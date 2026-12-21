//! Step 6e, registered objects inside the set, and its re-read in step 10a
//! item 1 (design §9.1). Lane A.
//!
//! An object is inside the set when one of these holds:
//! - its `path` field (`file`, `directory`, `worktree`) equals or lies
//!   under a root (ASCII case ignored, so another spelling on a
//!   case-insensitive volume still counts);
//! - its `repo` field (`worktree`, `branch`: the common git directory)
//!   equals or lies under a root;
//! - (step 6e only) its path's `(st_dev, st_ino)` is in a walk manifest.
//!
//! [`find`] records every object inside, whatever its status, so that
//! [`recheck`] can compare the whole set and every status inside the
//! claim transaction. `recheck` has no file-system port: it re-reads the
//! store facts (membership by path, statuses, and exception 1's "nothing
//! newer than `moved_at`"), and cannot run `locate` again.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::deny::{Key, key};
use super::model::CleanPlan;
use super::sanity::SanityReport;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BlockerState, ObjectId, ObjectRow, QuarantineRow, QuarantineState, RegistrationId,
    Source, Status,
};
use crate::ports::Ports;
use crate::store::StoreRead;
use crate::types::TypeRegistry;

/// What step 6e approved, for the step-10a re-read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contained {
    /// Every live-locator (`is_live_locator()`) object found inside the set,
    /// with its status text.
    pub inside: Vec<(ObjectId, String)>,
    /// Snapshot of EVERY object matching `inside_by_fields` at step 6e
    /// (including historical rows) so [`recheck`] detects a child that was
    /// registered AND finished cleaning/quarantining between step 6e and
    /// step 10a (`BROT508`) while pre-existing historical rows never block
    /// step 6e.
    observed_all: Vec<(ObjectId, String)>,
    /// The same-path objects of another type that exception 2 lets join
    /// the claim group.
    pub joining: Vec<ObjectId>,
}

/// A stored locator field (`path` or `repo`).
fn field(o: &ObjectRow, name: &str) -> Option<PathBuf> {
    let v: serde_json::Value = serde_json::from_str(&o.locator_json).ok()?;
    v.get(name)?.as_str().map(PathBuf::from)
}

fn has_path(o: &ObjectRow) -> bool {
    matches!(o.type_key.as_str(), "file" | "directory" | "worktree")
}

fn has_repo(o: &ObjectRow) -> bool {
    matches!(o.type_key.as_str(), "worktree" | "branch")
}

fn root_keys(plan: &CleanPlan) -> Vec<Key> {
    plan.roots.iter().map(|r| key(&r.path)).collect()
}

fn under(p: &Path, roots: &[Key]) -> bool {
    let k = key(p);
    roots.iter().any(|r| k.starts_with(r))
}

/// Membership by the stored fields alone: the rule `find` and `recheck`
/// share.
fn inside_by_fields(o: &ObjectRow, roots: &[Key]) -> bool {
    (has_path(o) && field(o, "path").is_some_and(|p| under(&p, roots)))
        || (has_repo(o) && field(o, "repo").is_some_and(|p| under(&p, roots)))
}

fn storage(e: impl Into<BrotError>) -> BrotError {
    e.into()
}

fn not_cleanable(lines: &[String]) -> BrotError {
    BrotError::new(
        ErrorCode::NotCleanable,
        format!(
            "registered objects lie inside the set: {}; no override clears this",
            lines.join("; ")
        ),
    )
    .with_hint("clean the children first, or run 'brot object view <id>'")
}

fn changed(why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("the objects inside the set changed since step 6e: {why}"),
    )
    .with_hint("run the clean again")
}

/// What was recorded about a quarantined object after its row became
/// `held` (exception 1 of step 6e, and the purge's "nothing newer" rule).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AfterHold {
    /// Each registration recorded after the hold, oldest first, with its
    /// source (`None` for a registration ID the action does not name).
    pub registrations: Vec<(Option<RegistrationId>, Source)>,
    /// The number of blockers added after the hold.
    pub blockers: usize,
}

impl AfterHold {
    /// Whether nothing was recorded after the hold.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty() && self.blockers == 0
    }
}

/// Which registrations and blockers were recorded about `row`'s object
/// after `row` became `held`, by the action log's own order, never by a
/// clock.
///
/// The order is exact because:
/// - only `finish_tx` (step 10d, and the recovery that ends a claim as
///   `quarantined`) moves a row to `held`, and in the same transaction it
///   appends the object's `clean` action; while the row stays `held` no
///   other `clean` action is written for the object (a quarantined object
///   cannot be claimed), so the object's newest `clean` action is the
///   hold's watermark;
/// - every registration (`record_registration`, CLI and hook) appends a
///   `register` action, and every blocker (`insert_blocker`, `blocker add`
///   and `register --blocked-by-*`) a `blocker-add` action, in its own
///   write transaction;
/// - write transactions are serialized and `action_log.id` grows with
///   each append (`INTEGER PRIMARY KEY`, append-only), so an action
///   committed after the hold has a larger ID than the watermark. An
///   import copies the IDs with the rows, so the order survives it.
///
/// # Errors
/// `BROT000` when the row is not `held` or no `clean` action marks its
/// hold (the order cannot be told, so the caller must refuse); storage
/// failure.
pub fn recorded_after_hold(
    read: &dyn StoreRead,
    row: &QuarantineRow,
) -> Result<AfterHold, BrotError> {
    let unknown = |why: &str| {
        BrotError::new(
            ErrorCode::Unexpected,
            format!(
                "{}: what was recorded after its hold cannot be told: {why}",
                row.object_id
            ),
        )
    };
    if row.state != QuarantineState::Held {
        return Err(unknown("its quarantine row is not held"));
    }
    let actions = read.actions(Some(row.object_id)).map_err(storage)?;
    let id = |a: &crate::model::ActionRow| a.id.map_or(i64::MIN, |i| i.0);
    let watermark = actions
        .iter()
        .filter(|a| a.action == Action::Clean)
        .map(id)
        .max()
        .ok_or_else(|| unknown("no clean action marks the hold"))?;
    let mut after: Vec<&crate::model::ActionRow> =
        actions.iter().filter(|a| id(a) > watermark).collect();
    after.sort_by_key(|a| id(a));
    let rows = read.registrations(row.object_id).map_err(storage)?;
    let blockers = read.blockers(Some(row.object_id)).map_err(storage)?;
    let mut out = AfterHold::default();
    for a in after {
        match a.action {
            Action::Register => {
                let reg: Option<RegistrationId> =
                    serde_json::from_str::<serde_json::Value>(&a.detail)
                        .ok()
                        .and_then(|d| d.get("registration")?.as_str()?.parse().ok());
                // ADR-0001 §2.4 Step 3a.4: if a named registration was moved to
                // another object (e.g. Migration 16 split), ignore the historical
                // append-only log entry on `old_id`.
                let source = match reg {
                    Some(id) => {
                        let Some(found) = rows.iter().find(|r| r.id == id) else {
                            continue;
                        };
                        found.source
                    }
                    None => a.trust,
                };
                out.registrations.push((reg, source));
            }
            Action::BlockerAdd => {
                let blk: Option<crate::model::BlockerId> =
                    serde_json::from_str::<serde_json::Value>(&a.detail)
                        .ok()
                        .and_then(|d| d.get("blocker")?.as_str()?.parse().ok());
                if let Some(bid) = blk
                    && !blockers.iter().any(|b| b.id == bid)
                {
                    continue;
                }
                out.blockers += 1;
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Step 6e for the object `object` and its plan (ADR-0001 §2.2 live-locator
/// vs. held-`quarantine_path` separation).
///
/// Matches `original_path` / `repo` / manifest `file_id` **ONLY for
/// `is_live_locator()` objects** so historical `quarantined`, `cleaned`, and
/// `gone` rows never block cleaning a recreated object. Held quarantine
/// payloads are protected separately by matching `quarantine_items.quarantine_path
/// WHERE state = 'held'` against the plan's roots and manifest file IDs.
///
/// # Errors
/// `BROT503` for a live child or a held quarantine payload inside the set,
/// `BROT508` for a child in `cleaning`.
pub fn find(
    read: &dyn StoreRead,
    object: ObjectId,
    plan: &CleanPlan,
    sanity: &SanityReport,
    _types: &TypeRegistry,
    ports: &Ports<'_>,
) -> Result<Contained, BrotError> {
    let leader = read
        .object(object)
        .map_err(storage)?
        .ok_or_else(|| BrotError::new(ErrorCode::NotFound, format!("object {object}")))?;
    let roots = root_keys(plan);
    let mut ids: BTreeSet<(u64, u64)> = BTreeSet::new();
    let mut root_ids: BTreeSet<(u64, u64)> = BTreeSet::new();
    for (_, m) in &sanity.manifests {
        for e in m.iter().flat_map(|m| &m.entries) {
            ids.insert((e.stat.id.dev, e.stat.id.ino));
            if e.rel.as_os_str().is_empty() {
                root_ids.insert((e.stat.id.dev, e.stat.id.ino));
            }
        }
    }
    let mut out = Contained::default();
    let mut refused = Vec::new();
    let mut cleaning = Vec::new();
    for o in read.objects(None).map_err(storage)? {
        if o.id == object {
            continue;
        }
        let by_fields = inside_by_fields(&o, &roots);
        if by_fields {
            out.observed_all.push((o.id, o.status.to_string()));
        }
        if !o.is_live_locator() {
            continue;
        }
        let path = field(&o, "path").filter(|_| has_path(&o));
        let identity = match &path {
            Some(p) => ports.fs.file_id(p).ok().flatten(),
            None => None,
        };
        let inside = by_fields || identity.is_some_and(|i| ids.contains(&(i.dev, i.ino)));
        if !inside {
            continue;
        }
        out.inside.push((o.id, o.status.to_string()));
        // Exception 2 lets an object join the claim and end `cleaned`, so
        // "the same path" is exact: equal paths, or the root's identity.
        let same_path = path
            .as_ref()
            .is_some_and(|p| plan.roots.iter().any(|r| r.path == *p))
            || identity.is_some_and(|i| root_ids.contains(&(i.dev, i.ino)));
        let name = || format!("{} ({}, {})", o.id, o.type_key, o.status);
        match o.status {
            Status::Cleaning => cleaning.push(name()),
            Status::Active | Status::Ready
                if same_path && o.type_key != leader.type_key && !o.needs_validation =>
            {
                let open = read
                    .blockers(Some(o.id))
                    .map_err(storage)?
                    .iter()
                    .any(|b| b.state == BlockerState::Open);
                if open {
                    refused.push(name());
                } else {
                    out.joining.push(o.id);
                }
            }
            _ => refused.push(name()),
        }
    }
    // Protect held quarantine payloads separately by their `quarantine_path`
    // (never by the historical object's `original_path`).
    for q in read
        .quarantine_items(&[QuarantineState::Held])
        .map_err(storage)?
    {
        if q.object_id == object {
            continue;
        }
        let q_path = Path::new(&q.quarantine_path);
        let q_id = ports.fs.file_id(q_path).ok().flatten();
        if under(q_path, &roots) || q_id.is_some_and(|i| ids.contains(&(i.dev, i.ino))) {
            refused.push(format!(
                "{} (quarantined): its held quarantine payload {} lies inside the set",
                q.object_id, q.quarantine_path
            ));
        }
    }
    if !refused.is_empty() {
        return Err(not_cleanable(&refused));
    }
    if !cleaning.is_empty() {
        return Err(BrotError::new(
            ErrorCode::CleanClaimRefused,
            format!(
                "registered objects inside the set are being cleaned: {}",
                cleaning.join("; ")
            ),
        ));
    }
    Ok(out)
}

/// Step 10a item 1: refuse with `BROT508` if what [`find`] approved
/// changed, inside the claim transaction.
///
/// # Errors
/// `BROT508` when anything changed.
pub fn recheck(
    read: &dyn StoreRead,
    object: ObjectId,
    plan: &CleanPlan,
    before: &Contained,
) -> Result<(), BrotError> {
    let roots = root_keys(plan);
    let known: BTreeSet<ObjectId> = before.inside.iter().map(|(id, _)| *id).collect();
    let all_objects = read.objects(None).map_err(storage)?;
    let mut now_live: Vec<(ObjectId, String)> = all_objects
        .iter()
        .filter(|o| {
            o.id != object
                && (known.contains(&o.id) || (o.is_live_locator() && inside_by_fields(o, &roots)))
        })
        .map(|o| (o.id, o.status.to_string()))
        .collect();
    now_live.sort();
    let mut was_live = before.inside.clone();
    was_live.sort();
    if now_live != was_live {
        return Err(changed(
            "an object was registered, removed or changed status",
        ));
    }
    let mut now_all: Vec<(ObjectId, String)> = all_objects
        .iter()
        .filter(|o| o.id != object && inside_by_fields(o, &roots))
        .map(|o| (o.id, o.status.to_string()))
        .collect();
    now_all.sort();
    let mut was_all = before.observed_all.clone();
    was_all.sort();
    if now_all != was_all {
        return Err(changed(
            "an object inside the set was registered, removed or changed status",
        ));
    }
    for q in read
        .quarantine_items(&[QuarantineState::Held])
        .map_err(storage)?
    {
        if q.object_id != object && under(Path::new(&q.quarantine_path), &roots) {
            return Err(changed(&format!(
                "held quarantine payload for {} appeared inside the set",
                q.object_id
            )));
        }
    }
    Ok(())
}

/// The roots of every object in `cleaning`, for step 10a item 2 and the
/// "registration inside a cleaning object's roots" guard (§9.4): the
/// `path` of each `file`, `directory` or `worktree` object in `cleaning`,
/// by status, so an object whose claim row is missing is still found.
///
/// # Errors
/// Storage failure.
pub fn cleaning_roots(read: &dyn StoreRead) -> Result<Vec<(ObjectId, PathBuf)>, BrotError> {
    Ok(read
        .objects(None)
        .map_err(storage)?
        .into_iter()
        .filter(|o| o.status == Status::Cleaning && has_path(o))
        .filter_map(|o| field(&o, "path").map(|p| (o.id, p)))
        .collect())
}

/// [`cleaning_roots`] found through the claim rows (one per `cleaning`
/// object, P05-TS24), for the registration guard on the hook path, which
/// must not read every object. A `cleaning` object whose claim row is
/// missing (a state only `doctor --fix` ends, §8.3) is not seen here.
///
/// # Errors
/// Storage failure.
pub fn claimed_roots(read: &dyn StoreRead) -> Result<Vec<(ObjectId, PathBuf)>, BrotError> {
    let mut out = Vec::new();
    for claim in read.claims(None).map_err(storage)? {
        let Some(o) = read.object(claim.object_id).map_err(storage)? else {
            continue;
        };
        if o.status == Status::Cleaning
            && has_path(&o)
            && let Some(p) = field(&o, "path")
        {
            out.push((o.id, p));
        }
    }
    Ok(out)
}

/// Whether `path` equals or lies under one of `roots` (ASCII case
/// ignored), for the registration guard.
#[must_use]
pub fn lies_under(path: &Path, roots: &[(ObjectId, PathBuf)]) -> Option<ObjectId> {
    let k = key(path);
    roots
        .iter()
        .find(|(_, r)| k.starts_with(&key(r)))
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::model::Root;
    use crate::clean::walk::{MountTable, walk};
    use crate::fakes::{FakeFs, FakeGit};
    use crate::model::StatusUpdate;
    use crate::model::{
        BlockerKind, NewBlocker, NewObject, NewQuarantineItem, QuarantineMarker, Source,
    };
    use crate::ports::OpenDir;
    use crate::store::{self, InMemoryStore, StoreTx};
    use crate::types::builtin_registry;

    const T0: &str = "2026-11-14T08:00:00.000Z";
    const T1: &str = "2026-11-14T09:00:00.000Z";

    struct World {
        store: InMemoryStore,
        fs: FakeFs,
        git: FakeGit,
        types: TypeRegistry,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/w/job/sub")
                .file("/w/job/out.csv")
                .dir("/elsewhere");
            Self {
                store: InMemoryStore::new(),
                fs,
                git: FakeGit::new(),
                types: builtin_registry(),
            }
        }

        fn ports(&self) -> Ports<'_> {
            Ports {
                fs: &self.fs,
                git: &self.git,
            }
        }

        fn add(&self, type_key: &str, fields: &[(&str, &str)], status: Status) -> ObjectId {
            let map: serde_json::Map<String, serde_json::Value> = fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), serde_json::Value::String((*v).to_owned())))
                .collect();
            let lk = format!("{type_key}:{}", fields.first().map_or("", |f| f.1));
            let lk = if type_key == "branch" {
                format!("{lk}#{}", fields.len())
            } else {
                lk
            };
            store::write(&self.store, |tx| {
                let id = tx.insert_object(&NewObject {
                    type_key: type_key.to_owned(),
                    subtype: None,
                    locator_key: lk.clone(),
                    locator_json: serde_json::Value::Object(map.clone()).to_string(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: T0.to_owned(),
                    planes: crate::model::ObjectPlanes::ephemeral_unknown(),
                })?;
                tx.insert_registration(id, None, Source::Human, "test", T0)?;
                Self::status(tx, id, status, false)?;
                Ok(id)
            })
            .unwrap()
        }

        fn status(
            tx: &mut dyn StoreTx,
            id: ObjectId,
            status: Status,
            nv: bool,
        ) -> store::StoreResult<()> {
            tx.set_status(
                id,
                &StatusUpdate {
                    status,
                    reason: "seeded".to_owned(),
                    needs_validation: nv,
                    checked_at: T0.to_owned(),
                    now: T0.to_owned(),
                    planes: crate::model::ObjectPlanes::for_initial_status(status, T0),
                },
            )
        }

        fn set(&self, id: ObjectId, status: Status, nv: bool) {
            store::write(&self.store, |tx| Self::status(tx, id, status, nv)).unwrap();
        }

        fn blocker(&self, id: ObjectId, at: &str) {
            store::write(&self.store, |tx| {
                tx.insert_blocker(
                    id,
                    &NewBlocker {
                        kind: BlockerKind::Agent,
                        condition: None,
                        reference: None,
                        text: Some("wait".into()),
                    },
                    None,
                    at,
                )?;
                log(tx, id, Action::BlockerAdd, "{}", at)
            })
            .unwrap();
        }

        /// A registration as `record_registration` writes it: the row and
        /// its `register` action, stamped `at`.
        fn reregister(&self, id: ObjectId, source: Source, at: &str) {
            store::write(&self.store, |tx| {
                let reg = tx.insert_registration(id, None, source, "test", at)?;
                log(
                    tx,
                    id,
                    Action::Register,
                    &serde_json::json!({ "registration": reg }).to_string(),
                    at,
                )
            })
            .unwrap();
        }

        fn held(&self, id: ObjectId, original: &str, item: &str) {
            store::write(&self.store, |tx| {
                let q = tx.insert_quarantine_item(&NewQuarantineItem {
                    object_id: id,
                    original_path: original.to_owned(),
                    quarantine_path: item.to_owned(),
                    attempt_token: "tok".to_owned(),
                    now: T0.to_owned(),
                })?;
                tx.set_quarantine_marker(q, QuarantineMarker::Verified, Some(T1))?;
                tx.set_quarantine_state(q, QuarantineState::Held, T1)?;
                // Step 10d's `clean` action, in the same transaction.
                log(tx, id, Action::Clean, "{}", T1)
            })
            .unwrap();
        }

        /// Claim `id` as a clean's leader (status `cleaning` plus its row).
        fn claim(&self, id: ObjectId) {
            store::write(&self.store, |tx| {
                tx.insert_claim(&crate::model::ClaimRow {
                    object_id: id,
                    leader_id: id,
                    prior_status: Status::Active,
                    prior_reason: "registered".to_owned(),
                    session_id: None,
                    mode: None,
                    backup_ref: None,
                    effect_started_at: None,
                    created_at: T1.to_owned(),
                })?;
                Self::status(tx, id, Status::Cleaning, false)
            })
            .unwrap();
        }

        fn plan(&self) -> (CleanPlan, SanityReport) {
            let plan = CleanPlan {
                roots: vec![Root {
                    path: PathBuf::from("/w/job"),
                    must_be_absent: false,
                }],
                ..CleanPlan::default()
            };
            let parent = OpenDir::open(&self.fs, Path::new("/w")).unwrap();
            let m = walk(
                &self.fs,
                &parent,
                Path::new("/w/job"),
                &MountTable::read(&self.fs),
            )
            .unwrap();
            let report = SanityReport {
                manifests: vec![(PathBuf::from("/w/job"), Some(m))],
                ..SanityReport::default()
            };
            (plan, report)
        }

        fn find(&self, leader: ObjectId) -> Result<Contained, BrotError> {
            let (plan, report) = self.plan();
            store::read(&self.store, |r| {
                Ok(find(r, leader, &plan, &report, &self.types, &self.ports()))
            })
            .unwrap()
        }

        fn recheck(&self, leader: ObjectId, before: &Contained) -> Result<(), BrotError> {
            let (plan, _) = self.plan();
            store::read(&self.store, |r| Ok(recheck(r, leader, &plan, before))).unwrap()
        }
    }

    fn log(
        tx: &mut dyn StoreTx,
        id: ObjectId,
        action: Action,
        detail: &str,
        at: &str,
    ) -> store::StoreResult<()> {
        let machine_id = tx.machine_id()?;
        tx.append_action(&crate::model::ActionRow {
            id: None,
            ts: at.to_owned(),
            action,
            object_id: Some(id),
            session_id: None,
            harness: None,
            trust: Source::Human,
            hostname: "h".to_owned(),
            machine_id,
            os_user: "u".to_owned(),
            brot_version: "0".to_owned(),
            detail: detail.to_owned(),
        })
        .map(|_| ())
    }

    fn leader(w: &World) -> ObjectId {
        w.add("directory", &[("path", "/w/job")], Status::Active)
    }

    /// P05-TS12: a `keep` child, a blocked child, a `needs_validation`
    /// child and a live worktree refuse with `BROT503`, naming the child.
    #[test]
    fn ts12_live_children_refuse() {
        for (status, nv) in [
            (Status::Keep, false),
            (Status::Blocked, false),
            (Status::Active, true),
            (Status::Active, false),
        ] {
            let w = World::new();
            let l = leader(&w);
            let c = w.add("file", &[("path", "/w/job/out.csv")], status);
            w.set(c, status, nv);
            let e = w.find(l).unwrap_err();
            assert_eq!(e.code, ErrorCode::NotCleanable, "{status}");
            assert!(e.message.contains(&c.to_string()), "{e:?}");
        }
        let w = World::new();
        let l = leader(&w);
        w.add(
            "worktree",
            &[("path", "/w/job/sub"), ("repo", "/r/.git")],
            Status::Active,
        );
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
    }

    /// P05-TS12 + ADR-0001 §2.2: historical `cleaned` and `gone` rows are not
    /// live locators, so they do not occupy the path even if recreated on disk;
    /// a live child in `cleaning` refuses `BROT508`.
    #[test]
    fn ts12_finished_and_cleaning_children() {
        let w = World::new();
        let l = leader(&w);
        w.add("file", &[("path", "/w/job/old.txt")], Status::Cleaned);
        w.add("file", &[("path", "/w/job/gone.txt")], Status::Gone);
        let ok = w.find(l).unwrap();
        assert!(ok.inside.is_empty());
        // Recreating a path under a historical `gone` row does not make the
        // historical row a live locator blocking container cleanup.
        w.fs.file("/w/job/gone.txt");
        assert!(w.find(l).unwrap().inside.is_empty());

        let w = World::new();
        let l = leader(&w);
        w.add("file", &[("path", "/w/job/out.csv")], Status::Cleaning);
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::CleanClaimRefused);
    }

    /// ADR-0001 §2.2 live-locator vs held-payload separation: a `quarantined`
    /// row is NOT a live locator, so its `original_path` does not block
    /// container cleanup even if recreated on disk. However, a held
    /// `quarantine_path` lying inside the roots refuses `BROT503`, and one
    /// appearing between 6e (`find`) and 10a (`recheck`) refuses `BROT508`.
    #[test]
    fn ts12_quarantined_children_separate_live_locator_from_held_payload() {
        let w = World::new();
        let l = leader(&w);
        let c = w.add("file", &[("path", "/w/job/moved.csv")], Status::Quarantined);
        w.held(c, "/w/job/moved.csv", "/q/m/1/1/item/moved.csv");
        let ok = w.find(l).unwrap();
        assert!(ok.inside.is_empty());
        assert!(w.recheck(l, &ok).is_ok());

        // Recreating the file at the historical original_path does not cause
        // the quarantined row to shadow or block via original_path.
        w.fs.file("/w/job/moved.csv");
        assert!(w.find(l).unwrap().inside.is_empty());

        // If a held quarantine payload appears inside the roots between 6e and
        // 10a, `recheck` refuses with `BROT508`, and a fresh `find` refuses
        // with `BROT503`.
        let c2 = w.add("file", &[("path", "/elsewhere/a.csv")], Status::Quarantined);
        w.held(c2, "/elsewhere/a.csv", "/w/job/.q/item");
        assert_eq!(
            w.recheck(l, &ok).unwrap_err().code,
            ErrorCode::CleanClaimRefused
        );
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);

        // A `quarantined` row whose held payload lies outside the roots does
        // not refuse even when its `original_path` still exists on disk.
        let w = World::new();
        let l = leader(&w);
        let c = w.add("file", &[("path", "/w/job/out.csv")], Status::Quarantined);
        w.held(c, "/w/job/out.csv", "/q/item");
        let ok_pre = w.find(l).unwrap();
        assert!(ok_pre.inside.is_empty());
        assert!(w.recheck(l, &ok_pre).is_ok());

        // Concurrent child registered AND quarantined between step 6e (`find`)
        // and step 10a (`recheck`) MUST refuse `BROT508` (prevents racing
        // parent clean from claiming after child mutated the directory tree).
        let w = World::new();
        let l = leader(&w);
        let ok_before = w.find(l).unwrap();
        let c_raced = w.add("file", &[("path", "/w/job/raced.csv")], Status::Quarantined);
        w.held(c_raced, "/w/job/raced.csv", "/q/m/1/2/item/raced.csv");
        assert_eq!(
            w.recheck(l, &ok_before).unwrap_err().code,
            ErrorCode::CleanClaimRefused
        );
    }

    fn held_row(w: &World, id: ObjectId) -> QuarantineRow {
        store::read(&w.store, |r| r.live_quarantine_item(id))
            .unwrap()
            .unwrap()
    }

    /// Review finding 2: "after the hold" is the action log's order, not
    /// the clock. Registrations stamped equal to and earlier than
    /// `moved_at` but recorded after the hold count; one recorded before
    /// does not.
    #[test]
    fn recorded_after_hold_orders_by_the_action_log() {
        let w = World::new();
        let c = w.add("file", &[("path", "/w/job/moved.csv")], Status::Quarantined);
        w.reregister(c, Source::Agent, T0);
        w.held(c, "/w/job/moved.csv", "/q/item");
        let row = held_row(&w, c);
        let none = store::read(&w.store, |r| Ok(recorded_after_hold(r, &row)))
            .unwrap()
            .unwrap();
        assert!(none.is_empty(), "{none:?}");
        w.reregister(c, Source::Hook, T1);
        w.reregister(c, Source::Agent, T0);
        w.blocker(c, T0);
        let row = held_row(&w, c);
        let after = store::read(&w.store, |r| Ok(recorded_after_hold(r, &row)))
            .unwrap()
            .unwrap();
        let sources: Vec<Source> = after.registrations.iter().map(|r| r.1).collect();
        assert_eq!(sources, [Source::Hook, Source::Agent]);
        assert!(after.registrations.iter().all(|r| r.0.is_some()));
        assert_eq!(after.blockers, 1);
    }

    /// A row that is not `held`, or a hold without its `clean` action,
    /// cannot be ordered: an error, never "nothing newer".
    #[test]
    fn recorded_after_hold_refuses_what_it_cannot_order() {
        let w = World::new();
        let c = w.add("file", &[("path", "/w/job/moved.csv")], Status::Quarantined);
        store::write(&w.store, |tx| {
            let q = tx.insert_quarantine_item(&NewQuarantineItem {
                object_id: c,
                original_path: "/w/job/moved.csv".to_owned(),
                quarantine_path: "/q/item".to_owned(),
                attempt_token: "tok".to_owned(),
                now: T0.to_owned(),
            })?;
            tx.set_quarantine_marker(q, QuarantineMarker::Verified, Some(T1))?;
            Ok(())
        })
        .unwrap();
        let pending = held_row(&w, c);
        let e = store::read(&w.store, |r| Ok(recorded_after_hold(r, &pending)))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected);
        store::write(&w.store, |tx| {
            tx.set_quarantine_state(pending.id, QuarantineState::Held, T1)
        })
        .unwrap();
        let row = held_row(&w, c);
        let e = store::read(&w.store, |r| Ok(recorded_after_hold(r, &row)))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected);
    }

    /// P05-TS12: a `keep` worktree located elsewhere whose repository lies
    /// under the root, and a branch whose repository lies under it, refuse.
    #[test]
    fn ts12_objects_whose_repository_lies_under_the_root() {
        let w = World::new();
        let l = leader(&w);
        w.add(
            "worktree",
            &[("path", "/elsewhere"), ("repo", "/w/job/sub/.git")],
            Status::Keep,
        );
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
        let w = World::new();
        let l = leader(&w);
        w.add(
            "branch",
            &[("repo", "/w/job/sub/.git"), ("ref", "refs/heads/x")],
            Status::Active,
        );
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
    }

    /// P05-TS12: a child registered under another spelling is found by
    /// `(st_dev, st_ino)`.
    #[test]
    fn ts12_a_child_under_another_spelling_is_found_by_identity() {
        let w = World::new();
        w.fs.hard_link("/elsewhere/alias.csv", "/w/job/out.csv");
        let l = leader(&w);
        w.add("file", &[("path", "/elsewhere/alias.csv")], Status::Keep);
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
        // By case: lexical membership ignores ASCII case.
        let w = World::new();
        let l = leader(&w);
        w.add("file", &[("path", "/W/Job/Out.csv")], Status::Keep);
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
    }

    /// P05-TS12: exception 2. Another type at the same path joins when it
    /// is not `keep`, `quarantined`, blocked or `needs_validation`.
    #[test]
    fn ts12_same_path_objects_of_another_type() {
        let w = World::new();
        let l = leader(&w);
        let wt = w.add(
            "worktree",
            &[("path", "/w/job"), ("repo", "/r/.git")],
            Status::Active,
        );
        assert_eq!(w.find(l).unwrap().joining, vec![wt]);
        for (status, nv, block) in [
            (Status::Keep, false, false),
            (Status::Active, true, false),
            (Status::Active, false, true),
        ] {
            let w = World::new();
            let l = leader(&w);
            let wt = w.add(
                "worktree",
                &[("path", "/w/job"), ("repo", "/r/.git")],
                status,
            );
            w.set(wt, status, nv);
            if block {
                w.blocker(wt, T1);
            }
            assert_eq!(
                w.find(l).unwrap_err().code,
                ErrorCode::NotCleanable,
                "{status}"
            );
        }
    }

    /// Review N4 follow-up: exception 2 lets an object join only at the
    /// exact path; another spelling is a child and refuses.
    #[test]
    fn exception_two_needs_the_exact_path() {
        let w = World::new();
        let l = leader(&w);
        w.add(
            "worktree",
            &[("path", "/W/Job"), ("repo", "/r/.git")],
            Status::Active,
        );
        assert_eq!(w.find(l).unwrap_err().code, ErrorCode::NotCleanable);
    }

    /// P05-TS09 / TS12: an object registered under the roots between step
    /// 6e and step 10a makes the claim refuse with `BROT508`; so does a
    /// status change of one found.
    #[test]
    fn ts09_the_claim_compares_the_set() {
        let w = World::new();
        let l = leader(&w);
        let c = w.add("file", &[("path", "/w/job/old.txt")], Status::Cleaned);
        let before = w.find(l).unwrap();
        assert!(w.recheck(l, &before).is_ok());
        w.add("file", &[("path", "/w/job/new.txt")], Status::Active);
        assert_eq!(
            w.recheck(l, &before).unwrap_err().code,
            ErrorCode::CleanClaimRefused
        );

        let w = World::new();
        let l = leader(&w);
        let c2 = w.add("file", &[("path", "/w/job/old.txt")], Status::Cleaned);
        let before = w.find(l).unwrap();
        w.set(c2, Status::Active, false);
        assert_eq!(
            w.recheck(l, &before).unwrap_err().code,
            ErrorCode::CleanClaimRefused
        );
        let _ = c;
    }

    #[test]
    fn cleaning_roots_lists_path_objects_in_cleaning() {
        let w = World::new();
        let d = w.add("directory", &[("path", "/w/job")], Status::Active);
        w.claim(d);
        w.add("file", &[("path", "/w/other")], Status::Active);
        let roots = store::read(&w.store, |r| Ok(cleaning_roots(r)))
            .unwrap()
            .unwrap();
        assert_eq!(roots, vec![(d, PathBuf::from("/w/job"))]);
        assert_eq!(lies_under(Path::new("/w/job/x"), &roots), Some(d));
        assert_eq!(lies_under(Path::new("/w/jobs"), &roots), None);
    }
}
