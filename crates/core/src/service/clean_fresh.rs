//! Stage 2 of the clean pipeline, fresh status (design §9.1 steps 2a–2g;
//! FR-OBJ-4c). Lane E.
//!
//! Every fact is gathered outside any transaction; the one correction write
//! of step 2g re-reads the row and writes nothing if it moved meanwhile.
//! Nothing here names a type except [`UNKNOWN_BY_NATURE`]: each type's own
//! `canonicalize`, `locate` and `check` decide, so a type whose `check` is
//! not built yet surfaces that error.

use std::path::Path;

use serde_json::json;

use super::Services;
use super::cloud::{CLEAN_SKIPS_CHECKS, Checks, CloudChecks};
use super::evaluate::{Timed, evaluation_candidates_for_clean_target, next_state, object_cleaned};
use crate::clean::TypeCheck;
use crate::clean::plan_view::NotEvaluated;
use crate::config::Config;
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BlockerState, ConditionKind, Intent, LedgerState, ObjectRow, ObservedConfidence,
    ObservedState, Status,
};
use crate::ports::{EvalPorts, LivenessPort, LockMode, LockName, LockPort};
use crate::status::{StatusFacts, derive_status};
use crate::store;
use crate::types::{CheckPorts, Existence, Locator, ObjectType, ObjectView, RawLocator};

/// What stage 2 reads.
#[derive(Clone, Copy)]
pub struct FreshDeps<'a> {
    /// The caller, who the step-2g writes are attributed to.
    pub caller: &'a Caller,
    /// Blocker evaluation (step 2c).
    pub eval: EvalPorts<'a>,
    /// The type check (step 2e).
    pub check: CheckPorts<'a>,
    /// Session liveness (step 2f).
    pub liveness: &'a dyn LivenessPort,
    /// The effective configuration.
    pub config: &'a Config,
    /// The object locks: a `gone` correction is written only under the
    /// object's lock, after `locate` again (review R2-N7).
    pub locks: &'a dyn LockPort,
    /// Stage 1's `git worktree list` answer when already queried for a
    /// `Status::Gone` worktree (`Some(true)` = listed, `Some(false)` = not
    /// listed, `None` = not yet queried), preventing duplicate git calls.
    pub worktree_listed: Option<bool>,
}

/// The fresh facts of one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fresh {
    /// The fresh status (step 2g).
    pub status: Status,
    /// Its reason.
    pub reason: String,
    /// The recomputed `needs_validation` (step 2d).
    pub needs_validation: bool,
    /// The step-2e check result, which stage 4 acts on.
    pub check: TypeCheck,
    /// Whether the object's sessions read as orphaned (step 2f).
    pub orphaned: bool,
    /// The blockers step 2c left out because evaluating them would run a
    /// check command (design §9.3, §11); their stored state stands.
    pub not_evaluated: Vec<crate::clean::plan_view::NotEvaluated>,
    /// True when the target is positively verified absent with zero remaining
    /// physical or remote effects and enters the dedicated `already-gone`
    /// convergence path (ADR-0001 §2.2 item 6).
    pub already_gone: bool,
    /// Live open blocker count after Step 2c re-evaluation (carried explicitly
    /// because `derive_status_only` projects verified-absent `Gone` ahead of
    /// `Blocked`).
    pub open_blockers: usize,
    /// Evaluated Step 2c blockers awaiting atomic persistence in
    /// `stage10_already_gone` (empty when already written or none existed).
    pub(super) timed_blockers: Vec<Timed>,
}

/// The types whose existence cannot be checked locally by their nature:
/// for them an `Unknown` from `locate` is not a refusal. Every other type
/// refuses an unknown existence with `BROT502` (fail closed, step 2b).
pub const UNKNOWN_BY_NATURE: &[&str] = &["custom", "cloud", "pr"];

/// Why a live object found missing becomes `gone` here.
const GONE_REASON: &str = "found missing by object clean";
/// Why a `gone` object found present again becomes `active` (step 2b).
const BACK_REASON: &str = "found present again by object clean; needs validation";
/// Reason carried when an absent target enters `already-gone` convergence.
const ALREADY_GONE_REASON: &str = "already gone; confirmed absent by object clean";

/// Whether an object whose `locate` returned `Existence::Gone` has zero
/// remaining physical or remote effects (eligible for `already-gone`
/// convergence rather than stale worktree pruning or cloud check-command flow).
fn absent_has_no_remaining_effects(
    row: &ObjectRow,
    t: &dyn ObjectType,
    stored: &Locator,
    deps: &FreshDeps<'_>,
) -> bool {
    if super::cloud::has_check(row) {
        return false;
    }
    if t.key() == "worktree" {
        if let Some(listed) = deps.worktree_listed {
            return !listed;
        }
        let field = |k: &str| stored.fields.get(k).map(Path::new);
        let (Some(repo), Some(path)) = (field("repo"), field("path")) else {
            return false;
        };
        return matches!(
            crate::clean::git::worktree_listing(repo, path, deps.check.git, deps.check.at),
            crate::clean::git::Listing::NotListed
        );
    }
    true
}

fn stale(message: String) -> BrotError {
    BrotError::new(ErrorCode::StaleStatus, message)
}

/// A stored locator fed back to `canonicalize` (step 2a), by its fields
/// only: `ref`, `path`, `url` or `value` is the input, and `repo`,
/// `remote` and the subtype are carried. Stored paths are absolute, so no
/// working directory is given.
pub(super) fn reraw(loc: &Locator) -> RawLocator {
    let f = |k: &str| loc.fields.get(k).cloned();
    let input = f("ref")
        .or_else(|| f("path"))
        .or_else(|| f("url"))
        .or_else(|| f("value"))
        .unwrap_or_else(|| loc.display().to_owned());
    let mut raw = RawLocator::with_cwd(input, None);
    raw.repo = f("repo").map(Into::into);
    raw.remote = f("remote");
    raw.subtype = loc.subtype.clone();
    raw
}

impl Services<'_> {
    /// Steps 2a to 2g. When the fresh status differs from the stored one,
    /// it writes the correction (2g) and refuses with `BROT502`; with
    /// `dry_run` it writes nothing and refuses all the same, the message
    /// naming the correction. When only blocker states changed, they are
    /// written (not under `dry_run`) and the facts are returned.
    ///
    /// # Errors
    /// `BROT509` (locator form changed), `BROT502` (stale or unconfirmable),
    /// `BROT901` (a signal during evaluation); the type check's own error.
    pub(super) fn fresh_status(
        &self,
        row: &ObjectRow,
        deps: &FreshDeps<'_>,
        dry_run: bool,
    ) -> Result<Fresh, BrotError> {
        let t = self.types.get(&row.type_key)?;
        let stored = Locator::from_stored(
            t.key(),
            row.subtype.clone(),
            &row.locator_key,
            &row.locator_json,
        )?;
        // 2b gathers first: 2a needs to know whether the thing is there.
        let existence = t.locate(&stored, &self.ports).map_err(|e| {
            stale(format!(
                "{}: its existence cannot be confirmed: {}; nothing was written",
                row.id, e.message
            ))
        })?;
        self.locator_form(t, &stored, &existence)?;
        let clone_present = stored
            .fields
            .get("repo")
            .is_some_and(|r| matches!(self.ports.fs.lstat(std::path::Path::new(r)), Ok(Some(_))));
        // In P31 remote-branch delete modes (`backup-ref` / `hard`), brot
        // probes the remote directly with `git ls-remote` and can fetch into a
        // backup ref (or mark an already-deleted branch `cleaned`) even when
        // no local remote-tracking ref exists — provided the local clone itself
        // is present. In `print` mode, a local tracking ref is still required.
        let remote_delete_mode = t.key() == "branch"
            && stored.fields.contains_key("remote")
            && clone_present
            && matches!(
                crate::clean::git::remote::effective_mode(&stored, deps.check.delete_mode),
                crate::config::DeleteMode::BackupRef | crate::config::DeleteMode::Hard
            );
        if let Existence::Unknown(why) = &existence
            && (row.status == Status::Gone
                || (!UNKNOWN_BY_NATURE.contains(&t.key()) && !remote_delete_mode))
        {
            let e = stale(format!(
                "{}: its existence cannot be confirmed: {why}; nothing was written",
                row.id
            ));
            // A remote branch whose clone is there has no tracking ref:
            // name the fetch that creates it, as stage 5 does (design §6.2,
            // P05-TS30; P14 loose end 2).
            return Err(
                match crate::clean::git::remote::missing_tracking_hint(&stored, row.id) {
                    Some(hint) if t.key() == "branch" && clone_present => e.with_hint(hint),
                    _ => e,
                },
            );
        }

        // 2c. `object clean` runs no check command, in a real run or a dry
        // run (design §11: FR-CLOUD-6 names where one runs). A `cloud-gone`
        // blocker is answered only by one, so it is left out: not
        // evaluated, its state and last result unchanged, and listed in the
        // plan. It is not counted below, so it is not "could not be
        // evaluated" either.
        //
        // Uses `evaluation_candidates_for_clean_target` so Stage 1 `Gone`
        // objects entering `already-gone` explicitly re-evaluate ALL `Open`
        // and `Satisfied` checked blockers (ADR-0001 §2.2 item 6).
        let mut candidates = store::read(self.store, |r| {
            evaluation_candidates_for_clean_target(r, row.id)
        })?;
        let not_evaluated: Vec<NotEvaluated> = candidates
            .iter()
            .filter(|b| b.condition == Some(ConditionKind::CloudGone))
            .map(|b| NotEvaluated {
                blocker: b.id,
                condition: format!(
                    "{} {}",
                    ConditionKind::CloudGone,
                    b.reference.as_deref().unwrap_or_default()
                ),
                state: b.state,
                last_evaluated_at: b.last_evaluated_at.clone(),
                last_result: b.last_result.clone(),
                reason: CLEAN_SKIPS_CHECKS.to_owned(),
            })
            .collect();
        candidates.retain(|b| b.condition != Some(ConditionKind::CloudGone));
        let wanted = candidates.len();
        let cloud = CloudChecks::new(
            Checks::Skip(CLEAN_SKIPS_CHECKS),
            deps.caller,
            "object-clean",
            &[],
        );
        let timed = self.evaluate_timed(candidates, deps.eval.forge, &cloud);
        if deps.eval.forge.cancelled() {
            return Err(cloud.stopped(deps.eval.forge, "interrupted; nothing was written"));
        }
        if timed.len() < wanted {
            // A blocker left unchecked proves nothing about its state.
            return Err(stale(format!(
                "{}: {} of {wanted} blockers could not be evaluated; nothing was written",
                row.id,
                wanted - timed.len()
            )));
        }
        let (open, blockers_changed) = store::read(self.store, |r| {
            let mut open = 0;
            let mut changed = false;
            for b in r.blockers(Some(row.id))? {
                let state = match timed.iter().find(|x| x.blocker.id == b.id) {
                    Some(Timed { tri: Some(tri), .. }) => next_state(tri, b.state),
                    Some(Timed { tri: None, .. }) => {
                        next_state(&object_cleaned(r, b.reference.as_deref())?, b.state)
                    }
                    None => b.state,
                };
                changed |= state != b.state;
                open += usize::from(state == BlockerState::Open);
            }
            Ok((open, changed))
        })?;

        // 2f (computed early so `already-gone` entry paths carry it too).
        let orphaned = row.orphaned
            || self
                .liveness_check(deps.liveness, deps.config.liveness.stale_after.duration)?
                .orphaned
                .contains(&row.id);

        // Dedicated `already-gone` Entry Path A (ADR-0001 §2.2 item 6):
        // stored `Status::Gone` with `Absent(Verified)` + `LedgerState::None`,
        // positively confirmed absent (`Existence::Gone`), and zero remaining
        // physical/remote effects (not a stale listed worktree, not cloud with
        // `--check-command`).
        if row.status == Status::Gone
            && existence == Existence::Gone
            && row.planes.observed_state == ObservedState::Absent
            && row.planes.observed_confidence == Some(ObservedConfidence::Verified)
            && row.planes.ledger_state == LedgerState::None
            && absent_has_no_remaining_effects(row, t, &stored, deps)
        {
            if open > 0 {
                if blockers_changed && !dry_run {
                    let now = self.now();
                    store::write(self.store, |tx| {
                        let actor = self.actor(tx, deps.caller, &now)?;
                        self.record_timed_for_clean_target(tx, &actor, &timed, &now)
                            .map(drop)
                    })?;
                }
                return Ok(Fresh {
                    status: Status::Gone,
                    reason: row.status_reason.clone(),
                    needs_validation: row.needs_validation,
                    check: TypeCheck::pass(),
                    orphaned,
                    not_evaluated,
                    already_gone: false,
                    open_blockers: open,
                    timed_blockers: Vec::new(),
                });
            }
            let _guard = self.gone_still(t, &stored, row, deps.locks, dry_run)?;
            return Ok(Fresh {
                status: Status::Gone,
                reason: ALREADY_GONE_REASON.to_owned(),
                needs_validation: row.needs_validation,
                check: TypeCheck::pass(),
                orphaned,
                not_evaluated,
                already_gone: true,
                open_blockers: 0,
                timed_blockers: timed,
            });
        }

        // Dedicated `already-gone` Entry Path B (ADR-0001 §2.2 item 6):
        // freshly vanished `Active`/`Blocked`/`Ready` target positively
        // confirmed absent (`Existence::Gone`) with zero remaining physical or
        // remote effects (replaces `BROT502`; pending unverified closes route
        // through `confirm_pending_close_tx` in Stage 10).
        let confirming_pending_close = row.needs_close_verification()
            && matches!(existence, Existence::Gone)
            && row.status != Status::Keep;
        if matches!(row.status, Status::Active | Status::Blocked | Status::Ready)
            && existence == Existence::Gone
            && absent_has_no_remaining_effects(row, t, &stored, deps)
        {
            let _guard = self.gone_still(t, &stored, row, deps.locks, dry_run)?;
            if open > 0 {
                if blockers_changed && !dry_run {
                    let now = self.now();
                    store::write(self.store, |tx| {
                        let actor = self.actor(tx, deps.caller, &now)?;
                        self.record_timed(tx, &actor, &timed, &now).map(drop)
                    })?;
                }
                return Ok(Fresh {
                    status: Status::Blocked,
                    reason: if open == 1 {
                        "1 open blocker".to_owned()
                    } else {
                        format!("{open} open blockers")
                    },
                    needs_validation: if confirming_pending_close {
                        false
                    } else {
                        row.needs_validation
                    },
                    check: TypeCheck::pass(),
                    orphaned,
                    not_evaluated,
                    already_gone: false,
                    open_blockers: open,
                    timed_blockers: Vec::new(),
                });
            }
            return Ok(Fresh {
                status: Status::Gone,
                reason: ALREADY_GONE_REASON.to_owned(),
                needs_validation: if confirming_pending_close {
                    false
                } else {
                    row.needs_validation
                },
                check: TypeCheck::pass(),
                orphaned,
                not_evaluated,
                already_gone: true,
                open_blockers: 0,
                timed_blockers: timed,
            });
        }

        // 2b, 2d and 2e.
        let mut needs_validation = if confirming_pending_close {
            false
        } else {
            row.needs_validation
        };
        let mut requested = if confirming_pending_close {
            Some((Status::Cleaned, GONE_REASON.to_owned()))
        } else {
            super::doctor_core::gone_request(row.status, &existence)
                .map(|s| (s, GONE_REASON.to_owned()))
        };
        if row.status == Status::Gone && existence == Existence::Exists {
            requested = Some((Status::Active, BACK_REASON.to_owned()));
            needs_validation = true;
        }
        let check = if requested.is_some() {
            // Refused below anyway: a check of what is not there proves
            // nothing.
            TypeCheck::pass()
        } else {
            let view = ObjectView {
                id: row.id,
                locator: &stored,
                stored: row.status,
                commands: &row.commands,
            };
            let check = t.check(&view, &deps.check)?;
            if row.status == Status::Ready && !check.passes() {
                let keys: Vec<&str> = check.keys().iter().map(|k| k.as_str()).collect();
                requested = Some((
                    Status::Active,
                    format!("type check now refuses: {}", keys.join(", ")),
                ));
            }
            check
        };

        // 2g.
        let mut candidate_planes = row.planes.clone();
        if let Some((target, why)) = &requested {
            candidate_planes = candidate_planes.apply_status_transition(*target, Some(why), None);
        }
        let (status, reason) = derive_status(&StatusFacts {
            planes: &candidate_planes,
            current: row.status,
            current_reason: &row.status_reason,
            requested_reason: requested.as_ref().map(|r| r.1.as_str()),
            open_blockers: open,
        });
        if status != row.status || needs_validation != row.needs_validation {
            let what = format!(
                "{}: the stored status {} is stale; it is {status} ({reason})",
                row.id, row.status
            );
            // A `gone` correction rests on the existence read above, made
            // with no lock: another process's clean may have had the item in
            // quarantine then and moved it back since. Read it again under
            // the object's lock, which a clean holds from claim to release
            // (review R2-N7). A dry run takes nothing and creates no lock
            // file: it only asks whether the lock is held.
            let _guard =
                if (status == Status::Gone || confirming_pending_close) && row.status != status {
                    self.gone_still(t, &stored, row, deps.locks, dry_run)?
                } else {
                    None
                };
            // A live object found missing leaves nothing to clean when stage
            // 1 would refuse it as `gone`: a second clean could only refuse
            // (P26 F3, U1). Stage 1's own decision answers, so the two never
            // disagree (a worktree git still lists stays cleanable). A
            // listing that cannot be read is not that refusal.
            let refused = ((status == Status::Gone || confirming_pending_close)
                && matches!(row.status, Status::Active | Status::Blocked | Status::Ready))
            .then(|| {
                let corrected = ObjectRow {
                    status,
                    ..row.clone()
                };
                super::clean::stage1(&corrected, t, &stored, deps.check.git, deps.check.at).err()
            })
            .flatten()
            .filter(|e| e.code == ErrorCode::NotCleanable);
            let refused_any = refused.is_some();
            // A cloud object with a check command keeps stage 1's way out
            // (`mark-cleaned`, P09-T10); no other hint carries over.
            let hint = refused
                .filter(|_| !confirming_pending_close && super::cloud::has_check(row))
                .and_then(|e| e.hint);
            let vanished = |message: String| match &hint {
                Some(h) => stale(message).with_hint(h.clone()),
                None => stale(message),
            };
            if dry_run {
                return Err(if confirming_pending_close && refused_any {
                    vanished(format!(
                        "{}: pending close confirmed absent ({reason}); a clean would record it as \
                         cleaned; nothing was written",
                        row.id
                    ))
                } else if refused_any {
                    vanished(format!(
                        "{}: it is gone ({reason}); a clean would record it as gone; \
                         nothing was written",
                        row.id
                    ))
                } else {
                    stale(format!("{what}; dry run: nothing was written"))
                });
            }
            self.correct(
                row,
                deps.caller,
                &timed,
                (status, &reason),
                needs_validation,
            )?;
            return Err(if confirming_pending_close && refused_any {
                vanished(format!(
                    "{}: pending close confirmed absent ({reason}); recorded as cleaned; there is \
                     nothing left to clean",
                    row.id
                ))
            } else if refused_any {
                vanished(format!(
                    "{}: it is gone ({reason}); recorded as gone; there is nothing left to clean",
                    row.id
                ))
            } else {
                stale(format!("{what}; corrected, run the clean again"))
            });
        }
        let timed_blockers = if blockers_changed {
            if dry_run {
                timed
            } else {
                let now = self.now();
                store::write(self.store, |tx| {
                    let actor = self.actor(tx, deps.caller, &now)?;
                    if row.status == Status::Gone {
                        self.record_timed_for_clean_target(tx, &actor, &timed, &now)
                            .map(drop)
                    } else {
                        self.record_timed(tx, &actor, &timed, &now).map(drop)
                    }
                })?;
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok(Fresh {
            status,
            reason,
            needs_validation,
            check,
            orphaned,
            not_evaluated,
            already_gone: false,
            open_blockers: open,
            timed_blockers,
        })
    }

    /// The lock for a `gone` correction (review R2-N7): `BROT508` when
    /// another brot process holds it; otherwise `locate` again under it
    /// (with `dry_run`, without taking it) and `BROT502`, nothing written,
    /// unless the object is still gone. Returns the guard to hold over the
    /// write; dropping it releases the lock before stage 2 returns.
    fn gone_still(
        &self,
        t: &dyn ObjectType,
        stored: &Locator,
        row: &ObjectRow,
        locks: &dyn LockPort,
        dry_run: bool,
    ) -> Result<Option<Box<dyn crate::ports::LockGuard>>, BrotError> {
        let name = LockName::Object(row.id);
        let lock_err =
            |e: std::io::Error| BrotError::new(ErrorCode::Io, format!("locking {}: {e}", row.id));
        let busy = || {
            BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!(
                    "{} is locked by another brot process (a clean, restore or purge is \
                     running); nothing was written",
                    row.id
                ),
            )
        };
        let guard = if dry_run {
            if locks.held_elsewhere(name).map_err(lock_err)? {
                return Err(busy());
            }
            None
        } else {
            Some(
                locks
                    .try_lock(name, LockMode::Exclusive)
                    .map_err(lock_err)?
                    .ok_or_else(busy)?,
            )
        };
        let again = t
            .locate(stored, &self.ports)
            .unwrap_or_else(|e| Existence::Unknown(e.message));
        if again != Existence::Gone {
            return Err(stale(format!(
                "{}: its existence changed while it was checked; nothing was written; check \
                 what is at its path, then run a dry run again",
                row.id
            )));
        }
        Ok(guard)
    }

    /// Step 2a: the stored locator must canonicalize to itself. When
    /// `canonicalize` cannot run and the thing is not there (a worktree
    /// whose directory is gone), a stored `path` is checked instead: its
    /// parent resolved, its final component compared as stored.
    fn locator_form(
        &self,
        t: &dyn ObjectType,
        stored: &Locator,
        existence: &Existence,
    ) -> Result<(), BrotError> {
        let changed = |now: &str| {
            BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "the locator of {} no longer resolves to itself: stored {}, now {now}; \
                     nothing was written",
                    stored.display(),
                    stored.key
                ),
            )
            .with_hint("register the object again at its current location")
        };
        let err = match t.canonicalize(&reraw(stored), &self.ports) {
            Ok(now) if now.key == stored.key => return Ok(()),
            Ok(now) => {
                // When migration v14 skipped a protected PR collision, a
                // surviving legacy alias may still hold its pre-v14
                // non-canonical key after the duplicate alias is marked
                // cleaned. Permit direct cleanup when it canonicalizes to
                // `now.key` and the v14 fallback flag is active (live sibling
                // collisions are refused in `pipeline.rs`, MA03).
                if t.key() == "pr"
                    && crate::store::read(self.store, |r| {
                        super::pr_alias::has_skipped_v14_pr_collisions(r)
                    })
                    .unwrap_or(false)
                    && crate::dbio::pr_url_from_row_v14(&stored.key, &stored.json())
                        .is_some_and(|u| crate::types::pr_locator_key(&u) == now.key)
                {
                    return Ok(());
                }
                return Err(changed(&now.key));
            }
            Err(e) => e,
        };
        let cannot = |why: &str| {
            stale(format!(
                "the locator of {} cannot be confirmed: {why}; nothing was written",
                stored.display()
            ))
        };
        let Some(path) = stored
            .fields
            .get("path")
            .filter(|_| *existence != Existence::Exists)
        else {
            return Err(cannot(&err.message));
        };
        let path = Path::new(path);
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(cannot(&err.message));
        };
        match self.ports.fs.realpath(parent) {
            Ok(p) if p.join(name) == path => Ok(()),
            Ok(p) => Err(changed(&p.join(name).display().to_string())),
            Err(e) => Err(cannot(&format!("resolving {}: {e}", parent.display()))),
        }
    }

    /// The step-2g write, in one transaction: the blocker results (each
    /// state change with its `blocker-evaluate` action), the status and
    /// `needs_validation`, and an `update` action. Nothing is written when
    /// the row changed since it was read.
    fn correct(
        &self,
        row: &ObjectRow,
        caller: &Caller,
        timed: &[Timed],
        (status, reason): (Status, &str),
        needs_validation: bool,
    ) -> Result<(), BrotError> {
        let now = self.now();
        store::write(self.store, |tx| {
            let current = super::require_object(tx, row.id)?;
            if current.status != row.status
                || current.needs_validation != row.needs_validation
                || current.is_pending_unverified_close() != row.is_pending_unverified_close()
            {
                return Err(stale(format!(
                    "{} changed while it was checked; nothing was written",
                    row.id
                )));
            }
            let actor = self.actor(tx, caller, &now)?;
            self.record_timed(tx, &actor, timed, &now)?;
            let revived = matches!(current.status, Status::Gone | Status::Cleaned)
                && status != current.status;
            if needs_validation && (!current.needs_validation || revived) {
                tx.set_provenance(
                    row.id,
                    &crate::model::ObjectProvenance {
                        validation_reason: Some(crate::model::ValidationReason::Revived),
                        creation_proving: if revived {
                            false
                        } else {
                            current.provenance.creation_proving
                        },
                        ..current.provenance.clone()
                    },
                )?;
            }
            if matches!(status, Status::Cleaned | Status::Gone)
                && current.needs_close_verification()
            {
                Self::confirm_pending_close_tx(tx, &current, reason, &now)?;
            } else if revived {
                let mut p = current.planes.clone();
                p.intent = Intent::Ephemeral;
                p.ledger_state = LedgerState::None;
                p.observed_state = ObservedState::Exists;
                p.observed_confidence = Some(ObservedConfidence::Verified);
                p.observed_reason = Some(reason.to_owned());
                p.observed_at = Some(now.clone());
                Self::transition_to_live_checked(
                    tx,
                    row.id,
                    p,
                    (status != row.status).then_some(reason),
                    Some(needs_validation),
                    true,
                    &now,
                )?;
            } else {
                let next_planes = if status == Status::Gone {
                    let mut p = current.planes.clone();
                    p.intent = Intent::Ephemeral;
                    p.ledger_state = LedgerState::None;
                    p.observed_state = ObservedState::Absent;
                    p.observed_confidence = Some(ObservedConfidence::Verified);
                    p.observed_reason = Some(reason.to_owned());
                    p.observed_at = Some(now.clone());
                    p
                } else if status != row.status {
                    current
                        .planes
                        .apply_status_transition(status, Some(reason), Some(&now))
                } else {
                    current.planes.clone()
                };
                Self::refresh_planes(
                    tx,
                    row.id,
                    next_planes,
                    (status != row.status).then_some(reason),
                    Some(needs_validation),
                    true,
                    &now,
                )?;
            }
            self.log(
                tx,
                &actor,
                Action::Update,
                Some(row.id),
                &json!({"source": "clean-stage-2", "from": row.status, "to": status}),
                &now,
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
