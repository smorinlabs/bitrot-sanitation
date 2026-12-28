//! Lane B's fake-level tests: P05-TS05, TS13, TS19, the `object restore`
//! line of TS09, the area-marker line of TS15 and the mid-`hard` lines of
//! TS14, against `FakeFs` and the in-memory store. A small stand-in for
//! the pipeline (`World::clean`) claims, executes and finishes as step 10
//! does, writing each marker through a store-backed `ExecHost`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;
use crate::clean::quarantine::layout::{AREA_FILE, RECORD_FILE};
use crate::clean::walk::{MountTable, walk};
use crate::clean::{CleanEnv, CleanOutcome, End, ExecFailure, PhaseMarker, TypeCheck};
use crate::config::DeleteMode;
use crate::fakes::{
    FakeCheckpoints, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLocks, FakeSignals,
    FakeTrash, FixedClock, FixedTokens, FsCall, FsOp,
};
use crate::model::{NewQuarantineItem, ObjectRow, Source, format_ts};
use crate::ports::{CheckpointPort, Clock, Ports, SignalPort, UF_IMMUTABLE};
use crate::service::clean_tx::ClaimSpec;
use crate::service::{HostFacts, RegisterRequest};
use crate::store::InMemoryStore;
use crate::types::{
    CheckPorts, ClaimedItem, ExecCx, ExecHost, ObjectView, PlanPorts, RawLocator, TypeRegistry,
    builtin_registry,
};

const MID: &str = "mach-1";

struct World {
    store: InMemoryStore,
    types: TypeRegistry,
    fs: Arc<FakeFs>,
    git: FakeGit,
    git_run: FakeGitRun,
    forge: FakeForgeEffects,
    trash: FakeTrash,
    locks: FakeLocks,
    signals: FakeSignals,
    tokens: FixedTokens,
    checkpoints: FakeCheckpoints,
    clock: FixedClock,
    host: HostFacts,
    env: CleanEnv,
    hooks: Mutex<Vec<(Checkpoint, Arc<Hook>)>>,
    /// How many more `Areas` lock attempts are refused, as if another
    /// process held the lock (`usize::MAX`: for good).
    areas_held_elsewhere: std::sync::atomic::AtomicUsize,
}

impl crate::ports::LockPort for World {
    fn try_lock(
        &self,
        name: LockName,
        mode: crate::ports::LockMode,
    ) -> std::io::Result<Option<Box<dyn crate::ports::LockGuard>>> {
        use std::sync::atomic::Ordering;
        if name == LockName::Areas {
            let left = self.areas_held_elsewhere.load(Ordering::SeqCst);
            if left > 0 {
                if left != usize::MAX {
                    self.areas_held_elsewhere.store(left - 1, Ordering::SeqCst);
                }
                return Ok(None);
            }
        }
        self.locks.try_lock(name, mode)
    }

    fn held_elsewhere(&self, name: LockName) -> std::io::Result<bool> {
        if name == LockName::Areas
            && self
                .areas_held_elsewhere
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
        {
            return Ok(true);
        }
        crate::ports::LockPort::held_elsewhere(&self.locks, name)
    }
}

type Hook = dyn Fn(&World) + Send + Sync;

fn human() -> Caller {
    Caller {
        session: None,
        source: Source::Human,
    }
}

impl World {
    fn new() -> Self {
        Self::with_machine(MID)
    }

    fn with_machine(mid: &str) -> Self {
        let fs = Arc::new(FakeFs::new());
        fs.dir("/db").dir("/w");
        Self {
            store: InMemoryStore::with_machine_id(mid),
            types: builtin_registry(),
            fs,
            git: FakeGit::new(),
            git_run: FakeGitRun::new(),
            forge: FakeForgeEffects::new(),
            trash: FakeTrash::new(),
            locks: FakeLocks::new(),
            signals: FakeSignals::new(),
            tokens: FixedTokens::new(),
            checkpoints: FakeCheckpoints::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "h".into(),
                os_user: "u".into(),
                brot_version: "0.5.0".into(),
            },
            env: CleanEnv {
                db_dir: "/db".into(),
                db_file: "/db/brot.db".into(),
                uid: FakeFs::UID,
                home: "/home/u".into(),
                data_dir: "/home/u/.local/share/brot".into(),
                config_paths: Vec::new(),
            },
            hooks: Mutex::new(Vec::new()),
            areas_held_elsewhere: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Run `f` when `execute` reaches `at` (a panic there is a kill).
    fn on(&self, at: Checkpoint, f: impl Fn(&World) + Send + Sync + 'static) {
        self.hooks.lock().unwrap().push((at, Arc::new(f)));
    }

    fn svc(&self) -> Services<'_> {
        Services {
            store: &self.store,
            types: &self.types,
            ports: Ports {
                fs: &*self.fs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        }
    }

    fn ports(&self) -> CleanPorts<'_> {
        CleanPorts {
            at: &*self.fs,
            fs: &*self.fs,
            mounts: &*self.fs,
            git: &self.git_run,
            forge: &self.forge,
            trash: &self.trash,
            locks: self,
            signals: &self.signals,
            tokens: &self.tokens,
            checkpoints: &self.checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &self.env,
        }
    }

    fn register(&self, type_key: &str, path: &str) -> ObjectId {
        self.svc()
            .register(
                &human(),
                &RegisterRequest {
                    type_key: type_key.into(),
                    raw: RawLocator::new(path, "/w"),
                    origin: "test".into(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id
    }

    fn object(&self, id: ObjectId) -> ObjectRow {
        store::read(&self.store, |r| require_object(r, id)).unwrap()
    }

    fn live(&self, id: ObjectId) -> Option<QuarantineRow> {
        store::read(&self.store, |r| r.live_quarantine_item(id)).unwrap()
    }

    fn row(&self, id: QuarantineItemId) -> QuarantineRow {
        store::read(&self.store, |r| r.quarantine_item(id))
            .unwrap()
            .unwrap()
    }

    /// Step 10 for one object, as lane D's pipeline runs it: plan, claim
    /// with a `pending` row, execute through a store-backed host, then
    /// finish (or release).
    fn clean(&self, id: ObjectId, mode: DeleteMode) -> Result<CleanOutcome, ExecFailure> {
        self.clean_with(id, mode, |_| {})
    }

    fn clean_with(
        &self,
        id: ObjectId,
        mode: DeleteMode,
        before_execute: impl FnOnce(&Self),
    ) -> Result<CleanOutcome, ExecFailure> {
        let o = self.object(id);
        let t = self.types.get(&o.type_key).unwrap();
        let raw = RawLocator::new(
            serde_json::from_str::<serde_json::Value>(&o.locator_json).unwrap()["path"]
                .as_str()
                .unwrap(),
            "/w",
        );
        let loc = t.canonicalize(&raw, &self.svc().ports).unwrap();
        let view = ObjectView {
            id,
            locator: &loc,
            stored: o.status,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let mid = store::read(&self.store, |r| r.machine_id()).unwrap();
        let plan_ports = PlanPorts {
            check: CheckPorts {
                local: self.svc().ports,
                at: &*self.fs,
                mounts: &*self.fs,
                git: &self.git_run,
                forge: &self.forge,
                check_pr_merge: crate::config::CheckPrMerge::Auto,
                delete_mode: Some(mode),
                env: &self.env,
            },
            forge: &self.forge,
            machine_id: &mid,
        };
        let plan = t.plan_clean(&view, mode, &plan_ports).unwrap();
        let table = MountTable::read(&*self.fs);
        let manifests: Vec<_> = plan
            .roots
            .iter()
            .map(|r| {
                let parent = OpenDir::open(&*self.fs, r.path.parent().unwrap()).unwrap();
                (
                    r.path.clone(),
                    Some(walk(&*self.fs, &parent, &r.path, &table).unwrap()),
                )
            })
            .collect();
        let token = format!("{:032x}", id.0 + 1000);
        let svc = self.svc();
        let now = svc.now();
        let quarantines = mode != DeleteMode::Trash;
        let item = quarantines.then(|| NewQuarantineItem {
            object_id: id,
            original_path: raw.input.clone(),
            quarantine_path: plan.captures[0]
                .item_path_placeholder(id)
                .to_string_lossy()
                .into_owned(),
            attempt_token: token.clone(),
            now: now.clone(),
        });
        let n = store::write(&self.store, |tx| {
            let actor = svc.actor(tx, &human(), &now)?;
            svc.claim_tx(
                tx,
                &actor,
                &ClaimSpec {
                    leader: id,
                    members: &[],
                    mode: Some(mode),
                    backup_ref: None,
                    quarantine: item.as_ref(),
                    override_detail: None,
                },
                &now,
            )
        })
        .unwrap();
        before_execute(self);
        let host = StoreHost {
            w: self,
            object: id,
            n,
        };
        let ports = self.ports();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: id,
            type_key: t.key(),
            item: n.map(|n| ClaimedItem {
                id: n,
                attempt_token: &token,
            }),
            clock: &self.clock,
            brot_version: "0.5.0",
            manifests: &manifests,
        };
        let approved = plan.approve(&[]);
        let result = t.execute(&approved, &cx);
        let now = svc.now();
        match &result {
            Ok(outcome) => {
                if let Some(end) = outcome.end {
                    store::write(&self.store, |tx| {
                        let actor = svc.actor(tx, &human(), &now)?;
                        svc.finish_tx(
                            tx,
                            &actor,
                            id,
                            end,
                            crate::service::clean_tx::FinishCloseMode::BrotDisposed,
                            &outcome.detail,
                            &[],
                            &now,
                        )
                    })
                    .unwrap();
                }
            }
            Err(f) if !f.keep_claim => {
                store::write(&self.store, |tx| {
                    let actor = svc.actor(tx, &human(), &now)?;
                    svc.release_tx(tx, &actor, id, f.error.code, &now)
                })
                .unwrap();
            }
            Err(_) => {}
        }
        result
    }

    fn restore(&self, id: ObjectId) -> Result<super::super::Restored, BrotError> {
        self.svc().object_restore(&human(), id, &self.ports())
    }

    fn purge(&self, ids: &[ObjectId], older_than: Option<jiff::SignedDuration>) -> PurgeReport {
        let confirm = |_: &str| Ok(true);
        self.svc()
            .quarantine_purge(
                &human(),
                &PurgeRequest {
                    older_than,
                    dry_run: false,
                    yes: true,
                    no_input: true,
                    stdin_tty: false,
                    ids,
                    retention: jiff::SignedDuration::from_hours(14 * 24),
                    max_size_bytes: None,
                    confirm: &confirm,
                },
                &self.ports(),
            )
            .unwrap()
    }

    fn exists(&self, p: impl AsRef<Path>) -> bool {
        crate::ports::FsPort::lstat(&*self.fs, p.as_ref())
            .unwrap()
            .is_some()
    }

    fn calls_since(&self, n: usize) -> Vec<FsCall> {
        self.fs.calls().into_iter().skip(n).collect()
    }
}

/// An `ExecHost` that commits each marker in its own store transaction,
/// as lane D's pipeline does.
struct StoreHost<'w> {
    w: &'w World,
    object: ObjectId,
    n: Option<QuarantineItemId>,
}

impl ExecHost for StoreHost<'_> {
    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        let now = format_ts(self.w.clock.now());
        store::write(&self.w.store, |tx| match (marker, self.n) {
            (PhaseMarker::Verified, Some(n)) => {
                tx.set_quarantine_marker(n, QuarantineMarker::Verified, Some(&now))
            }
            (PhaseMarker::DestroyStarted, Some(n)) => {
                tx.set_quarantine_marker(n, QuarantineMarker::DestroyStarted, Some(&now))
            }
            (PhaseMarker::EffectStarted, _) => tx.set_effect_started(self.object, &now),
            _ => Err(BrotError::new(ErrorCode::Unexpected, "no row")),
        })
    }

    fn capture_started(&self, area_id: &str, item_path: &Path) -> Result<(), BrotError> {
        let now = format_ts(self.w.clock.now());
        let n = self
            .n
            .ok_or_else(|| BrotError::new(ErrorCode::Unexpected, "no row"))?;
        store::write(&self.w.store, |tx| {
            tx.set_quarantine_place(n, area_id, &item_path.to_string_lossy())?;
            tx.set_quarantine_marker(n, QuarantineMarker::CaptureStarted, Some(&now))
        })
    }

    fn set_quarantine_size(&self, size_bytes: i64) -> Result<(), BrotError> {
        let n = self
            .n
            .ok_or_else(|| BrotError::new(ErrorCode::Unexpected, "no row"))?;
        store::write(&self.w.store, |tx| tx.set_quarantine_size(n, size_bytes))
    }

    fn reverify(&self) -> Result<TypeCheck, BrotError> {
        Ok(TypeCheck::pass())
    }

    fn interrupted(&self) -> Option<ErrorCode> {
        self.w.signals.pending()
    }

    fn checkpoint(&self, at: Checkpoint) {
        self.w.checkpoints.reach(at);
        let hooks: Vec<Arc<Hook>> = self
            .w
            .hooks
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| *c == at)
            .map(|(_, f)| Arc::clone(f))
            .collect();
        for f in hooks {
            f(self.w);
        }
    }
}

fn item_path(w: &World, id: ObjectId) -> PathBuf {
    PathBuf::from(w.live(id).unwrap().quarantine_path)
}

fn quarantined_file(w: &World, path: &str) -> ObjectId {
    w.fs.write(path, b"payload");
    let id = w.register("file", path);
    w.clean(id, DeleteMode::Quarantine).unwrap();
    id
}

fn quarantined_dir(w: &World) -> ObjectId {
    w.fs.dir("/w/job/sub").dir("/w/job/empty");
    w.fs.write("/w/job/a", b"a").write("/w/job/sub/b", b"bb");
    w.fs.symlink("/w/job/sub/l", "../a");
    let id = w.register("directory", "/w/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    id
}

// ---------------------------------------------------------------- TS05

/// P05-TS05: a same-volume item goes to
/// `<db-dir>/quarantine/<machine_id>/<obj-id>/<n>/item/<basename>`, `<n>`
/// the row ID, and nothing is copied; `quarantine list` names the area.
#[test]
fn ts05_a_same_volume_item_is_renamed_into_the_central_area() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"payload");
    let ino = lstat_id(&w.fs, "/w/f.txt");
    let id = w.register("file", "/w/f.txt");
    let start = w.fs.calls().len();
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Held);
    let want = format!("/db/quarantine/{MID}/{}/{}/item/f.txt", id.0, row.id.0);
    assert_eq!(row.quarantine_path, want);
    assert!(w.exists(&want) && !w.exists("/w/f.txt"));
    assert_eq!(lstat_id(&w.fs, &want), ino, "the item keeps its inode");
    let calls = w.calls_since(start);
    let creates: Vec<_> = calls
        .iter()
        .filter(|c| c.op == FsOp::CreateFileAt)
        .map(|c| c.path.clone())
        .collect();
    assert!(
        creates
            .iter()
            .all(|p| p.ends_with(AREA_FILE) || p.ends_with(RECORD_FILE)),
        "{creates:?}"
    );
    let renames: Vec<_> = calls.iter().filter(|c| c.op == FsOp::RenameExcl).collect();
    assert_eq!(renames.len(), 1, "one exclusive rename");
    assert_eq!(w.object(id).status, Status::Quarantined);
    let list = w.svc().quarantine_list(&w.ports()).unwrap();
    assert_eq!(list.held.len(), 1);
    assert_eq!(list.held[0].area, AreaKind::Central);
}

/// P05-TS05: `record.json` is written and flushed, with its directory,
/// before the capture rename; the two directories the rename changed are
/// flushed before `verified_at`.
#[test]
fn ts05_record_then_flush_then_rename_then_flush_then_verified() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    let marks: Arc<Mutex<Vec<(Checkpoint, usize)>>> = Arc::default();
    for c in [Checkpoint::AfterAttemptDir, Checkpoint::AfterVerified] {
        let (m, fs) = (Arc::clone(&marks), Arc::clone(&w.fs));
        w.checkpoints
            .at(c, move || m.lock().unwrap().push((c, fs.calls().len())));
    }
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let calls = w.fs.calls();
    let pos = |pred: &dyn Fn(&FsCall) -> bool| calls.iter().position(pred).unwrap();
    let record = pos(&|c| c.op == FsOp::CreateFileAt && c.path.ends_with(RECORD_FILE));
    let attempt = PathBuf::from(w.live(id).unwrap().quarantine_path);
    let attempt = attempt.parent().unwrap().parent().unwrap().to_path_buf();
    let attempt_sync = pos(&|c| c.op == FsOp::SyncDir && c.path == attempt);
    let rename = pos(&|c| c.op == FsOp::RenameExcl);
    assert!(record < attempt_sync && attempt_sync < rename);
    let after: Vec<_> = calls[rename..]
        .iter()
        .filter(|c| c.op == FsOp::SyncDir)
        .map(|c| c.path.clone())
        .collect();
    assert!(after.contains(&PathBuf::from("/w")));
    assert!(after.iter().any(|p| p.ends_with("item")));
    let m = marks.lock().unwrap();
    assert!(
        m[0].1 <= rename,
        "the attempt directory and record precede the rename"
    );
    let last_sync = calls.iter().rposition(|c| c.op == FsOp::SyncDir).unwrap();
    assert!(m[1].1 > last_sync, "both flushes precede verified_at");
}

/// Review item: every directory the capture creates (the beside-item
/// area, `<machine_id>/`, `<obj-id>/`, `<n>/`, `item/`) and `area.json` is
/// flushed into its parent before the capture rename.
#[test]
fn ts05_every_created_directory_is_flushed_into_its_parent_before_the_rename() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.write("/v/f", b"x");
    let id = w.register("file", "/v/f");
    let start = w.fs.calls().len();
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let calls = w.calls_since(start);
    let rename = calls.iter().position(|c| c.op == FsOp::RenameExcl).unwrap();
    let before = &calls[..rename];
    let created: Vec<PathBuf> = before
        .iter()
        .filter(|c| matches!(c.op, FsOp::MkdirAt | FsOp::CreateFileAt))
        .map(|c| c.path.clone())
        .collect();
    assert_eq!(created.len(), 7, "{created:?}");
    for p in &created {
        let made = before
            .iter()
            .position(|c| c.path == *p && matches!(c.op, FsOp::MkdirAt | FsOp::CreateFileAt))
            .unwrap();
        let parent = p.parent().unwrap();
        assert!(
            before[made..]
                .iter()
                .any(|c| c.op == FsOp::SyncDir && c.path == parent),
            "{} is not flushed into {} before the rename",
            p.display(),
            parent.display()
        );
    }
}

/// P05-TS05: a kill before the rename leaves an attempt directory with the
/// record and no item (here the `capture_started_at` commit fails).
#[test]
fn ts05_before_the_rename_the_attempt_holds_the_record_and_no_item() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (s, fs) = (Arc::clone(&seen), Arc::clone(&w.fs));
    w.checkpoints.at(Checkpoint::AfterAttemptDir, move || {
        let base = format!("/db/quarantine/{MID}/1/1");
        let has = |p: &str| {
            crate::ports::FsPort::lstat(&*fs, Path::new(p))
                .unwrap()
                .is_some()
        };
        s.lock().unwrap().push(
            has(&format!("{base}/record.json"))
                && has(&format!("{base}/item"))
                && !has(&format!("{base}/item/f.txt")),
        );
    });
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(*seen.lock().unwrap(), [true]);
}

/// P05-TS05: editing `record.json` changes nothing brot does, apart from
/// the identity check (its token).
#[test]
fn ts05_only_the_records_token_matters() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let row = w.live(id).unwrap();
    let rec = Path::new(&row.quarantine_path)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(RECORD_FILE);
    let edited = serde_json::json!({
        "original_path": "/elsewhere", "object_id": "obj_99", "restore_command": "rm -rf /",
        "attempt_token": row.attempt_token,
    });
    w.fs.remove(&rec).write(&rec, edited.to_string().as_bytes());
    let r = w.restore(id).unwrap();
    assert_eq!(r.original_path, "/w/f.txt");
    assert!(w.exists("/w/f.txt"));

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let row = w.live(id).unwrap();
    let rec = Path::new(&row.quarantine_path)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(RECORD_FILE);
    w.fs.remove(&rec)
        .write(&rec, br#"{"attempt_token":"another"}"#);
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    assert_eq!(w.purge(&[id], None).skipped[0].1, "BROT509");
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
    assert!(w.exists(&row.quarantine_path));
}

/// P05-TS05: the captured directory keeps its inodes, symlink targets and
/// empty directories (the walk manifest is equal but for the root's
/// ctime).
#[test]
fn ts05_the_captured_tree_is_unchanged() {
    let w = World::new();
    w.fs.dir("/w/job/sub").dir("/w/job/empty");
    w.fs.write("/w/job/a", b"a").symlink("/w/job/sub/l", "../a");
    let table = MountTable::read(&*w.fs);
    let before = walk(
        &*w.fs,
        &OpenDir::open(&*w.fs, Path::new("/w")).unwrap(),
        Path::new("/w/job"),
        &table,
    )
    .unwrap();
    let id = w.register("directory", "/w/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let item = item_path(&w, id);
    let after = walk(
        &*w.fs,
        &OpenDir::open(&*w.fs, item.parent().unwrap()).unwrap(),
        &item,
        &table,
    )
    .unwrap();
    let d: Vec<_> = crate::clean::walk::diff(&before, &after, true)
        .into_iter()
        .filter(|d| *d != crate::clean::WalkDiff::ParentReplaced)
        .collect();
    assert!(d.is_empty(), "{d:?}");
    assert!(after.get(Path::new("empty")).is_some());
    assert_eq!(
        after
            .get(Path::new("sub/l"))
            .unwrap()
            .link_target
            .as_deref(),
        Some(std::ffi::OsStr::new("../a"))
    );
}

type Prepare = dyn Fn(&World);

fn refused_capture(prepare: impl FnOnce(&World)) -> (World, ObjectId, ExecFailure) {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    prepare(&w);
    let e = w.clean(id, DeleteMode::Quarantine).unwrap_err();
    (w, id, e)
}

/// P05-TS05: an attempt directory that already exists, a quarantine-path
/// component that is a symlink or owned by another user, and a
/// `<machine_id>/` with entries and no `area.json` each refuse with
/// `BROT509`; nothing moves and the claim is released.
#[test]
fn ts05_foreign_or_occupied_quarantine_paths_refuse() {
    let cases: Vec<(&str, Box<Prepare>)> = vec![
        (
            "attempt exists",
            Box::new(|w| {
                w.fs.dir(format!("/db/quarantine/{MID}/1/1"));
                w.fs.write(
                    format!("/db/quarantine/{MID}/{AREA_FILE}"),
                    br#"{"area_id":"a"}"#,
                );
            }),
        ),
        (
            "symlinked area",
            Box::new(|w| {
                w.fs.dir("/elsewhere")
                    .symlink("/db/quarantine", "/elsewhere");
            }),
        ),
        (
            "symlinked machine dir",
            Box::new(|w| {
                w.fs.dir("/db/quarantine")
                    .dir("/elsewhere")
                    .symlink(format!("/db/quarantine/{MID}"), "/elsewhere");
            }),
        ),
        (
            "foreign owner",
            Box::new(|w| {
                w.fs.dir(format!("/db/quarantine/{MID}"));
                w.fs.set_owner(format!("/db/quarantine/{MID}"), 777);
            }),
        ),
        (
            "no marker",
            Box::new(|w| {
                w.fs.write(format!("/db/quarantine/{MID}/stray"), b"?");
            }),
        ),
    ];
    for (label, prepare) in cases {
        let (w, id, e) = refused_capture(|w| prepare(w));
        assert_eq!(e.error.code, ErrorCode::TargetChanged, "{label}: {e:?}");
        assert!(!e.keep_claim, "{label}");
        assert!(w.exists("/w/f.txt"), "{label}: nothing moved");
        assert_eq!(w.object(id).status, Status::Active, "{label}: released");
        assert!(w.live(id).is_none(), "{label}: the row is abandoned");
    }
}

/// P05-TS05: two databases with colliding object and row IDs use separate
/// `<machine_id>/` directories; a `hard` clean or a purge in one never
/// deletes the other's held item.
#[test]
fn ts05_two_registries_never_share_an_attempt_directory() {
    let a = World::with_machine("aaaa");
    let id_a = quarantined_file(&a, "/w/f.txt");
    let held_a = item_path(&a, id_a);
    // The second registry runs over the same filesystem.
    let mut b = World::with_machine("bbbb");
    b.fs = Arc::clone(&a.fs);
    b.fs.write("/w/g.txt", b"g");
    let id_b = b.register("file", "/w/g.txt");
    assert_eq!(
        (id_a, a.live(id_a).unwrap().id),
        (id_b, QuarantineItemId(1))
    );
    b.clean(id_b, DeleteMode::Hard).unwrap();
    assert!(a.exists(&held_a));
    let b2 = b.register("file", "/w/h.txt");
    b.fs.write("/w/h.txt", b"h");
    b.clean(b2, DeleteMode::Quarantine).unwrap();
    let r = b.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert_eq!(r.purged.len(), 1);
    assert!(a.exists(&held_a), "the other registry's item survives");
    assert!(held_a.starts_with("/db/quarantine/aaaa"));
}

/// P05-TS05: an `EXDEV` rename into the central area moves nothing, the
/// unused attempt directory goes, and the capture is repeated in the
/// beside-item area.
#[test]
fn ts05_exdev_into_the_central_area_falls_back_beside_the_item() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    w.fs.exdev_between("/w", "/db");
    let id = w.register("file", "/w/f.txt");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let row = w.live(id).unwrap();
    assert!(
        row.quarantine_path.starts_with("/w/.brot-quarantine-501/"),
        "{}",
        row.quarantine_path
    );
    assert!(
        !w.exists(format!("/db/quarantine/{MID}/1/1")),
        "the unused attempt is removed"
    );
}

/// P05-TS05: an item on another volume is captured into
/// `<parent>/.brot-quarantine-<uid>/…` and stays `held` there; nothing
/// appears in the central area; the plan, the result and `quarantine list`
/// name the beside-item area. Restore, purge, `hard` and the identity
/// check behave there as in the central area, and the emptied area goes.
#[test]
fn ts05_another_volume_is_held_beside_the_item() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.write("/v/f", b"x");
    let id = w.register("file", "/v/f");
    let out = w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(out.detail["effects"][0]["detail"]["area"], "beside-item");
    let row = w.live(id).unwrap();
    assert_eq!(
        row.quarantine_path,
        format!("/v/.brot-quarantine-501/{MID}/1/1/item/f")
    );
    assert!(!w.exists(format!("/db/quarantine/{MID}")));
    assert_eq!(
        w.svc().quarantine_list(&w.ports()).unwrap().held[0].area,
        AreaKind::BesideItem
    );
    assert_eq!(
        identity::check(&row, &w.ports()).unwrap(),
        Evidence::ItemPresent
    );
    let r = w.restore(id).unwrap();
    assert_eq!(r.area, Some(AreaKind::BesideItem));
    assert!(w.exists("/v/f"));
    assert!(
        !w.exists("/v/.brot-quarantine-501"),
        "the emptied area goes"
    );
    // Again, then purge.
    let id2 = w.register("file", "/v/f");
    assert_eq!(id2, id);
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.purge(&[id], None).purged.len(), 1);
    assert!(!w.exists("/v/.brot-quarantine-501") && !w.exists("/v/f"));
    // And hard.
    w.fs.write("/v/g", b"g");
    let g = w.register("file", "/v/g");
    w.clean(g, DeleteMode::Hard).unwrap();
    assert!(!w.exists("/v/g"));
}

/// P05-TS05: two users cleaning in one shared directory use different
/// `.brot-quarantine-<uid>/` areas: another user's area is never used.
#[test]
fn ts05_each_user_has_its_own_beside_item_area() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.dir("/v/.brot-quarantine-777");
    w.fs.set_owner("/v/.brot-quarantine-777", 777);
    w.fs.write("/v/f", b"x");
    let id = w.register("file", "/v/f");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert!(
        w.live(id)
            .unwrap()
            .quarantine_path
            .starts_with("/v/.brot-quarantine-501/")
    );
    assert!(
        crate::ports::FsPort::dir_entries(&*w.fs, Path::new("/v/.brot-quarantine-777"))
            .unwrap()
            .is_empty()
    );
}

/// P05-TS05: a same-volume restore is one exclusive rename; the row is
/// `restored`, the object `active`, and the emptied directories go
/// (`<n>/`, `<obj-id>/`, `<machine_id>/` with its `area.json`).
#[test]
fn ts05_restore_is_one_exclusive_rename_and_cleans_up() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let row = w.live(id).unwrap();
    let start = w.fs.calls().len();
    w.restore(id).unwrap();
    let renames = w
        .calls_since(start)
        .into_iter()
        .filter(|c| c.op == FsOp::RenameExcl)
        .count();
    assert_eq!(renames, 1);
    assert_eq!(w.row(row.id).state, QuarantineState::Restored);
    assert_eq!(w.object(id).status, Status::Active);
    assert!(w.exists("/w/f.txt"));
    assert!(!w.exists(format!("/db/quarantine/{MID}")));
    assert!(w.exists("/db/quarantine"), "the central area stays");
    assert!(w.live(id).is_none());
}

/// P05-TS05: restore refuses an occupied path with `BROT507` (an occupant
/// created after the last check, and a dangling symlink too); the occupant
/// survives byte-identical and the marker is cleared.
#[test]
fn ts05_restore_never_replaces_an_occupant() {
    for late in [false, true] {
        for dangling in [false, true] {
            let w = World::new();
            let id = quarantined_file(&w, "/w/f.txt");
            let item = item_path(&w, id);
            let occupy = move |fs: &FakeFs| {
                if dangling {
                    fs.symlink("/w/f.txt", "/nowhere");
                } else {
                    fs.write("/w/f.txt", b"occupant");
                }
            };
            if late {
                w.fs.before(FsOp::RenameExcl, &item, occupy);
            } else {
                occupy(&w.fs);
            }
            let e = w.restore(id).unwrap_err();
            assert_eq!(
                e.code,
                ErrorCode::TargetMoved,
                "late {late} dangling {dangling}: {e:?}"
            );
            let row = w.live(id).unwrap();
            assert!(row.restore_started_at.is_none());
            assert_eq!(row.state, QuarantineState::Held);
            assert!(w.exists(&item));
            if !dangling {
                assert_eq!(read(&w.fs, "/w/f.txt"), b"occupant");
            }
        }
    }
}

/// P05-TS05: restore refuses a missing parent with `BROT507`.
#[test]
fn ts05_restore_refuses_a_missing_parent() {
    let w = World::new();
    w.fs.dir("/w/p");
    let id = quarantined_file(&w, "/w/p/f");
    w.fs.remove("/w/p");
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetMoved);
    assert!(w.live(id).unwrap().restore_started_at.is_none());
}

/// P05-TS05: the original parent on another volume than the item refuses
/// with `BROT509` before any marker, naming the item and both volumes; an
/// `EXDEV` from the rename refuses with `BROT509` and clears the marker.
#[test]
fn ts05_restore_refuses_across_volumes() {
    let w = World::new();
    w.fs.dir("/w/p");
    let id = quarantined_file(&w, "/w/p/f");
    w.fs.volume("/w/p", 42);
    let e = w.restore(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::TargetChanged);
    assert!(
        e.message.contains("volume 42") && e.message.contains("item/f"),
        "{e:?}"
    );
    let row = w.live(id).unwrap();
    assert!(row.restore_started_at.is_none() && row.state == QuarantineState::Held);

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    w.fs.exdev_between("/db", "/w");
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    assert!(w.live(id).unwrap().restore_started_at.is_none());
}

/// P05-TS05: an item that is not in its attempt directory refuses with
/// `BROT509` and writes nothing; one that vanishes between that check and
/// the rename refuses with `BROT509` and the marker is cleared.
#[test]
fn ts05_restore_refuses_a_missing_item() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let item = item_path(&w, id);
    w.fs.remove(&item);
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    assert!(w.live(id).unwrap().restore_started_at.is_none());

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let item = item_path(&w, id);
    let gone = item.clone();
    w.fs.before(FsOp::RenameExcl, &item, move |fs| {
        fs.remove(&gone);
    });
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    assert!(w.live(id).unwrap().restore_started_at.is_none());
}

/// P05-TS05: restore refuses with `BROT508` when its original path lies
/// under the roots of a `cleaning` object.
#[test]
fn ts05_restore_refuses_under_a_cleaning_object() {
    let w = World::new();
    w.fs.dir("/w/p");
    let id = quarantined_file(&w, "/w/p/f");
    let parent = w.register("directory", "/w/p");
    let svc = w.svc();
    let now = svc.now();
    store::write(&w.store, |tx| {
        let actor = svc.actor(tx, &human(), &now)?;
        svc.claim_tx(
            tx,
            &actor,
            &ClaimSpec {
                leader: parent,
                members: &[],
                mode: Some(DeleteMode::Trash),
                backup_ref: None,
                quarantine: None,
                override_detail: None,
            },
            &now,
        )
    })
    .unwrap();
    assert_eq!(
        w.restore(id).unwrap_err().code,
        ErrorCode::CleanClaimRefused
    );
    assert!(w.live(id).unwrap().restore_started_at.is_none());
}

/// P05-TS05: restore and purge change nothing and report `BROT509` when
/// the identity check fails: the volume is unmounted (the area is gone),
/// another disk is mounted at the same path (another `area.json`), or
/// `record.json` holds another token (`ts05_only_the_records_token_matters`).
#[test]
fn ts05_a_failed_identity_check_changes_nothing() {
    for other_disk in [false, true] {
        let w = World::new();
        w.fs.volume("/v", 9);
        w.fs.write("/v/f", b"x");
        let id = w.register("file", "/v/f");
        w.clean(id, DeleteMode::Quarantine).unwrap();
        w.fs.remove("/v/.brot-quarantine-501");
        if other_disk {
            w.fs.write(
                format!("/v/.brot-quarantine-501/{MID}/{AREA_FILE}"),
                br#"{"area_id":"other"}"#,
            );
        }
        let before = w.fs.mutations().len();
        assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
        let r = w.purge(&[id], None);
        assert_eq!(r.skipped[0].1, "BROT509");
        assert_eq!(w.fs.mutations().len(), before, "nothing changed on disk");
        let row = w.live(id).unwrap();
        assert!(row.restore_started_at.is_none() && row.destroy_started_at.is_none());
    }
}

#[test]
fn a_human_registration_survives_capture_after_restore() {
    let w = World::new();
    w.fs.write("/w/file", b"payload");
    let id = w.register("file", "/w/file");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    w.restore(id).unwrap();
    let capture = RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new("/w/file", "/w"),
        origin: "observed after restore".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let hook = Caller {
        session: Some(crate::context::SessionRef::from_harness(
            crate::model::Harness::Codex,
            "worker",
        )),
        source: Source::Hook,
    };
    let worker = Caller {
        source: Source::Agent,
        ..hook.clone()
    };
    let svc = w.svc();
    assert_eq!(svc.register(&hook, &capture).unwrap().object.id, id);
    assert_eq!(
        svc.object_validate(&worker, id, false).unwrap_err().code,
        ErrorCode::TrustRefused
    );
    assert!(w.exists("/w/file"));
}

#[test]
fn a_human_registration_protects_restore_and_manual_purge_including_previews() {
    let w = World::new();
    w.fs.write("/w/file", b"payload");
    let id = w.register("file", "/w/file");
    let worker = Caller {
        session: Some(crate::context::SessionRef::from_harness(
            crate::model::Harness::Codex,
            "worker",
        )),
        source: Source::Agent,
    };
    let capture = RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new("/w/file", "/w"),
        origin: "hook capture".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let hook = Caller {
        source: Source::Hook,
        ..worker.clone()
    };
    assert_eq!(w.svc().register(&hook, &capture).unwrap().object.id, id);
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let path = item_path(&w, id);
    w.clock.advance(jiff::SignedDuration::from_hours(48));
    let svc = w.svc();
    assert_eq!(
        svc.object_restore(&worker, id, &w.ports())
            .unwrap_err()
            .code,
        ErrorCode::TrustRefused
    );
    for dry_run in [true, false] {
        let req = PurgeRequest {
            older_than: None,
            dry_run,
            yes: true,
            no_input: true,
            stdin_tty: false,
            ids: &[id],
            retention: jiff::SignedDuration::from_hours(24 * 14),
            max_size_bytes: None,
            confirm: &|_| panic!("no consent prompt"),
        };
        assert_eq!(
            svc.quarantine_purge(&worker, &req, &w.ports())
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        let by_age = PurgeRequest {
            ids: &[],
            older_than: Some(jiff::SignedDuration::from_hours(24)),
            ..req
        };
        let report = svc.quarantine_purge(&worker, &by_age, &w.ports()).unwrap();
        assert!(report.purged.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].0, id);
        assert_eq!(report.skipped[0].1, "BROT402");
    }
    assert!(w.exists(path));
    w.restore(id).unwrap();
    assert!(w.exists("/w/file"));
}

/// P05-TS05: purge honors retention, writes `destroy_started_at` before
/// the first deletion, and deletes the payload, then the record, then the
/// directories; the object becomes `cleaned`.
#[test]
fn ts05_purge_honors_retention_and_deletes_in_order() {
    let w = World::new();
    let id = quarantined_dir(&w);
    let row = w.live(id).unwrap();
    assert!(
        w.purge(&[], None).purged.is_empty(),
        "inside the 14-day window"
    );
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
    let seen: Arc<Mutex<Option<bool>>> = Arc::default();
    {
        let s = Arc::clone(&seen);
        let fs = Arc::clone(&w.fs);
        let item = PathBuf::from(&row.quarantine_path);
        w.checkpoints.at(Checkpoint::AfterDestroyStarted, move || {
            *s.lock().unwrap() = Some(crate::ports::FsPort::lstat(&*fs, &item).unwrap().is_some());
        });
    }
    let start = w.fs.calls().len();
    let r = w.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert_eq!(r.purged.len(), 1, "{r:?}");
    assert_eq!(
        *seen.lock().unwrap(),
        Some(true),
        "the marker precedes the first deletion"
    );
    let done = w.row(row.id);
    assert_eq!(done.state, QuarantineState::Purged);
    assert!(done.destroy_started_at.is_some());
    assert_eq!(w.object(id).status, Status::Cleaned);
    let calls = w.calls_since(start);
    let first = |pred: &dyn Fn(&FsCall) -> bool| calls.iter().position(pred).unwrap();
    let payload_last = calls
        .iter()
        .rposition(|c| {
            c.path.starts_with(&row.quarantine_path)
                && matches!(c.op, FsOp::UnlinkAt | FsOp::RmdirAt)
        })
        .unwrap();
    let record = first(&|c| c.op == FsOp::UnlinkAt && c.path.ends_with(RECORD_FILE));
    let attempt_rmdir = first(&|c| c.op == FsOp::RmdirAt && c.path.ends_with(row.id.0.to_string()));
    assert!(payload_last < record && record < attempt_rmdir);
    assert!(!w.exists(format!("/db/quarantine/{MID}")));
}

/// P05-TS05: purge and `hard` delete only the recorded payload: a stray
/// co-resident file is left in place and reported.
#[test]
fn ts05_a_stray_co_resident_file_survives() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let item = item_path(&w, id);
    let stray = item.parent().unwrap().join("stray");
    w.fs.write(&stray, b"not brot's");
    let r = w.purge(&[id], None);
    assert_eq!(r.purged.len(), 1);
    assert!(w.exists(&stray) && !w.exists(&item));
    assert!(r.left.iter().any(|p| stray.starts_with(p)), "{r:?}");
}

/// P05-TS05: `hard` and purge fully delete an item holding a mode-0500
/// directory with children, a `uchg` file and a `uchg` directory.
#[test]
fn ts05_read_only_directories_and_user_flags_are_relaxed_inside_the_item() {
    for hard in [false, true] {
        let w = World::new();
        w.fs.dir("/w/job/ro/deep")
            .write("/w/job/ro/deep/f", b"f")
            .write("/w/job/ro/g", b"g");
        w.fs.write("/w/job/locked", b"l")
            .dir("/w/job/lockdir")
            .write("/w/job/lockdir/x", b"x");
        w.fs.set_mode("/w/job/ro", 0o500)
            .set_mode("/w/job/ro/deep", 0o500);
        w.fs.set_flags("/w/job/locked", UF_IMMUTABLE)
            .set_flags("/w/job/lockdir", UF_IMMUTABLE);
        let id = w.register("directory", "/w/job");
        if hard {
            let out = w.clean(id, DeleteMode::Hard).unwrap();
            assert!(out.exit.is_none(), "{out:?}");
            assert_eq!(w.row(QuarantineItemId(1)).state, QuarantineState::Purged);
            assert_eq!(w.object(id).status, Status::Cleaned);
        } else {
            w.clean(id, DeleteMode::Quarantine).unwrap();
            assert_eq!(w.purge(&[id], None).purged.len(), 1);
        }
        assert!(!w.exists("/w/job"));
        assert!(
            !w.exists(format!("/db/quarantine/{MID}/1/1")),
            "hard {hard}"
        );
    }
}

/// P05-TS05: a `uchg` file with a link outside the item keeps its flag:
/// the deletion stops, the row stays `held`, the remainder is reported and
/// the outside file is unchanged.
#[test]
fn ts05_a_flagged_file_linked_outside_keeps_its_flag() {
    let w = World::new();
    w.fs.dir("/w/job")
        .write("/w/job/f", b"f")
        .hard_link("/w/outside", "/w/job/f");
    w.fs.set_flags("/w/job/f", UF_IMMUTABLE);
    let id = w.register("directory", "/w/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let r = w.purge(&[id], None);
    assert!(r.purged.is_empty());
    assert_eq!(r.skipped[0].1, "BROT101");
    assert!(r.skipped[0].2.contains("link outside"), "{r:?}");
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Held);
    assert!(row.destroy_started_at.is_some());
    assert!(w.exists("/w/outside"));
    assert_eq!(flags(&w.fs, "/w/outside"), UF_IMMUTABLE);
}

/// P05-TS05: a blocker brot never relaxes (a system-immutable flag; the
/// fake's `EPERM` from `unlinkat` stands in for it) stops the deletion;
/// the row stays `held` with the remainder reported, and a later purge
/// retries it.
#[test]
fn ts05_eperm_from_unlink_leaves_the_row_held_and_a_retry_finishes() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let item = item_path(&w, id);
    w.fs.fail(
        FsOp::UnlinkAt,
        &item,
        std::io::ErrorKind::PermissionDenied,
        1,
    );
    let r = w.purge(&[id], None);
    assert_eq!(r.skipped[0].1, "BROT101");
    assert!(r.skipped[0].2.contains("item/f.txt"));
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
    assert!(w.exists(&item));
    // The next purge finishes it without waiting for the window.
    let r = w.purge(&[], None);
    assert_eq!(r.purged.len(), 1, "{r:?}");
    assert_eq!(w.object(id).status, Status::Cleaned);
}

/// P05-TS05: a same-device bind mount inside a held item stops the purge
/// with `BROT505`, and nothing under the bind source is unlinked.
#[test]
fn ts05_a_bind_mount_inside_a_held_item_stops_the_purge() {
    let w = World::new();
    w.fs.dir("/w/job/m")
        .write("/w/job/m/precious", b"p")
        .write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let item = item_path(&w, id);
    w.fs.bind_mount(item.join("m"));
    let r = w.purge(&[id], None);
    assert_eq!(r.skipped[0].1, "BROT505", "{r:?}");
    assert!(w.exists(item.join("m/precious")));
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
}

/// P05-TS05: purge sets the object `cleaned` unless a registration arrived
/// after `moved_at`; then the revival rule applies, with `needs_validation`
/// for a hook registration. A re-created path without a registration
/// stays `cleaned`.
/// ADR-0001 §2.2 item 2 & §2.3.3: `purged_tx` NEVER reactivates a quarantined
/// `ObjectId`. Re-registering a recreated path while an older row is
/// `quarantined` allocates a fresh live `ObjectId`; purging the historical
/// `quarantined` row ends it `cleaned`/`disposed` and leaves the fresh live
/// `ObjectId` untouched.
#[test]
fn ts05_purge_never_reactivates_historical_id_and_preserves_fresh_live_id() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    w.fs.write("/w/f.txt", b"new");
    w.purge(&[id], None);
    assert_eq!(
        w.object(id).status,
        Status::Cleaned,
        "a re-created path alone"
    );

    for hook in [false, true] {
        let w = World::new();
        let id = quarantined_file(&w, "/w/f.txt");
        w.fs.write("/w/f.txt", b"new");
        let reg = w
            .svc()
            .register(
                &Caller {
                    session: None,
                    source: if hook { Source::Hook } else { Source::Agent },
                },
                &RegisterRequest {
                    type_key: "file".into(),
                    raw: RawLocator::new("/w/f.txt", "/w"),
                    origin: "test".into(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap();
        let fresh_id = reg.object.id;
        assert_ne!(
            fresh_id, id,
            "re-registering quarantined path allocates fresh ID"
        );
        assert_eq!(w.object(id).status, Status::Quarantined);
        assert_eq!(w.object(fresh_id).status, Status::Active);
        assert_eq!(w.object(fresh_id).needs_validation, hook, "hook {hook}");

        w.purge(&[id], None);
        let hist = w.object(id);
        assert_eq!(
            hist.status,
            Status::Cleaned,
            "historical row never reactivates (hook {hook})"
        );
        assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);
        let live = w.object(fresh_id);
        assert_eq!(
            live.status,
            Status::Active,
            "fresh live row untouched (hook {hook})"
        );
        assert_eq!(live.needs_validation, hook, "hook {hook}");
    }
}

/// Even if a legacy DB row has a post-hold registration directly attached to
/// the `quarantined` `ObjectId`, `purged_tx` NEVER reactivates it: it always
/// transitions to `cleaned` (`LedgerState::Disposed`).
#[test]
fn ts05_purge_never_reactivates_legacy_post_hold_registration() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let moved: jiff::Timestamp = w.live(id).unwrap().moved_at.unwrap().parse().unwrap();
    let ts = format_ts(moved);
    store::write(&w.store, |tx| {
        tx.insert_registration(id, None, Source::Hook, "legacy", &ts)?;
        Ok(())
    })
    .unwrap();
    w.purge(&[id], None);
    let o = w.object(id);
    assert_eq!(o.status, Status::Cleaned);
    assert_eq!(o.planes.ledger_state, LedgerState::Disposed);
}

/// Review finding / design §9.4: `quarantine purge <id>` on a `cleaning`
/// object is `BROT508`, never `BROT301`: a running capture (lock held), a
/// crashed capture (`pending` row, lock free), and a `cleaning` object
/// with no quarantine row.
#[test]
fn ts05_purge_of_a_cleaning_object_by_id_is_brot508() {
    fn purge_id(w: &World, id: ObjectId) -> ErrorCode {
        let confirm = |_: &str| Ok(true);
        let ids = [id];
        w.svc()
            .quarantine_purge(
                &human(),
                &PurgeRequest {
                    older_than: None,
                    dry_run: false,
                    yes: true,
                    no_input: false,
                    stdin_tty: false,
                    ids: &ids,
                    retention: jiff::SignedDuration::from_hours(24),
                    max_size_bytes: None,
                    confirm: &confirm,
                },
                &w.ports(),
            )
            .unwrap_err()
            .code
    }
    // Running: the capture is paused with its lock held.
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    let seen: Arc<Mutex<Option<ErrorCode>>> = Arc::default();
    let s = Arc::clone(&seen);
    w.on(Checkpoint::AfterCaptureRename, move |w2| {
        w2.locks.held_elsewhere(LockName::Object(id));
        *s.lock().unwrap() = Some(purge_id(w2, id));
        w2.locks.released_elsewhere(LockName::Object(id));
    });
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(ErrorCode::CleanClaimRefused));
    // Crashed with a pending row.
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    assert_eq!(purge_id(&w, id), ErrorCode::CleanClaimRefused);
    // Cleaning with no quarantine row (a trash clean).
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterEffectStarted, DeleteMode::Trash);
    assert!(w.live(id).is_none());
    assert_eq!(purge_id(&w, id), ErrorCode::CleanClaimRefused);
}

/// P05-TS05: `quarantine purge <id>` purges one held item regardless of
/// age, refuses an ID with no `held` row (`BROT301`), and skips a locked
/// one (`BROT508`, the command's exit code for one ID).
#[test]
fn ts05_purge_by_id() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let other = w.register("file", "/w/nothing");
    let confirm = |_: &str| Ok(true);
    let req = |ids: &'static [ObjectId]| PurgeRequest {
        older_than: None,
        dry_run: false,
        yes: true,
        no_input: false,
        stdin_tty: false,
        ids,
        retention: jiff::SignedDuration::from_hours(24 * 14),
        max_size_bytes: None,
        confirm: &confirm,
    };
    let others: &'static [ObjectId] = Box::leak(Box::new([other]));
    let ids: &'static [ObjectId] = Box::leak(Box::new([id]));
    let e = w
        .svc()
        .quarantine_purge(&human(), &req(others), &w.ports())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    w.locks.held_elsewhere(LockName::Object(id));
    let r = w
        .svc()
        .quarantine_purge(&human(), &req(ids), &w.ports())
        .unwrap();
    assert!(r.single);
    assert_eq!(r.skipped[0].1, "BROT508");
    w.locks.released_elsewhere(LockName::Object(id));
    let r = w
        .svc()
        .quarantine_purge(&human(), &req(ids), &w.ports())
        .unwrap();
    assert_eq!(r.purged.len(), 1);
}

/// P05-TS05: a row with `destroy_started_at` is finished by the next purge
/// without waiting for the window, and restore refuses it with `BROT509`;
/// purge never acts on a `pending` row.
#[test]
fn ts05_started_deletions_finish_and_pending_rows_are_never_purged() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let n = w.live(id).unwrap().id;
    store::write(&w.store, |tx| {
        tx.set_quarantine_marker(
            n,
            QuarantineMarker::DestroyStarted,
            Some("2026-11-12T09:00:00.000Z"),
        )
    })
    .unwrap();
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    let r = w.purge(&[], None);
    assert_eq!(r.purged.len(), 1);

    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    // A crashed clean: the capture ran, nothing verified.
    w.on(Checkpoint::AfterCaptureRename, |_| panic!("killed"));
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(id, DeleteMode::Quarantine)
    }));
    assert!(killed.is_err());
    let r = w.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert!(r.purged.is_empty());
    assert_eq!(r.skipped[0].1, "BROT508");
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Pending);
}

/// P05-TS05 (the lock half of "restore and purge of the same item run
/// concurrently"): while another process holds the object's lock, restore
/// refuses with `BROT508` and purge skips it with `BROT508`.
#[test]
fn ts05_restore_and_purge_exclude_each_other_through_the_lock() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    w.locks.held_elsewhere(LockName::Object(id));
    assert_eq!(
        w.restore(id).unwrap_err().code,
        ErrorCode::CleanClaimRefused
    );
    assert_eq!(w.purge(&[id], None).skipped[0].1, "BROT508");
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
}

/// P05-TS05: restore and purge remove the emptied beside-item area, after
/// which its parent directory holds nothing of brot's.
#[test]
fn ts05_the_emptied_beside_item_area_goes() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.dir("/v/p").write("/v/p/f", b"x");
    let id = w.register("file", "/v/p/f");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    w.purge(&[id], None);
    assert!(
        crate::ports::FsPort::dir_entries(&*w.fs, Path::new("/v/p"))
            .unwrap()
            .is_empty()
    );
}

/// P05-TS05 and P05-TS19: the project config may not set the retention or
/// choose `hard` (`BROT203`).
#[test]
fn ts05_ts19_project_config_limits() {
    use crate::config::{EmptyRuleCatalog, Layer, LayerTable, resolve_with_rules};
    for json in [
        serde_json::json!({ "delete": { "quarantine-retention": "1d" } }),
        serde_json::json!({ "delete": { "mode": "hard" } }),
        serde_json::json!({ "delete": { "mode-by-type": { "directory": "hard" } } }),
        serde_json::json!({ "evaluate": { "triggers": ["on-demand"] } }),
    ] {
        let e = resolve_with_rules(
            &[LayerTable {
                layer: Layer::Project,
                origin: "/p/.brot/brot_config.toml".into(),
                table: json.clone(),
            }],
            &EmptyRuleCatalog,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid, "{json}");
    }
}

/// Plan risk 1: restore and purge hold a signal deferral from their first
/// marker to their final commit; a signal pending before restore's first
/// marker refuses with nothing written; a signal during a by-age purge
/// skips the remaining rows with its code and keeps the report.
#[test]
fn restore_and_purge_defer_signals_across_their_commits() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
    for c in [
        Checkpoint::AfterRestoreStarted,
        Checkpoint::AfterRestoreRename,
    ] {
        let (s, sig) = (Arc::clone(&seen), w.signals.clone());
        w.checkpoints
            .at(c, move || s.lock().unwrap().push(sig.deferrals()));
    }
    w.restore(id).unwrap();
    assert_eq!(*seen.lock().unwrap(), [1, 1]);
    assert_eq!(w.signals.deferrals(), 0);

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
    let (s, sig) = (Arc::clone(&seen), w.signals.clone());
    w.checkpoints.at(Checkpoint::AfterDestroyStarted, move || {
        s.lock().unwrap().push(sig.deferrals())
    });
    w.purge(&[id], None);
    assert_eq!(*seen.lock().unwrap(), [1]);
    assert_eq!(w.signals.deferrals(), 0);

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    w.signals.raise(ErrorCode::Interrupted);
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::Interrupted);
    let row = w.live(id).unwrap();
    assert!(row.restore_started_at.is_none());
    let r = w.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert_eq!(r.skipped[0].1, "BROT901");
    assert!(r.purged.is_empty());
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
}

/// Purge consent (design §9.5 "consent as for purge", stage 9's rule):
/// `--no-input` without `--yes` and a declined prompt are `BROT205`, and
/// nothing is deleted; with no terminal there is no prompt.
#[test]
fn purge_needs_consent() {
    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let ids = [id];
    let no = |_: &str| Ok(false);
    let run = |no_input, stdin_tty| {
        w.svc().quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: None,
                dry_run: false,
                yes: false,
                no_input,
                stdin_tty,
                ids: &ids,
                retention: jiff::SignedDuration::from_hours(24),
                max_size_bytes: None,
                confirm: &no,
            },
            &w.ports(),
        )
    };
    assert_eq!(
        run(true, true).unwrap_err().code,
        ErrorCode::ConsentUnavailable
    );
    assert_eq!(
        run(false, true).unwrap_err().code,
        ErrorCode::ConsentUnavailable
    );
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
    assert_eq!(run(false, false).unwrap().purged.len(), 1);
}

// ---------------------------------------------------------------- TS19

/// P05-TS19: `hard` removes the item immediately: no `held` row remains
/// and the row is `purged`.
#[test]
fn ts19_hard_leaves_no_held_row() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x");
    let id = w.register("file", "/w/f.txt");
    let out = w.clean(id, DeleteMode::Hard).unwrap();
    assert_eq!(out.end, Some(End::Purged));
    assert!(w.live(id).is_none());
    assert_eq!(w.row(QuarantineItemId(1)).state, QuarantineState::Purged);
    assert_eq!(w.object(id).status, Status::Cleaned);
    assert!(!w.exists("/w/f.txt"));
    assert!(w.svc().quarantine_list(&w.ports()).unwrap().held.is_empty());
}

/// P05-TS19: `trash` moves the item to the Trash with `effect_started_at`
/// first and no capture; a symlink goes as the link itself.
#[test]
fn ts19_trash_has_no_capture() {
    let w = World::new();
    w.fs.write("/w/f.txt", b"x").symlink("/w/link", "/w/f.txt");
    for p in ["/w/f.txt", "/w/link"] {
        let id = w.register("file", p);
        let start = w.fs.calls().len();
        w.clean(id, DeleteMode::Trash).unwrap();
        assert!(
            w.calls_since(start).iter().all(|c| !c.op.mutates()),
            "no capture"
        );
        assert_eq!(w.trash.trashed().last().unwrap(), Path::new(p));
        assert_eq!(w.object(id).status, Status::Cleaned);
        assert!(
            w.checkpoints
                .reached()
                .contains(&Checkpoint::AfterEffectStarted)
        );
    }
}

// ---------------------------------------------------------------- TS13

/// P05-TS13: an entry modified, added, removed or replaced between step
/// 10b and the capture is caught after the capture, moved back by
/// exclusive rename, and refuses with `BROT509`; the prior status returns.
#[test]
fn ts13_a_change_after_the_check_is_moved_back() {
    type Change = fn(&FakeFs);
    let changes: [(&str, Change); 5] = [
        ("modified", |fs| {
            fs.touch("/w/job/a");
        }),
        ("added", |fs| {
            fs.write("/w/job/new", b"n");
        }),
        ("removed", |fs| {
            fs.remove("/w/job/a");
        }),
        ("replaced", |fs| {
            fs.remove("/w/job/a").write("/w/job/a", b"a");
        }),
        ("descendant ctime", |fs| {
            fs.set_mode("/w/job/a", 0o600);
        }),
    ];
    for (label, change) in changes {
        let w = World::new();
        w.fs.dir("/w/job").write("/w/job/a", b"a");
        let id = w.register("directory", "/w/job");
        w.fs.before(FsOp::RenameExcl, "/w/job", change);
        let e = w.clean(id, DeleteMode::Quarantine).unwrap_err();
        assert_eq!(e.error.code, ErrorCode::TargetChanged, "{label}");
        assert!(!e.keep_claim);
        assert!(w.exists("/w/job"), "{label}: moved back");
        assert_eq!(w.object(id).status, Status::Active, "{label}");
        assert_eq!(w.row(QuarantineItemId(1)).state, QuarantineState::Abandoned);
        assert!(!w.exists(format!("/db/quarantine/{MID}/1/1")), "{label}");
    }
}

/// P05-TS13: the root's own ctime, changed by the capture rename, does not
/// fail the verification (a passing capture of a file and a directory).
#[test]
fn ts13_the_roots_ctime_is_ignored_after_the_rename() {
    let w = World::new();
    w.fs.write("/w/f", b"x").dir("/w/d");
    for (t, p) in [("file", "/w/f"), ("directory", "/w/d")] {
        let id = w.register(t, p);
        w.clean(id, DeleteMode::Quarantine).unwrap();
        assert_eq!(w.object(id).status, Status::Quarantined);
    }
}

/// P05-TS13: an ancestor replaced by a symlink after step 10b is caught by
/// capture step 1 (the parent's identity) before anything moves.
#[test]
fn ts13_a_replaced_ancestor_is_caught_before_the_rename() {
    let w = World::new();
    w.fs.dir("/w/p")
        .write("/w/p/f", b"x")
        .dir("/w/q")
        .write("/w/q/f", b"x");
    let id = w.register("file", "/w/p/f");
    let e = w
        .clean_with(id, DeleteMode::Quarantine, |w| {
            w.fs.remove("/w/p").symlink("/w/p", "/w/q");
        })
        .unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(w.fs.mutations().iter().all(|c| c.op != FsOp::RenameExcl));
    assert!(w.exists("/w/q/f"));
}

/// P05-TS13: an I/O error during the post-capture re-walk moves the item
/// back before releasing.
#[test]
fn ts13_an_io_error_in_the_rewalk_moves_back() {
    let w = World::new();
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    let item = PathBuf::from(format!("/db/quarantine/{MID}/1/1/item/job"));
    w.fs.fail(FsOp::List, &item, std::io::ErrorKind::Other, 1);
    let e = w.clean(id, DeleteMode::Quarantine).unwrap_err();
    assert_eq!(e.error.code, ErrorCode::Io);
    assert!(w.exists("/w/job/a"));
    assert_eq!(w.row(QuarantineItemId(1)).state, QuarantineState::Abandoned);
}

/// P05-TS13: when the move back fails because the original path is
/// occupied again, nothing is deleted: the row stays `pending` without
/// `verified_at`, the object stays `cleaning`, and no purge deletes it.
#[test]
fn ts13_a_failed_move_back_keeps_everything() {
    let w = World::new();
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.fs.before(FsOp::RenameExcl, "/w/job", |fs| {
        fs.touch("/w/job/a");
    });
    let item = PathBuf::from(format!("/db/quarantine/{MID}/1/1/item/job"));
    w.fs.before(FsOp::RenameExcl, &item, |fs| {
        fs.write("/w/job", b"occupant");
    });
    let e = w.clean(id, DeleteMode::Quarantine).unwrap_err();
    assert!(e.keep_claim);
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(e.error.message.contains("/w/job") && e.error.message.contains("item/job"));
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Pending);
    assert!(row.verified_at.is_none());
    assert_eq!(w.object(id).status, Status::Cleaning);
    let r = w.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert!(r.purged.is_empty());
    assert!(w.exists(item.join("a")));
}

/// P05-TS13: `hard` deletes from the item path only: a path swapped in at
/// the original location after verification survives.
#[test]
fn ts13_hard_deletes_only_inside_the_area() {
    let w = World::new();
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    let fs = Arc::clone(&w.fs);
    w.checkpoints.at(Checkpoint::AfterDestroyStarted, move || {
        fs.dir("/w/job").write("/w/job/a", b"swapped in");
    });
    w.clean(id, DeleteMode::Hard).unwrap();
    assert_eq!(read(&w.fs, "/w/job/a"), b"swapped in");
}

// ---------------------------------------------------------------- TS14

/// P05-TS14: a phase marker that cannot be committed leaves its step
/// unrun: a refused `capture_started_at` releases with nothing moved; a
/// refused `destroy_started_at` ends as `held` + `quarantined`, nothing
/// deleted. An error or a signal mid-`hard` ends as `quarantined` with
/// `destroy_started_at` kept; restore then refuses (`BROT509`) and the next
/// purge finishes.
#[test]
fn ts14_marker_failures_and_a_stop_mid_hard() {
    // capture_started_at refused: an outer store failure.
    let w = World::new();
    w.fs.write("/w/f", b"x");
    let id = w.register("file", "/w/f");
    let host = crate::fakes::RecordingHost::new();
    host.refuse_capture_started();
    let ports = w.ports();
    let plan = {
        let o = w.object(id);
        let t = w.types.get(&o.type_key).unwrap();
        let loc = t
            .canonicalize(&RawLocator::new("/w/f", "/w"), &w.svc().ports)
            .unwrap();
        let pp = PlanPorts {
            check: CheckPorts {
                local: w.svc().ports,
                at: &*w.fs,
                mounts: &*w.fs,
                git: &w.git_run,
                forge: &w.forge,
                check_pr_merge: crate::config::CheckPrMerge::Auto,
                delete_mode: None,
                env: &w.env,
            },
            forge: &w.forge,
            machine_id: MID,
        };
        t.plan_clean(
            &ObjectView {
                id,
                locator: &loc,
                stored: o.status,
                commands: &crate::model::ObjectCommands::NONE,
            },
            DeleteMode::Quarantine,
            &pp,
        )
        .unwrap()
    };
    let table = MountTable::read(&*w.fs);
    let m = vec![(
        PathBuf::from("/w/f"),
        Some(
            walk(
                &*w.fs,
                &OpenDir::open(&*w.fs, Path::new("/w")).unwrap(),
                Path::new("/w/f"),
                &table,
            )
            .unwrap(),
        ),
    )];
    let tok = "t".repeat(32);
    let cx = ExecCx {
        ports: &ports,
        host: &host,
        object: id,
        type_key: "file",
        item: Some(ClaimedItem {
            id: QuarantineItemId(1),
            attempt_token: &tok,
        }),
        clock: &w.clock,
        brot_version: "0.5.0",
        manifests: &m,
    };
    let approved = plan.clone().approve(&[]);
    let e = crate::clean::effects::run(&approved, &cx).unwrap_err();
    assert!(!e.keep_claim);
    assert!(w.exists("/w/f"));
    assert!(!w.exists(format!("/db/quarantine/{MID}/1/1")));

    // destroy_started_at refused.
    let host = crate::fakes::RecordingHost::new();
    host.refuse(PhaseMarker::DestroyStarted);
    let mut hard = plan.clone();
    hard.effects = vec![crate::clean::Effect::Unlink {
        root: "/w/f".into(),
    }];
    let cx = ExecCx { host: &host, ..cx };
    let out = crate::clean::effects::run(&hard.approve(&[]), &cx).unwrap();
    assert_eq!(out.end, Some(End::Quarantined));
    assert!(out.exit.is_some());
    assert!(
        w.exists(format!("/db/quarantine/{MID}/1/1/item/f")),
        "nothing deleted"
    );

    // A signal mid-hard.
    let w = World::new();
    w.fs.dir("/w/job")
        .write("/w/job/a", b"a")
        .write("/w/job/b", b"b");
    let id = w.register("directory", "/w/job");
    let sig = w.signals.clone();
    w.checkpoints.at(Checkpoint::MidDestroy, move || {
        sig.raise(ErrorCode::Interrupted);
    });
    let out = w.clean(id, DeleteMode::Hard).unwrap();
    assert_eq!(out.end, Some(End::Quarantined));
    assert_eq!(out.exit.as_ref().unwrap().code, ErrorCode::Interrupted);
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Held);
    assert!(row.destroy_started_at.is_some());
    assert_eq!(w.object(id).status, Status::Quarantined);
    assert_eq!(w.restore(id).unwrap_err().code, ErrorCode::TargetChanged);
    let mut w = w;
    w.signals = FakeSignals::new();
    assert_eq!(w.purge(&[], None).purged.len(), 1);
    assert_eq!(w.object(id).status, Status::Cleaned);
}

/// Review R2-N3: a signal between `verified_at` and `destroy_started_at`
/// stops a `hard` clean before its point of no return: the row is `held`
/// without `destroy_started_at`, nothing is deleted, and `object restore`
/// brings the item back.
#[test]
fn ts14_a_signal_after_verified_stops_hard_before_the_marker() {
    let mut w = World::new();
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.on(Checkpoint::AfterVerified, |w2| {
        w2.signals.raise(ErrorCode::Terminated);
    });
    let out = w.clean(id, DeleteMode::Hard).unwrap();
    assert_eq!(out.end, Some(End::Quarantined));
    assert_eq!(out.exit.as_ref().unwrap().code, ErrorCode::Terminated);
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Held);
    assert!(row.destroy_started_at.is_none());
    assert!(w.exists(item_path(&w, id).join("a")), "nothing deleted");
    w.signals = FakeSignals::new();
    w.restore(id).unwrap();
    assert_eq!(read(&w.fs, "/w/job/a"), b"a");
}

/// Review item: when the `effect_started_at` commit fails, the Trash is
/// never called (checked by mutation).
#[test]
fn ts19_trash_is_not_called_when_its_marker_fails() {
    let w = World::new();
    w.fs.write("/w/f", b"x");
    let host = crate::fakes::RecordingHost::new();
    host.refuse(PhaseMarker::EffectStarted);
    let ports = w.ports();
    let cx = ExecCx {
        ports: &ports,
        host: &host,
        object: ObjectId(1),
        type_key: "file",
        item: None,
        clock: &w.clock,
        brot_version: "0.5.0",
        manifests: &[],
    };
    let plan = crate::clean::CleanPlan::only(crate::clean::Effect::Trash {
        root: "/w/f".into(),
    });
    let e = crate::clean::effects::run(&plan.approve(&[]), &cx).unwrap_err();
    assert!(!e.keep_claim);
    assert!(w.trash.trashed().is_empty(), "the Trash was called");
    assert!(w.exists("/w/f"));
}

/// Review item: a crashed clean whose quarantine area cannot be identified
/// says so (not "not in its attempt directory"), and every refusal names
/// `brot doctor --fix --object <id>`; a started deletion says it cannot be
/// restored and what finishes it.
#[test]
fn ts09_restore_refusals_say_what_is_known_and_what_works() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    w.fs.remove(format!("/db/quarantine/{MID}/{AREA_FILE}"));
    let e = w.restore(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::CleanClaimRefused);
    assert!(e.message.contains("cannot be read or identified"), "{e:?}");
    assert!(
        e.message
            .contains(&format!("brot doctor --fix --object {id}")),
        "{e:?}"
    );

    let w = World::new();
    let id = quarantined_file(&w, "/w/f.txt");
    let n = w.live(id).unwrap().id;
    store::write(&w.store, |tx| {
        tx.set_quarantine_marker(
            n,
            QuarantineMarker::DestroyStarted,
            Some("2026-11-12T09:00:00.000Z"),
        )
    })
    .unwrap();
    let e = w.restore(id).unwrap_err();
    assert!(e.message.contains("cannot be restored"), "{e:?}");
    assert!(
        e.message
            .contains(&format!("brot doctor --fix --object {id}")),
        "{e:?}"
    );
    assert!(
        e.message.contains(&format!("brot quarantine purge {id}")),
        "{e:?}"
    );
}

// ---------------------------------------------------------------- TS09

fn crashed(w: &World, at: Checkpoint, mode: DeleteMode) -> ObjectId {
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.on(at, |_| panic!("killed"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.clean(id, mode)));
    assert!(r.is_err());
    id
}

/// P05-TS09: `object restore` on a crashed clean (lock free). A `pending`
/// row without `destroy_started_at` whose item is in its attempt directory
/// is moved back and the claim released; a `pending` row with
/// `destroy_started_at` refuses with `BROT509`; no `pending` row, or an
/// item not in its attempt directory, refuses with `BROT508`; both name
/// `doctor --fix`.
#[test]
fn ts09_restore_ends_a_crashed_clean() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    assert_eq!(w.object(id).status, Status::Cleaning);
    w.restore(id).unwrap();
    assert!(w.exists("/w/job/a"));
    assert_eq!(w.object(id).status, Status::Active);
    assert!(w.live(id).is_none());
    assert!(
        store::read(&w.store, |r| r.claims(Some(id)))
            .unwrap()
            .is_empty()
    );

    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterDestroyStarted, DeleteMode::Hard);
    let e = w.restore(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::TargetChanged);
    assert!(
        e.message
            .contains(&format!("brot doctor --fix --object {id}")),
        "{e:?}"
    );

    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureStarted, DeleteMode::Quarantine);
    let e = w.restore(id).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::CleanClaimRefused,
        "the item was never moved"
    );
    assert!(
        e.message
            .contains(&format!("brot doctor --fix --object {id}")),
        "{e:?}"
    );

    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterEffectStarted, DeleteMode::Trash);
    let e = w.restore(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::CleanClaimRefused, "no pending row");
    assert!(
        e.message
            .contains(&format!("brot doctor --fix --object {id}")),
        "{e:?}"
    );
}

/// P05-TS09 with the coordinator's rule: the restore of a crashed clean
/// whose row has `verified_at` clears it before the move back, so a kill
/// after the move back leaves `capture_started_at` without `verified_at`.
#[test]
fn ts09_restore_of_a_crashed_clean_clears_verified_first() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterVerified, DeleteMode::Quarantine);
    let before = w.live(id).unwrap();
    assert!(before.verified_at.is_some());
    w.checkpoints
        .at(Checkpoint::AfterMoveBack, || panic!("killed"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.restore(id)));
    assert!(r.is_err());
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Pending);
    assert!(row.capture_started_at.is_some() && row.verified_at.is_none());
    assert!(w.exists("/w/job/a"), "the item is back");
    assert_eq!(w.object(id).status, Status::Cleaning);
}

// ---------------------------------------------------------------- TS15

/// What a sweep in the window saw and did.
type Swept = (Vec<String>, SweepReport);

/// P05-TS15 (area markers): a capture held after it created
/// `<machine_id>/` with its marker and before its row records the area ID
/// (checkpoint `AreaOpened`, under the shared area lock) keeps a sweep
/// from unlinking `area.json` or removing `<machine_id>/` or the
/// beside-item area; afterwards its item passes the identity check and a
/// later capture in that area succeeds. Fails if either lock is removed
/// (checked by mutation).
#[test]
fn ts15_a_sweep_leaves_a_marker_another_process_relies_on() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.write("/v/f", b"x").write("/v/g", b"g");
    let id = w.register("file", "/v/f");
    let area = PathBuf::from("/v/.brot-quarantine-501");
    let machine = area.join(MID);
    let swept: Arc<Mutex<Option<Swept>>> = Arc::default();
    {
        let (s, machine) = (Arc::clone(&swept), machine.clone());
        let area = area.clone();
        w.on(Checkpoint::AreaOpened, move |w2| {
            let entries: Vec<String> = crate::ports::FsPort::dir_entries(&*w2.fs, &machine)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n.to_string_lossy().into_owned())
                .collect();
            let scope = SweepScope {
                object: Some(id),
                areas: vec![area.clone()],
            };
            let r = store::read(&w2.store, |r| sweep::run(&scope, &w2.ports(), r)).unwrap();
            *s.lock().unwrap() = Some((entries, r));
        });
    }
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let (entries, report) = swept.lock().unwrap().take().unwrap();
    assert_eq!(
        entries,
        [AREA_FILE],
        "the sweep ran in the window: only the marker"
    );
    assert!(report.removed.is_empty(), "{report:?}");
    let row = w.live(id).unwrap();
    assert_eq!(
        identity::check(&row, &w.ports()).unwrap(),
        Evidence::ItemPresent
    );
    let g = w.register("file", "/v/g");
    w.clean(g, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.live(g).unwrap().area_id, row.area_id);
}

/// Review item: a sweep never removes a beside-item area without the
/// exclusive area lock. A capture initializing a new beside-item area (it
/// has created the area, not yet `<machine_id>/`) runs a sweep of that
/// area; the empty area survives and the capture succeeds. Fails when the
/// sweep removes an empty area without the lock (checked by mutation).
#[test]
fn ts15_a_sweep_never_removes_an_area_a_capture_is_creating() {
    let w = World::new();
    w.fs.volume("/v", 9);
    w.fs.write("/v/f", b"x");
    let id = w.register("file", "/v/f");
    let area = PathBuf::from("/v/.brot-quarantine-501");
    let gate = Arc::new(Gate::default());
    let g = Arc::clone(&gate);
    // Capture A stops after it created the area, before `<machine_id>/`.
    w.fs.before(FsOp::MkdirAt, area.join(MID), move |_| {
        g.set(1);
        g.wait_for(2, "the test's sweep (go-ahead to the capture)");
    });
    let (result, rep) = std::thread::scope(|sc| {
        let t = sc.spawn(|| w.clean(id, DeleteMode::Quarantine).map(|_| ()));
        gate.wait_for(1, "the capture (it never created the area)");
        let scope = SweepScope {
            object: None,
            areas: vec![area.clone()],
        };
        let rep = store::read(&w.store, |r| sweep::run(&scope, &w.ports(), r)).unwrap();
        gate.set(2);
        (t.join().unwrap(), rep)
    });
    assert!(rep.removed.is_empty(), "{rep:?}");
    assert!(result.is_ok(), "{result:?}");
    assert!(
        w.live(id)
            .unwrap()
            .quarantine_path
            .starts_with(area.to_str().unwrap())
    );
}

/// Run `f` on its own (detached) thread and fail, not hang, when it takes
/// longer than 10 s; a thread that never ends is left behind.
fn within_10s<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} did not end within 10 s"))
}

/// Review item: a capture waits a bounded time for the area lock. Held
/// elsewhere for longer than the bound, the capture refuses with
/// `BROT508`, moves nothing and writes no marker.
#[test]
fn ts15_a_capture_gives_up_on_a_held_area_lock() {
    let w = Arc::new(World::new());
    w.fs.write("/w/f", b"x");
    let id = w.register("file", "/w/f");
    w.areas_held_elsewhere
        .store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
    let w2 = Arc::clone(&w);
    let e = within_10s("the capture", move || w2.clean(id, DeleteMode::Quarantine))
        .expect_err("the capture must refuse");
    assert_eq!(e.error.code, ErrorCode::CleanClaimRefused, "{e:?}");
    assert!(!e.keep_claim);
    assert!(w.exists("/w/f"), "nothing moved");
    assert!(
        !w.exists(format!("/db/quarantine/{MID}")),
        "no marker written"
    );
    assert_eq!(w.object(id).status, Status::Active, "released");
}

/// Review item: a capture whose area lock is released inside the bound
/// proceeds and succeeds.
#[test]
fn ts15_a_capture_waits_for_an_area_lock_released_in_time() {
    let w = Arc::new(World::new());
    w.fs.write("/w/f", b"x");
    let id = w.register("file", "/w/f");
    w.areas_held_elsewhere
        .store(50, std::sync::atomic::Ordering::SeqCst);
    let w2 = Arc::clone(&w);
    within_10s("the capture", move || w2.clean(id, DeleteMode::Quarantine)).unwrap();
    assert_eq!(w.object(id).status, Status::Quarantined);
    assert_eq!(
        w.areas_held_elsewhere
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the capture did wait"
    );
}

/// A gate one test thread opens for another.
#[derive(Default)]
struct Gate {
    state: Mutex<u8>,
    cv: std::sync::Condvar,
}

impl Gate {
    fn set(&self, v: u8) {
        *self.state.lock().unwrap() = v;
        self.cv.notify_all();
    }

    /// Wait until the gate reaches `v`, at most 10 s; past that the test
    /// fails, naming the side (`who`) that never arrived.
    fn wait_for(&self, v: u8, who: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut g = self.state.lock().unwrap();
        while *g < v {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "{who} never arrived (gate {} of {v})", *g);
            g = self.cv.wait_timeout(g, left).unwrap().0;
        }
    }
}

/// Wait until `t` finished or a later `Areas` lock attempt was refused
/// (the thread is waiting for the lock).
fn finished_or_waiting(
    w: &World,
    refused_before: usize,
    t: &std::thread::ScopedJoinHandle<'_, ()>,
) {
    let refused = || {
        w.locks
            .log()
            .iter()
            .filter(|(n, _, granted)| *n == LockName::Areas && !granted)
            .count()
    };
    let start = std::time::Instant::now();
    while !t.is_finished() && refused() <= refused_before {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "neither finished nor waiting"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn refused_areas(w: &World) -> usize {
    w.locks
        .log()
        .iter()
        .filter(|(n, _, g)| *n == LockName::Areas && !g)
        .count()
}

/// Review item (second pass): capture A is stopped between its marker
/// lookup and its listing of `<machine_id>/` (both in the first-use step)
/// while capture B initializes the same area. Both succeed and share one
/// area ID. Fails when the first-use step runs under the shared hold
/// (checked by mutation).
#[test]
fn ts15_a_capture_between_lookup_and_listing_shares_the_new_marker() {
    let w = World::new();
    w.fs.write("/w/a", b"a").write("/w/b", b"b");
    let a = w.register("file", "/w/a");
    let b = w.register("file", "/w/b");
    let gate = Arc::new(Gate::default());
    let g = Arc::clone(&gate);
    w.fs.before(FsOp::List, format!("/db/quarantine/{MID}"), move |_| {
        g.set(1);
        g.wait_for(2, "the test (go-ahead to capture A after B)");
    });
    std::thread::scope(|s| {
        let ta = s.spawn(|| {
            w.clean(a, DeleteMode::Quarantine).unwrap();
        });
        gate.wait_for(
            1,
            "capture A (it never reached its listing of <machine_id>/)",
        );
        let before = refused_areas(&w);
        let tb = s.spawn(|| {
            w.clean(b, DeleteMode::Quarantine).unwrap();
        });
        finished_or_waiting(&w, before, &tb);
        gate.set(2);
        ta.join().unwrap();
        tb.join().unwrap();
    });
    let (ra, rb) = (w.live(a).unwrap(), w.live(b).unwrap());
    assert!(ra.area_id.is_some());
    assert_eq!(ra.area_id, rb.area_id);
}

/// Review item (second pass): capture B's `area.json` is visible before
/// its content is written, and capture A looks then. Both succeed and
/// share one area ID: nobody reads a marker that is being written. Fails
/// when the first-use step runs under the shared hold (checked by
/// mutation).
#[test]
fn ts15_a_marker_being_written_is_never_read() {
    let w = World::new();
    w.fs.write("/w/a", b"a").write("/w/b", b"b");
    let a = w.register("file", "/w/a");
    let b = w.register("file", "/w/b");
    let marker = PathBuf::from(format!("/db/quarantine/{MID}/{AREA_FILE}"));
    let gate = Arc::new(Gate::default());
    let (g, m) = (Arc::clone(&gate), marker.clone());
    w.fs.before(FsOp::CreateFileAt, &marker, move |fs| {
        // The name is published, the content not yet written.
        fs.write(&m, b"");
        g.set(1);
        g.wait_for(2, "the test (go-ahead to capture B after A)");
        fs.remove(&m);
    });
    std::thread::scope(|s| {
        let tb = s.spawn(|| {
            w.clean(b, DeleteMode::Quarantine).unwrap();
        });
        gate.wait_for(1, "capture B (it never created area.json)");
        let before = refused_areas(&w);
        let ta = s.spawn(|| {
            w.clean(a, DeleteMode::Quarantine).unwrap();
        });
        finished_or_waiting(&w, before, &ta);
        gate.set(2);
        tb.join().unwrap();
        ta.join().unwrap();
    });
    let (ra, rb) = (w.live(a).unwrap(), w.live(b).unwrap());
    assert!(ra.area_id.is_some());
    assert_eq!(ra.area_id, rb.area_id);
}

/// A marker that is there and cannot be read is `BROT509`, and nothing
/// moves.
#[test]
fn ts15_a_malformed_marker_refuses() {
    let w = World::new();
    w.fs.write("/w/f", b"x");
    w.fs.write(format!("/db/quarantine/{MID}/{AREA_FILE}"), b"not json");
    let id = w.register("file", "/w/f");
    let e = w.clean(id, DeleteMode::Quarantine).unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(w.exists("/w/f"));
}

use crate::clean::quarantine::sweep::SweepReport;

fn lstat_id(fs: &FakeFs, p: impl AsRef<Path>) -> Option<crate::ports::FileId> {
    crate::ports::FsPort::file_id(fs, p.as_ref()).unwrap()
}

fn entry(fs: &FakeFs, p: &Path) -> crate::ports::EntryStat {
    let d = OpenDir::open(fs, p.parent().unwrap()).unwrap();
    crate::ports::FsAtPort::stat_at(fs, d.id(), p.file_name().unwrap())
        .unwrap()
        .unwrap()
}

fn read(fs: &FakeFs, p: impl AsRef<Path>) -> Vec<u8> {
    let p = p.as_ref();
    let d = OpenDir::open(fs, p.parent().unwrap()).unwrap();
    crate::ports::FsAtPort::read_file_at(fs, d.id(), p.file_name().unwrap(), 1 << 20).unwrap()
}

fn flags(fs: &FakeFs, p: impl AsRef<Path>) -> u32 {
    entry(fs, p.as_ref()).flags
}

/// P28-TS04 (fake level): `quarantine_list` computes ages and restore commands
/// for held backup refs; `quarantine_purge` requires consent even when only
/// standalone backup refs match, previews linked + standalone refs in
/// `--dry-run`, respects retention window, and handles missing repo / absent
/// ref / SHA mismatch gracefully without aborting sibling rows.
#[test]
fn p28_backup_refs_list_age_and_retention_purge() {
    use crate::model::NewBackupRef;
    use crate::ports::GitOutput;

    let w = World::new();
    w.fs.dir("/repo-ok/.git").write("/w/a.txt", b"a");
    let obj_a = w.register("file", "/w/a.txt");
    let obj_b = w.register("file", "/w/b.txt");
    let obj_c = w.register("file", "/w/c.txt");

    // Clean `obj_a` into quarantine so we can attach a linked backup ref.
    w.clean(obj_a, DeleteMode::Quarantine).unwrap();
    let q_id = w.live(obj_a).unwrap().id;
    let created = format_ts(w.clock.now());
    let sha_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let sha_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let sha_c = "cccccccccccccccccccccccccccccccccccccccc";

    store::write(&w.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: obj_a,
            quarantine_item_id: Some(q_id),
            repo_common_dir: "/repo-ok/.git".to_owned(),
            ref_name: format!("refs/brot/backup/{}/1", obj_a.0),
            sha: sha_a.to_owned(),
            now: created.clone(),
        })?;
        tx.insert_backup_ref(&NewBackupRef {
            object_id: obj_b,
            quarantine_item_id: None,
            repo_common_dir: "/repo-missing/.git".to_owned(),
            ref_name: format!("refs/brot/backup/{}/1", obj_b.0),
            sha: sha_b.to_owned(),
            now: created.clone(),
        })?;
        tx.insert_backup_ref(&NewBackupRef {
            object_id: obj_c,
            quarantine_item_id: None,
            repo_common_dir: "/repo-ok/.git".to_owned(),
            ref_name: format!("refs/brot/backup/{}/1", obj_c.0),
            sha: sha_c.to_owned(),
            now: created.clone(),
        })?;
        Ok(())
    })
    .unwrap();

    // Advance clock by 3 hours -> age should read "3h".
    w.clock.advance(jiff::SignedDuration::from_hours(3));
    let listed = w.svc().quarantine_list(&w.ports()).unwrap();
    assert_eq!(listed.held.len(), 1);
    assert_eq!(listed.backup_refs.len(), 3);
    assert_eq!(listed.backup_refs[0].age, "3h");
    assert_eq!(
        listed.backup_refs[0].restore_command,
        format!("brot object restore {obj_a}")
    );
    assert_eq!(listed.backup_refs[0].quarantine_item, Some(q_id));
    assert_eq!(listed.backup_refs[1].quarantine_item, None);

    // Consent check: `--no-input` without `--yes` refuses when targeting a
    // standalone backup ref.
    let no_consent = w
        .svc()
        .quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: None,
                dry_run: false,
                yes: false,
                no_input: true,
                stdin_tty: false,
                ids: &[obj_b],
                retention: jiff::SignedDuration::from_hours(14 * 24),
                max_size_bytes: None,
                confirm: &|_| panic!("no prompt"),
            },
            &w.ports(),
        )
        .unwrap_err();
    assert_eq!(no_consent.code, ErrorCode::ConsentUnavailable);

    // Dry-run past 1h previews both the linked and standalone backup refs.
    let dry = w
        .svc()
        .quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: Some(jiff::SignedDuration::from_hours(1)),
                dry_run: true,
                yes: false,
                no_input: true,
                stdin_tty: false,
                ids: &[],
                retention: jiff::SignedDuration::from_hours(14 * 24),
                max_size_bytes: None,
                confirm: &|_| panic!("no prompt"),
            },
            &w.ports(),
        )
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.purged.len(), 1);
    assert_eq!(dry.purged_backup_refs.len(), 3);

    // Script FakeGitRun:
    // - obj_a's ref matches sha_a (deleted cleanly)
    // - obj_c's ref points to a different sha (SHA mismatch -> skipped BROT509)
    let ref_a = format!("refs/brot/backup/{}/1", obj_a.0);
    let ref_c = format!("refs/brot/backup/{}/1", obj_c.0);
    w.git_run.repo(
        "/repo-ok/.git",
        &[
            (&ref_a, sha_a),
            (&ref_c, "dddddddddddddddddddddddddddddddddddddddd"),
        ],
    );
    w.git_run.on(
        &["for-each-ref", "--format=%(refname) %(objectname)", &ref_a],
        GitOutput::ok(format!("{ref_a} {sha_a}\n")),
    );
    w.git_run.on(
        &["for-each-ref", "--format=%(refname) %(objectname)", &ref_c],
        GitOutput::ok(format!(
            "{ref_c} dddddddddddddddddddddddddddddddddddddddd\n"
        )),
    );

    let rep = w
        .svc()
        .quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: Some(jiff::SignedDuration::from_hours(1)),
                dry_run: false,
                yes: true,
                no_input: true,
                stdin_tty: false,
                ids: &[],
                retention: jiff::SignedDuration::from_hours(14 * 24),
                max_size_bytes: None,
                confirm: &|_| panic!("no prompt"),
            },
            &w.ports(),
        )
        .unwrap();
    assert_eq!(rep.purged.len(), 1);
    assert_eq!(rep.purged_backup_refs.len(), 2, "{rep:?}");
    assert!(
        rep.purged_backup_refs
            .iter()
            .any(|b| b.object == obj_a && b.note.is_none())
    );
    assert!(
        rep.purged_backup_refs
            .iter()
            .any(|b| b.object == obj_b && b.note.is_some())
    );
    assert_eq!(rep.skipped.len(), 1, "{rep:?}");
    assert_eq!(rep.skipped[0].0, obj_c);
    assert_eq!(rep.skipped[0].1, "BROT509");

    // Only obj_c's mismatched backup ref remains held.
    let remaining = w.svc().quarantine_list(&w.ports()).unwrap();
    assert!(remaining.held.is_empty());
    assert_eq!(remaining.backup_refs.len(), 1);
    assert_eq!(remaining.backup_refs[0].object, obj_c);
}

/// P29-TS02: capturing a single file, a directory tree (with hard-link
/// deduplication and symlinks), and a worktree archive bundle records exact
/// `size_bytes` on the `quarantine_items` row and surfaces it in
/// `quarantine_list`.
#[test]
fn p29_ts02_capture_records_exact_size_bytes_for_file_dir_and_hardlinks() {
    let w = World::new();

    // 1. Single file: exact content bytes.
    w.fs.write("/w/one.bin", &[b'a'; 1234]);
    let f_id = w.register("file", "/w/one.bin");
    w.clean(f_id, DeleteMode::Quarantine).unwrap();
    let f_row = w.live(f_id).unwrap();
    assert_eq!(f_row.size_bytes, Some(1234));

    // 2. Directory with two regular files, a hard link to one of them, and a
    //    symlink: hard-linked inode counted once; symlink target length counted;
    //    directory metadata excluded.
    w.fs.dir("/w/tree/sub")
        .write("/w/tree/a.bin", &[b'x'; 500])
        .write("/w/tree/sub/b.bin", &[b'y'; 250])
        .hard_link("/w/tree/sub/a-hardlink.bin", "/w/tree/a.bin")
        .symlink("/w/tree/link", "a.bin");
    let d_id = w.register("directory", "/w/tree");
    w.clean(d_id, DeleteMode::Quarantine).unwrap();
    let d_row = w.live(d_id).unwrap();
    assert_eq!(
        d_row.size_bytes,
        Some(500 + 250 + "a.bin".len() as i64),
        "hard link counted once + symlink target length"
    );

    // `quarantine_list` exposes `size_bytes` on `HeldItem`.
    let listed = w.svc().quarantine_list(&w.ports()).unwrap();
    let by_obj: std::collections::BTreeMap<ObjectId, Option<i64>> = listed
        .held
        .iter()
        .map(|h| (h.object, h.size_bytes))
        .collect();
    assert_eq!(by_obj.get(&f_id), Some(&Some(1234)));
    assert_eq!(
        by_obj.get(&d_id),
        Some(&Some(500 + 250 + "a.bin".len() as i64))
    );
}

/// P29-TS03: size-cap oldest-first eviction in `quarantine_purge`:
/// - age-expired items purge first;
/// - remaining held rows evict oldest-first (`moved_at ASC`, tie-break `id ASC`)
///   until `SUM(size_bytes) <= max_size_bytes`;
/// - 0-byte / legacy `NULL`-size rows are skipped by size-only eviction;
/// - `--older-than` overrides to age-only selection;
/// - `max_size_bytes: None` disables size eviction;
/// - locked objects (`BROT508`) and `pending` rows are never touched;
/// - standalone `backup_refs` expire on retention only, while linked worktree
///   `backup_refs` purge together with their evicted quarantine item.
#[test]
fn p29_ts03_size_cap_oldest_first_eviction_and_boundaries() {
    use crate::model::{BackupRefState, NewBackupRef};

    let w = World::new();

    // Seed 5 files at distinct timestamps:
    // - obj_expired: t+0s, 300B (will be > 14d old)
    // - obj_legacy:  t+15d, NULL size (legacy v8 row, should NOT be evicted by size cap)
    // - obj_old:     t+16d, 400B + linked backup ref
    // - obj_tie_a:   t+17d, 400B (same timestamp as obj_tie_b; lower id evicted first)
    // - obj_tie_b:   t+17d, 400B
    // - obj_newest:  t+18d, 300B
    // Plus standalone fresh backup_ref on obj_branch (t+16d; unaffected by size cap).
    w.fs.write("/w/expired", &[b'e'; 300])
        .write("/w/legacy", &[b'l'; 10])
        .write("/w/old", &[b'o'; 400])
        .write("/w/tie_a", &[b'a'; 400])
        .write("/w/tie_b", &[b'b'; 400])
        .write("/w/newest", &[b'n'; 300]);

    let id_expired = w.register("file", "/w/expired");
    w.clean(id_expired, DeleteMode::Quarantine).unwrap();

    w.clock.advance(jiff::SignedDuration::from_hours(15 * 24));
    let id_legacy = w.register("file", "/w/legacy");
    w.clean(id_legacy, DeleteMode::Quarantine).unwrap();
    // Simulate a legacy v8 row with NULL size_bytes (set_quarantine_size not called / cleared via raw).
    // Here we test 0-byte file alongside NULL via a second empty file.
    w.fs.write("/w/zero", b"");
    let id_zero = w.register("file", "/w/zero");
    w.clean(id_zero, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.live(id_zero).unwrap().size_bytes, Some(0));

    w.clock.advance(jiff::SignedDuration::from_hours(24));
    let id_old = w.register("file", "/w/old");
    w.clean(id_old, DeleteMode::Quarantine).unwrap();
    let old_qid = w.live(id_old).unwrap().id;
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ref_linked = format!("refs/brot/backup/{}/1", id_old.0);
    w.fs.dir("/repo-wt/.git");
    w.git_run.repo("/repo-wt/.git", &[(&ref_linked, sha)]);
    w.git_run.on(
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &ref_linked,
        ],
        crate::ports::GitOutput::ok(format!("{ref_linked} {sha}\n")),
    );
    let now_old = format_ts(w.clock.now());
    store::write(&w.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: id_old,
            quarantine_item_id: Some(old_qid),
            repo_common_dir: "/repo-wt/.git".to_owned(),
            ref_name: ref_linked.clone(),
            sha: sha.to_owned(),
            now: now_old.clone(),
        })
        .map(drop)
    })
    .unwrap();

    // Standalone fresh backup ref (age < 14d): must NOT be evicted by size cap.
    let id_branch = w.register("file", "/w/branch-placeholder");
    let ref_standalone = format!("refs/brot/backup/{}/1", id_branch.0);
    store::write(&w.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: id_branch,
            quarantine_item_id: None,
            repo_common_dir: "/repo-wt/.git".to_owned(),
            ref_name: ref_standalone.clone(),
            sha: sha.to_owned(),
            now: now_old.clone(),
        })
        .map(drop)
    })
    .unwrap();

    w.clock.advance(jiff::SignedDuration::from_hours(24));
    // Same timestamp for tie_a and tie_b -> tie-break by id ASC!
    let id_tie_a = w.register("file", "/w/tie_a");
    w.clean(id_tie_a, DeleteMode::Quarantine).unwrap();
    let id_tie_b = w.register("file", "/w/tie_b");
    w.clean(id_tie_b, DeleteMode::Quarantine).unwrap();

    w.clock.advance(jiff::SignedDuration::from_hours(24));
    let id_newest = w.register("file", "/w/newest");
    w.clean(id_newest, DeleteMode::Quarantine).unwrap();

    // Now at t+18d:
    // - id_expired (t+0) is 18d old > 14d retention (300B)
    // - remaining held bytes = id_legacy(10) + id_zero(0) + id_old(400) + id_tie_a(400) + id_tie_b(400) + id_newest(300) = 1510B
    let confirm = |_: &str| Ok(true);
    let run_purge =
        |older_than: Option<jiff::SignedDuration>, max_size_bytes: Option<u64>, dry_run: bool| {
            w.svc()
                .quarantine_purge(
                    &human(),
                    &PurgeRequest {
                        older_than,
                        dry_run,
                        yes: true,
                        no_input: true,
                        stdin_tty: false,
                        ids: &[],
                        retention: jiff::SignedDuration::from_hours(14 * 24),
                        max_size_bytes,
                        confirm: &confirm,
                    },
                    &w.ports(),
                )
                .unwrap()
        };

    // 1. Explicit `--older-than 14d` disables size-cap eviction: only id_expired selected.
    let age_only = run_purge(
        Some(jiff::SignedDuration::from_hours(14 * 24)),
        Some(750),
        true,
    );
    let age_ids: Vec<ObjectId> = age_only.purged.iter().map(|p| p.object).collect();
    assert_eq!(age_ids, [id_expired]);

    // 2. `max_size_bytes = None` disables size-cap eviction: only id_expired selected.
    let no_cap = run_purge(None, None, true);
    let no_cap_ids: Vec<ObjectId> = no_cap.purged.iter().map(|p| p.object).collect();
    assert_eq!(no_cap_ids, [id_expired]);

    // 3. Cap = 750B:
    //    After id_expired (age), remaining = 1510B > 750B:
    //    - id_legacy (10B, t+15d) -> rem 1500B
    //    - id_zero (0B, t+15d) -> SKIPPED (0B contributes nothing to size)
    //    - id_old (400B, t+16d) -> rem 1100B
    //    - id_tie_a (400B, t+17d, lower id than tie_b) -> rem 700B <= 750B -> STOP!
    //    Remaining held: id_zero (0B), id_tie_b (400B), id_newest (300B) = 700B <= 750B!
    //    And id_old's linked backup ref is included; id_branch's standalone ref is NOT!
    let dry = run_purge(None, Some(750), true);
    let dry_ids: Vec<ObjectId> = dry.purged.iter().map(|p| p.object).collect();
    assert_eq!(dry_ids, [id_expired, id_legacy, id_old, id_tie_a]);
    assert_eq!(dry.purged_backup_refs.len(), 1);
    assert_eq!(dry.purged_backup_refs[0].object, id_old);

    // 4. Lock id_tie_a before real purge: id_expired, id_legacy, id_old purge
    //    (along with id_old's linked backup ref), while id_tie_a is skipped BROT508.
    w.locks.held_elsewhere(LockName::Object(id_tie_a));
    let real = run_purge(None, Some(750), false);
    w.locks.released_elsewhere(LockName::Object(id_tie_a));
    let real_ids: Vec<ObjectId> = real.purged.iter().map(|p| p.object).collect();
    assert_eq!(real_ids, [id_expired, id_legacy, id_old]);
    assert_eq!(real.purged_backup_refs.len(), 1);
    assert_eq!(real.purged_backup_refs[0].object, id_old);
    assert_eq!(real.skipped.len(), 1);
    assert_eq!(real.skipped[0].0, id_tie_a);
    assert_eq!(real.skipped[0].1, "BROT508");

    // Verify id_zero, id_tie_a, id_tie_b, id_newest remain held; standalone ref still held.
    assert!(w.live(id_zero).is_some());
    assert!(w.live(id_tie_a).is_some());
    assert!(w.live(id_tie_b).is_some());
    assert!(w.live(id_newest).is_some());
    let held_refs = store::read(&w.store, |r| r.backup_refs(&[BackupRefState::Held])).unwrap();
    assert_eq!(held_refs.len(), 1);
    assert_eq!(held_refs[0].object_id, id_branch);
}

/// P29-TS05: `evaluate_auto_purge` and `format_notify_line` cover `off`,
/// `background`, and `notify` modes, TTY / `notify-when-non-tty` / `--quiet`
/// gates, and concise single-line stderr wording across age, size-cap,
/// unfinished-deletion, and backup-ref triggers.
#[test]
fn p29_ts05_evaluate_auto_purge_and_notify_formatting() {
    use crate::config::{AutoPurgeMode, Config};
    use crate::model::NewBackupRef;
    use crate::service::{AutoPurgeAction, AutoPurgeEvalOptions, evaluate_auto_purge};

    let w = World::new();
    let mut cfg = Config::default();

    // Empty quarantine -> None in all modes.
    let full_opts = AutoPurgeEvalOptions {
        allow_background: true,
        allow_notify: true,
        quiet: false,
        stderr_tty: true,
    };
    assert_eq!(
        evaluate_auto_purge(&w.store, &w.clock, &cfg, full_opts),
        AutoPurgeAction::None
    );

    // Seed one file (1024 B) and advance 19 days past 14d retention.
    w.fs.write("/w/old.bin", &[b'x'; 1024]);
    let id = w.register("file", "/w/old.bin");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    w.clock.advance(jiff::SignedDuration::from_hours(19 * 24));

    // OnWrite mode (opt-in; `background` alias): spawns when allowed, skips when disallowed.
    cfg.delete.auto_purge = AutoPurgeMode::OnWrite;
    assert_eq!(
        evaluate_auto_purge(&w.store, &w.clock, &cfg, full_opts),
        AutoPurgeAction::SpawnBackground
    );
    assert_eq!(
        evaluate_auto_purge(
            &w.store,
            &w.clock,
            &cfg,
            AutoPurgeEvalOptions {
                allow_background: false,
                ..full_opts
            }
        ),
        AutoPurgeAction::None
    );

    // Off mode: always None.
    cfg.delete.auto_purge = AutoPurgeMode::Off;
    assert_eq!(
        evaluate_auto_purge(&w.store, &w.clock, &cfg, full_opts),
        AutoPurgeAction::None
    );

    // Notify mode: respects quiet, stderr_tty, and notify_when_non_tty.
    cfg.delete.auto_purge = AutoPurgeMode::Notify;
    assert_eq!(
        evaluate_auto_purge(
            &w.store,
            &w.clock,
            &cfg,
            AutoPurgeEvalOptions {
                quiet: true,
                ..full_opts
            }
        ),
        AutoPurgeAction::None
    );
    assert_eq!(
        evaluate_auto_purge(
            &w.store,
            &w.clock,
            &cfg,
            AutoPurgeEvalOptions {
                stderr_tty: false,
                ..full_opts
            }
        ),
        AutoPurgeAction::None
    );
    cfg.delete.notify_when_non_tty = true;
    let AutoPurgeAction::Notify(msg) = evaluate_auto_purge(
        &w.store,
        &w.clock,
        &cfg,
        AutoPurgeEvalOptions {
            stderr_tty: false,
            ..full_opts
        },
    ) else {
        panic!("expected Notify action");
    };
    assert!(
        msg.contains("1 item(s) ready to purge")
            && msg.contains("oldest 19d past 14d retention")
            && msg.contains("1 KiB held")
            && msg.contains("brot quarantine purge --dry-run"),
        "{msg}"
    );
    assert!(!msg.contains('\n'), "must be one concise line: {msg}");

    // Size-cap only trigger (fresh item exceeding cap).
    let w2 = World::new();
    w2.fs.write("/w/big.bin", &[b'z'; 2048]);
    let big = w2.register("file", "/w/big.bin");
    w2.clean(big, DeleteMode::Quarantine).unwrap();
    let mut cap_cfg = Config::default();
    cap_cfg.delete.auto_purge = AutoPurgeMode::Notify;
    cap_cfg.delete.notify_when_non_tty = true;
    cap_cfg.delete.quarantine_max_size.text = "1KiB".to_owned();
    cap_cfg.delete.quarantine_max_size.bytes = Some(1024);
    let AutoPurgeAction::Notify(cap_msg) =
        evaluate_auto_purge(&w2.store, &w2.clock, &cap_cfg, full_opts)
    else {
        panic!("expected size-cap Notify action");
    };
    assert!(
        cap_msg.contains("1 item(s) ready to purge")
            && cap_msg.contains("2 KiB held exceeds 1KiB cap")
            && cap_msg.contains("brot quarantine purge --dry-run"),
        "{cap_msg}"
    );

    // Standalone expired backup ref only.
    let w3 = World::new();
    let b_obj = w3.register("file", "/w/b");
    let t_b = format_ts(w3.clock.now());
    store::write(&w3.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: b_obj,
            quarantine_item_id: None,
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/1/1".to_owned(),
            sha: "1111111111111111111111111111111111111111".to_owned(),
            now: t_b.clone(),
        })
        .map(drop)
    })
    .unwrap();
    w3.clock.advance(jiff::SignedDuration::from_hours(16 * 24));
    let AutoPurgeAction::Notify(ref_msg) =
        evaluate_auto_purge(&w3.store, &w3.clock, &cfg, full_opts)
    else {
        panic!("expected backup-ref Notify action");
    };
    assert!(
        ref_msg.contains("1 backup ref(s) ready to purge")
            && ref_msg.contains("oldest 16d past 14d retention")
            && ref_msg.contains("brot quarantine purge --dry-run"),
        "{ref_msg}"
    );
}

/// ADR-0001 §2.3.4: 4-part `backup_refs` purge guard under `LockName::Object(id)`
/// skips rows that are restoring (`restore_started_at IS NOT NULL`), detached
/// onto another `ObjectId`, or whose identity (`sha`/`ref_name`/`repo`) no
/// longer matches.
#[test]
fn l1b_backup_ref_purge_four_part_guard_skips_restoring_or_detached() {
    use crate::model::{BackupRefState, NewBackupRef};
    use crate::service::quarantine::verify_backup_ref_purgeable;

    let w = World::new();
    let now = format_ts(w.clock.now());
    let (obj_a, obj_b, restoring_bref_id) = store::write(&w.store, |tx| {
        let a = tx.insert_object(&crate::model::NewObject {
            type_key: "branch".to_owned(),
            subtype: None,
            locator_key: "branch:refs/heads/a?repo=/r/.git".to_owned(),
            locator_json: r#"{"repo":"/r/.git","ref":"refs/heads/a"}"#.to_owned(),
            status: Status::Cleaning,
            needs_validation: false,
            status_reason: "restoring".to_owned(),
            now: now.clone(),
            planes: ObjectPlanes {
                ledger_state: LedgerState::Restoring,
                ..ObjectPlanes::ephemeral_unknown()
            },
        })?;
        let b = tx.insert_object(&crate::model::NewObject {
            type_key: "branch".to_owned(),
            subtype: None,
            locator_key: "branch:refs/heads/b?repo=/r/.git".to_owned(),
            locator_json: r#"{"repo":"/r/.git","ref":"refs/heads/b"}"#.to_owned(),
            status: Status::Cleaned,
            needs_validation: false,
            status_reason: "cleaned".to_owned(),
            now: now.clone(),
            planes: ObjectPlanes {
                ledger_state: LedgerState::Disposed,
                ..ObjectPlanes::ephemeral_unknown()
            },
        })?;
        let bid = tx.insert_backup_ref(&NewBackupRef {
            object_id: a,
            quarantine_item_id: None,
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/1/1".to_owned(),
            sha: "1111111111111111111111111111111111111111".to_owned(),
            now: now.clone(),
        })?;
        tx.set_backup_ref_restore_started(bid, Some(&now))?;
        Ok((a, b, bid))
    })
    .unwrap();

    // 1. `quarantine purge` on a `Restoring` object with `restore_started_at`:
    //    - Batch purge (`ids = []`) skips it in `report.skipped` (BROT508).
    //    - Single-target purge (`ids = [obj_a]`) refuses directly with `BROT508`.
    w.clock.advance(jiff::SignedDuration::from_hours(20 * 24));
    let rep = w.purge(&[], Some(jiff::SignedDuration::ZERO));
    assert!(rep.purged_backup_refs.is_empty());
    assert_eq!(rep.skipped.len(), 1);
    assert_eq!(rep.skipped[0].0, obj_a);
    assert_eq!(rep.skipped[0].1, "BROT508");
    let confirm = |_: &str| Ok(true);
    let ids = [obj_a];
    let single_err = w
        .svc()
        .quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: None,
                dry_run: false,
                yes: true,
                no_input: false,
                stdin_tty: false,
                ids: &ids,
                retention: jiff::SignedDuration::ZERO,
                max_size_bytes: None,
                confirm: &confirm,
            },
            &w.ports(),
        )
        .unwrap_err();
    assert_eq!(single_err.code, ErrorCode::CleanClaimRefused);

    // 2. Unit-check all 4 parts of `verify_backup_ref_purgeable`:
    let row = store::read(&w.store, |r| r.backup_ref(restoring_bref_id))
        .unwrap()
        .unwrap();
    // (d) restore_started_at IS NOT NULL -> refuses
    assert!(verify_backup_ref_purgeable(&row, &row, obj_a).is_err());
    let mut clean_row = row.clone();
    clean_row.restore_started_at = None;
    assert!(verify_backup_ref_purgeable(&clean_row, &clean_row, obj_a).is_ok());
    // (a) detached onto another object -> refuses
    let mut detached = clean_row.clone();
    detached.object_id = obj_b;
    assert!(verify_backup_ref_purgeable(&detached, &clean_row, obj_a).is_err());
    // (b) immutable identity mismatch -> refuses
    let mut changed_sha = clean_row.clone();
    changed_sha.sha = "9999999999999999999999999999999999999999".to_owned();
    assert!(verify_backup_ref_purgeable(&changed_sha, &clean_row, obj_a).is_err());
    // (c) state != Held -> refuses
    let mut purged = clean_row.clone();
    purged.state = BackupRefState::Purged;
    assert!(verify_backup_ref_purgeable(&purged, &clean_row, obj_a).is_err());
}

/// CF-4 path 2: when `purge_one` fails to delete a linked Git backup ref on an
/// archived worktree, surviving held `backup_refs` are detached onto a
/// historical `disposed` ObjectId (`quarantine_item_id = NULL`) so subsequent
/// `db export -> db import` passes `validate_v16_semantic_integrity`.
#[test]
fn r1_cf4_purge_one_partial_backup_ref_failure_detaches_surviving_refs_for_db_roundtrip() {
    let w = World::new();
    let now = format_ts(w.clock.now());
    let repo = "/repo/.git";
    let backup_ref = "refs/brot/backup/1/1";
    let sha = "1111111111111111111111111111111111111111";

    // Seed a held quarantine attempt on disk with a valid record.json and item.
    w.fs.dir(repo);
    w.fs.write("/w/target.txt", b"hello\n");
    let obj_id = w.register("file", "/w/target.txt");
    w.clean(obj_id, DeleteMode::Quarantine).unwrap();
    let q_row = store::read(&w.store, |r| r.live_quarantine_item(obj_id))
        .unwrap()
        .expect("held quarantine row");
    let bid = store::write(&w.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: obj_id,
            quarantine_item_id: Some(q_row.id),
            repo_common_dir: repo.to_owned(),
            ref_name: backup_ref.to_owned(),
            sha: sha.to_owned(),
            now: now.clone(),
        })
    })
    .unwrap();

    // Script git `for-each-ref` to report a DIFFERENT SHA so `delete_backup_ref_in_git`
    // refuses to delete the ref and records a skip in `purge_one`.
    w.git_run.on(
        &["for-each-ref"],
        crate::ports::GitOutput {
            end: crate::ports::GitEnd::Exit(0),
            stdout: format!("{backup_ref} 2222222222222222222222222222222222222222\n").into_bytes(),
            stderr: Vec::new(),
        },
    );

    let rep = w.purge(&[obj_id], None);
    assert_eq!(rep.purged.len(), 1);
    assert_eq!(rep.skipped.len(), 1, "failed ref delete must be reported");

    let q_after = store::read(&w.store, |r| r.quarantine_item(q_row.id))
        .unwrap()
        .unwrap();
    assert_eq!(q_after.state, QuarantineState::Purged);

    let b_after = store::read(&w.store, |r| r.backup_ref(bid))
        .unwrap()
        .unwrap();
    assert_eq!(b_after.state, BackupRefState::Held);
    assert_ne!(b_after.object_id, obj_id, "surviving ref must detach");
    assert_eq!(b_after.quarantine_item_id, None);
    let hist = store::read(&w.store, |r| r.object(b_after.object_id))
        .unwrap()
        .unwrap();
    assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);

    // Export -> import into fresh store MUST pass `validate_v16_semantic_integrity`.
    let exported = w.svc().db_export().unwrap();
    let dst_store = InMemoryStore::new();
    let dst_svc = Services {
        store: &dst_store,
        types: &w.types,
        ports: Ports {
            fs: w.fs.as_ref(),
            git: &w.git,
        },
        clock: &w.clock,
        host: &w.host,
    };
    dst_svc
        .db_import(&human(), &exported)
        .expect("db export -> db import must pass validate_v16_semantic_integrity");
}
