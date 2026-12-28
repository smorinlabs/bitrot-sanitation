//! Checked-blocker references (P03-T07) and `blocker evaluate` (P03-T05;
//! design §8.2, FR-STAT-5, FR-STAT-8).

use std::path::Path;

use serde::Serialize;
use serde_json::json;

use super::cloud::{Checks, CloudChecks};
use super::{Actor, BlockerView, Scope, Services};
use crate::context::Caller;
use crate::error::BrotError;
use crate::model::{
    Action, BlockerKind, BlockerRow, BlockerState, ConditionKind, ObjectId, ObjectRow, Status,
};
use crate::ports::{EvalPorts, ForgePort};
use crate::store::{self, StoreRead, StoreTx};
use crate::types::{
    BranchMergedRef, Condition, RawLocator, Tri, branch_merged_reference, condition_owner,
    evaluate_declared, is_legacy_branch_merged,
};

/// `why` with the `<object>` and `<blocker>` placeholders filled in.
fn name_ids(why: &str, b: &BlockerRow) -> String {
    why.replace("<object>", &b.object_id.to_string())
        .replace("<blocker>", &b.id.to_string())
}

/// Whether blockers on an object in `status` are evaluated: not on a
/// finished object (as `blocker list` hides them) nor on one a clean has
/// claimed (design §9).
pub(super) const fn evaluable(status: Status) -> bool {
    !matches!(status, Status::Cleaned | Status::Gone | Status::Cleaning)
}

/// `object-cleaned`: true only when the target's stored status is
/// `cleaned` (design §6.2); a missing target is unknown.
pub(super) fn object_cleaned(r: &dyn StoreRead, reference: Option<&str>) -> Result<Tri, BrotError> {
    let Some(id) = reference.and_then(|s| s.parse::<ObjectId>().ok()) else {
        return Ok(Tri::Unknown(format!(
            "'{}' is not an object ID",
            reference.unwrap_or("")
        )));
    };
    Ok(match r.object(id)? {
        Some(o) if o.needs_close_verification() => {
            Tri::FalseBecause(
                "target auto-close is unverified; run 'brot reconcile --verify-only --all' (add '--network' for PRs or remote branches if network checks are disabled)"
                    .to_owned(),
            )
        }
        Some(o) if o.status == Status::Cleaned => Tri::True,
        Some(_) => Tri::False,
        None => Tri::Unknown(format!("no object {id}")),
    })
}

/// Checked blockers to evaluate on `objects` (design §8.2): open or
/// satisfied ones, on objects whose status allows evaluation.
pub(super) fn evaluation_candidates(
    r: &dyn StoreRead,
    objects: &[ObjectRow],
) -> Result<Vec<BlockerRow>, BrotError> {
    let ids: Vec<ObjectId> = objects
        .iter()
        .filter(|o| evaluable(o.status))
        .map(|o| o.id)
        .collect();
    Ok(r.blockers(None)?
        .into_iter()
        .filter(|b| {
            matches!(b.state, BlockerState::Open | BlockerState::Satisfied)
                && b.kind == BlockerKind::Checked
                && ids.contains(&b.object_id)
        })
        .collect())
}

/// Checked blockers (`Open` or `Satisfied`) on a single `object clean`
/// target, explicitly including Stage 1 `Status::Gone` targets entering the
/// dedicated `already-gone` convergence path (ADR-0001 §2.2 item 6).
pub(super) fn evaluation_candidates_for_clean_target(
    r: &dyn StoreRead,
    id: ObjectId,
) -> Result<Vec<BlockerRow>, BrotError> {
    Ok(r.blockers(Some(id))?
        .into_iter()
        .filter(|b| {
            matches!(b.state, BlockerState::Open | BlockerState::Satisfied)
                && b.kind == BlockerKind::Checked
        })
        .collect())
}

/// Open or satisfied `branch-merged` blockers on `objects` whose
/// reference is the raw `--ref` text v0.2.1 stored (review E5). They can
/// never be evaluated; `doctor` lists them as a note.
pub fn legacy_branch_blockers(
    r: &dyn StoreRead,
    objects: &[ObjectRow],
) -> Result<Vec<BlockerView>, BrotError> {
    Ok(evaluation_candidates(r, objects)?
        .into_iter()
        .filter(|b| {
            b.condition == Some(ConditionKind::BranchMerged)
                && b.reference.as_deref().is_some_and(is_legacy_branch_merged)
        })
        .map(BlockerView::from)
        .collect())
}

/// A blocker's state after a result: true satisfies, false (re)opens,
/// unknown keeps the state.
pub(super) const fn next_state(tri: &Tri, current: BlockerState) -> BlockerState {
    match tri {
        Tri::True => BlockerState::Satisfied,
        Tri::False | Tri::FalseBecause(_) => BlockerState::Open,
        Tri::Unknown(_) => current,
    }
}

/// Hints to show after adding blocker `b` (P03 F1): a `branch-merged`
/// blocker on a branch its base already contains stays open until the
/// branch gets commits of its own and they are merged.
#[must_use]
pub fn blocker_hints(b: &BlockerView) -> Vec<String> {
    let parsed = match (b.condition, b.reference.as_deref()) {
        (Some(ConditionKind::BranchMerged), Some(r)) => BranchMergedRef::parse(r),
        _ => None,
    };
    parsed
        .filter(|r| r.contained_at_add)
        .map(|r| {
            format!(
                "{} has no commits beyond {} yet; {} stays open until the branch gets \
                 commits of its own and a merge commit brings them into {}; work \
                 fast-forwarded into the base does not count: resolve it by hand, or use a \
                 pr-merged-or-closed blocker",
                r.reference, r.base, b.id, r.base
            )
        })
        .into_iter()
        .collect()
}

/// One check's result and the time it ran (review E2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Timed {
    pub(super) blocker: BlockerRow,
    pub(super) tri: Option<Tri>,
    pub(super) at: String,
}

/// One blocker evaluated by `blocker evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockerEvaluation {
    /// The blocker after the evaluation was recorded.
    pub blocker: BlockerView,
    /// `true`, `false`, or `unknown`.
    pub result: &'static str,
    /// Why the result is `unknown`.
    pub reason: Option<String>,
    /// Whether the blocker's state changed (and a `blocker-evaluate`
    /// action was appended).
    pub changed: bool,
}

impl Services<'_> {
    /// `blocker evaluate` (design §8.2; FR-STAT-5, 8).
    ///
    /// # Errors
    /// Storage failure.
    ///
    /// Evaluates every open or satisfied `checked` blocker on the objects in
    /// scope, the same objects `blocker list` covers, through the type that
    /// owns each condition (`object-cleaned` from the store). Evaluation
    /// runs outside any transaction, since `pr-merged-or-closed` makes a
    /// network call (NFR-2a). One short write then stores each result and
    /// time (FR-STAT-8). `true` satisfies an open blocker and `false`
    /// reopens a satisfied one; either change appends a `blocker-evaluate`
    /// action and recomputes the object's status in the same transaction
    /// (FR-OBJ-4a). `unknown` keeps the state. A `resolved` blocker is never
    /// evaluated, including one resolved in between.
    ///
    /// The forge is passed in rather than held by [`Services`], so only the
    /// evaluating commands can reach the network.
    ///
    /// # Errors
    /// Storage failure.
    pub fn blocker_evaluate(
        &self,
        caller: &Caller,
        scope: Scope,
        forge: &dyn ForgePort,
        checks: Checks<'_>,
    ) -> Result<Vec<BlockerEvaluation>, BrotError> {
        self.blocker_refresh(caller, scope, forge, checks)
            .map(|(out, _)| out)
    }

    /// [`Self::blocker_evaluate`], also returning how many candidates were
    /// left unchecked because [`ForgePort::expired`] reported the refresh
    /// deadline (design §5). The deadline is not an interrupt: no further
    /// check starts, the check it cut is dropped, and every result
    /// gathered before it is recorded with its own check time. A signal
    /// ([`ForgePort::cancelled`]) still writes nothing, except the
    /// `check-run` entries of check commands that already ran.
    ///
    /// `cloud-gone` runs the cloud object's check command through
    /// `checks` (design §11), only for a cloud object in the evaluated
    /// scope and at most once per call; each run appends a `check-run`
    /// action at once. With [`Checks::Skip`] (the session-start refresh),
    /// `cloud-gone` blockers are not evaluated at all: their stored state
    /// and last result stay as they are.
    ///
    /// # Errors
    /// Storage failure; `BROT901` to `BROT903` after a signal.
    pub fn blocker_refresh(
        &self,
        caller: &Caller,
        scope: Scope,
        forge: &dyn ForgePort,
        checks: Checks<'_>,
    ) -> Result<(Vec<BlockerEvaluation>, usize), BrotError> {
        self.refresh_selected(caller, forge, checks, |r| {
            Self::scoped_objects(r, caller, scope)
        })
    }

    /// Re-evaluate only one object's checked conditions. This lets a
    /// borrower refresh the exact dependency without using machine-wide
    /// scope or manually releasing another session's hold.
    ///
    /// # Errors
    /// As for [`Self::blocker_refresh`], plus `BROT301` for an unknown ID.
    pub fn blocker_refresh_object(
        &self,
        caller: &Caller,
        id: ObjectId,
        forge: &dyn ForgePort,
        checks: Checks<'_>,
    ) -> Result<(Vec<BlockerEvaluation>, usize), BrotError> {
        self.refresh_selected(caller, forge, checks, |r| {
            Ok(vec![super::require_object(r, id)?])
        })
    }

    fn refresh_selected(
        &self,
        caller: &Caller,
        forge: &dyn ForgePort,
        checks: Checks<'_>,
        select: impl Fn(&dyn StoreRead) -> Result<Vec<ObjectRow>, BrotError>,
    ) -> Result<(Vec<BlockerEvaluation>, usize), BrotError> {
        // Resolve the caller first, read-only, so an unknown session fails
        // before any check (and any network call) runs (review N5).
        let (actor, mut candidates, objects) = store::read(self.store, |r| {
            let actor = super::doctor_core::observed_actor(r, caller)?;
            let objects = select(r)?;
            Ok((actor, evaluation_candidates(r, &objects)?, objects))
        })?;
        let cloud = CloudChecks::new(checks, caller, "blocker-evaluate", &objects);
        if !cloud.runs() {
            candidates.retain(|b| b.condition != Some(ConditionKind::CloudGone));
        }
        if candidates.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let total = candidates.len();
        let results = self.evaluate_timed(candidates, forge, &cloud);
        let left = total - results.len();
        if forge.cancelled() || cloud.interrupted() {
            return Err(cloud.stopped(forge, "interrupted; nothing was written"));
        }
        let now = self.now();
        // The actor was resolved read-only, like doctor's: evaluating
        // revives or creates no session (review E4).
        let mut out = store::write(self.store, |tx| {
            self.record_timed(tx, &actor, &results, &now)
        })?;
        out.sort_by_key(|e| e.blocker.id);
        Ok((out, left))
    }

    /// Evaluate each candidate outside any transaction. Blockers never
    /// evaluated go first, then the oldest `last_evaluated_at`, so a
    /// refresh stopped by its deadline makes progress the next time
    /// (review X2); among equals, network checks (`pr-merged-or-closed`, `cloud-gone`)
    /// go before local ones, so a local result is as fresh as possible
    /// when written. Each result carries the time
    /// taken just before its own check (review E2), so "as of" is never
    /// later than what the check saw. `None` marks `object-cleaned`, which
    /// is read from the store when recorded.
    pub(super) fn evaluate_timed(
        &self,
        mut candidates: Vec<BlockerRow>,
        forge: &dyn ForgePort,
        cloud: &CloudChecks<'_>,
    ) -> Vec<Timed> {
        let ports = EvalPorts {
            local: self.ports,
            forge,
        };
        candidates.sort_by(|a, b| {
            let key = |b: &BlockerRow| {
                (
                    b.last_evaluated_at.is_some(),
                    b.last_evaluated_at.clone(),
                    !matches!(
                        b.condition,
                        Some(ConditionKind::PrMergedOrClosed | ConditionKind::CloudGone)
                    ),
                    b.id,
                )
            };
            key(a).cmp(&key(b))
        });
        let mut out = Vec::new();
        for b in candidates {
            // A pending signal or the refresh deadline stops between
            // blockers (review E3, X2).
            if forge.cancelled() || forge.expired() || cloud.interrupted() {
                break;
            }
            let at = self.now();
            let tri = self.evaluate_one(&b, &ports, cloud);
            // A check the deadline cut is not a result.
            if forge.expired() {
                break;
            }
            out.push(Timed {
                blocker: b,
                tri,
                at,
            });
        }
        out
    }

    /// Store evaluation results inside the caller's write (FR-STAT-8):
    /// each result with its own check time as its `last_evaluated_at`
    /// (`object-cleaned`, read here, gets `now`), the state change, a
    /// `blocker-evaluate` action per change, and the object's recomputed
    /// status (FR-OBJ-4a).
    pub(super) fn record_timed(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        results: &[Timed],
        now: &str,
    ) -> Result<Vec<BlockerEvaluation>, BrotError> {
        self.record_timed_inner(tx, actor, results, now, false)
    }

    /// Like [`Self::record_timed`], additionally permitting recording blocker
    /// evaluations on a Stage 1 `Status::Gone` object during `object clean`
    /// `already-gone` convergence (ADR-0001 §2.2 item 6).
    pub(super) fn record_timed_for_clean_target(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        results: &[Timed],
        now: &str,
    ) -> Result<Vec<BlockerEvaluation>, BrotError> {
        self.record_timed_inner(tx, actor, results, now, true)
    }

    fn record_timed_inner(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        results: &[Timed],
        now: &str,
        allow_gone: bool,
    ) -> Result<Vec<BlockerEvaluation>, BrotError> {
        let mut out = Vec::new();
        for Timed {
            blocker: b,
            tri,
            at,
        } in results
        {
            let Some(current) = tx.blocker(b.id)? else {
                continue;
            };
            // Re-check what the read saw: the blocker may have been
            // resolved, or its object claimed or finished, meanwhile.
            let skipped = tx
                .object(b.object_id)?
                .is_none_or(|o| !(evaluable(o.status) || (allow_gone && o.status == Status::Gone)));
            if current.state == BlockerState::Resolved || skipped {
                continue;
            }
            let (tri, at) = match tri {
                Some(t) => (t.clone(), at.as_str()),
                None => (object_cleaned(tx, current.reference.as_deref())?, now),
            };
            let state = next_state(&tri, current.state);
            tx.record_evaluation(b.id, tri.as_str(), state, at)?;
            let changed = state != current.state;
            if changed {
                self.log(
                    tx,
                    actor,
                    Action::BlockerEvaluate,
                    Some(b.object_id),
                    &json!({
                        "blocker": b.id,
                        "condition": current.condition,
                        "result": tri.as_str(),
                        "from": current.state,
                        "to": state,
                    }),
                    now,
                )?;
                Self::refresh(tx, b.object_id, None, None, false, now)?;
            }
            let blocker = tx
                .blocker(b.id)?
                .map(BlockerView::from)
                .ok_or_else(|| super::not_found(format!("blocker {}", b.id)))?;
            out.push(BlockerEvaluation {
                blocker,
                result: tri.as_str(),
                reason: match tri {
                    Tri::Unknown(r) | Tri::FalseBecause(r) => Some(r),
                    _ => None,
                },
                changed,
            });
        }
        Ok(out)
    }

    /// Evaluate one blocker through its condition's owning type; `None` for
    /// `object-cleaned`, which is read from the store inside the write.
    fn evaluate_one(
        &self,
        b: &BlockerRow,
        ports: &EvalPorts<'_>,
        cloud: &CloudChecks<'_>,
    ) -> Option<Tri> {
        let (Some(kind), Some(reference)) = (b.condition, b.reference.as_deref()) else {
            return Some(Tri::Unknown("the blocker has no condition".to_owned()));
        };
        // The check command is stored with the cloud object, not in the
        // reference, so the service runs it (design §11).
        if kind == ConditionKind::CloudGone {
            return Some(cloud.cloud_gone(self, reference));
        }
        let owner = condition_owner(kind)?;
        Some(match self.types.get(owner) {
            Ok(t) => match evaluate_declared(t, &Condition { kind, reference }, ports) {
                // Name the object and blocker in the advice (E5, N3).
                Tri::Unknown(why) if kind == ConditionKind::BranchMerged => {
                    Tri::Unknown(name_ids(&why, b))
                }
                Tri::FalseBecause(why) if kind == ConditionKind::BranchMerged => {
                    Tri::FalseBecause(name_ids(&why, b))
                }
                other => other,
            },
            Err(e) => Tri::Unknown(e.message),
        })
    }

    /// The canonical stored reference of a `branch-merged` or `cloud-gone`
    /// blocker, made by the owning object type (FR-OBJ-7 "exact
    /// reference").
    ///
    /// - `branch-merged`: the repository's common git dir, the branch's full
    ///   ref, and the base's full ref, resolved now with local git. The
    ///   repository is the one containing `cwd`, as for `object register
    ///   --type branch`.
    /// - `cloud-gone`: the reference must be a cloud locator.
    pub(super) fn checked_reference(
        &self,
        condition: ConditionKind,
        reference: &str,
        base: Option<&str>,
        cwd: Option<&Path>,
    ) -> Result<String, BrotError> {
        match condition {
            ConditionKind::BranchMerged => {
                let t = self.types.get("branch")?;
                let loc = t.canonicalize(
                    &RawLocator::with_cwd(reference, cwd.map(Path::to_path_buf)),
                    &self.ports,
                )?;
                branch_merged_reference(&loc, base, &self.ports)
            }
            ConditionKind::CloudGone => {
                let t = self.types.get("cloud")?;
                let loc = t.canonicalize(
                    &RawLocator::with_cwd(reference, cwd.map(Path::to_path_buf)),
                    &self.ports,
                )?;
                Ok(loc.display().to_owned())
            }
            _ => Ok(reference.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::context::{Caller, SessionRef};
    use crate::error::ErrorCode;
    use crate::fakes::{FakeForge, FakeFs, FakeGit, FakeRepo, FixedClock};
    use crate::model::{
        Action, BlockerId, BlockerState, ConditionKind, Harness, ObjectId, Source, Status,
    };
    use crate::ports::{Ports, PrState};
    use crate::service::{BlockerSpec, HostFacts, RegisterRequest, Scope, Services};
    use crate::store::{self, InMemoryStore};
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

    const FILE: &str = "/r/x/src/a.rs";

    struct World {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
        forge: FakeForge,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/r/x/.git").file(FILE);
            let git = FakeGit::new();
            git.repo(FakeRepo {
                common_dir: "/r/x/.git".into(),
                worktrees: vec!["/r/x".into()],
                remotes: [("origin".to_owned(), "https://github.com/o/x.git".to_owned())].into(),
                refs: [
                    "refs/heads/main".to_owned(),
                    "refs/heads/feat".to_owned(),
                    "refs/remotes/origin/main".to_owned(),
                ]
                .into(),
            });
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git,
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "host-a".to_owned(),
                    os_user: "s".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
                forge: FakeForge::new(),
            }
        }

        fn svc(&self) -> Services<'_> {
            Services {
                store: &self.store,
                types: &self.types,
                ports: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                clock: &self.clock,
                host: &self.host,
            }
        }

        fn object(&self) -> ObjectId {
            self.svc()
                .register(
                    &human(),
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(FILE, "/r/x"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
                .id
        }

        fn add(
            &self,
            condition: ConditionKind,
            reference: &str,
            base: Option<&str>,
        ) -> Result<Option<String>, crate::BrotError> {
            let o = self.object();
            self.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Checked {
                        condition,
                        reference: reference.to_owned(),
                        base: base.map(str::to_owned),
                    },
                    Path::new("/r/x/src"),
                )
                .map(|b| b.reference)
        }
    }

    fn human() -> Caller {
        Caller {
            session: None,
            source: Source::Human,
        }
    }

    #[test]
    fn branch_merged_stores_repository_full_ref_and_base() {
        let w = World::new();
        let want = "refs/heads/feat at sha-refs/heads/feat into refs/heads/main in /r/x/.git";
        let add = |r, b| w.add(ConditionKind::BranchMerged, r, b);
        assert_eq!(add("feat", Some("main")).unwrap().as_deref(), Some(want));
        assert_eq!(
            add("refs/heads/feat", Some("refs/heads/main"))
                .unwrap()
                .as_deref(),
            Some(want)
        );
        let e = add("feat", None).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "no base and no origin/HEAD");
        let e = add("feat", Some("nope")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "unknown base");
        w.git
            .symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/main");
        assert_eq!(
            add("feat", None).unwrap().as_deref(),
            Some(
                "refs/heads/feat at sha-refs/heads/feat into refs/remotes/origin/main in /r/x/.git"
            )
        );
    }

    /// P03 F1: adding a blocker on a branch its base already contains
    /// gives a hint; any other blocker gives none.
    #[test]
    fn a_branch_already_in_its_base_gets_a_hint() {
        let w = World::new();
        let o = w.object();
        let spec = |reference: &str| BlockerSpec::Checked {
            condition: ConditionKind::BranchMerged,
            reference: reference.to_owned(),
            base: Some("main".to_owned()),
        };
        let add = |reference| {
            w.svc()
                .blocker_add(&human(), o, &spec(reference), Path::new("/r/x/src"))
                .unwrap()
        };
        let pending = add("feat");
        assert!(super::blocker_hints(&pending).is_empty());
        w.git.merged("refs/heads/feat", "refs/heads/main");
        let fresh = add("refs/heads/feat");
        assert_eq!(
            super::blocker_hints(&fresh),
            vec![format!(
                "refs/heads/feat has no commits beyond refs/heads/main yet; {} stays open \
                 until the branch gets commits of its own and a merge commit brings them \
                 into refs/heads/main; work fast-forwarded into the base does not count: \
                 resolve it by hand, or use a pr-merged-or-closed blocker",
                fresh.id
            )]
        );
    }

    #[test]
    fn cloud_gone_needs_a_cloud_locator() {
        let w = World::new();
        let add = |r| w.add(ConditionKind::CloudGone, r, None);
        assert_eq!(
            add("  gcp/p/us-central1/run.service/api/v2 ")
                .unwrap()
                .as_deref(),
            Some("gcp/p/us-central1/run.service/api/v2")
        );
        for bad in ["api", "gcp/p/us-central1/run.service", "gcp//r/t/id"] {
            assert_eq!(add(bad).unwrap_err().code, ErrorCode::Usage, "{bad}");
        }
    }

    #[test]
    fn base_applies_only_to_branch_merged() {
        let w = World::new();
        let e = w
            .add(ConditionKind::PathAbsent, FILE, Some("main"))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
    }

    const PR: &str = "https://github.com/o/x/pull/12";
    const OTHER: &str = "/r/x/src/b.rs";

    impl World {
        fn register_file(&self, caller: &Caller, path: &str) -> ObjectId {
            self.fs.file(path);
            self.svc()
                .register(
                    caller,
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(path, "/r/x"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
                .id
        }

        fn block(&self, o: ObjectId, condition: ConditionKind, reference: &str) -> BlockerId {
            self.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Checked {
                        condition,
                        reference: reference.to_owned(),
                        base: (condition == ConditionKind::BranchMerged).then(|| "main".to_owned()),
                    },
                    Path::new("/r/x/src"),
                )
                .unwrap()
                .id
        }

        fn hold(&self, o: ObjectId) -> BlockerId {
            self.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Agent {
                        text: "wait for the demo".to_owned(),
                        reference: None,
                    },
                    Path::new("/r/x"),
                )
                .unwrap()
                .id
        }

        fn evaluate(&self, caller: &Caller, scope: Scope) -> Vec<super::BlockerEvaluation> {
            self.svc()
                .blocker_evaluate(caller, scope, &self.forge, crate::service::NO_CHECKS)
                .unwrap()
        }

        fn row(&self, id: BlockerId) -> crate::model::BlockerRow {
            store::read(&self.store, |r| r.blocker(id))
                .unwrap()
                .unwrap()
        }

        fn status(&self, o: ObjectId) -> (Status, String) {
            let o = store::read(&self.store, |r| r.object(o)).unwrap().unwrap();
            (o.status, o.status_reason)
        }

        fn evaluate_actions(&self) -> usize {
            store::read(&self.store, |r| r.actions(None))
                .unwrap()
                .iter()
                .filter(|a| a.action == Action::BlockerEvaluate)
                .count()
        }
    }

    #[test]
    fn true_results_satisfy_blockers_and_update_the_object() {
        let w = World::new();
        w.forge.pr(PR, PrState::Merged);
        let a = w.object();
        let pr = w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let gone = w.block(a, ConditionKind::PathAbsent, "/r/x/src/never.rs");
        let present = w.block(a, ConditionKind::PathAbsent, FILE);
        let hold = w.hold(a);
        let b = w.register_file(&human(), OTHER);
        let merged = w.block(b, ConditionKind::BranchMerged, "feat");
        // Merged after the blocker was added, so the work it waited for landed.
        w.git.merged("sha-refs/heads/feat", "sha-refs/heads/main");
        let cleaned = w.block(b, ConditionKind::ObjectCleaned, &a.to_string());

        let out = w.evaluate(&human(), Scope::All);
        let got: Vec<_> = out
            .iter()
            .map(|e| (e.blocker.id, e.result, e.changed, e.blocker.state))
            .collect();
        assert_eq!(
            got,
            vec![
                (pr, "true", true, BlockerState::Satisfied),
                (gone, "true", true, BlockerState::Satisfied),
                (present, "false", false, BlockerState::Open),
                (merged, "true", true, BlockerState::Satisfied),
                (cleaned, "false", false, BlockerState::Open),
            ],
            "agent blockers are never evaluated"
        );
        assert!(out.iter().all(|e| e.reason.is_none()));
        assert_eq!(w.row(hold).last_result, None);
        let r = w.row(present);
        assert_eq!(r.last_result.as_deref(), Some("false"));
        assert!(r.last_evaluated_at.is_some(), "every result is stamped");
        assert_eq!(w.row(pr).last_result.as_deref(), Some("true"));
        assert_eq!(w.evaluate_actions(), 3, "one action per state change");
        assert_eq!(w.status(a), (Status::Blocked, "2 open blockers".to_owned()));
        assert_eq!(w.status(b), (Status::Blocked, "1 open blocker".to_owned()));

        // object-cleaned turns true once its target is cleaned.
        w.fs.remove(FILE);
        w.svc()
            .object_mark_cleaned(&human(), a, None, crate::service::NO_CHECKS)
            .unwrap();
        let out = w.evaluate(&human(), Scope::All);
        assert_eq!(
            out.iter()
                .map(|e| (e.blocker.id, e.result))
                .collect::<Vec<_>>(),
            vec![(merged, "true"), (cleaned, "true")],
            "a cleaned object's blockers are not evaluated; b's satisfied one is re-checked"
        );
        assert_eq!(w.status(b), (Status::Active, "no open blockers".to_owned()));
        assert_eq!(w.evaluate_actions(), 4);
    }

    #[test]
    fn unknown_never_satisfies_and_appends_no_action() {
        let w = World::new();
        w.forge.fail();
        let a = w.object();
        let pr = w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let before = store::read(&w.store, |r| r.object(a)).unwrap().unwrap();
        let out = w.evaluate(&human(), Scope::All);
        let e = &out[0];
        assert_eq!((e.blocker.id, e.result, e.changed), (pr, "unknown", false));
        assert!(e.reason.as_deref().unwrap_or("").contains("not logged in"));
        let r = w.row(pr);
        assert_eq!(r.state, BlockerState::Open);
        assert_eq!(r.last_result.as_deref(), Some("unknown"));
        assert!(r.last_evaluated_at.is_some());
        assert_eq!(w.evaluate_actions(), 0);
        let after = store::read(&w.store, |r| r.object(a)).unwrap().unwrap();
        assert_eq!(after.status, Status::Blocked);
        assert_eq!(after.status_checked_at, before.status_checked_at);
    }

    #[test]
    fn re_evaluation_without_a_change_only_restamps() {
        let w = World::new();
        let a = w.object();
        let b = w.block(a, ConditionKind::PathAbsent, FILE);
        w.evaluate(&human(), Scope::All);
        let first = w.row(b).last_evaluated_at;
        let out = w.evaluate(&human(), Scope::All);
        assert!(!out[0].changed);
        assert!(w.row(b).last_evaluated_at > first);
        assert_eq!(w.evaluate_actions(), 0);
        w.fs.remove(FILE);
        let out = w.evaluate(&human(), Scope::All);
        assert!(out[0].changed);
        let again = w.evaluate(&human(), Scope::All);
        assert_eq!(
            again
                .iter()
                .map(|e| (e.blocker.id, e.result, e.changed))
                .collect::<Vec<_>>(),
            vec![(b, "true", false)],
            "a satisfied blocker is re-checked, and stays satisfied"
        );
        assert_eq!(w.evaluate_actions(), 1);
    }

    /// P03 F2: a satisfied blocker whose condition is false again reopens,
    /// with an action and the object's status recomputed; `unknown` keeps
    /// it satisfied.
    #[test]
    fn satisfied_blockers_reopen_when_false_again() {
        let w = World::new();
        w.forge.pr(PR, PrState::Merged);
        let a = w.object();
        let path = w.block(a, ConditionKind::PathAbsent, "/r/x/src/later.rs");
        let pr = w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let out = w.evaluate(&human(), Scope::All);
        assert!(
            out.iter()
                .all(|e| e.changed && e.blocker.state == BlockerState::Satisfied)
        );
        assert_eq!(w.status(a), (Status::Active, "no open blockers".to_owned()));
        assert_eq!(w.evaluate_actions(), 2);

        w.fs.file("/r/x/src/later.rs");
        w.forge.fail();
        let out = w.evaluate(&human(), Scope::All);
        let got: Vec<_> = out
            .iter()
            .map(|e| (e.blocker.id, e.result, e.changed, e.blocker.state))
            .collect();
        assert_eq!(
            got,
            vec![
                (path, "false", true, BlockerState::Open),
                (pr, "unknown", false, BlockerState::Satisfied),
            ]
        );
        assert_eq!(w.row(pr).last_result.as_deref(), Some("unknown"));
        assert_eq!(w.evaluate_actions(), 3);
        assert_eq!(w.status(a), (Status::Blocked, "1 open blocker".to_owned()));
        let last = store::read(&w.store, |r| r.actions(None)).unwrap();
        let detail: serde_json::Value = serde_json::from_str(&last.last().unwrap().detail).unwrap();
        assert_eq!(
            (detail["from"].as_str(), detail["to"].as_str()),
            (Some("satisfied"), Some("open"))
        );
        let listed = w.svc().blocker_list(&human(), Scope::All).unwrap();
        assert_eq!(listed.iter().map(|b| b.id).collect::<Vec<_>>(), vec![path]);
    }

    #[test]
    fn scope_follows_blocker_list() {
        let w = World::new();
        w.forge.pr(PR, PrState::Open);
        let mine = Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, "s1")),
            source: Source::Agent,
        };
        let theirs = Caller {
            session: Some(SessionRef::from_harness(Harness::Codex, "s2")),
            source: Source::Agent,
        };
        let a = w.register_file(&mine, FILE);
        let b = w.register_file(&theirs, OTHER);
        w.block(a, ConditionKind::PrMergedOrClosed, PR);
        w.block(
            b,
            ConditionKind::PrMergedOrClosed,
            "https://github.com/o/x/pull/13",
        );
        let out = w.evaluate(&mine, Scope::Caller);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].blocker.object, a);
        assert_eq!(w.forge.calls(), vec![PR.to_owned()]);
        let unknown = Caller {
            session: Some(SessionRef::from_harness(Harness::Muse, "none")),
            source: Source::Agent,
        };
        assert!(w.evaluate(&unknown, Scope::Caller).is_empty());
        assert_eq!(w.evaluate(&mine, Scope::All).len(), 2);
    }

    #[test]
    fn resolved_blockers_are_not_evaluated() {
        let w = World::new();
        let a = w.object();
        let b = w.block(a, ConditionKind::PathAbsent, "/r/x/src/never.rs");
        w.svc().blocker_resolve(&human(), b, Some("done")).unwrap();
        assert!(w.evaluate(&human(), Scope::All).is_empty());
        assert_eq!(w.row(b).state, BlockerState::Resolved);
        assert_eq!(w.row(b).last_result, None);
    }

    /// FR-OBJ-7b: `blocker resolve` settles a satisfied blocker for good;
    /// resolving a resolved one changes nothing.
    #[test]
    fn resolving_a_satisfied_blocker_ends_its_evaluation() {
        let w = World::new();
        let agent = Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, "s1")),
            source: Source::Agent,
        };
        let a = w.register_file(&agent, FILE);
        let b = w.block(a, ConditionKind::PathAbsent, "/r/x/src/later.rs");
        w.evaluate(&human(), Scope::All);
        assert_eq!(w.row(b).state, BlockerState::Satisfied);
        let actions = |kind| {
            store::read(&w.store, |r| r.actions(None))
                .unwrap()
                .iter()
                .filter(|x| x.action == kind)
                .count()
        };
        let v = w.svc().blocker_resolve(&agent, b, Some("shipped")).unwrap();
        assert_eq!(v.state, BlockerState::Resolved);
        assert_eq!(v.resolved_note.as_deref(), Some("shipped"));
        assert!(v.resolved_by_session.is_some());
        assert!(v.resolved_at.is_some());
        assert_eq!(actions(Action::BlockerResolve), 1);
        // The path comes back: a resolved blocker is never re-evaluated.
        w.fs.file("/r/x/src/later.rs");
        assert!(w.evaluate(&human(), Scope::All).is_empty());
        assert_eq!(w.row(b).state, BlockerState::Resolved);
        assert_eq!(w.status(a).0, Status::Active);
        let again = w.svc().blocker_resolve(&human(), b, Some("again")).unwrap();
        assert_eq!(again, v, "resolving a resolved blocker changes nothing");
        assert_eq!(actions(Action::BlockerResolve), 1);
    }

    /// Review E5: a v0.2.1 `branch-merged` blocker is listed for doctor and
    /// evaluates `unknown` with instructions naming its object.
    #[test]
    fn v021_branch_blockers_are_listed_and_explained() {
        use crate::model::{BlockerKind, NewBlocker};
        let w = World::new();
        let a = w.object();
        let current = w.block(a, ConditionKind::PathAbsent, FILE);
        let legacy = store::write(&w.store, |tx| {
            tx.insert_blocker(
                a,
                &NewBlocker {
                    kind: BlockerKind::Checked,
                    condition: Some(ConditionKind::BranchMerged),
                    reference: Some("feature".to_owned()),
                    text: None,
                },
                None,
                "2026-11-12T09:00:00.000Z",
            )
        })
        .unwrap();
        let listed = store::read(&w.store, |r| {
            let objects = r.objects(None)?;
            super::legacy_branch_blockers(r, &objects)
        })
        .unwrap();
        assert_eq!(
            listed.iter().map(|b| b.id).collect::<Vec<_>>(),
            vec![legacy]
        );
        let out = w.evaluate(&human(), Scope::All);
        let e = out.iter().find(|e| e.blocker.id == legacy).unwrap();
        assert_eq!(e.result, "unknown");
        assert_eq!(
            e.reason.as_deref(),
            Some(
                "written by an older brot; add it again with `brot blocker add obj_1 \
                 --condition branch-merged --ref feature --base <base>` and resolve this one"
            )
        );
        assert!(out.iter().any(|e| e.blocker.id == current));
        // A resolved one is no longer listed.
        w.svc().blocker_resolve(&human(), legacy, None).unwrap();
        let listed = store::read(&w.store, |r| {
            let objects = r.objects(None)?;
            super::legacy_branch_blockers(r, &objects)
        })
        .unwrap();
        assert!(listed.is_empty());
    }

    /// A forge whose call re-creates a path, like a file put back while a
    /// slow `gh` call runs.
    struct RecreatingForge<'a> {
        fs: &'a FakeFs,
        path: &'static str,
    }

    impl crate::ports::ForgePort for RecreatingForge<'_> {
        fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
            self.fs.file(self.path);
            Ok(PrState::Merged)
        }
    }

    /// Review E2: network checks run first and each result carries the
    /// time its own check ran, so a path re-created during a `gh` call is
    /// seen, not stamped absent as of the end of the run.
    #[test]
    fn each_result_carries_the_time_its_check_ran() {
        let w = World::new();
        let a = w.object();
        let path = w.block(a, ConditionKind::PathAbsent, "/r/x/src/later.rs");
        let pr = w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let forge = RecreatingForge {
            fs: &w.fs,
            path: "/r/x/src/later.rs",
        };
        let out = w
            .svc()
            .blocker_evaluate(&human(), Scope::All, &forge, crate::service::NO_CHECKS)
            .unwrap();
        let result = |id| out.iter().find(|e| e.blocker.id == id).unwrap().result;
        assert_eq!(result(pr), "true");
        assert_eq!(
            result(path),
            "false",
            "the path was back before it was checked"
        );
        let (p, q) = (w.row(pr), w.row(path));
        assert!(
            p.last_evaluated_at < q.last_evaluated_at,
            "{:?} then {:?}",
            p.last_evaluated_at,
            q.last_evaluated_at
        );
        assert_eq!(
            out.iter().map(|e| e.blocker.id).collect::<Vec<_>>(),
            vec![path, pr],
            "output stays in blocker order"
        );
    }

    /// Review E4: evaluation resolves the caller read-only: it neither
    /// revives a presumed-dead session nor creates one.
    #[test]
    fn evaluation_does_not_revive_or_create_the_caller_session() {
        use crate::model::Liveness;
        let w = World::new();
        let dead = Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, "dead")),
            source: Source::Agent,
        };
        let a = w.register_file(&dead, OTHER);
        w.block(a, ConditionKind::PathAbsent, "/r/x/src/never.rs");
        let sid = store::write(&w.store, |tx| {
            let s = tx
                .session_by_harness(&Harness::ClaudeCode.slug(), "dead")?
                .expect("session")
                .id;
            tx.set_session_liveness(s, Liveness::PresumedDead, "2026-11-12T09:30:00.000Z")?;
            tx.set_orphaned(a, true, "2026-11-12T09:30:00.000Z")?;
            Ok(s)
        })
        .unwrap();
        let out = w.evaluate(&dead, Scope::Caller);
        assert!(out[0].changed, "the blocker flipped");
        let (session, orphaned) = store::read(&w.store, |r| {
            Ok((
                r.session(sid)?.expect("session"),
                r.object(a)?.expect("object").orphaned,
            ))
        })
        .unwrap();
        assert_eq!(session.liveness, Liveness::PresumedDead, "not revived");
        assert!(orphaned, "not adopted");
        let actions = store::read(&w.store, |r| r.actions(None)).unwrap();
        let last = actions.last().unwrap();
        assert_eq!(last.action, Action::BlockerEvaluate);
        assert_eq!(
            last.session_id,
            Some(sid),
            "attributed to the existing session"
        );

        // An unseen caller session is not created.
        let b = w.object();
        w.block(b, ConditionKind::PathAbsent, "/r/x/src/also-never.rs");
        let before = store::read(&w.store, |r| r.sessions()).unwrap().len();
        let stranger = Caller {
            session: Some(SessionRef::from_harness(Harness::Codex, "unseen")),
            source: Source::Agent,
        };
        let out = w.evaluate(&stranger, Scope::All);
        assert!(out.iter().any(|e| e.changed));
        assert_eq!(
            store::read(&w.store, |r| r.sessions()).unwrap().len(),
            before
        );
        let last = store::read(&w.store, |r| r.actions(None)).unwrap();
        assert_eq!(last.last().unwrap().session_id, None);
    }

    /// A forge that reports a pending signal once it has been called.
    struct CancelsAfterOneCall(std::sync::atomic::AtomicBool);

    impl crate::ports::ForgePort for CancelsAfterOneCall {
        fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(PrState::Merged)
        }
        fn cancelled(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// Review E3: a signal noticed between blockers stops the evaluation,
    /// which then writes nothing and fails with BROT901.
    #[test]
    fn a_cancelled_evaluation_writes_nothing() {
        let w = World::new();
        let a = w.object();
        let pr = w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let path = w.block(a, ConditionKind::PathAbsent, "/r/x/src/never.rs");
        let forge = CancelsAfterOneCall(std::sync::atomic::AtomicBool::new(false));
        let before = store::read(&w.store, |r| r.actions(None)).unwrap().len();
        let e = w
            .svc()
            .blocker_evaluate(&human(), Scope::All, &forge, crate::service::NO_CHECKS)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Interrupted);
        for id in [pr, path] {
            let r = w.row(id);
            assert_eq!((r.state, r.last_result), (BlockerState::Open, None), "{id}");
        }
        assert_eq!(
            store::read(&w.store, |r| r.actions(None)).unwrap().len(),
            before
        );
    }

    /// Review N3: the branch-merged advice names the blocker to resolve.
    #[test]
    fn branch_merged_advice_names_the_blocker() {
        let w = World::new();
        let a = w.object();
        w.git.tip("refs/heads/feat", "x1");
        let b = w.block(a, ConditionKind::BranchMerged, "feat");
        w.git.tip("refs/heads/feat", "sha-refs/heads/main");
        let out = w.evaluate(&human(), Scope::All);
        let why = out[0].reason.clone().unwrap_or_default();
        assert!(
            why.contains(&format!("`brot blocker resolve {b}`")),
            "{why}"
        );
        assert!(!why.contains("<blocker>"), "{why}");
    }

    /// Review N5: an unknown `--session ses_N` fails before any check runs.
    #[test]
    fn an_unknown_session_fails_before_any_check() {
        let w = World::new();
        w.forge.pr(PR, PrState::Merged);
        let a = w.object();
        w.block(a, ConditionKind::PrMergedOrClosed, PR);
        let ghost = Caller {
            session: Some(SessionRef::Id(crate::model::SessionId(999))),
            source: Source::Agent,
        };
        let e = w
            .svc()
            .blocker_evaluate(&ghost, Scope::All, &w.forge, crate::service::NO_CHECKS)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(w.forge.calls().is_empty(), "no network check ran");
    }
}
