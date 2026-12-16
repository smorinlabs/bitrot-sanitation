//! `brot quarantine list`, `brot quarantine purge` and `brot object
//! restore` (design §9.5 "Restore and purge"). Lane B.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::{Actor, Services, require_object};
use crate::clean::effects::worktree_archive;
use crate::clean::git::branch as git_branch;
use crate::clean::git::refs::{self, RefUpdate, TxOutcome};
use crate::clean::quarantine::capture::{self, rename_back};
use crate::clean::quarantine::delete::{self, Hooks, delete_attempt};
use crate::clean::quarantine::identity::{self, Evidence};
use crate::clean::quarantine::layout::{ITEM_DIR, Place, changed, io_err};
use crate::clean::quarantine::sweep::{self, SweepScope};
use crate::clean::{AreaKind, Checkpoint, contained};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ObjectId, QuarantineItemId, QuarantineMarker, QuarantineRow, QuarantineState, Source,
    Status,
};
use crate::ports::{CleanPorts, FsAtPort, LockGuard, LockMode, LockName, OpenDir};
use crate::store::{self, StoreTx};

/// One `held` row, as `quarantine list` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldItem {
    /// The object.
    pub object: ObjectId,
    /// The row.
    pub item: QuarantineItemId,
    /// Where it came from.
    pub original_path: String,
    /// Where it is.
    pub quarantine_path: String,
    /// Which area holds it.
    pub area: AreaKind,
    /// When it was captured.
    pub moved_at: Option<String>,
}

/// One `quarantine purge` command line.
pub struct PurgeRequest<'a> {
    /// `--older-than`; `None` is the retention window.
    pub older_than: Option<jiff::SignedDuration>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--yes`.
    pub yes: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// `<id>…`: purge these objects' rows now, whatever their age.
    pub ids: &'a [ObjectId],
    /// The retention window (`delete.quarantine-retention`).
    pub retention: jiff::SignedDuration,
    /// Show what will be purged on stderr and read a yes or no.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
}

/// The result of one purge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PurgeReport {
    /// Rows purged (or, under `--dry-run`, that would be).
    pub purged: Vec<HeldItem>,
    /// Rows skipped, with the code and the reason (the command exits 1).
    pub skipped: Vec<(ObjectId, &'static str, String)>,
    /// Whether the command named exactly one object (`purge <id>`): a
    /// skip then exits with its own code.
    #[serde(skip)]
    pub single: bool,
    /// `--dry-run`: nothing was purged.
    pub dry_run: bool,
    /// Brot-owned directories that are not empty and that no live row
    /// needs, left for a person.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<PathBuf>,
}

/// Extract `(backup_ref, sha)` from the `detail` JSON of a completed local-branch
/// `Action::Clean`. Returns `None` if the clean had no backup ref (for example
/// `--mode hard`).
fn extract_branch_backup_ref(detail: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(detail).ok()?;
    if let Some(first) = v
        .get("backup_refs")
        .and_then(|b| b.as_array())
        .and_then(|a| a.first())
    {
        let name = first
            .get("name")
            .or_else(|| first.get("ref"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty());
        let sha = first
            .get("sha")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty());
        if let (Some(name), Some(sha)) = (name, sha) {
            return Some((name.to_owned(), sha.to_owned()));
        }
    }
    if let Some(effects) = v.get("effects").and_then(|e| e.as_array()) {
        for e in effects {
            if e.get("effect").and_then(|s| s.as_str()) == Some("GitBranchDeleteLocal")
                && let Some(d) = e.get("detail")
            {
                let name = d
                    .get("backup_ref")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                let sha = d
                    .get("sha")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                if let (Some(name), Some(sha)) = (name, sha) {
                    return Some((name.to_owned(), sha.to_owned()));
                }
            }
        }
    }
    None
}

fn is_released_clean(detail: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()
        .is_some_and(|v| v.get("outcome").and_then(|o| o.as_str()) == Some("released"))
}

fn held_item(row: &QuarantineRow, env: &crate::clean::CleanEnv) -> HeldItem {
    let area = Place::parse(Path::new(&row.quarantine_path), row.object_id, row.id, env)
        .map(|p| p.kind)
        .unwrap_or_else(|_| {
            if row.quarantine_path.contains(&env.beside_area_name()) {
                AreaKind::BesideItem
            } else {
                AreaKind::Central
            }
        });
    HeldItem {
        object: row.object_id,
        item: row.id,
        original_path: row.original_path.clone(),
        quarantine_path: row.quarantine_path.clone(),
        area,
        moved_at: row.moved_at.clone(),
    }
}

/// `BROT508` naming `doctor --fix` for a crashed clean.
fn cleaning_refused(id: ObjectId, why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("{id} is cleaning and {why}; run 'brot doctor --fix --object {id}'"),
    )
}

fn lock<'p>(ports: &CleanPorts<'p>, id: ObjectId) -> Result<Option<Box<dyn LockGuard>>, BrotError> {
    ports
        .locks
        .try_lock(LockName::Object(id), LockMode::Exclusive)
        .map_err(|e| io_err(&ports.env.locks_dir(), &e))
}

/// The areas a sweep of `row` looks in (design §9.5 "Empty directories",
/// §8.3): the central area, the area its item path names, and the
/// beside-item area of its original path's parent. Reads and writes
/// nothing; pass the result as [`SweepScope::areas`].
pub(super) fn areas_of(row: &QuarantineRow, env: &crate::clean::CleanEnv) -> Vec<PathBuf> {
    let mut v = vec![env.central_area()];
    if let Ok(p) = Place::parse(Path::new(&row.quarantine_path), row.object_id, row.id, env) {
        v.push(p.area);
    }
    if let Some(parent) = Path::new(&row.original_path).parent() {
        v.push(parent.join(env.beside_area_name()));
    }
    v
}

impl Services<'_> {
    /// Every `held` row.
    ///
    /// # Errors
    /// Storage failure.
    pub fn quarantine_list(&self, ports: &CleanPorts<'_>) -> Result<Vec<HeldItem>, BrotError> {
        let rows = store::read(self.store, |r| r.quarantine_items(&[QuarantineState::Held]))?;
        Ok(rows.iter().map(|r| held_item(r, ports.env)).collect())
    }

    fn sweep_after(&self, row: &QuarantineRow, ports: &CleanPorts<'_>) -> Vec<PathBuf> {
        let scope = SweepScope {
            object: Some(row.object_id),
            areas: areas_of(row, ports.env),
        };
        store::read(self.store, |r| sweep::run(&scope, ports, r))
            .map(|s| s.left)
            .unwrap_or_default()
    }

    /// Restore the object's `held` row, or end a crashed clean (design
    /// §9.5, §9.4's `object restore` row).
    ///
    /// # Errors
    /// The codes of design §9.4's `object restore` row.
    pub(super) fn restore(
        &self,
        caller: &Caller,
        id: ObjectId,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let Some(_lock) = lock(ports, id)? else {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!(
                    "{id} is locked by another brot process (a clean, restore or purge is running)"
                ),
            ));
        };
        let (object, row) = store::read(self.store, |r| {
            Ok((require_object(r, id)?, r.live_quarantine_item(id)?))
        })?;
        if object.status == Status::Cleaning {
            if object.type_key == "worktree" {
                return Err(cleaning_refused(
                    id,
                    "is a worktree archive clean in progress",
                ));
            }
            return self.restore_crashed(caller, id, row, ports);
        }
        if row.is_none() && object.type_key == "branch" {
            return self.restore_local_branch(caller, &object, ports);
        }
        let row = row
            .filter(|r| r.state == QuarantineState::Held)
            .ok_or_else(|| {
                BrotError::new(
                    ErrorCode::NotFound,
                    format!("{id} has nothing held in quarantine"),
                )
            })?;
        if row.destroy_started_at.is_some() {
            return Err(changed(format!(
                "the deletion of {id}'s quarantined item has started; it cannot be restored. \
                 'brot doctor --fix --object {id}' or 'brot quarantine purge {id}' finishes it"
            )));
        }
        if row.restore_started_at.is_some() {
            return Err(changed(format!(
                "quarantine row {} of {id} has an unfinished restore; run 'brot doctor --fix --object {id}' first",
                row.id
            )));
        }
        if object.type_key == "worktree" {
            return self.restore_worktree_archive(caller, id, row, ports);
        }
        let at: &dyn FsAtPort = ports.fs;
        let proved = identity::prove(&row, at, ports.env)?;
        let attempt = match (proved.evidence, proved.attempt) {
            (Evidence::ItemPresent, Some(a)) => a,
            (Evidence::Unavailable(why), _) => {
                return Err(changed(format!(
                    "the evidence of {id}'s quarantine row is unavailable: {why}"
                )));
            }
            _ => {
                return Err(changed(format!(
                    "the item of {id} is not in its attempt directory {}; run 'brot doctor --fix --object {id}'",
                    proved.place.attempt_dir().display()
                )));
            }
        };
        let place = proved.place;
        let item_path = place.item_path();
        let original = PathBuf::from(&row.original_path);
        let (Some(parent_path), Some(name)) = (original.parent(), original.file_name()) else {
            return Err(changed(format!("{} has no parent", original.display())));
        };
        let item_dir = attempt
            .open_at(OsStr::new(ITEM_DIR))
            .map_err(|e| io_err(&place.item_dir(), &e))?;
        let item_dev = at
            .stat_at(item_dir.id(), &place.basename)
            .map_err(|e| io_err(&item_path, &e))?
            .map(|s| s.id.dev)
            .ok_or_else(|| changed(format!("{} vanished", item_path.display())))?;
        let parent = match OpenDir::open(at, parent_path) {
            Ok(p) => p,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} does not exist; nothing was restored",
                        parent_path.display()
                    ),
                ));
            }
            Err(e) => return Err(io_err(parent_path, &e)),
        };
        let parent_dev = at
            .stat_dir(parent.id())
            .map_err(|e| io_err(parent_path, &e))?
            .id
            .dev;
        if parent_dev != item_dev {
            return Err(changed(format!(
                "{} is on volume {item_dev} and {} is on volume {parent_dev}: brot restores only by a \
                 rename within one volume; copy the item out by hand",
                item_path.display(),
                parent_path.display()
            )));
        }
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        // Signals are deferred from the first marker to the final commit.
        let _defer = ports.signals.defer();
        let now = self.now();
        store::write(self.store, |tx| {
            if let Some(other) = contained::lies_under(&original, &contained::cleaning_roots(tx)?) {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies under the roots of {other}, which is cleaning",
                        original.display()
                    ),
                ));
            }
            tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, Some(&now))
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);
        if let Err(e) = rename_back(ports.fs, &item_dir, &place.basename, &parent, name) {
            let item_gone = at
                .stat_at(item_dir.id(), &place.basename)
                .ok()
                .flatten()
                .is_none();
            let err = match e.kind() {
                io::ErrorKind::NotFound if item_gone => changed(format!(
                    "{} is no longer in its attempt directory; nothing was restored",
                    item_path.display()
                )),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound => BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} is occupied or its parent is gone; nothing was restored",
                        original.display()
                    ),
                ),
                io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported => changed(format!(
                    "{} cannot be renamed to {}: {e}; nothing was restored",
                    item_path.display(),
                    original.display()
                )),
                _ => io_err(&original, &e),
            };
            store::write(self.store, |tx| {
                tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, None)
            })?;
            return Err(err);
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        let _ = ports.fs.sync_dir(parent.id());
        let _ = ports.fs.sync_dir(item_dir.id());
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            tx.set_quarantine_state(row.id, QuarantineState::Restored, &now)?;
            Self::refresh(
                tx,
                id,
                Some((Status::Active, "restored from quarantine")),
                None,
                true,
                &now,
            )?;
            self.log(
                tx,
                actor,
                Action::Restore,
                Some(id),
                &json!({ "item": row.id.0, "from": item_path.to_string_lossy(), "to": row.original_path }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        drop(item_dir);
        self.finish_attempt(&row, &place, attempt, proved.object, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(place.kind),
            backup_ref: None,
        })
    }

    /// Restore a `held` worktree archive bundle (`worktree` `archive` mode, P23).
    fn restore_worktree_archive(
        &self,
        caller: &Caller,
        id: ObjectId,
        row: QuarantineRow,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let at: &dyn FsAtPort = ports.fs;
        let proved = identity::prove(&row, at, ports.env)?;
        let attempt = match (proved.evidence, proved.attempt) {
            (Evidence::ItemPresent, Some(a)) => a,
            (Evidence::Unavailable(why), _) => {
                return Err(changed(format!(
                    "the evidence of {id}'s quarantine row is unavailable: {why}"
                )));
            }
            _ => {
                return Err(changed(format!(
                    "the archive of {id} is not in its attempt directory {}; run 'brot doctor --fix --object {id}'",
                    proved.place.attempt_dir().display()
                )));
            }
        };
        let place = proved.place;
        let item_path = place.item_path();
        let item_dir = attempt
            .open_at(OsStr::new(ITEM_DIR))
            .map_err(|e| io_err(&place.item_dir(), &e))?;
        let (bundle, prep) = worktree_archive::prepare_restore(&place, &item_dir, ports)?;
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        store::write(self.store, |tx| {
            if let Some(other) =
                contained::lies_under(&prep.worktree_path, &contained::cleaning_roots(tx)?)
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies under the roots of {other}, which is cleaning",
                        prep.worktree_path.display()
                    ),
                ));
            }
            tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, Some(&now))
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);
        if let Err((created, err)) =
            worktree_archive::apply_restore(&prep, &bundle, &item_path, ports)
        {
            if !created {
                store::write(self.store, |tx| {
                    tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, None)
                })?;
            }
            return Err(err);
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            tx.set_quarantine_state(row.id, QuarantineState::Restored, &now)?;
            Self::refresh(
                tx,
                id,
                Some((Status::Active, "restored from worktree archive")),
                None,
                true,
                &now,
            )?;
            self.log(
                tx,
                actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "worktree-archive",
                    "item": row.id.0,
                    "from": item_path.to_string_lossy(),
                    "to": row.original_path,
                    "backup_ref": prep.manifest.backup_ref,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        drop(bundle);
        drop(item_dir);
        self.finish_attempt(&row, &place, attempt, proved.object, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(place.kind),
            backup_ref: prep.manifest.backup_ref,
        })
    }

    /// Restore a deleted local branch from its retained `refs/brot/backup/<id>/<k>`
    /// backup ref (`branch` `backup-ref` mode, P23).
    fn restore_local_branch(
        &self,
        caller: &Caller,
        object: &crate::model::ObjectRow,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let id = object.id;
        let nothing_held = || {
            BrotError::new(
                ErrorCode::NotFound,
                format!("{id} has nothing held in quarantine"),
            )
        };
        let locator = crate::types::Locator::from_stored(
            "branch",
            object.subtype.clone(),
            &object.locator_key,
            &object.locator_json,
        )?;
        if locator.fields.contains_key("remote") || object.status != Status::Cleaned {
            return Err(nothing_held());
        }
        let (Some(repo), Some(branch_ref)) =
            (locator.fields.get("repo"), locator.fields.get("ref"))
        else {
            return Err(nothing_held());
        };
        let common_dir = PathBuf::from(repo);
        let actions = store::read(self.store, |r| r.actions(Some(id)))?;
        // Inspect ONLY the most recent completed clean (ignoring released
        // attempts), so a later `--mode hard` clean never falls back to an
        // older clean's backup ref.
        let newest_clean = actions
            .iter()
            .rev()
            .find(|a| a.action == Action::Clean && !is_released_clean(&a.detail));
        let Some((backup_ref, sha)) =
            newest_clean.and_then(|a| extract_branch_backup_ref(&a.detail))
        else {
            return Err(nothing_held());
        };
        let at: &dyn FsAtPort = ports.fs;
        OpenDir::open(at, &common_dir).map_err(|e| {
            changed(format!(
                "repository {} is not accessible: {e}",
                common_dir.display()
            ))
        })?;
        match refs::read_ref(&common_dir, &backup_ref, ports.git)? {
            Some(found) if found == sha => {}
            Some(found) => {
                return Err(changed(format!(
                    "backup ref {backup_ref} points at {found}, not {sha}; nothing was restored"
                )));
            }
            None => {
                return Err(changed(format!(
                    "backup ref {backup_ref} no longer exists in {}; nothing was restored",
                    common_dir.display()
                )));
            }
        }
        if git_branch::is_symbolic(&common_dir, branch_ref, ports.git)?.is_some()
            || refs::read_ref(&common_dir, branch_ref, ports.git)?.is_some()
        {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!("{branch_ref} already exists; nothing was restored"),
            ));
        }
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let outcome = refs::transaction_outcome(
            &common_dir,
            &[RefUpdate::Create {
                name: branch_ref.clone(),
                new: sha.clone(),
            }],
            ports.git,
        );
        match outcome {
            TxOutcome::Committed => {}
            TxOutcome::Aborted(e) => {
                if refs::read_ref(&common_dir, branch_ref, ports.git)?.is_some() {
                    return Err(BrotError::new(
                        ErrorCode::TargetMoved,
                        format!("{branch_ref} already exists; nothing was restored"),
                    ));
                }
                return Err(e);
            }
            TxOutcome::Uncertain(e) => match refs::read_ref(&common_dir, branch_ref, ports.git)? {
                Some(v) if v == sha => {}
                _ => return Err(e),
            },
        }
        let now = self.now();
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            Self::refresh(
                tx,
                id,
                Some((Status::Active, "restored from backup ref")),
                None,
                true,
                &now,
            )?;
            self.log(
                tx,
                actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "branch-backup-ref",
                    "branch_ref": branch_ref,
                    "backup_ref": backup_ref,
                    "sha": sha,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        Ok(super::Restored {
            id,
            item: None,
            original_path: branch_ref.clone(),
            area: None,
            backup_ref: Some(backup_ref),
        })
    }

    /// Remove the emptied attempt directory and sweep, best effort.
    fn finish_attempt(
        &self,
        row: &QuarantineRow,
        place: &Place,
        attempt: OpenDir<'_>,
        object: Option<OpenDir<'_>>,
        ports: &CleanPorts<'_>,
    ) -> Vec<PathBuf> {
        let mut left = Vec::new();
        if let Some(object) = object {
            let checkpoint = |_| {};
            let interrupted = || None;
            if let Ok(r) = delete_attempt(
                ports.fs,
                ports.mounts,
                &object,
                attempt,
                &place.attempt_dir(),
                &place.basename,
                &Hooks {
                    checkpoint: &checkpoint,
                    interrupted: &interrupted,
                },
            ) {
                left.extend(r.left);
            }
        }
        left.extend(self.sweep_after(row, ports));
        left
    }

    /// `object restore` of a crashed clean (design §9.5): the lock is free,
    /// so no brot process is working on the object.
    fn restore_crashed(
        &self,
        caller: &Caller,
        id: ObjectId,
        row: Option<QuarantineRow>,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let row = row
            .filter(|r| r.state == QuarantineState::Pending)
            .ok_or_else(|| cleaning_refused(id, "has no pending quarantine row"))?;
        if row.destroy_started_at.is_some() {
            return Err(changed(format!(
                "{id} is cleaning and the deletion of its item has started; it cannot be restored. \
                 'brot doctor --fix --object {id}' finishes it"
            )));
        }
        let at: &dyn FsAtPort = ports.fs;
        let evidence = if row.capture_started_at.is_some() {
            identity::prove(&row, at, ports.env)?.evidence
        } else {
            Evidence::Absent
        };
        match evidence {
            Evidence::ItemPresent => {}
            Evidence::Unavailable(why) => {
                return Err(cleaning_refused(
                    id,
                    &format!(
                        "its quarantine area cannot be read or identified ({why}), so where its item is \
                         cannot be told"
                    ),
                ));
            }
            _ => {
                return Err(cleaning_refused(
                    id,
                    "its item is not in its attempt directory",
                ));
            }
        }
        // Coordinator's rule: clear `verified_at` before the move back, so
        // a kill between the move back and the release leaves the
        // recovery row "`capture_started_at`, no `verified_at`", which
        // moves back or abandons and releases (never `held` over an item
        // that is back at its original path).
        let _defer = ports.signals.defer();
        if row.verified_at.is_some() {
            store::write(self.store, |tx| {
                tx.set_quarantine_marker(row.id, QuarantineMarker::Verified, None)
            })?;
        }
        capture::move_back(&row, ports)?;
        ports.checkpoints.reach(Checkpoint::AfterMoveBack);
        let now = self.now();
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            if tx.claims(Some(id))?.iter().any(|c| c.object_id == id) {
                self.release_tx(tx, actor, id, ErrorCode::TargetChanged, &now)?;
            } else {
                tx.set_quarantine_state(row.id, QuarantineState::Abandoned, &now)?;
                Self::refresh(
                    tx,
                    id,
                    Some((Status::Active, "cleaning without a claim row")),
                    Some(true),
                    true,
                    &now,
                )?;
            }
            self.log(
                tx,
                actor,
                Action::Restore,
                Some(id),
                &json!({ "item": row.id.0, "crashed_clean": true, "to": row.original_path }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        let area = Place::parse(Path::new(&row.quarantine_path), id, row.id, ports.env)
            .map_or(AreaKind::Central, |p| p.kind);
        self.sweep_after(&row, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(area),
            backup_ref: None,
        })
    }

    /// Purge rows past the window, rows whose deletion started, or the
    /// named objects' rows.
    ///
    /// # Errors
    /// `BROT301` for an ID with no `held` row, `BROT508` for a locked one,
    /// `BROT205` without consent.
    pub fn quarantine_purge(
        &self,
        caller: &Caller,
        req: &PurgeRequest<'_>,
        ports: &CleanPorts<'_>,
    ) -> Result<PurgeReport, BrotError> {
        let now_ts = self.clock.now();
        let window = req.older_than.unwrap_or(req.retention);
        let cutoff = now_ts
            .checked_sub(window)
            .map_err(|e| BrotError::new(ErrorCode::Usage, format!("--older-than: {e}")))?;
        let (rows, pending) = store::read(self.store, |r| {
            let held = r.quarantine_items(&[QuarantineState::Held])?;
            let pending = r.quarantine_items(&[QuarantineState::Pending])?;
            Ok((held, pending))
        })?;
        let mut report = PurgeReport {
            single: req.ids.len() == 1,
            ..PurgeReport::default()
        };
        let chosen: Vec<QuarantineRow> = if req.ids.is_empty() {
            for p in &pending {
                report.skipped.push((
                    p.object_id,
                    ErrorCode::CleanClaimRefused.as_str(),
                    format!(
                        "row {} is pending (a clean is running or crashed); it is never purged",
                        p.id
                    ),
                ));
            }
            rows.into_iter()
                .filter(|r| {
                    r.destroy_started_at.is_some()
                        || r.moved_at
                            .as_deref()
                            .and_then(|m| m.parse::<jiff::Timestamp>().ok())
                            .is_some_and(|m| m < cutoff)
                })
                .collect()
        } else {
            let mut v = Vec::new();
            for id in req.ids {
                let cleaning = store::read(self.store, |r| {
                    Ok(r.object(*id)?.is_some_and(|o| o.status == Status::Cleaning))
                })?;
                if cleaning || pending.iter().any(|p| p.object_id == *id) {
                    return Err(BrotError::new(
                        ErrorCode::CleanClaimRefused,
                        format!(
                            "{id} is cleaning; nothing of it is purged (run 'brot doctor --fix --object {id}' if no clean is running)"
                        ),
                    ));
                }
                let row = rows.iter().find(|r| r.object_id == *id).ok_or_else(|| {
                    BrotError::new(
                        ErrorCode::NotFound,
                        format!("{id} has nothing held in quarantine"),
                    )
                })?;
                if !v.iter().any(|r: &QuarantineRow| r.id == row.id) {
                    v.push(row.clone());
                }
            }
            v
        };
        if req.dry_run {
            report.dry_run = true;
            report.purged = chosen.iter().map(|r| held_item(r, ports.env)).collect();
            return Ok(report);
        }
        if !chosen.is_empty() && !req.yes {
            if req.no_input {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    "--no-input without --yes: purging needs consent",
                ));
            }
            if req.stdin_tty {
                let text = chosen
                    .iter()
                    .map(|r| format!("  {} {}", r.object_id, r.quarantine_path))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !(req.confirm)(&format!(
                    "purge {} quarantined item(s)?\n{text}",
                    chosen.len()
                ))? {
                    return Err(BrotError::new(
                        ErrorCode::ConsentUnavailable,
                        "purge declined",
                    ));
                }
            }
        }
        for row in &chosen {
            if let Some(code) = ports.signals.pending() {
                // The rows already purged stay in the report; the rest are
                // skipped with the signal's code.
                report.skipped.push((
                    row.object_id,
                    code.as_str(),
                    "interrupted before this row".to_owned(),
                ));
                continue;
            }
            match self.purge_one(caller, row, ports) {
                Ok(left) => {
                    report.purged.push(held_item(row, ports.env));
                    report.left.extend(left);
                }
                Err(e) => report
                    .skipped
                    .push((row.object_id, e.code.as_str(), e.message)),
            }
        }
        Ok(report)
    }

    /// One row of a purge (design §9.5 steps 1 to 5).
    fn purge_one(
        &self,
        caller: &Caller,
        row: &QuarantineRow,
        ports: &CleanPorts<'_>,
    ) -> Result<Vec<PathBuf>, BrotError> {
        let id = row.object_id;
        let Some(_lock) = lock(ports, id)? else {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{id} is locked by another brot process"),
            ));
        };
        // Re-read under the lock: the row must still be the one chosen.
        let row = store::read(self.store, |r| r.quarantine_item(row.id))?
            .filter(|r| r.state == QuarantineState::Held)
            .ok_or_else(|| changed(format!("quarantine row {} is no longer held", row.id)))?;
        if row.restore_started_at.is_some() {
            return Err(changed(format!(
                "row {} has an unfinished restore; run 'brot doctor --fix --object {}' first",
                row.id, row.object_id
            )));
        }
        match identity::check(&row, ports)? {
            Evidence::Unavailable(why) => {
                return Err(changed(format!(
                    "the evidence of row {} is unavailable: {why}",
                    row.id
                )));
            }
            Evidence::ItemPresent => {}
            Evidence::RecordOnly | Evidence::Absent if row.destroy_started_at.is_some() => {}
            Evidence::RecordOnly | Evidence::Absent => {
                return Err(changed(format!(
                    "the item of row {} is not in its attempt directory; 'brot doctor' reports it",
                    row.id
                )));
            }
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        if row.destroy_started_at.is_none() {
            store::write(self.store, |tx| {
                tx.set_quarantine_marker(row.id, QuarantineMarker::DestroyStarted, Some(&now))
            })?;
        }
        ports.checkpoints.reach(Checkpoint::AfterDestroyStarted);
        let report = delete::delete_payload(&row, ports)?;
        store::write(self.store, |tx| self.purged_tx(tx, caller, &row, &now))?;
        drop(_defer);
        let mut left = report.left;
        left.extend(self.sweep_after(&row, ports));
        Ok(left)
    }

    /// Step 5 of a purge (design §9.5, §3.4), inside the caller's write
    /// transaction: the row `purged` with `closed_at`; the object `cleaned`,
    /// unless a registration was recorded after the hold, by the action
    /// log's order (`contained::recorded_after_hold`), never by a clock;
    /// then `active`, with `needs_validation` when every such registration
    /// came from a hook or was unattributed; and one `purge` action.
    ///
    /// The caller holds the object's lock, has deleted the payload, and
    /// passes the row as it read it; the row must still be `held` in `tx`
    /// (it is read again there before it is set `purged`).
    ///
    /// # Errors
    /// `BROT000` when the row is not `held` or no `clean` action marks its
    /// hold; storage failure.
    pub(super) fn purged_tx(
        &self,
        tx: &mut dyn StoreTx,
        caller: &Caller,
        row: &QuarantineRow,
        now: &str,
    ) -> Result<(), BrotError> {
        let actor: Actor = self.actor(tx, caller, now)?;
        // Ordered by the action log, never by a clock: read while the row is
        // still `held`.
        let held = tx
            .quarantine_item(row.id)?
            .ok_or_else(|| changed(format!("quarantine row {} vanished", row.id)))?;
        let newer: Vec<Source> = contained::recorded_after_hold(tx, &held)?
            .registrations
            .into_iter()
            .map(|(_, source)| source)
            .collect();
        tx.set_quarantine_state(row.id, QuarantineState::Purged, now)?;
        if newer.is_empty() {
            Self::refresh(
                tx,
                row.object_id,
                Some((Status::Cleaned, "purged from quarantine")),
                None,
                true,
                now,
            )?;
        } else {
            let nv = newer
                .iter()
                .all(|s| matches!(s, Source::Hook | Source::Unattributed));
            Self::refresh(
                tx,
                row.object_id,
                Some((Status::Active, "registered again while quarantined")),
                nv.then_some(true),
                true,
                now,
            )?;
        }
        self.log(
            tx,
            actor,
            Action::Purge,
            Some(row.object_id),
            &json!({ "item": row.id.0, "quarantine_path": row.quarantine_path }),
            now,
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "quarantine_tests.rs"]
mod tests;
