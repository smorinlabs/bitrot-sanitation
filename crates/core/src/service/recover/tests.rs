//! Lane E executor tests against the fakes: P05-TS10 in-process (the run
//! stopped at each boundary by a panic from a checkpoint hook, which is
//! what a kill leaves, then recovered), TS15's `doctor` lines, TS18, TS26
//! and TS27 line 6. Captures run through the real `execute`, claimed and
//! finished as step 10 does (the stand-in of lane B's tests); the git,
//! trash and branch claims are seeded as the rows a kill at the boundary
//! leaves, since their effects are scripted fakes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;
use crate::clean::recovery::{NO_CLAIM_ROW, NO_QUARANTINE_ROW, TRASH_STARTED};
use crate::clean::walk::{MountTable, walk};
use crate::clean::{CleanEnv, CleanOutcome, ExecFailure, PhaseMarker, TypeCheck};
use crate::config::DeleteMode;
use crate::fakes::{
    FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLiveness,
    FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens, FsOp,
};
use crate::model::{NewObject, NewQuarantineItem, QuarantineItemId, Source, format_ts};
use crate::ports::{
    CheckpointPort, Clock, FsAtPort, GitEnd, GitOutput, OpenDir, Ports, SignalPort,
};
use crate::service::clean_tx::ClaimSpec;
use crate::service::{
    DEFAULT_STALE_AFTER, DatabaseCheck, DoctorCoreReport, DoctorCoreRequest, HostFacts,
    PurgeRequest, RegisterRequest, SchemaCheck, SchemaState, Scope,
};
use crate::store::InMemoryStore;
use crate::types::{
    CheckPorts, ClaimedItem, ExecCx, ExecHost, ObjectView, PlanPorts, RawLocator, TypeRegistry,
    builtin_registry,
};

const MID: &str = "mach-1";

type Hook = dyn Fn(&World) + Send + Sync;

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
}

fn human() -> Caller {
    Caller {
        session: None,
        source: Source::Human,
    }
}

impl World {
    fn new() -> Self {
        let fs = Arc::new(FakeFs::new());
        fs.dir("/db").dir("/w");
        Self {
            store: InMemoryStore::with_machine_id(MID),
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
        }
    }

    /// The same world with fresh checkpoints: the process that a
    /// checkpoint hook killed is gone, the next one starts clean.
    fn restarted(self) -> Self {
        Self {
            checkpoints: FakeCheckpoints::new(),
            ..self
        }
    }

    /// Run `f` when the clean reaches `at` (a panic there is a kill).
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
            locks: &self.locks,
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

    fn claims(&self, id: ObjectId) -> usize {
        store::read(&self.store, |r| r.claims(Some(id)))
            .unwrap()
            .len()
    }

    fn exists(&self, p: impl AsRef<Path>) -> bool {
        crate::ports::FsPort::lstat(&*self.fs, p.as_ref())
            .unwrap()
            .is_some()
    }

    fn read(&self, p: &Path) -> Vec<u8> {
        let at: &dyn FsAtPort = &*self.fs;
        let dir = OpenDir::open(at, p.parent().unwrap()).unwrap();
        at.read_file_at(dir.id(), p.file_name().unwrap(), 1 << 20)
            .unwrap()
    }

    fn fix(&self, id: ObjectId) -> Recovered {
        self.svc()
            .recover(&human(), id, &self.ports(), None)
            .unwrap()
    }

    fn assume(&self, id: ObjectId) -> Result<Recovered, BrotError> {
        self.svc()
            .recover(&human(), id, &self.ports(), Some("the disk died"))
    }

    fn doctor_fix_actions(&self, id: ObjectId) -> Vec<Value> {
        store::read(&self.store, |r| r.actions(Some(id)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == Action::DoctorFix)
            .map(|a| serde_json::from_str(&a.detail).unwrap())
            .collect()
    }

    fn snapshot(&self) -> crate::dbio::Snapshot {
        store::read(&self.store, |r| r.snapshot()).unwrap()
    }

    /// Step 10 for one object, as lane D's pipeline runs it.
    fn clean(&self, id: ObjectId, mode: DeleteMode) -> Result<CleanOutcome, ExecFailure> {
        let o = self.object(id);
        let t = self.types.get(&o.type_key).unwrap();
        let path = serde_json::from_str::<Value>(&o.locator_json).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();
        let raw = RawLocator::new(path.clone(), "/w");
        let loc = t.canonicalize(&raw, &self.svc().ports).unwrap();
        let view = ObjectView {
            id,
            locator: &loc,
            stored: o.status,
            commands: &crate::model::ObjectCommands::NONE,
        };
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
            machine_id: MID,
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
        let item = (mode != DeleteMode::Trash).then(|| NewQuarantineItem {
            object_id: id,
            original_path: path.clone(),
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
        let result = t.execute(&plan.approve(&[]), &cx);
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

    /// Insert an object as an earlier run left it.
    fn insert(&self, type_key: &str, fields: Value, status: Status) -> ObjectId {
        let key = format!("{type_key}:{fields}");
        store::write(&self.store, |tx| {
            tx.insert_object(&NewObject {
                type_key: type_key.to_owned(),
                subtype: None,
                locator_key: key.clone(),
                locator_json: fields.to_string(),
                status,
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: crate::model::ObjectPlanes::for_initial_status(
                    status,
                    "2026-01-01T00:00:00Z",
                ),
            })
        })
        .unwrap()
    }

    /// A claim row as step 10a writes it (the object becomes `cleaning`).
    fn claim(
        &self,
        id: ObjectId,
        leader: ObjectId,
        mode: Option<DeleteMode>,
        backup_ref: Option<&str>,
        effect_started: bool,
    ) {
        store::write(&self.store, |tx| {
            let o = require_object(tx, id)?;
            tx.insert_claim(&ClaimRow {
                object_id: id,
                leader_id: leader,
                prior_status: o.status,
                prior_reason: o.status_reason.clone(),
                session_id: None,
                mode,
                backup_ref: backup_ref.map(str::to_owned),
                effect_started_at: effect_started.then(|| "2026-01-01T00:00:01Z".to_owned()),
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            })?;
            Services::refresh(
                tx,
                id,
                Some((Status::Cleaning, "cleaning")),
                None,
                true,
                "t",
            )
            .map(drop)
        })
        .unwrap();
    }
}

/// An `ExecHost` that commits each marker in its own store transaction.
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

/// A directory object killed at `at` during a clean in `mode`.
fn crashed(w: &World, at: Checkpoint, mode: DeleteMode) -> ObjectId {
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.on(at, |_| panic!("killed"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.clean(id, mode)));
    assert!(r.is_err(), "the run was not stopped at {at}");
    w.hooks.lock().unwrap().clear();
    assert_eq!(w.object(id).status, Status::Cleaning);
    id
}

fn quarantined(w: &World) -> ObjectId {
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.object(id).status, Status::Quarantined);
    id
}

/// After a released recovery, a second clean is not refused with
/// `BROT508` (TS10, last but one line).
fn cleans_again(w: &World, id: ObjectId) {
    assert_eq!(w.claims(id), 0);
    w.clean(id, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.object(id).status, Status::Quarantined);
}

fn git_fails() -> GitOutput {
    GitOutput {
        end: GitEnd::Exit(128),
        stdout: Vec::new(),
        stderr: b"fatal: not a git repository".to_vec(),
    }
}

// ------------------------------------------------------------ Captures

/// TS10: "`pending` row without `capture_started_at`: released, row
/// `abandoned`, whatever exists at either path"; a second clean is not
/// `BROT508`.
#[test]
fn ts10_killed_before_the_capture_is_released() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterAttemptDir, DeleteMode::Quarantine);
    let n = w.live(id).unwrap().id;
    let r = w.fix(id);
    assert_eq!(r.action, "released");
    assert!(r.changed);
    assert_eq!(w.object(id).status, Status::Active);
    assert_eq!(w.row(n).state, QuarantineState::Abandoned);
    assert!(w.exists("/w/job/a"));
    assert_eq!(w.doctor_fix_actions(id)[0]["recovery"], "released");
    cleans_again(&w, id);
}

/// TS10: "killed after the capture rename, before `verified_at`: the item
/// is moved back and the claim released".
#[test]
fn ts10_killed_after_the_capture_rename_moves_back_and_releases() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    assert!(!w.exists("/w/job"));
    let n = w.live(id).unwrap().id;
    let r = w.fix(id);
    assert_eq!(r.action, "moved-back-and-released");
    assert!(w.exists("/w/job/a"), "the item is back");
    assert_eq!(w.object(id).status, Status::Active);
    assert_eq!(w.row(n).state, QuarantineState::Abandoned);
    cleans_again(&w, id);
}

/// TS10: "the same with a file replaced after step 10b: the replacement
/// is moved back, never purged".
#[test]
fn ts10_a_replacement_captured_after_10b_is_moved_back_never_purged() {
    let w = World::new();
    w.fs.dir("/w/job").write("/w/job/a", b"a");
    let id = w.register("directory", "/w/job");
    // After step 10b, just before the capture rename.
    w.on(Checkpoint::AfterCaptureStarted, |w| {
        w.fs.remove("/w/job/a");
        w.fs.write("/w/job/a", b"replacement");
    });
    w.on(Checkpoint::AfterCaptureRename, |_| panic!("killed"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(id, DeleteMode::Quarantine)
    }));
    assert!(r.is_err());
    w.hooks.lock().unwrap().clear();
    let confirm = |_: &str| Ok(true);
    let purge = w
        .svc()
        .quarantine_purge(
            &human(),
            &PurgeRequest {
                older_than: Some(jiff::SignedDuration::from_secs(0)),
                dry_run: false,
                yes: true,
                no_input: true,
                stdin_tty: false,
                ids: &[],
                retention: jiff::SignedDuration::from_hours(1),
                max_size_bytes: None,
                confirm: &confirm,
            },
            &w.ports(),
        )
        .unwrap();
    assert!(purge.purged.is_empty(), "a pending row is never purged");
    assert_eq!(w.fix(id).action, "moved-back-and-released");
    assert_eq!(w.read(Path::new("/w/job/a")), b"replacement");
    assert_eq!(w.object(id).status, Status::Active);
}

/// TS10: "a move back that cannot run (original occupied; parent
/// removed): the row stays `pending`, both paths are reported, and
/// `object restore` (once the path is usable) or `--assume-lost` ends it".
#[test]
fn ts10_ts26_a_move_back_that_cannot_run_is_reported_then_ended() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let row = w.live(id).unwrap();
    w.fs.dir("/w/job"); // the original path is occupied
    let before = w.snapshot();
    let r = w.fix(id);
    assert_eq!(r.action, "cannot-move-back");
    assert!(!r.changed);
    assert!(
        r.notes
            .iter()
            .any(|n| n.contains(&row.quarantine_path) && n.contains(&row.original_path)),
        "{r:?}"
    );
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Pending);

    // Once the path is usable, `object restore` ends it.
    w.fs.remove("/w/job");
    w.svc().object_restore(&human(), id, &w.ports()).unwrap();
    assert!(w.exists("/w/job/a"));
    assert_eq!(w.object(id).status, Status::Active);

    // Otherwise `--assume-lost` does, moving no file.
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let row = w.live(id).unwrap();
    w.fs.dir("/w/job");
    let r = w.assume(id).unwrap();
    assert_eq!(r.action, "assumed-lost");
    assert_eq!(w.row(row.id).state, QuarantineState::Abandoned);
    let o = w.object(id);
    assert_eq!(o.status, Status::Active, "something is at the path");
    assert!(o.needs_validation);
    assert_eq!(w.claims(id), 0);
    assert!(w.exists(&row.quarantine_path), "the item is left");
    let record = Path::new(&row.quarantine_path)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("record.json");
    assert!(w.exists(record), "its record.json is kept");
    let fix = w.doctor_fix_actions(id);
    assert_eq!(fix.last().unwrap()["assume_lost"], true);
    assert_eq!(fix.last().unwrap()["reason"], "the disk died");
}

/// TS26: the assume-lost step deletes or moves no file.
#[test]
fn ts26_assume_lost_moves_and_deletes_nothing() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    let r = w.fix(id);
    assert_eq!(r.action, "held-item-missing");
    let before = w.fs.mutations().len();
    let r = w.assume(id).unwrap();
    assert_eq!(r.action, "assumed-lost");
    assert_eq!(w.fs.mutations().len(), before, "{:?}", w.fs.mutations());
}

/// TS10: "`verified_at` without step 10d: row `held`, object
/// `quarantined`".
#[test]
fn ts10_verified_without_finish_ends_quarantined() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterVerified, DeleteMode::Quarantine);
    let n = w.live(id).unwrap().id;
    assert_eq!(w.fix(id).action, "finished-as-quarantined");
    assert_eq!(w.object(id).status, Status::Quarantined);
    assert_eq!(w.row(n).state, QuarantineState::Held);
    assert!(w.row(n).moved_at.is_some());
    assert_eq!(w.claims(id), 0);
}

/// TS10: "`hard` killed after `destroy_started_at`: the deletion is
/// finished, row `purged`, object `cleaned`; this also holds when another
/// file was created at the original path meanwhile, and that file is not
/// revived into the old object".
#[test]
fn ts10_a_started_hard_deletion_is_finished() {
    for recreate in [false, true] {
        let w = World::new();
        let id = crashed(&w, Checkpoint::AfterDestroyStarted, DeleteMode::Hard);
        let row = w.live(id).unwrap();
        if recreate {
            w.fs.dir("/w/job").write("/w/job/new", b"new");
        }
        assert_eq!(w.fix(id).action, "deletion-finished");
        assert_eq!(w.row(row.id).state, QuarantineState::Purged);
        assert_eq!(w.object(id).status, Status::Cleaned);
        assert!(!w.exists(&row.quarantine_path));
        assert_eq!(
            w.exists("/w/job/new"),
            recreate,
            "the new file is untouched"
        );
    }
}

/// TS10: "a `hard` remainder whose deletion fails again: row `held`,
/// object `quarantined`"; a later run reports the remainder and
/// `--assume-lost` ends it (state 4).
#[test]
fn ts10_ts26_a_hard_remainder_that_fails_again() {
    let w = World::new();
    // A `uchg` file linked outside the item: its deletion always fails.
    w.fs.dir("/w/job")
        .write("/w/job/f", b"f")
        .hard_link("/w/outside", "/w/job/f");
    w.fs.set_flags("/w/job/f", crate::ports::UF_IMMUTABLE);
    let id = w.register("directory", "/w/job");
    w.on(Checkpoint::AfterDestroyStarted, |_| panic!("killed"));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(id, DeleteMode::Hard)
    }));
    assert!(r.is_err());
    w.hooks.lock().unwrap().clear();
    let row = w.live(id).unwrap();
    assert_eq!(w.fix(id).action, "deletion-failed-finished-as-quarantined");
    assert_eq!(w.object(id).status, Status::Quarantined);
    let held = w.row(row.id);
    assert_eq!(held.state, QuarantineState::Held);
    assert!(held.destroy_started_at.is_some());
    let r = w.fix(id);
    assert_eq!(r.action, "deletion-remainder");
    assert!(!r.changed);
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_eq!(w.row(row.id).state, QuarantineState::Abandoned);
    assert_eq!(w.object(id).status, Status::Gone);
}

// ------------------------------------------------------------ Missing rows

/// TS10: "claim row missing with `pending` row present" reaches its row:
/// the capture table, a release ending `active` with `needs_validation`.
#[test]
fn ts10_missing_claim_row_with_a_pending_row() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    store::write(&w.store, |tx| tx.delete_claims(id).map(drop)).unwrap();
    assert_eq!(w.fix(id).action, "moved-back-and-released");
    let o = w.object(id);
    assert_eq!(
        (o.status, o.status_reason.as_str()),
        (Status::Active, NO_CLAIM_ROW)
    );
    assert!(o.needs_validation);
    assert!(w.exists("/w/job/a"));
}

/// TS10: "`pending` row missing with claim present" reaches its row.
#[test]
fn ts10_missing_pending_row_with_a_claim() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let row = w.live(id).unwrap();
    store::write(&w.store, |tx| {
        tx.set_quarantine_state(row.id, QuarantineState::Abandoned, "t")
    })
    .unwrap();
    let r = w.fix(id);
    assert_eq!(r.action, "ended-needing-validation");
    assert!(
        r.notes.iter().any(|n| n.contains("attempt directory kept")),
        "{r:?}"
    );
    let o = w.object(id);
    assert_eq!(o.status_reason, NO_QUARANTINE_ROW);
    assert!(o.needs_validation);
    assert!(
        w.exists(&row.quarantine_path),
        "attempt directories are never deleted"
    );
}

/// TS10: "both missing" reaches its row.
#[test]
fn ts10_both_rows_missing() {
    let w = World::new();
    let id = w.insert(
        "custom",
        serde_json::json!({"value": "x"}),
        Status::Cleaning,
    );
    assert_eq!(w.fix(id).action, "ended-needing-validation");
    let o = w.object(id);
    assert_eq!(
        (o.status, o.status_reason.as_str()),
        (Status::Active, NO_CLAIM_ROW)
    );
    assert!(o.needs_validation);
}

// ------------------------------------------------------------ Other claims

fn worktree(w: &World, effect_started: bool) -> ObjectId {
    w.fs.dir("/r/x/.git").dir("/r/wt");
    w.git_run.on(
        &["for-each-ref"],
        GitOutput::ok("refs/brot/backup/1/1 1111111111111111111111111111111111111111\n"),
    );
    let id = w.insert(
        "worktree",
        serde_json::json!({"path": "/r/wt", "repo": "/r/x/.git"}),
        Status::Active,
    );
    w.claim(id, id, None, Some("refs/brot/backup/1/1"), effect_started);
    id
}

fn listed(paths: &[&str]) -> GitOutput {
    let mut out = String::new();
    for p in paths {
        out.push_str(&format!("worktree {p}\0HEAD 0123\0\0"));
    }
    GitOutput::ok(out)
}

/// TS10: "worktree, killed before `effect_started_at`: released", with no
/// git call ("a worktree claim without the marker is released even
/// then", when the repository is missing).
#[test]
fn ts10_worktree_before_the_marker_is_released() {
    let w = World::new();
    let id = worktree(&w, false);
    w.fs.remove("/r/x");
    assert_eq!(w.fix(id).action, "released");
    assert_eq!(w.object(id).status, Status::Active);
    assert!(w.git_run.calls().is_empty());
}

/// TS10: "worktree, killed after `effect_started_at`, git finished:
/// `cleaned`"; a directory still there is reported as left over.
#[test]
fn ts10_worktree_removed_by_git_is_cleaned() {
    let w = World::new();
    let id = worktree(&w, true);
    w.git_run.on(&["worktree", "list"], listed(&["/r/x"]));
    let r = w.fix(id);
    assert_eq!(r.action, "finished-as-cleaned");
    assert!(r.notes.iter().any(|n| n.contains("left over")), "{r:?}");
    assert_eq!(w.object(id).status, Status::Cleaned);
}

/// TS10: "worktree, killed after `effect_started_at` with the `git
/// worktree remove` child paused: not released; ... after the child
/// finishes, the next `--fix` ends it as `cleaned`"; and "git refused: it
/// stays `cleaning` and reported until `--assume-lost`" (state 5).
#[test]
fn ts10_ts26_worktree_still_listed_is_not_released() {
    let w = World::new();
    let id = worktree(&w, true);
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![listed(&["/r/x", "/r/wt"]), listed(&["/r/x"])],
    );
    assert_eq!(w.fix(id).action, "worktree-still-listed");
    assert_eq!(w.object(id).status, Status::Cleaning);
    assert_eq!(w.fix(id).action, "finished-as-cleaned");

    let w = World::new();
    let id = worktree(&w, true);
    w.git_run
        .on(&["worktree", "list"], listed(&["/r/x", "/r/wt"]));
    assert_eq!(w.fix(id).action, "worktree-still-listed");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    let o = w.object(id);
    assert_eq!(o.status, Status::Active, "the directory is still there");
    assert!(o.needs_validation);
    assert_eq!(w.claims(id), 0);
}

/// TS10: "a worktree claim with `effect_started_at`, whose repository
/// directory is missing or unreadable: reported, unchanged; recovered
/// after the repository returns; `--assume-lost` ends it otherwise"
/// (state 6).
#[test]
fn ts10_ts26_worktree_in_an_unreadable_repository() {
    let w = World::new();
    let id = worktree(&w, true);
    w.git_run
        .on_seq(&["worktree", "list"], vec![git_fails(), listed(&["/r/x"])]);
    let before = w.snapshot();
    assert_eq!(w.fix(id).action, "repository-unreadable");
    assert_eq!(w.snapshot(), before);
    assert_eq!(
        w.fix(id).action,
        "finished-as-cleaned",
        "the repository is back"
    );

    let w = World::new();
    let id = worktree(&w, true);
    w.git_run.on(&["worktree", "list"], git_fails());
    w.fs.remove("/r/wt");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_eq!(w.object(id).status, Status::Gone);
}

fn trash_claim(w: &World, effect_started: bool) -> ObjectId {
    w.fs.write("/w/t", b"t");
    let id = w.register("file", "/w/t");
    w.claim(id, id, Some(DeleteMode::Trash), None, effect_started);
    id
}

/// TS10: "`trash`: no marker, released; marker and path gone, `cleaned`;
/// marker and path present, `active` with `needs_validation`".
#[test]
fn ts10_trash_claims() {
    let w = World::new();
    let id = trash_claim(&w, false);
    assert_eq!(w.fix(id).action, "released");
    assert_eq!(w.object(id).status, Status::Active);

    let w = World::new();
    let id = trash_claim(&w, true);
    w.fs.remove("/w/t");
    assert_eq!(w.fix(id).action, "finished-as-cleaned");
    assert_eq!(w.object(id).status, Status::Cleaned);

    let w = World::new();
    let id = trash_claim(&w, true);
    assert_eq!(w.fix(id).action, "ended-needing-validation");
    let o = w.object(id);
    assert_eq!(
        (o.status, o.status_reason.as_str()),
        (Status::Active, TRASH_STARTED)
    );
    assert!(o.needs_validation);
    assert_eq!(w.claims(id), 0);
}

fn branch(w: &World) -> ObjectId {
    let id = w.insert(
        "branch",
        serde_json::json!({"repo": "/r/x/.git", "ref": "refs/heads/topic"}),
        Status::Active,
    );
    w.claim(id, id, None, Some("refs/brot/backup/1/1"), false);
    id
}

/// TS10: "local branch: the backup ref exists, `cleaned`, also when the
/// branch name was created again; no backup ref, released"; an unreadable
/// repository is reported and `--assume-lost` ends it (state 6).
#[test]
fn ts10_ts26_local_branch_claims() {
    let w = World::new();
    let id = branch(&w);
    w.git_run
        .on(&["for-each-ref"], GitOutput::ok("refs/brot/backup/1/1\n"));
    assert_eq!(w.fix(id).action, "finished-as-cleaned");
    assert_eq!(w.object(id).status, Status::Cleaned);

    let w = World::new();
    let id = branch(&w);
    w.git_run.on(&["for-each-ref"], GitOutput::ok(""));
    assert_eq!(w.fix(id).action, "released");
    assert_eq!(w.object(id).status, Status::Active);

    let w = World::new();
    let id = branch(&w);
    w.git_run.on(&["for-each-ref"], git_fails());
    assert_eq!(w.fix(id).action, "repository-unreadable");
    assert_eq!(w.object(id).status, Status::Cleaning);
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_ne!(w.object(id).status, Status::Cleaning);
}

/// Other claims, `pr` and `custom`: released.
#[test]
fn ts10_custom_claim_is_released() {
    let w = World::new();
    let id = w.insert("custom", serde_json::json!({"value": "x"}), Status::Active);
    w.claim(id, id, None, None, false);
    assert_eq!(w.fix(id).action, "released");
    assert_eq!(w.object(id).status, Status::Active);
}

// ------------------------------------------------------------ Rows in held

/// TS10: "restore killed after its same-volume rename: row `restored`,
/// object `active`; killed before it: marker cleared, row `held`".
#[test]
fn ts10_interrupted_restores() {
    for (at, want) in [
        (Checkpoint::AfterRestoreRename, "restore-completed"),
        (Checkpoint::AfterRestoreStarted, "restore-marker-cleared"),
    ] {
        let w = World::new();
        let id = quarantined(&w);
        let n = w.live(id).unwrap().id;
        w.checkpoints.at(at, || panic!("killed"));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            w.svc().object_restore(&human(), id, &w.ports())
        }));
        assert!(r.is_err());
        let w = w.restarted();
        assert_eq!(w.fix(id).action, want);
        if want == "restore-completed" {
            assert_eq!(w.row(n).state, QuarantineState::Restored);
            assert_eq!(w.object(id).status, Status::Active);
        } else {
            let row = w.row(n);
            assert_eq!(row.state, QuarantineState::Held);
            assert!(row.restore_started_at.is_none());
            assert_eq!(w.object(id).status, Status::Quarantined);
        }
    }
}

/// TS10: "purge killed mid-deletion, and purge killed after the record
/// was removed but before its directory was: finished, row `purged`".
#[test]
fn ts10_interrupted_purges_are_finished() {
    for at in [Checkpoint::MidDestroy, Checkpoint::AfterPurgeRecordRemoved] {
        let w = World::new();
        let id = quarantined(&w);
        w.fs.write("/w/job2", b"x");
        let n = w.live(id).unwrap().id;
        w.checkpoints.at(at, || panic!("killed"));
        let confirm = |_: &str| Ok(true);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            w.svc().quarantine_purge(
                &human(),
                &PurgeRequest {
                    older_than: None,
                    dry_run: false,
                    yes: true,
                    no_input: true,
                    stdin_tty: false,
                    ids: &[id],
                    retention: jiff::SignedDuration::from_hours(1),
                    max_size_bytes: None,
                    confirm: &confirm,
                },
                &w.ports(),
            )
        }));
        assert!(r.is_err(), "{at}");
        let w = w.restarted();
        assert_eq!(w.fix(id).action, "purge-finished", "{at}");
        assert_eq!(w.row(n).state, QuarantineState::Purged);
        assert_eq!(w.object(id).status, Status::Cleaned);
    }
}

/// TS10: "a `held` row whose item is missing with no marker: reported,
/// unchanged, never `active`; `--assume-lost` ends it" (state 2).
#[test]
fn ts10_ts26_a_held_item_missing() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    let before = w.snapshot();
    assert_eq!(w.fix(id).action, "held-item-missing");
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.object(id).status, Status::Quarantined);
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_eq!(w.row(row.id).state, QuarantineState::Abandoned);
    let o = w.object(id);
    assert_eq!(o.status, Status::Gone);
    assert_eq!(o.status_reason, "assumed lost: the disk died");
}

/// TS10: "evidence unavailable (the volume unmounted; another disk at the
/// same mount point): reported, unchanged; recovered after the right
/// volume returns" (state 1).
#[test]
fn ts10_ts26_evidence_unavailable_until_the_area_returns() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let area_json = PathBuf::from("/db/quarantine").join(MID).join("area.json");
    let bytes = w.read(&area_json);
    w.fs.write(&area_json, b"{\"format\":1,\"area_id\":\"another-disk\"}");
    let before = w.snapshot();
    assert_eq!(w.fix(id).action, "evidence-unavailable");
    assert_eq!(w.snapshot(), before);
    w.fs.write(&area_json, &bytes);
    assert_eq!(w.fix(id).action, "moved-back-and-released");
    assert!(w.exists("/w/job/a"));
}

/// TS27 line 6: "an item quarantined beside its original shares that
/// volume's fate: with the volume gone, the row's evidence is
/// unavailable, `doctor` reports it, and `--assume-lost` records the
/// loss".
#[test]
fn ts27_a_beside_item_capture_shares_its_volumes_fate() {
    let w = World::new();
    w.fs.volume("/vol", 7)
        .dir("/vol/job")
        .write("/vol/job/a", b"a");
    let id = w.register("directory", "/vol/job");
    w.clean(id, DeleteMode::Quarantine).unwrap();
    let row = w.live(id).unwrap();
    assert!(
        row.quarantine_path.starts_with("/vol/.brot-quarantine-"),
        "{row:?}"
    );
    w.fs.remove("/vol");
    assert_eq!(w.fix(id).action, "evidence-unavailable");
    let r = w.assume(id).unwrap();
    assert_eq!(r.detail["state"], "evidence-unavailable");
    assert_eq!(
        w.object(id).status,
        Status::Gone,
        "unknown existence ends as gone"
    );
    assert_eq!(w.row(row.id).state, QuarantineState::Abandoned);
}

// ------------------------------------------------------------ The lock (TS15)

/// TS15: with the lock held elsewhere, recovery reports a live operation
/// and changes nothing; `--assume-lost` refuses with `BROT508`; once the
/// lock is free, recovery runs.
#[test]
fn ts15_a_held_lock_is_a_live_operation() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    w.locks.held_elsewhere(LockName::Object(id));
    let before = w.snapshot();
    assert_eq!(w.fix(id).action, "lock-held");
    assert_eq!(w.assume(id).unwrap_err().code, ErrorCode::CleanClaimRefused);
    assert_eq!(w.snapshot(), before);
    w.locks.released_elsewhere(LockName::Object(id));
    assert_eq!(w.fix(id).action, "moved-back-and-released");
}

fn group(w: &World) -> (ObjectId, ObjectId) {
    let leader = w.insert("custom", serde_json::json!({"value": "l"}), Status::Active);
    let member = w.insert("custom", serde_json::json!({"value": "m"}), Status::Active);
    w.claim(leader, leader, None, None, false);
    w.claim(member, leader, None, None, false);
    (leader, member)
}

/// TS15: "a claim group is recovered through its leader: `doctor --fix`
/// changes no member while the leader's lock is held"; TS26: a member is
/// refused with `BROT503` naming the leader.
#[test]
fn ts15_ts26_a_claim_group_is_recovered_through_its_leader() {
    let w = World::new();
    let (leader, member) = group(&w);
    w.locks.held_elsewhere(LockName::Object(leader));
    assert_eq!(w.fix(member).action, "lock-held");
    assert_eq!(w.object(member).status, Status::Cleaning);
    w.locks.released_elsewhere(LockName::Object(leader));
    assert_eq!(w.fix(member).action, "not-leader");
    let e = w.assume(member).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
    assert!(e.message.contains(&leader.to_string()), "{e:?}");
    assert_eq!(w.fix(leader).action, "released");
    assert_eq!(w.object(member).status, Status::Active);
    assert_eq!(w.object(leader).status, Status::Active);
}

// ------------------------------------------------------------ TS26 rules

/// TS26: refused for a `hook` or `unattributed` caller (`BROT402`) and
/// without a reason (`BROT201`).
#[test]
fn ts26_assume_lost_needs_an_explicit_caller_and_a_reason() {
    let w = World::new();
    let id = quarantined(&w);
    for source in [Source::Hook, Source::Unattributed] {
        let c = Caller {
            session: None,
            source,
        };
        let e = w
            .svc()
            .recover(&c, id, &w.ports(), Some("why"))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::TrustRefused, "{source}");
    }
    let e = w
        .svc()
        .recover(&human(), id, &w.ports(), Some("  "))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
}

/// TS26: refused with `BROT503` for a healthy `held` row and for an
/// object a plain `doctor --fix` can end (which that recovery then ends).
#[test]
fn ts26_assume_lost_refuses_where_normal_recovery_applies() {
    let w = World::new();
    let id = quarantined(&w);
    let before = w.snapshot();
    assert_eq!(w.assume(id).unwrap_err().code, ErrorCode::NotCleanable);
    assert_eq!(w.snapshot(), before, "a healthy held row is not touched");

    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterVerified, DeleteMode::Quarantine);
    let e = w.assume(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
    assert!(e.message.contains("normal recovery applies"), "{e:?}");
    assert_eq!(
        w.object(id).status,
        Status::Quarantined,
        "normal recovery ran"
    );
}

/// TS26 with the coordinator's decision: a combination no table lists is
/// reported by a plain `--fix` and ended by `--assume-lost`.
#[test]
fn ts26_assume_lost_ends_anomalies() {
    // A quarantined object without its held row.
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    store::write(&w.store, |tx| {
        tx.set_quarantine_state(row.id, QuarantineState::Abandoned, "t")
    })
    .unwrap();
    assert_eq!(w.fix(id).action, "anomaly");
    let r = w.assume(id).unwrap();
    assert_eq!(r.detail["state"], "anomaly");
    assert_eq!(w.object(id).status, Status::Gone);

    // A claim on a type whose plan takes none (cloud).
    let w = World::new();
    let id = w.insert(
        "cloud",
        serde_json::json!({"provider": "aws", "account": "1", "region": "r",
                           "resource_type": "s3", "resource_id": "b"}),
        Status::Active,
    );
    w.claim(id, id, None, None, false);
    assert_eq!(w.fix(id).action, "anomaly");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_eq!(
        w.object(id).status,
        Status::Gone,
        "unknown existence ends as gone"
    );
    assert_eq!(w.claims(id), 0);

    // A branch claim without a planned backup ref.
    let w = World::new();
    let id = w.insert(
        "branch",
        serde_json::json!({"repo": "/r/x/.git", "ref": "refs/heads/t"}),
        Status::Active,
    );
    w.claim(id, id, None, None, false);
    assert_eq!(w.fix(id).action, "anomaly");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
}

/// TS18: recovery never changes a `cleaning` object to `gone` from its
/// existence: a released object returns to its prior status.
#[test]
fn ts18_recovery_never_makes_a_cleaning_object_gone() {
    let w = World::new();
    let id = trash_claim(&w, false);
    w.fs.remove("/w/t");
    assert_eq!(w.fix(id).action, "released");
    assert_eq!(
        w.object(id).status,
        Status::Active,
        "the prior status, not gone"
    );
}

// ------------------------------------------------------------ doctor wiring

fn doctor(
    w: &World,
    fix: bool,
    assume_lost: Option<(ObjectId, &str)>,
) -> Result<DoctorCoreReport, BrotError> {
    doctor_as(w, fix, assume_lost, &human(), Scope::All)
}

fn doctor_as(
    w: &World,
    fix: bool,
    assume_lost: Option<(ObjectId, &str)>,
    caller: &Caller,
    scope: Scope,
) -> Result<DoctorCoreReport, BrotError> {
    doctor_typed(w, fix, assume_lost, caller, scope, Vec::new())
}

fn doctor_typed(
    w: &World,
    fix: bool,
    assume_lost: Option<(ObjectId, &str)>,
    caller: &Caller,
    scope: Scope,
    types: Vec<String>,
) -> Result<DoctorCoreReport, BrotError> {
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let ports = w.ports();
    let req = DoctorCoreRequest {
        checks: crate::service::NO_CHECKS,
        scope,
        object: None,
        types,
        fix,
        discover: false,
        evaluate: false,
        stale_after: DEFAULT_STALE_AFTER,
        forge: &forge,
        liveness: &live,
        warn: &|_| {},
        database: DatabaseCheck::new(
            "/db/brot.db",
            None,
            SchemaCheck {
                found: 4,
                latest: 4,
                state: SchemaState::Current,
            },
        ),
        clean: Some(&ports),
        assume_lost,
        reconcile: None,
    };
    w.svc().doctor_core(caller, &req)
}

/// A caller in session `name`, with one file of its own registered so the
/// session exists and its scope is that file alone.
fn session_with_a_file(w: &World, name: &str) -> Caller {
    let caller = Caller {
        session: Some(crate::service::SessionRef::from_harness(
            crate::model::Harness::ClaudeCode,
            name,
        )),
        source: Source::Agent,
    };
    let path = format!("/elsewhere/{name}.txt");
    w.fs.dir("/elsewhere").write(&path, b"x");
    w.svc()
        .register(
            &caller,
            &RegisterRequest {
                type_key: "file".into(),
                raw: RawLocator::new(&path, "/elsewhere"),
                origin: "test".into(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap();
    caller
}

/// Owner decision 2026-11-15 (P14-T02): `doctor --fix` without
/// `--object` recovers every `cleaning` and `quarantined` object on the
/// machine, whatever the caller's scope; report-only shows the same set.
#[test]
fn claim_recovery_is_machine_wide_whatever_the_scope() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let elsewhere = session_with_a_file(&w, "another-session");
    let r = doctor_as(&w, false, None, &elsewhere, Scope::Caller).unwrap();
    assert!(
        r.objects.iter().all(|o| o.id != id),
        "not in the caller's scope: {:?}",
        r.objects
    );
    assert_eq!(r.cleaning.objects, [id]);
    assert_eq!(r.recovery.len(), 1, "{r:?}");
    assert_eq!(r.recovery[0].action, "moved-back-and-released");
    assert_eq!(w.object(id).status, Status::Cleaning);
    let r = doctor_as(&w, true, None, &elsewhere, Scope::Caller).unwrap();
    assert!(r.recovery[0].changed, "{r:?}");
    assert_eq!(w.object(id).status, Status::Active);
    assert!(w.exists("/w/job/a"));
}

/// Machine-wide recovery still honours `--type`: a run for another type
/// leaves the crashed claim; a run for its type recovers it.
#[test]
fn machine_wide_recovery_is_narrowed_by_type() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let elsewhere = session_with_a_file(&w, "another-session");
    let r = doctor_typed(
        &w,
        true,
        None,
        &elsewhere,
        Scope::Caller,
        vec!["file".to_owned()],
    )
    .unwrap();
    assert!(r.recovery.is_empty(), "{r:?}");
    assert_eq!(w.object(id).status, Status::Cleaning);
    let r = doctor_typed(
        &w,
        true,
        None,
        &elsewhere,
        Scope::Caller,
        vec!["directory".to_owned()],
    )
    .unwrap();
    assert!(r.recovery[0].changed, "{r:?}");
    assert_eq!(w.object(id).status, Status::Active);
}

/// Machine-wide recovery still acts only on a free lock: another
/// process's live clean is reported and left, and the run does not fail.
#[test]
fn machine_wide_recovery_leaves_a_claim_whose_lock_is_held() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    w.locks.held_elsewhere(LockName::Object(id));
    let elsewhere = session_with_a_file(&w, "another-session");
    let r = doctor_as(&w, true, None, &elsewhere, Scope::Caller).unwrap();
    assert!(r.recovery.iter().all(|x| x.failure.is_none()), "{r:?}");
    assert_eq!(w.object(id).status, Status::Cleaning);
    assert!(!w.exists("/w/job/a"), "nothing moved back");
}

/// `doctor` reports what `--fix` would do and writes only its `doctor`
/// action; `--fix` recovers, counts the change, and writes one
/// `doctor-fix` action for the object. A healthy held row is not listed.
#[test]
fn doctor_reports_then_fixes_a_crashed_clean() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let r = doctor(&w, false, None).unwrap();
    assert_eq!(r.recovery.len(), 1);
    assert_eq!(r.recovery[0].action, "moved-back-and-released");
    assert!(!r.recovery[0].changed);
    assert_eq!(r.changes, 1);
    assert_eq!(w.object(id).status, Status::Cleaning);
    assert!(!w.exists("/w/job"), "report-only moves nothing");

    let r = doctor(&w, true, None).unwrap();
    assert!(r.recovery[0].changed);
    assert_eq!(w.object(id).status, Status::Active);
    assert!(w.exists("/w/job/a"));
    assert_eq!(w.doctor_fix_actions(id).len(), 1, "one doctor-fix action");

    w.fs.write("/w/f", b"f");
    let held = w.register("file", "/w/f");
    w.clean(held, DeleteMode::Quarantine).unwrap();
    let r = doctor(&w, true, None).unwrap();
    assert!(
        r.recovery.iter().all(|x| x.leader != held),
        "{:?}",
        r.recovery
    );
}

/// TS10, last line: "a crash after a restore or purge commits, before its
/// directory removals: the next `doctor --fix` removes the emptied
/// directories and the parent can be cleaned".
#[test]
fn ts10_doctor_fix_sweeps_what_a_crash_left() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    let object_dir = PathBuf::from("/db/quarantine")
        .join(MID)
        .join(id.0.to_string());
    // The restore commits, then its directory removal does not happen (a
    // crash there leaves the same tree; a panic inside the store's read
    // would poison the in-memory store, so the removal fails instead).
    w.fs.fail(
        FsOp::RmdirAt,
        &object_dir,
        std::io::ErrorKind::Interrupted,
        1,
    );
    w.svc().object_restore(&human(), id, &w.ports()).unwrap();
    assert!(w.exists(&object_dir), "left by the interrupted restore");
    assert_eq!(w.object(id).status, Status::Active);
    assert_eq!(w.row(row.id).state, QuarantineState::Restored);
    doctor(&w, true, None).unwrap();
    assert!(!w.exists(&object_dir), "the emptied directories are gone");
    cleans_again(&w, id);
}

/// `--assume-lost` through `doctor`: it needs `--fix`, and its refusal
/// fails the command.
#[test]
fn doctor_assume_lost_runs_first_and_fails_the_command_on_refusal() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    assert_eq!(
        doctor(&w, false, Some((id, "gone"))).unwrap_err().code,
        ErrorCode::Usage
    );
    let r = doctor(&w, true, Some((id, "gone"))).unwrap();
    assert_eq!(r.recovery[0].action, "assumed-lost");
    assert_eq!(w.object(id).status, Status::Gone);
    let e = doctor(&w, true, Some((id, "again"))).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
}

/// A signal pending between recoveries stops `doctor --fix`.
#[test]
fn doctor_fix_stops_between_recoveries_on_a_signal() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    w.signals.raise(ErrorCode::Interrupted);
    let e = doctor(&w, true, None).unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted);
    assert_eq!(w.object(id).status, Status::Cleaning);
}

/// Each object's recovery holds one signal deferral, and only then.
#[test]
fn recovery_defers_signals_only_around_one_object() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    let seen = Arc::new(Mutex::new(0usize));
    {
        let s = Arc::clone(&seen);
        let sig = w.signals.clone();
        w.checkpoints.at(Checkpoint::AfterMoveBack, move || {
            *s.lock().unwrap() = sig.deferrals();
        });
    }
    w.fix(id);
    assert_eq!(*seen.lock().unwrap(), 1);
    assert_eq!(w.signals.deferrals(), 0);
}

/// A signal pending when `--assume-lost` would write ends nothing: normal
/// recovery reports the object (a held item missing; no step of it checks
/// signals), and the guard before the assume-lost transaction refuses
/// with the signal's code.
#[test]
fn ts26_a_signal_never_turns_into_assumed_lost() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    w.signals.raise(ErrorCode::Interrupted);
    let before = w.snapshot();
    let e = w.assume(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted, "{e:?}");
    assert!(e.message.contains("not declared lost"), "{e:?}");
    assert_eq!(w.snapshot(), before);
}

/// A signal stopping a held row's deletion is not a remainder that cannot
/// be deleted: it propagates, and nothing is declared lost.
#[test]
fn ts26_a_signal_inside_a_deletion_is_not_a_remainder() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    store::write(&w.store, |tx| {
        tx.set_quarantine_marker(row.id, QuarantineMarker::DestroyStarted, Some("t"))
    })
    .unwrap();
    w.signals.raise(ErrorCode::Interrupted);
    let e = w.svc().recover(&human(), id, &w.ports(), None).unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted, "{e:?}");
    assert_eq!(w.row(row.id).state, QuarantineState::Held);
}

/// Trash recovery: an unknown existence (the parent directory is gone) is
/// "otherwise", never `Gone`: the object ends `active` with
/// `needs_validation`, not `cleaned`.
#[test]
fn ts10_trash_started_with_an_unknown_existence_is_not_cleaned() {
    let w = World::new();
    w.fs.dir("/w/sub").write("/w/sub/t", b"t");
    let id = w.register("file", "/w/sub/t");
    w.claim(id, id, Some(DeleteMode::Trash), None, true);
    w.fs.remove("/w/sub");
    assert_eq!(w.fix(id).action, "ended-needing-validation");
    let o = w.object(id);
    assert_eq!(o.status, Status::Active);
    assert!(o.needs_validation);
}

/// TS26: the two remaining anomaly states (a quarantined object with a
/// claim row; a live row on an object neither cleaning nor quarantined)
/// are reported by `--fix` and ended by `--assume-lost`.
#[test]
fn ts26_assume_lost_ends_the_other_anomalies() {
    let w = World::new();
    let id = quarantined(&w);
    store::write(&w.store, |tx| {
        tx.insert_claim(&ClaimRow {
            object_id: id,
            leader_id: id,
            prior_status: Status::Active,
            prior_reason: "x".into(),
            session_id: None,
            mode: Some(DeleteMode::Quarantine),
            backup_ref: None,
            effect_started_at: None,
            created_at: "t".into(),
        })
    })
    .unwrap();
    assert_eq!(w.fix(id).action, "anomaly");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert_eq!(w.claims(id), 0);
    assert!(w.live(id).is_none());

    let w = World::new();
    let id = quarantined(&w);
    store::write(&w.store, |tx| {
        Services::refresh(tx, id, Some((Status::Active, "edited")), None, true, "t").map(drop)
    })
    .unwrap();
    assert_eq!(w.fix(id).action, "anomaly");
    assert_eq!(w.assume(id).unwrap().action, "assumed-lost");
    assert!(w.live(id).is_none());
}

/// TS10: "`trash`: ... marker and path present" through a run stopped at
/// the real boundary (after `effect_started_at`, before `trash::delete`).
#[test]
fn ts10_trash_stopped_after_its_marker() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterEffectStarted, DeleteMode::Trash);
    assert_eq!(w.fix(id).action, "ended-needing-validation");
    let o = w.object(id);
    assert_eq!(o.status_reason, TRASH_STARTED);
    assert!(o.needs_validation);
}

/// `--assume-lost` with an unknown `--object`: refused before anything is
/// written.
#[test]
fn doctor_assume_lost_writes_nothing_when_the_scope_is_refused() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let ports = w.ports();
    let before = w.snapshot();
    let req = DoctorCoreRequest {
        checks: crate::service::NO_CHECKS,
        scope: Scope::All,
        object: Some(ObjectId(99)),
        types: Vec::new(),
        fix: true,
        discover: false,
        evaluate: false,
        stale_after: DEFAULT_STALE_AFTER,
        forge: &forge,
        liveness: &live,
        warn: &|_| {},
        database: DatabaseCheck::new(
            "/db/brot.db",
            None,
            SchemaCheck {
                found: 4,
                latest: 4,
                state: SchemaState::Current,
            },
        ),
        clean: Some(&ports),
        assume_lost: Some((id, "gone")),
        reconcile: None,
    };
    let e = w.svc().doctor_core(&human(), &req).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(w.snapshot(), before);
}

/// `--assume-lost` is an explicit write: a first-seen calling session is
/// created and its `doctor-fix` action names it (coordinator's decision).
#[test]
fn ts26_assume_lost_records_its_calling_session() {
    let w = World::new();
    let id = quarantined(&w);
    let row = w.live(id).unwrap();
    w.fs.remove(&row.quarantine_path);
    let caller = Caller {
        session: Some(crate::context::SessionRef::from_harness(
            crate::model::Harness::ClaudeCode,
            "first-seen",
        )),
        source: Source::Agent,
    };
    w.svc()
        .recover(&caller, id, &w.ports(), Some("lost"))
        .unwrap();
    let action = store::read(&w.store, |r| r.actions(Some(id)))
        .unwrap()
        .into_iter()
        .rfind(|a| a.action == Action::DoctorFix)
        .unwrap();
    assert!(action.session_id.is_some(), "{action:?}");
    assert_eq!(action.trust, Source::Agent);
}

/// Report-only recovery takes no lock (FR-STAT-9).
#[test]
fn report_only_recovery_takes_no_lock() {
    let w = World::new();
    let id = crashed(&w, Checkpoint::AfterCaptureRename, DeleteMode::Quarantine);
    w.svc().recovery_plan(id, &w.ports()).unwrap();
    assert!(!w.locks.held(LockName::Object(id)));
    w.locks.held_elsewhere(LockName::Object(id));
    assert_eq!(
        w.svc().recovery_plan(id, &w.ports()).unwrap().action,
        "lock-held"
    );
}

/// Review R2-N7 in `doctor --fix`: the item was away (another process's
/// clean had it in quarantine) when `doctor` located it, and back before
/// the write. Read again under the object's lock it exists, so the object
/// stays `active`.
#[test]
fn doctor_fix_reads_a_gone_correction_again_under_the_lock() {
    let mut w = World::new();
    let answers = Arc::new(Mutex::new(vec![Existence::Gone, Existence::Exists]));
    w.types.register(Box::new(Seq(Arc::clone(&answers))));
    let id = w.insert("seq", serde_json::json!({"value": "s"}), Status::Active);
    let r = doctor(&w, true, None).unwrap();
    assert!(answers.lock().unwrap().is_empty(), "located twice");
    assert_eq!(w.object(id).status, Status::Active);
    let check = r.objects.iter().find(|o| o.id == id).unwrap();
    assert!(
        check.notes.iter().any(|n| n.contains("present again")),
        "{check:?}"
    );
    assert!(
        !w.locks.held(LockName::Object(id)),
        "released after the write"
    );
}

/// A type whose `locate` answers from a script, one answer per call.
struct Seq(Arc<Mutex<Vec<Existence>>>);

impl crate::types::ObjectType for Seq {
    fn key(&self) -> &'static str {
        "seq"
    }
    fn canonicalize(
        &self,
        raw: &RawLocator,
        _: &Ports<'_>,
    ) -> Result<crate::types::Locator, BrotError> {
        Ok(crate::types::Locator {
            type_key: "seq",
            subtype: None,
            key: format!("seq:{}", raw.input),
            fields: std::collections::BTreeMap::new(),
        })
    }
    fn locate(&self, _: &crate::types::Locator, _: &Ports<'_>) -> Result<Existence, BrotError> {
        let mut a = self.0.lock().unwrap();
        Ok(if a.is_empty() {
            Existence::Exists
        } else {
            a.remove(0)
        })
    }
    fn check(
        &self,
        _: &crate::types::ObjectView<'_>,
        _: &crate::types::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        Ok(crate::clean::TypeCheck::pass())
    }
    fn plan_clean(
        &self,
        _: &crate::types::ObjectView<'_>,
        _: DeleteMode,
        _: &crate::types::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "seq test double does not implement plan_clean",
        ))
    }
}

/// Review R2-N7: a held lock skips the `gone` correction, reports the
/// object as busy, and never refuses the run; a free lock writes it.
#[test]
fn doctor_fix_skips_a_gone_correction_while_the_lock_is_held() {
    let w = World::new();
    w.fs.write("/w/f", b"f");
    let id = w.register("file", "/w/f");
    w.fs.remove("/w/f");
    w.locks.held_elsewhere(LockName::Object(id));
    let r = doctor(&w, true, None).unwrap();
    assert_eq!(w.object(id).status, Status::Active);
    let check = r.objects.iter().find(|o| o.id == id).unwrap();
    assert!(
        check.notes.iter().any(|n| n.contains("--object")),
        "{check:?}"
    );
    w.locks.released_elsewhere(LockName::Object(id));
    doctor(&w, true, None).unwrap();
    assert_eq!(w.object(id).status, Status::Gone);
}

/// Review R2-N5: a report-only `doctor` lists what is left for a person,
/// reading only (no removal, no lock).
#[test]
fn report_only_doctor_lists_what_is_left_for_a_person() {
    let w = World::new();
    let id = quarantined(&w);
    // Not left for a person: a live row's attempt directory (another
    // object, held) ...
    w.fs.dir("/w/other").write("/w/other/x", b"x");
    let other = w.register("directory", "/w/other");
    w.clean(other, DeleteMode::Quarantine).unwrap();
    assert_eq!(w.object(other).status, Status::Quarantined);
    let row = w.live(id).unwrap();
    w.svc().object_restore(&human(), id, &w.ports()).unwrap();
    let attempt = Path::new(&row.quarantine_path)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    w.fs.dir(&attempt).write(attempt.join("stray"), b"s");
    // ... and an attempt directory holding only `record.json` and an
    // empty `item/`.
    let shell = attempt.parent().unwrap().join("99");
    w.fs.dir(shell.join("item"))
        .write(shell.join("record.json"), b"{}");
    let mutations = w.fs.mutations().len();
    let r = doctor(&w, false, None).unwrap();
    assert_eq!(
        r.quarantine_left,
        vec![attempt.display().to_string()],
        "{r:?}"
    );
    assert_eq!(w.fs.mutations().len(), mutations, "nothing removed");
    assert!(!w.locks.held(LockName::Object(id)));
}

/// Review R2-N2, as changed by the owner's decision of 2026-11-15: with
/// nothing in `cleaning`, the text says so and that a plain
/// `doctor --fix` recovers from any session.
#[test]
fn doctor_says_what_it_did_over_an_empty_scope() {
    let w = World::new();
    let r = doctor(&w, true, None).unwrap();
    assert!(r.cleaning.objects.is_empty());
    assert!(
        r.cleaning
            .recovery
            .contains("'brot doctor --fix' recovers every one on this machine"),
        "{}",
        r.cleaning.recovery
    );
}

/// Item 4: a recovery that ends in `error` carries the error under
/// `--fix` only.
#[test]
fn a_failed_recovery_carries_its_error_under_fix_only() {
    for fix in [false, true] {
        let w = World::new();
        let id = quarantined(&w);
        // `area.json` cannot be read: an I/O error, not unavailable
        // evidence.
        let area_json = PathBuf::from("/db/quarantine").join(MID).join("area.json");
        for nth in 1..=8 {
            w.fs.fail(
                FsOp::ReadFileAt,
                &area_json,
                std::io::ErrorKind::PermissionDenied,
                nth,
            );
        }
        let r = doctor(&w, fix, None).unwrap();
        let e = r.recovery.iter().find(|x| x.leader == id).unwrap();
        assert_eq!(e.action, "error", "{r:?}");
        assert_eq!(e.failure.is_some(), fix, "only --fix fails on it");
    }
}

/// A lock port that counts the object locks held at once and which.
#[derive(Default)]
pub(crate) struct CountingLocks(Arc<Mutex<Counting>>);

#[derive(Default)]
pub(crate) struct Counting {
    held: std::collections::BTreeSet<ObjectId>,
    max: usize,
    taken: usize,
    /// Held by another process.
    elsewhere: std::collections::BTreeSet<ObjectId>,
    /// Taking it fails with an I/O error.
    failing: std::collections::BTreeSet<ObjectId>,
}

struct CountingGuard(Arc<Mutex<Counting>>, ObjectId);

impl crate::ports::LockGuard for CountingGuard {}

impl Drop for CountingGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().held.remove(&self.1);
    }
}

impl CountingLocks {
    pub(crate) fn holds(&self, id: ObjectId) -> bool {
        self.0.lock().unwrap().held.contains(&id)
    }
    fn elsewhere(&self, id: ObjectId) {
        self.0.lock().unwrap().elsewhere.insert(id);
    }
    fn failing(&self, id: ObjectId) {
        self.0.lock().unwrap().failing.insert(id);
    }
    fn max(&self) -> usize {
        self.0.lock().unwrap().max
    }
    fn taken(&self) -> usize {
        self.0.lock().unwrap().taken
    }
}

impl crate::ports::LockPort for CountingLocks {
    fn try_lock(
        &self,
        name: LockName,
        _mode: LockMode,
    ) -> std::io::Result<Option<Box<dyn crate::ports::LockGuard>>> {
        let LockName::Object(id) = name else {
            return Ok(None);
        };
        let mut c = self.0.lock().unwrap();
        if c.failing.contains(&id) {
            return Err(std::io::Error::other("locks dir unwritable"));
        }
        if c.elsewhere.contains(&id) || !c.held.insert(id) {
            return Ok(None);
        }
        c.taken += 1;
        c.max = c.max.max(c.held.len());
        Ok(Some(Box::new(CountingGuard(Arc::clone(&self.0), id))))
    }

    fn held_elsewhere(&self, _name: LockName) -> std::io::Result<bool> {
        Ok(false)
    }
}

/// A store that records every object a write transaction made `gone`
/// while its lock was not held (the lock must be held over the write).
pub(crate) struct LockChecked<'a> {
    pub(crate) inner: &'a dyn crate::store::Store,
    pub(crate) locks: &'a CountingLocks,
    pub(crate) unlocked_gone: Mutex<Vec<ObjectId>>,
}

impl crate::store::Store for LockChecked<'_> {
    fn read(
        &self,
        f: &mut dyn FnMut(&dyn crate::store::StoreRead) -> crate::store::StoreResult<()>,
    ) -> crate::store::StoreResult<()> {
        self.inner.read(f)
    }

    fn write(
        &self,
        f: &mut dyn FnMut(&mut dyn StoreTx) -> crate::store::StoreResult<()>,
    ) -> crate::store::StoreResult<()> {
        let gone = |s: &dyn crate::store::Store| {
            store::read(s, |r| r.objects(None))
                .unwrap()
                .into_iter()
                .filter(|o| o.status == Status::Gone)
                .map(|o| o.id)
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = gone(self.inner);
        self.inner.write(f)?;
        for id in gone(self.inner).difference(&before) {
            if !self.locks.holds(*id) {
                self.unlocked_gone.lock().unwrap().push(*id);
            }
        }
        Ok(())
    }
}

/// Review R3-N1 and "Tests" item 5: `doctor --fix` with 300 pending
/// `gone` corrections holds at most one object lock at a time, marks all
/// 300, and holds each lock over the write that marks it.
#[test]
fn doctor_fix_marks_gone_one_lock_at_a_time_and_under_it() {
    let w = World::new();
    let ids: Vec<ObjectId> = (0..300)
        .map(|n| {
            w.insert(
                "file",
                serde_json::json!({ "path": format!("/w/f{n}") }),
                Status::Active,
            )
        })
        .collect();
    let locks = CountingLocks::default();
    let checked = LockChecked {
        inner: &w.store,
        locks: &locks,
        unlocked_gone: Mutex::new(Vec::new()),
    };
    let svc = Services {
        store: &checked,
        ..w.svc()
    };
    let ports = CleanPorts {
        locks: &locks,
        ..w.ports()
    };
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let req = DoctorCoreRequest {
        checks: crate::service::NO_CHECKS,
        scope: Scope::All,
        object: None,
        types: Vec::new(),
        fix: true,
        discover: false,
        evaluate: false,
        stale_after: DEFAULT_STALE_AFTER,
        forge: &forge,
        liveness: &live,
        warn: &|_| {},
        database: DatabaseCheck::new(
            "/db/brot.db",
            None,
            SchemaCheck {
                found: 4,
                latest: 4,
                state: SchemaState::Current,
            },
        ),
        clean: Some(&ports),
        assume_lost: None,
        reconcile: None,
    };
    svc.doctor_core(&human(), &req).unwrap();
    for id in &ids {
        assert_eq!(w.object(*id).status, Status::Gone, "{id}");
    }
    assert_eq!(locks.taken(), 300);
    assert_eq!(locks.max(), 1, "never more than one object lock at once");
    assert!(
        checked.unlocked_gone.lock().unwrap().is_empty(),
        "gone written without its lock: {:?}",
        checked.unlocked_gone.lock().unwrap()
    );
}

/// Review R3-N1: a lock that cannot be taken is reported as that error,
/// not blamed on another process.
#[test]
fn doctor_fix_names_a_lock_error_as_such() {
    let w = World::new();
    w.fs.write("/w/f", b"f");
    let id = w.register("file", "/w/f");
    w.fs.remove("/w/f");
    w.locks.fail(LockName::Object(id));
    let r = doctor(&w, true, None).unwrap();
    let check = r.objects.iter().find(|o| o.id == id).unwrap();
    assert!(
        check.notes.iter().any(|n| n.contains("cannot be taken")),
        "{check:?}"
    );
    assert!(
        !check
            .notes
            .iter()
            .any(|n| n.contains("another brot process")),
        "{check:?}"
    );
    assert_eq!(w.object(id).status, Status::Active);
}

/// Before R3-N1 restored: a deferred `gone` correction whose lock is held
/// elsewhere, or cannot be taken, still gets the rest of its correction in
/// the same run. A `blocked` object gone on disk, whose only blocker this
/// run evaluates as resolved, ends `active` (not `gone`, not `blocked`),
/// with the lock note and a `doctor-fix` action; never `gone` without its
/// lock.
#[test]
fn doctor_fix_still_corrects_a_busy_objects_blockers() {
    for held in [true, false] {
        let w = World::new();
        w.fs.write("/w/f", b"f");
        let id = w.register("file", "/w/f");
        let url = "https://github.com/o/x/pull/12";
        w.svc()
            .blocker_add(
                &human(),
                id,
                &crate::service::BlockerSpec::Checked {
                    condition: crate::model::ConditionKind::PrMergedOrClosed,
                    reference: url.to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap();
        assert_eq!(w.object(id).status, Status::Blocked);
        w.fs.remove("/w/f");
        let locks = CountingLocks::default();
        if held {
            locks.elsewhere(id);
        } else {
            locks.failing(id);
        }
        let checked = LockChecked {
            inner: &w.store,
            locks: &locks,
            unlocked_gone: Mutex::new(Vec::new()),
        };
        let svc = Services {
            store: &checked,
            ..w.svc()
        };
        let ports = CleanPorts {
            locks: &locks,
            ..w.ports()
        };
        let forge = FakeForge::new();
        forge.pr(url, crate::ports::PrState::Merged);
        let live = FakeLiveness::new();
        let req = DoctorCoreRequest {
            checks: crate::service::NO_CHECKS,
            scope: Scope::All,
            object: None,
            types: Vec::new(),
            fix: true,
            discover: false,
            evaluate: true,
            stale_after: DEFAULT_STALE_AFTER,
            forge: &forge,
            liveness: &live,
            warn: &|_| {},
            database: DatabaseCheck::new(
                "/db/brot.db",
                None,
                SchemaCheck {
                    found: 4,
                    latest: 4,
                    state: SchemaState::Current,
                },
            ),
            clean: Some(&ports),
            assume_lost: None,
            reconcile: None,
        };
        let r = svc.doctor_core(&human(), &req).unwrap();
        assert_eq!(w.object(id).status, Status::Active, "held {held}");
        let check = r.objects.iter().find(|o| o.id == id).unwrap();
        let want = if held {
            "another brot process holds its lock"
        } else {
            "its lock cannot be taken"
        };
        assert!(check.notes.iter().any(|n| n.contains(want)), "{check:?}");
        assert!(check.fixed, "{check:?}");
        assert!(
            !w.doctor_fix_actions(id).is_empty(),
            "a doctor-fix action for the blocker change"
        );
        assert!(checked.unlocked_gone.lock().unwrap().is_empty());
    }
}

#[test]
fn v16_doctor_confirms_pending_close_restores_migrated_restoring_and_assume_lost_respects_sibling()
{
    use crate::model::{
        CloseMetadata, CloseVerification, Intent, LedgerState, NewObject, ObjectPlanes,
        ObservedConfidence, ObservedState, QuarantineMarker, StatusUpdate,
    };

    // 1. `doctor --fix` confirms a live pending unverified close whose path is
    //    absent to `Status::Cleaned` (`Disposed`, `close.verified = Verified`).
    let w1 = World::new();
    let p_id = w1.insert("file", json!({"path": "/w/pending-doc"}), Status::Active);
    store::write(&w1.store, |tx| {
        tx.set_status(
            p_id,
            &StatusUpdate {
                status: Status::Active,
                reason: "auto-closed by hook (X201)".to_owned(),
                needs_validation: true,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some("2026-01-01T00:00:00Z".to_owned()),
                    ledger_state: LedgerState::None,
                },
            },
        )?;
        tx.set_close_metadata(
            p_id,
            &CloseMetadata {
                verified: Some(CloseVerification::Unverified),
                rule: Some("X201".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )
    })
    .unwrap();
    let rep = doctor(&w1, true, None).unwrap();
    assert!(rep.objects.iter().any(|o| o.id == p_id && o.fixed));
    let p_after = w1.object(p_id);
    assert_eq!(p_after.status, Status::Cleaned);
    assert_eq!(p_after.planes.ledger_state, LedgerState::Disposed);
    assert_eq!(p_after.planes.observed_state, ObservedState::Absent);
    assert_eq!(
        p_after.planes.observed_confidence,
        Some(ObservedConfidence::Verified)
    );
    assert_eq!(p_after.close.verified, Some(CloseVerification::Verified));
    assert!(!p_after.needs_validation);

    // 2. `--assume-lost` on a historical `Quarantined` object A whose payload
    //    is missing while live sibling B owns the exact same locator and B's
    //    file exists on disk must abandon A (`Unknown`/`Abandoned`/`Gone`)
    //    without colliding on `objects_live_locator`, leaving B untouched.
    let w2 = World::new();
    let hist_a = quarantined(&w2);
    let q_row = w2.live(hist_a).unwrap();
    w2.fs.remove(&q_row.quarantine_path);
    // Live sibling B owns the exact same locator `/w/job` and exists on disk.
    w2.fs.dir("/w/job").write("/w/job/live", b"live");
    let live_b = store::write(&w2.store, |tx| {
        tx.insert_object(&NewObject {
            type_key: "directory".to_owned(),
            subtype: None,
            locator_key: "directory:/w/job".to_owned(),
            locator_json: r#"{"path":"/w/job"}"#.to_owned(),
            status: Status::Active,
            status_reason: "recreated".to_owned(),
            needs_validation: false,
            now: "2026-01-02T00:00:00Z".to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })
    })
    .unwrap();
    let res = w2
        .assume(hist_a)
        .expect("--assume-lost must retire historical quarantined A despite live sibling B");
    assert_eq!(res.action, "assumed-lost");
    let a_after = w2.object(hist_a);
    assert_eq!(a_after.status, Status::Gone);
    assert_eq!(a_after.planes.ledger_state, LedgerState::Abandoned);
    assert_eq!(a_after.planes.observed_state, ObservedState::Unknown);
    assert!(w2.live(hist_a).is_none());
    let b_after = w2.object(live_b);
    assert_eq!(b_after.status, Status::Active);

    // 3. Migrated `LedgerState::Restoring` (`Status::Cleaning`, no claim row,
    //    held quarantine item with `restore_started_at`):
    //    (a) payload still in quarantine -> `doctor --fix` clears marker AND
    //        restores `LedgerState::Quarantined` (`Status::Quarantined`)
    //        without incrementing `lifetime`;
    //    (b) payload already moved back -> `doctor --fix` completes restore
    //        to `Status::Active`.
    let w3 = World::new();
    let r_clear = quarantined(&w3);
    let q_clear = w3.live(r_clear).unwrap();
    let lifetime_before = w3.object(r_clear).lifetime;
    store::write(&w3.store, |tx| {
        tx.set_quarantine_marker(
            q_clear.id,
            QuarantineMarker::RestoreStarted,
            Some("2026-01-02T00:00:00Z"),
        )?;
        tx.set_status(
            r_clear,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "restoring".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-02T00:00:00Z".to_owned(),
                now: "2026-01-02T00:00:00Z".to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            },
        )
    })
    .unwrap();
    let cleared = w3.fix(r_clear);
    assert_eq!(cleared.action, "restore-marker-cleared");
    let rc_after = w3.object(r_clear);
    assert_eq!(rc_after.status, Status::Quarantined);
    assert_eq!(rc_after.planes.ledger_state, LedgerState::Quarantined);
    assert_eq!(rc_after.lifetime, lifetime_before);
    assert!(w3.live(r_clear).unwrap().restore_started_at.is_none());

    let w4 = World::new();
    let r_done = quarantined(&w4);
    let q_done = w4.live(r_done).unwrap();
    w4.fs.remove(&q_done.quarantine_path);
    // Completed file rename leaves RecordOnly in quarantine AND the file restored at original_path.
    w4.fs.write(&q_done.original_path, b"x");
    store::write(&w4.store, |tx| {
        tx.set_quarantine_marker(
            q_done.id,
            QuarantineMarker::RestoreStarted,
            Some("2026-01-02T00:00:00Z"),
        )?;
        tx.set_status(
            r_done,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "restoring".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-02T00:00:00Z".to_owned(),
                now: "2026-01-02T00:00:00Z".to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            },
        )
    })
    .unwrap();
    let completed = w4.fix(r_done);
    assert_eq!(completed.action, "restore-completed");
    let rd_after = w4.object(r_done);
    assert_eq!(rd_after.status, Status::Active);
    assert_eq!(rd_after.planes.ledger_state, LedgerState::None);
    assert!(w4.live(r_done).is_none());

    // Fail-closed: RecordOnly with original_path absent MUST stay in `restoring`
    // and report `interrupted-restore` (never blindly complete).
    let w5 = World::new();
    let r_missing = quarantined(&w5);
    let q_missing = w5.live(r_missing).unwrap();
    w5.fs.remove(&q_missing.quarantine_path);
    store::write(&w5.store, |tx| {
        tx.set_quarantine_marker(
            q_missing.id,
            QuarantineMarker::RestoreStarted,
            Some("2026-01-02T00:00:00Z"),
        )?;
        tx.set_status(
            r_missing,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "restoring".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-02T00:00:00Z".to_owned(),
                now: "2026-01-02T00:00:00Z".to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            },
        )
    })
    .unwrap();
    let stuck = w5.fix(r_missing);
    assert_eq!(stuck.action, "interrupted-restore");
    let rm_after = w5.object(r_missing);
    assert_eq!(rm_after.status, Status::Cleaning);
    assert_eq!(rm_after.planes.ledger_state, LedgerState::Restoring);
    assert!(w5.live(r_missing).unwrap().restore_started_at.is_some());
}

/// ADR-0001 §2.2 item 5 & §2.3.3:
/// 1. Legacy `restoring -> quarantined` rollback executes the Step 3a post-hold
///    split once the live locator slot is freed, repointing post-hold inbound
///    `object-cleaned` blockers while leaving pre-hold blockers on `old_id`.
/// 2. `--assume-lost` starting from `Quarantined` ALWAYS ends `Abandoned`/`Gone`
///    even when a recreated file exists at `original_path`.
/// 3. `--assume-lost` on a `Quarantined` or `Restoring` worktree archive AND on
///    a standalone `backup_refs` restore (both present -> `active` and absent ->
///    `abandoned`) detaches held `backup_refs` onto dedicated historical
///    `disposed` `ObjectId`s (`quarantine_item_id = NULL`, `restore_started_at = NULL`,
///    `backup_ref_detached = true` logged) and `object restore <hist_id>` still
///    addresses the detached backup!
#[test]
fn l1b_rollback_post_hold_split_and_assume_lost_backup_detachment() {
    use crate::model::{
        BlockerKind, BlockerState, ConditionKind, NewBackupRef, NewBlocker, NoteRow, StatusUpdate,
    };

    // --- 1. Legacy `restoring -> quarantined` rollback runs Step 3a post-hold split ---
    let w1 = World::new();
    let old_id = quarantined(&w1);
    let q_row = w1.live(old_id).unwrap();
    let life_before = w1.object(old_id).lifetime;
    let now_post = "2026-12-20T01:00:00Z";
    let (pre_dep, post_dep) = store::write(&w1.store, |tx| {
        // Pre-hold dependent (must stay pointing at old_id).
        let pre_dep = tx.insert_object(&NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/pre-dep.txt".to_owned(),
            locator_json: r#"{"path":"/w/pre-dep.txt"}"#.to_owned(),
            status: Status::Blocked,
            needs_validation: false,
            status_reason: "1 open blocker(s)".to_owned(),
            now: "2020-01-01T00:00:00Z".to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        // Insert blocker WITHOUT post-hold BlockerAdd action so it is pre-hold.
        tx.insert_blocker(
            pre_dep,
            &NewBlocker {
                kind: BlockerKind::Checked,
                condition: Some(ConditionKind::ObjectCleaned),
                reference: Some(old_id.to_string()),
                text: None,
            },
            None,
            "2020-01-01T00:00:00Z",
        )?;

        // Simulate un-migrated legacy post-hold registration, note, and inbound blocker on old_id.
        let reg_id = tx.insert_registration(old_id, None, Source::Hook, "legacy-hook", now_post)?;
        let actor = w1.svc().actor(tx, &human(), now_post)?;
        w1.svc().log(
            tx,
            &actor,
            Action::Register,
            Some(old_id),
            &serde_json::json!({"registration": reg_id.to_string()}),
            now_post,
        )?;
        tx.insert_note(&NoteRow {
            object_id: old_id,
            session_id: None,
            body: "post-hold note".to_owned(),
            created_at: now_post.to_owned(),
        })?;
        let post_dep = tx.insert_object(&NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/post-dep.txt".to_owned(),
            locator_json: r#"{"path":"/w/post-dep.txt"}"#.to_owned(),
            status: Status::Blocked,
            needs_validation: false,
            status_reason: "1 open blocker(s)".to_owned(),
            now: now_post.to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        let post_bid = tx.insert_blocker(
            post_dep,
            &NewBlocker {
                kind: BlockerKind::Checked,
                condition: Some(ConditionKind::ObjectCleaned),
                reference: Some(old_id.to_string()),
                text: None,
            },
            None,
            now_post,
        )?;
        w1.svc().log(
            tx,
            &actor,
            Action::BlockerAdd,
            Some(post_dep),
            &serde_json::json!({"blocker": post_bid.to_string()}),
            now_post,
        )?;

        // Put old_id into `Restoring` with `restore_started_at` set (item still in quarantine,
        // original path absent -> rollback to Quarantined).
        tx.set_quarantine_marker(q_row.id, QuarantineMarker::RestoreStarted, Some(now_post))?;
        tx.set_status(
            old_id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "restoring".to_owned(),
                needs_validation: false,
                checked_at: now_post.to_owned(),
                now: now_post.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            },
        )?;
        Ok((pre_dep, post_dep))
    })
    .unwrap();

    let rb = w1.fix(old_id);
    assert_eq!(rb.action, "restore-marker-cleared");
    let old_after = w1.object(old_id);
    assert_eq!(old_after.status, Status::Quarantined);
    assert_eq!(old_after.planes.ledger_state, LedgerState::Quarantined);
    assert_eq!(
        old_after.lifetime, life_before,
        "rollback must not bump lifetime"
    );
    // A fresh live ObjectId was split off with the post-hold registration, note, and inbound blocker!
    let split_live = store::read(&w1.store, |r| {
        r.object_by_locator(&old_after.type_key, &old_after.locator_key)
    })
    .unwrap()
    .expect("post-hold split must create fresh live ObjectId");
    assert_ne!(split_live.id, old_id);
    assert_eq!(split_live.status, Status::Active);
    assert!(split_live.needs_validation);
    store::read(&w1.store, |r| {
        assert_eq!(r.notes(split_live.id)?.len(), 1);
        let pre_b = r.blockers(Some(pre_dep))?;
        assert_eq!(
            pre_b[0].reference.as_deref(),
            Some(old_id.to_string().as_str())
        );
        let post_b = r.blockers(Some(post_dep))?;
        assert_eq!(
            post_b[0].reference.as_deref(),
            Some(split_live.id.to_string().as_str()),
            "post-hold inbound blocker must repoint to split live ObjectId"
        );
        assert_eq!(post_b[0].state, BlockerState::Open);
        Ok(())
    })
    .unwrap();
    // Purging `old_id` unblocks `pre_dep` (Tri::True) while `post_dep` stays blocked
    // on `split_live.id` (Tri::False)!
    let confirm = |_: &str| Ok(true);
    let ids = [old_id];
    w1.svc()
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
            &w1.ports(),
        )
        .unwrap();
    store::read(&w1.store, |r| {
        assert_eq!(
            crate::service::evaluate::object_cleaned(r, Some(&old_id.to_string()))?,
            crate::types::Tri::True,
            "pre-hold dependent must unblock once historical quarantined old_id is purged"
        );
        assert_eq!(
            crate::service::evaluate::object_cleaned(r, Some(&split_live.id.to_string()))?,
            crate::types::Tri::False,
            "post-hold dependent must stay blocked on active split_live ObjectId"
        );
        Ok(())
    })
    .unwrap();

    // --- 2. `--assume-lost` from Quarantined with recreated file at original_path ---
    let w2 = World::new();
    let q2 = quarantined(&w2);
    let q2_row = w2.live(q2).unwrap();
    // Missing quarantine item -> HeldItemMissing (stuck), AND a recreated file sits at original_path!
    w2.fs.remove(&q2_row.quarantine_path);
    w2.fs.write(&q2_row.original_path, b"recreated-untracked");
    let al2 = w2.assume(q2).unwrap();
    assert_eq!(al2.action, "assumed-lost");
    let q2_after = w2.object(q2);
    assert_eq!(
        q2_after.planes.ledger_state,
        LedgerState::Abandoned,
        "assume-lost from Quarantined must ALWAYS end Abandoned even when original_path exists"
    );
    assert_eq!(q2_after.status, Status::Gone);
    assert_eq!(q2_after.planes.observed_state, ObservedState::Unknown);

    // --- 3. `--assume-lost` on Quarantined worktree archive detaches linked backup_refs ---
    let w3 = World::new();
    let wt_id = quarantined(&w3);
    let q3 = w3.live(wt_id).unwrap();
    w3.fs.remove(&q3.quarantine_path);
    let bref3 = store::write(&w3.store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: wt_id,
            quarantine_item_id: Some(q3.id),
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/1/1".to_owned(),
            sha: "3333333333333333333333333333333333333333".to_owned(),
            now: now_post.to_owned(),
        })
    })
    .unwrap();
    let al3 = w3.assume(wt_id).unwrap();
    assert_eq!(al3.action, "assumed-lost");
    assert_eq!(w3.object(wt_id).planes.ledger_state, LedgerState::Abandoned);
    store::read(&w3.store, |r| {
        assert!(
            r.backup_refs_for_object(wt_id, &[BackupRefState::Held])?
                .is_empty()
        );
        let moved = r.backup_ref(bref3)?.unwrap();
        assert_ne!(moved.object_id, wt_id);
        assert_eq!(moved.quarantine_item_id, None);
        assert_eq!(moved.restore_started_at, None);
        let hist = r.object(moved.object_id)?.unwrap();
        assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(hist.status, Status::Cleaned);
        let acts = r.actions(Some(wt_id))?;
        assert!(acts.iter().any(|a| {
            a.action == Action::DoctorFix && a.detail.contains("\"backup_ref_detached\":true")
        }));
        Ok(())
    })
    .unwrap();

    // --- 4. `--assume-lost` on standalone `backup_refs` restore (`Restoring`):
    //        BOTH present (-> Active) and absent (-> Abandoned) detach held backup_refs
    //        and `brot object restore <hist_id>` still addresses the detached backup! ---
    for branch_present in [true, false] {
        let w4 = World::new();
        let repo = "/r/.git";
        let branch_ref = "refs/heads/feat/lost-test";
        let backup_ref = "refs/brot/backup/1/1";
        let sha = "4444444444444444444444444444444444444444";
        let other_sha = "5555555555555555555555555555555555555555";
        w4.fs.dir(repo);
        let mut refs_set = std::collections::BTreeSet::new();
        if branch_present {
            refs_set.insert(branch_ref.to_owned());
        }
        w4.git.repo(crate::fakes::FakeRepo {
            common_dir: PathBuf::from(repo),
            refs: refs_set,
            ..crate::fakes::FakeRepo::default()
        });
        // Script `git for-each-ref` so `refs::read_ref` sees `Partial` (divergent or missing backup)
        // when normal recovery runs:
        // - If branch_present: target points to `other_sha` (!= sha) -> Partial (`InterruptedRestore`)
        // - If !branch_present: target absent & backup points to `other_sha` -> Partial (`InterruptedRestore`)
        if branch_present {
            w4.git_run.on(
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    branch_ref,
                ],
                GitOutput::ok(format!("{branch_ref} {other_sha}\n")),
            );
        } else {
            w4.git_run.on(
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    branch_ref,
                ],
                GitOutput::ok(""),
            );
            w4.git_run.on(
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    backup_ref,
                ],
                GitOutput::ok(format!("{backup_ref} {other_sha}\n")),
            );
        }
        let (bid, bref_id) = store::write(&w4.store, |tx| {
            let bid = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: format!("branch:{branch_ref}?repo={repo}"),
                locator_json: serde_json::json!({"repo": repo, "ref": branch_ref}).to_string(),
                status: Status::Cleaning,
                needs_validation: false,
                status_reason: "restoring from backup ref".to_owned(),
                now: now_post.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            })?;
            let bref_id = tx.insert_backup_ref(&NewBackupRef {
                object_id: bid,
                quarantine_item_id: None,
                repo_common_dir: repo.to_owned(),
                ref_name: backup_ref.to_owned(),
                sha: sha.to_owned(),
                now: now_post.to_owned(),
            })?;
            tx.set_backup_ref_restore_started(bref_id, Some(now_post))?;
            Ok((bid, bref_id))
        })
        .unwrap();

        let al4 = w4.assume(bid).unwrap();
        assert_eq!(al4.action, "assumed-lost", "present={branch_present}");
        let after = w4.object(bid);
        if branch_present {
            assert_eq!(after.status, Status::Active);
            assert_eq!(after.planes.ledger_state, LedgerState::None);
            assert!(after.needs_validation);
        } else {
            assert_eq!(after.status, Status::Gone);
            assert_eq!(after.planes.ledger_state, LedgerState::Abandoned);
        }
        let hist_id = store::read(&w4.store, |r| {
            assert!(
                r.backup_refs_for_object(bid, &[BackupRefState::Held])?
                    .is_empty(),
                "original object must have zero held backup_refs after assume-lost"
            );
            let moved = r.backup_ref(bref_id)?.unwrap();
            assert_ne!(moved.object_id, bid);
            assert_eq!(moved.restore_started_at, None);
            assert_eq!(moved.quarantine_item_id, None);
            let hist = r.object(moved.object_id)?.unwrap();
            assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);
            Ok(hist.id)
        })
        .unwrap();

        // When !branch_present (locator slot is free), `object restore <hist_id>`
        // addresses the detached backup directly (fails only on our scripted SHA mismatch
        // rather than BROT301 "nothing held", proving hist_id owns the restorable backup!).
        // When branch_present (original bid is live), `object restore <hist_id>`
        // refuses BROT507 naming `bid`!
        let restore_err = w4
            .svc()
            .object_restore(&human(), hist_id, &w4.ports())
            .unwrap_err();
        if branch_present {
            assert_eq!(restore_err.code, ErrorCode::TargetMoved);
            assert!(
                restore_err.message.contains(&bid.to_string()),
                "must name occupying live object: {restore_err:?}"
            );
        } else {
            assert_eq!(
                restore_err.code,
                ErrorCode::TargetChanged,
                "hist_id must address the detached backup (not BROT301): {restore_err:?}"
            );
            assert!(restore_err.message.contains(backup_ref), "{restore_err:?}");
        }
    }
}

/// CF-4 path 3 (`R1-ADVERSARIAL` Claude finding): when `doctor --fix`
/// (`Act::FinishHeldPurge`) finishes an interrupted purge (`destroy_started_at`
/// set) and deleting a linked Git backup ref fails, surviving held
/// `backup_refs` are detached onto a historical `disposed` ObjectId
/// (`quarantine_item_id = NULL`) so `db export -> db import` passes
/// `validate_v16_semantic_integrity`.
#[test]
fn r1_cf4_finish_held_purge_partial_backup_ref_failure_detaches_for_db_roundtrip() {
    let w = World::new();
    let now = format_ts(w.clock.now());
    let repo = "/repo/.git";
    let backup_ref = "refs/brot/backup/1/1";
    let sha = "1111111111111111111111111111111111111111";

    w.fs.dir(repo);
    w.fs.write("/w/interrupted.txt", b"hello\n");
    let obj_id = w.register("file", "/w/interrupted.txt");
    w.clean(obj_id, DeleteMode::Quarantine).unwrap();
    let q_row = store::read(&w.store, |r| r.live_quarantine_item(obj_id))
        .unwrap()
        .expect("held quarantine row");
    let bid = store::write(&w.store, |tx| {
        tx.set_quarantine_marker(q_row.id, QuarantineMarker::DestroyStarted, Some(&now))?;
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

    // Script `for-each-ref` to report a moved SHA so `delete_backup_ref_in_git` fails.
    w.git_run.on(
        &["for-each-ref"],
        GitOutput {
            end: GitEnd::Exit(0),
            stdout: format!("{backup_ref} 3333333333333333333333333333333333333333\n").into_bytes(),
            stderr: Vec::new(),
        },
    );

    let rec = w.fix(obj_id);
    assert_eq!(rec.action, "purge-finished", "{rec:?}");
    assert!(
        rec.notes.iter().any(|n| n.contains("was not deleted")),
        "{rec:?}"
    );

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

/// R1-ADVERSARIAL: `--assume-lost` transitioning a pending-unverified-close row
/// to `LedgerState::Abandoned` (`Status::Gone`) must clear stale `close_verified
/// = 'unverified'` metadata so `db prune` does not permanently skip it.
#[test]
fn r1_assume_lost_clears_stale_unverified_close_metadata_so_db_prune_succeeds() {
    let w = World::new();
    let id = quarantined(&w);
    let q_row = w.live(id).unwrap();
    // Remove the held quarantine payload so normal recovery reports
    // `held-item-missing` and requires `--assume-lost`.
    w.fs.remove(&q_row.quarantine_path);
    store::write(&w.store, |tx| {
        tx.set_close_metadata(
            id,
            &CloseMetadata {
                verified: Some(crate::model::CloseVerification::Unverified),
                rule: Some("X101".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )
    })
    .unwrap();

    let rec = w.assume(id).unwrap();
    assert_eq!(rec.action, "assumed-lost");
    let after = w.object(id);
    assert_eq!(after.status, Status::Gone);
    assert_eq!(after.planes.ledger_state, LedgerState::Abandoned);
    assert!(
        after.close.is_empty(),
        "abandoned row must not retain stale close_verified='unverified'"
    );

    let files = crate::fakes::FakeDumpFiles::default();
    let prune = w
        .svc()
        .db_prune(
            &human(),
            &crate::service::PruneRequest {
                cutoff: "2099-01-01T00:00:00Z".parse().unwrap(),
                dry_run: false,
                yes: true,
            },
            &files,
        )
        .unwrap();
    assert_eq!(
        prune.objects.len(),
        1,
        "abandoned row must be prunable: {prune:?}"
    );
}
