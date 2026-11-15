//! The pipeline's side of `execute` (plan choice O2): phase markers in
//! their own transactions, step 10b and its repeat, signals, checkpoints.

use std::path::Path;

use super::pipeline::{Planned, Run};
use crate::clean::walk::{MountTable, diff, walk};
use crate::clean::{Checkpoint, PhaseMarker, RefusalKey, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId, QuarantineMarker};
use crate::ports::OpenDir;
use crate::store;
use crate::types::{ExecHost, ObjectType, ObjectView};

/// What a claimed run verifies against.
struct Claimed<'p> {
    t: &'p dyn ObjectType,
    view: ObjectView<'p>,
    plan: &'p Planned,
    item: Option<QuarantineItemId>,
}

/// The [`ExecHost`] of one object's run.
pub(super) struct PipelineHost<'h, 'r, 'a> {
    run: &'h Run<'r, 'a>,
    claimed: Option<Claimed<'h>>,
}

/// Whether a root the plan requires to be absent is absent: nothing at
/// `name` in `parent`, or a `parent` that does not exist at any depth
/// (`NotFound` opening it). Every other error is an error (permission
/// denied, not a directory, a symlink loop): the absence is not proved.
/// The same rule as lane A's stage 6 for a `must_be_absent` root.
///
/// # Errors
/// The I/O error that keeps the absence unproved.
pub(super) fn root_absent(
    at: &dyn crate::ports::FsAtPort,
    parent: &Path,
    name: &std::ffi::OsStr,
) -> std::io::Result<bool> {
    let dir = match OpenDir::open(at, parent) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    };
    Ok(at.stat_at(dir.id(), name)?.is_none())
}

fn changed(message: String) -> BrotError {
    BrotError::new(ErrorCode::TargetChanged, message)
}

impl<'h, 'r, 'a> PipelineHost<'h, 'r, 'a> {
    /// For a plan without a claim: no marker may be written.
    pub(super) fn print_only(run: &'h Run<'r, 'a>) -> Self {
        Self { run, claimed: None }
    }

    /// For a claimed run.
    pub(super) fn claimed(
        run: &'h Run<'r, 'a>,
        t: &'h dyn ObjectType,
        view: ObjectView<'h>,
        plan: &'h Planned,
        item: Option<QuarantineItemId>,
    ) -> Self {
        Self {
            run,
            claimed: Some(Claimed {
                t,
                view,
                plan,
                item,
            }),
        }
    }

    fn id(&self) -> ObjectId {
        self.claimed.as_ref().map_or(ObjectId(0), |c| c.view.id)
    }

    fn require(&self) -> Result<&Claimed<'h>, BrotError> {
        self.claimed.as_ref().ok_or_else(|| {
            BrotError::new(
                ErrorCode::CleanClaimRefused,
                "a plan without a claim writes no phase marker",
            )
        })
    }

    fn item(&self) -> Result<QuarantineItemId, BrotError> {
        self.require()?.item.ok_or_else(|| {
            BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{} has no pending quarantine row", self.id()),
            )
        })
    }

    /// Step 10b (and its repeat, design §6.2 "Worktree removal" item 2):
    /// the type check again, every refusal key cleared by stage 7, and
    /// every root walked again and compared with step 6a.
    ///
    /// # Errors
    /// `BROT509` for an uncleared key or any walk difference; the check's
    /// own error when it cannot run.
    pub(super) fn verify(&self) -> Result<TypeCheck, BrotError> {
        let c = self.require()?;
        let cports = self.run.check_ports();
        let check = c.t.check(&c.view, &cports)?;
        let cleared = &c.plan.approved.cleared;
        let new: Vec<RefusalKey> = check
            .keys()
            .into_iter()
            .filter(|k| !cleared.contains(k))
            .collect();
        if !new.is_empty() {
            let keys: Vec<&str> = new.iter().map(|k| k.as_str()).collect();
            return Err(changed(format!(
                "{} changed since it was checked: {}; the claim was released",
                c.view.id,
                keys.join(", ")
            )));
        }
        let at = self.run.ports.at;
        let mounts = MountTable::read(self.run.ports.mounts);
        let manifests = &c.plan.sanity.manifests;
        // Fail closed: every root of the plan must have been walked in
        // step 6a, or there is nothing to compare it with.
        if let Some(r) = c
            .plan
            .approved
            .plan
            .roots
            .iter()
            .find(|r| !manifests.iter().any(|(p, _)| *p == r.path))
        {
            return Err(changed(format!(
                "{}: no step-6a record of this root; the claim was released",
                r.path.display()
            )));
        }
        for (root, before) in manifests {
            let gone =
                |why: String| changed(format!("{}: {why}; the claim was released", root.display()));
            let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
                return Err(gone("no parent directory".to_owned()));
            };
            let Some(before) = before else {
                // A root the plan requires to be absent (the stale entry).
                match root_absent(at, parent, name) {
                    Ok(true) => continue,
                    Ok(false) => return Err(gone("it must be absent and now exists".to_owned())),
                    Err(e) => return Err(gone(format!("reading it: {e}"))),
                }
            };
            let dir =
                OpenDir::open(at, parent).map_err(|e| gone(format!("opening its parent: {e}")))?;
            let now = walk(at, &dir, root, &mounts).map_err(|e| match e.code {
                ErrorCode::DenyList => e,
                _ => gone(e.message),
            })?;
            let d = diff(before, &now, false);
            if let Some(first) = d.first() {
                return Err(gone(format!(
                    "{} difference(s) since step 6a, first {first:?}",
                    d.len()
                )));
            }
        }
        Ok(check)
    }

    fn write(
        &self,
        f: impl Fn(&mut dyn store::StoreTx, &str) -> store::StoreResult<()>,
    ) -> Result<(), BrotError> {
        let now = self.run.svc.now();
        store::write(self.run.svc.store, |tx| f(tx, &now))
    }
}

impl ExecHost for PipelineHost<'_, '_, '_> {
    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        let id = self.require()?.view.id;
        match marker {
            PhaseMarker::EffectStarted => self.write(|tx, now| tx.set_effect_started(id, now)),
            PhaseMarker::Verified | PhaseMarker::DestroyStarted => {
                let item = self.item()?;
                let m = if marker == PhaseMarker::Verified {
                    QuarantineMarker::Verified
                } else {
                    QuarantineMarker::DestroyStarted
                };
                self.write(|tx, now| tx.set_quarantine_marker(item, m, Some(now)))
            }
        }
    }

    fn capture_started(&self, area_id: &str, item_path: &Path) -> Result<(), BrotError> {
        let item = self.item()?;
        let path = item_path.display().to_string();
        self.write(|tx, now| {
            tx.set_quarantine_place(item, area_id, &path)?;
            tx.set_quarantine_marker(item, QuarantineMarker::CaptureStarted, Some(now))
        })
    }

    fn reverify(&self) -> Result<TypeCheck, BrotError> {
        self.verify()
    }

    fn interrupted(&self) -> Option<ErrorCode> {
        self.run.ports.signals.pending()
    }

    fn checkpoint(&self, at: Checkpoint) {
        self.run.ports.checkpoints.reach(at);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::root_absent;
    use crate::fakes::FakeFs;

    /// The absence rule of step 10b for a `must_be_absent` root: a missing
    /// parent or grandparent proves absence; an unreadable parent does not;
    /// a root that exists is not absent.
    #[test]
    fn ts25_a_missing_parent_at_any_depth_means_absent() {
        let fs = FakeFs::new();
        fs.dir("/s/batch").dir("/s/locked").dir("/s/here/wt");
        let wt = OsStr::new("wt");
        assert!(root_absent(&fs, Path::new("/s/batch"), wt).unwrap());
        assert!(
            root_absent(&fs, Path::new("/s/gone"), wt).unwrap(),
            "parent missing"
        );
        assert!(
            root_absent(&fs, Path::new("/s/gone/deeper"), wt).unwrap(),
            "grandparent missing"
        );
        assert!(
            !root_absent(&fs, Path::new("/s/here"), wt).unwrap(),
            "present"
        );
        fs.unsearchable("/s/locked");
        assert!(
            root_absent(&fs, Path::new("/s/locked"), wt).is_err(),
            "unreadable refuses"
        );
    }
}
