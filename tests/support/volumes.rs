//! Second-volume fixtures for the P05 quarantine tests: a disk image on
//! macOS, a tmpfs on Linux (design §9.5). Lane B owns it.
//!
//! Also [`Real`], the quarantine world on the real filesystem adapter
//! (`SystemFsAt`, `SystemMounts`) and a real SQLite store, with the core
//! fakes for locks, signals and checkpoints; it plays step 10 with the
//! store primitives, as the pipeline would, so restore and purge can be
//! tested before the pipeline exists.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use bitrot_sanitation::adapters::SystemFs;
use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation::mounts::SystemMounts;
use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation::trash::MacTrash;
use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::clean::walk::{MountTable, walk};
use bitrot_sanitation_core::clean::{
    CleanEnv, CleanOutcome, End, ExecFailure, PhaseMarker, TypeCheck,
};
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::error::ErrorCode;
use bitrot_sanitation_core::fakes::{
    FakeCheckpoints, FakeForgeEffects, FakeGit, FakeGitRun, FakeLocks, FakeSignals, FixedClock,
    FixedTokens,
};
use bitrot_sanitation_core::model::{
    Action, ActionRow, NewQuarantineItem, ObjectId, QuarantineItemId, QuarantineMarker,
    QuarantineRow, QuarantineState, Source, Status, StatusUpdate, format_ts,
};
use bitrot_sanitation_core::ports::{CleanPorts, Clock, OpenDir, Ports, TrashPort};
use bitrot_sanitation_core::service::{HostFacts, RegisterRequest, Services};
use bitrot_sanitation_core::store;
use bitrot_sanitation_core::types::{
    CheckPorts, ClaimedItem, ExecCx, ExecHost, ObjectView, PlanPorts, RawLocator, TypeRegistry,
    builtin_registry,
};

/// A second volume under the test's own directory: an 8 MB APFS disk
/// image attached at `<dir>/mnt` on macOS (no `sudo`), a folder of
/// `/dev/shm` on Linux. Dropping it detaches the image (forced) and
/// removes everything, so a failing test leaves nothing mounted.
pub struct SecondVolume {
    /// The volume's root, `realpath`-resolved.
    pub root: PathBuf,
    #[cfg(target_os = "macos")]
    image: PathBuf,
}

impl SecondVolume {
    /// A fresh volume; `None` when the platform has none to offer.
    #[must_use]
    pub fn new(dir: &Path) -> Option<Self> {
        Self::make(dir)
    }

    #[cfg(target_os = "macos")]
    fn make(dir: &Path) -> Option<Self> {
        let image = dir.join("vol.dmg");
        let mnt = dir.join("mnt");
        std::fs::create_dir_all(&mnt).expect("create the mount point");
        let _lock = hdiutil::lock();
        hdiutil::detach_leftovers();
        let name = hdiutil::volume_name();
        hdiutil::run(
            &image,
            Command::new("hdiutil")
                .args([
                    "create", "-quiet", "-size", "8m", "-fs", "APFS", "-volname", &name, "-o",
                ])
                .arg(&image),
        );
        let mut v = Self {
            root: mnt.clone(),
            image,
        };
        hdiutil::run(
            &v.image,
            Command::new("hdiutil")
                .args(["attach", "-quiet", "-nobrowse", "-noverify", "-mountpoint"])
                .arg(&mnt)
                .arg(&v.image),
        );
        v.root = std::fs::canonicalize(&mnt).expect("canonicalize the mount point");
        Some(v)
    }

    #[cfg(target_os = "linux")]
    fn make(_dir: &Path) -> Option<Self> {
        let shm = Path::new("/dev/shm");
        if !shm.is_dir() {
            return None;
        }
        let root = shm.join(format!(
            "brot-quarantine-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&root).ok()?;
        Some(Self { root })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn make(_dir: &Path) -> Option<Self> {
        None
    }
}

impl Drop for SecondVolume {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force", "-quiet"])
                .arg(&self.root)
                .status();
            let _ = std::fs::remove_file(&self.image);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = Command::new("chmod")
                .arg("-R")
                .arg("u+rwx")
                .arg(&self.root)
                .status();
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Every `hdiutil` call of the fixture: one lock across processes and
/// worktrees, a unique volume name, a time limit per call, and the
/// detach of images an earlier killed run left attached.
#[cfg(target_os = "macos")]
mod hdiutil {
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    /// How long one `hdiutil` call may take.
    const LIMIT: Duration = Duration::from_secs(60);

    /// The advisory lock every `hdiutil` call of the fixture holds, at a
    /// fixed path outside any worktree.
    pub(super) fn lock() -> File {
        let path = std::env::temp_dir().join("brot-test-hdiutil.lock");
        let f = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .expect("open the hdiutil lock");
        f.lock().expect("take the hdiutil lock");
        f
    }

    /// `brotq-<pid>-<n>`: no two images share a volume name.
    pub(super) fn volume_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            "brotq-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Run one `hdiutil` call under the time limit; a failure or a
    /// timeout fails the test, naming the image.
    pub(super) fn run(image: &Path, cmd: &mut Command) {
        match bounded(cmd) {
            Ok(true) => {}
            Ok(false) => panic!("hdiutil failed for {}: {cmd:?}", image.display()),
            Err(why) => panic!("hdiutil for {}: {why}: {cmd:?}", image.display()),
        }
    }

    fn bounded(cmd: &mut Command) -> Result<bool, String> {
        use std::os::unix::process::CommandExt;
        // Its own process group, so the time limit kills hdiutil and every
        // child it started in that group.
        let mut child = cmd
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot start: {e}"))?;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(status.success());
            }
            if start.elapsed() > LIMIT {
                if let Some(pid) = i32::try_from(child.id())
                    .ok()
                    .and_then(rustix::process::Pid::from_raw)
                {
                    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
                }
                let _ = child.wait();
                if let Some(name) = volume_of(cmd) {
                    kill_formatters(|n| n == name);
                }
                return Err(format!("killed after {} s", LIMIT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The `-volname` of an `hdiutil create` call.
    fn volume_of(cmd: &Command) -> Option<String> {
        let args: Vec<_> = cmd.get_args().collect();
        let i = args.iter().position(|a| *a == "-volname")?;
        args.get(i + 1)?.to_str().map(str::to_owned)
    }

    /// Whether `name` is one of this fixture's volume names whose run is
    /// over: the old fixed name `brotq`, or `brotq-<pid>-<n>` with a dead
    /// `<pid>`.
    fn stale_name(name: &str) -> bool {
        if name == "brotq" {
            return true;
        }
        let Some(rest) = name.strip_prefix("brotq-") else {
            return false;
        };
        let mut parts = rest.split('-');
        match (
            parts.next().and_then(|p| p.parse::<i32>().ok()),
            parts.next(),
            parts.next(),
        ) {
            (Some(pid), Some(n), None) if n.bytes().all(|b| b.is_ascii_digit()) => !alive(pid),
            _ => false,
        }
    }

    /// Kill every `newfs_apfs -i -v <name> …` whose `<name>` passes
    /// `ours`, and a `diskimages-helper` parent of one. Observed on macOS
    /// 27.2: after a group kill of `hdiutil create`, `newfs_apfs` survives
    /// in its own process group with launchd (PID 1) as its parent, and no
    /// helper remains; older releases left a `diskimages-helper` between
    /// them; when only the test was killed, the orphaned `hdiutil create`
    /// (parent launchd) is its parent and is killed with it. Nothing else
    /// is touched: the command must be `newfs_apfs`
    /// with `-v` and a name of this fixture.
    fn kill_formatters(ours: impl Fn(&str) -> bool) {
        let Ok(out) = Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let procs: Vec<(i32, i32, &str)> = text
            .lines()
            .filter_map(|l| {
                let l = l.trim_start();
                let (pid, rest) = l.split_once(char::is_whitespace)?;
                let rest = rest.trim_start();
                let (ppid, cmd) = rest.split_once(char::is_whitespace)?;
                Some((pid.parse().ok()?, ppid.parse().ok()?, cmd.trim_start()))
            })
            .collect();
        for &(pid, ppid, cmd) in &procs {
            let words: Vec<&str> = cmd.split_whitespace().collect();
            if !words.first().is_some_and(|w| w.ends_with("/newfs_apfs")) {
                continue;
            }
            let Some(name) = words
                .iter()
                .position(|w| *w == "-v")
                .and_then(|i| words.get(i + 1))
            else {
                continue;
            };
            if !ours(name) {
                continue;
            }
            let helper = procs.iter().find(|(p, pp, c)| {
                *p == ppid
                    && *pp == 1
                    && (c.contains("diskimages-helper") || c.contains("hdiutil create"))
            });
            if ppid != 1 && helper.is_none() {
                continue;
            }
            eprintln!("killing an orphaned format of {name} (newfs_apfs {pid})");
            kill(pid);
            if let Some((h, _, _)) = helper {
                kill(*h);
            }
        }
    }

    fn kill(pid: i32) {
        if let Some(p) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
    }

    /// Detach the image at `image` (mounted at `mnt`), forced.
    pub(super) fn detach(image: &Path, mnt: &Path) {
        let _ = bounded(
            Command::new("hdiutil")
                .args(["detach", "-force", "-quiet"])
                .arg(mnt),
        );
        let _ = image;
    }

    /// Whether `image` is an image of this fixture: `vol.dmg` in a
    /// `q-*` test directory under `target/tmp/sandbox/` of a brot
    /// worktree.
    fn ours(image: &Path) -> bool {
        let dir = image.parent();
        image.file_name().is_some_and(|n| n == "vol.dmg")
            && dir
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("q-"))
            && dir
                .and_then(Path::parent)
                .is_some_and(|p| p.ends_with("target/tmp/sandbox"))
            && image
                .to_str()
                .is_some_and(|s| s.contains("/bitrot-sanitation"))
    }

    /// The process that made the test directory `q-<label>-<pid>-<n>-<ts>`.
    fn maker(image: &Path) -> Option<i32> {
        let name = image.parent()?.file_name()?.to_str()?;
        let parts: Vec<&str> = name.rsplitn(4, '-').collect();
        parts.get(2)?.parse().ok()
    }

    fn alive(pid: i32) -> bool {
        rustix::process::Pid::from_raw(pid)
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }

    /// Detach every image of this fixture whose maker process is gone (a
    /// killed run): recognized by its image path, never by device alone.
    pub(super) fn detach_leftovers() {
        kill_formatters(stale_name);
        let Ok(out) = Command::new("hdiutil").arg("info").output() else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for block in text.split("================================================") {
            let Some(image) = block
                .lines()
                .find_map(|l| l.strip_prefix("image-path"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, p)| PathBuf::from(p.trim()))
            else {
                continue;
            };
            if !ours(&image) || maker(&image).is_none_or(alive) {
                continue;
            }
            let device = block
                .lines()
                .find(|l| l.starts_with("/dev/disk"))
                .and_then(|l| l.split_whitespace().next());
            if let Some(dev) = device {
                eprintln!("detaching {} left by a killed run ({dev})", image.display());
                let _ = bounded(Command::new("hdiutil").args(["detach", "-force", "-quiet", dev]));
            }
        }
    }
}

/// The quarantine world on the real filesystem.
pub struct Real {
    /// The test's directory; the database lives in `<dir>/db/`.
    pub dir: PathBuf,
    /// The store.
    pub store: SqliteStore,
    /// The real handle-relative filesystem.
    pub fs: SystemFsAt,
    /// Locks (lane D's `FileLocks` is not used here).
    pub locks: FakeLocks,
    /// Signals.
    pub signals: FakeSignals,
    /// Checkpoints.
    pub checkpoints: FakeCheckpoints,
    /// What the facade resolves.
    pub env: CleanEnv,
    sysfs: SystemFs,
    git: FakeGit,
    git_run: FakeGitRun,
    forge: FakeForgeEffects,
    mounts: SystemMounts,
    trash: MacTrash,
    tokens: FixedTokens,
    clock: FixedClock,
    host: HostFacts,
    types: TypeRegistry,
    hooks: Mutex<Vec<(bitrot_sanitation_core::clean::Checkpoint, Box<Hook>)>>,
}

type Hook = dyn Fn() + Send;

/// A human caller.
#[must_use]
pub fn human() -> Caller {
    Caller {
        session: None,
        source: Source::Human,
    }
}

impl Real {
    /// A world whose database is `<dir>/db/brot.db`.
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        let db_dir = dir.join("db");
        std::fs::create_dir_all(&db_dir).expect("db dir");
        Self {
            dir: dir.to_path_buf(),
            store: SqliteStore::open(&db_dir.join("brot.db")).expect("open store"),
            fs: SystemFsAt::new(),
            locks: FakeLocks::new(),
            signals: FakeSignals::new(),
            checkpoints: FakeCheckpoints::new(),
            env: CleanEnv {
                db_file: db_dir.join("brot.db"),
                db_dir,
                uid: nix_uid(),
                home: dir.to_path_buf(),
                data_dir: dir.join("data"),
                config_paths: Vec::new(),
            },
            sysfs: SystemFs,
            git: FakeGit::new(),
            git_run: FakeGitRun::new(),
            forge: FakeForgeEffects::new(),
            mounts: SystemMounts,
            trash: MacTrash,
            tokens: FixedTokens::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "h".into(),
                os_user: "u".into(),
                brot_version: "0.5.0".into(),
            },
            types: builtin_registry(),
            hooks: Mutex::new(Vec::new()),
        }
    }

    /// The services.
    #[must_use]
    pub fn svc(&self) -> Services<'_> {
        Services {
            store: &self.store,
            types: &self.types,
            ports: Ports {
                fs: &self.sysfs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        }
    }

    /// The clean ports.
    #[must_use]
    pub fn ports(&self) -> CleanPorts<'_> {
        CleanPorts {
            at: &self.fs,
            fs: &self.fs,
            mounts: &self.mounts,
            git: &self.git_run,
            forge: &self.forge,
            trash: &self.trash,
            locks: &self.locks,
            signals: &self.signals,
            tokens: &self.tokens,
            checkpoints: &self.checkpoints,
            digest: &bitrot_sanitation::adapters::SystemDigest,
            env: &self.env,
        }
    }

    /// Run `f` when the capture reaches `at`.
    pub fn on(&self, at: bitrot_sanitation_core::clean::Checkpoint, f: impl Fn() + Send + 'static) {
        self.hooks.lock().expect("hooks").push((at, Box::new(f)));
    }

    /// Register `path` as `type_key`.
    pub fn register(&self, type_key: &str, path: &Path) -> ObjectId {
        self.svc()
            .register(
                &human(),
                &RegisterRequest {
                    type_key: type_key.into(),
                    raw: RawLocator::new(path.to_str().expect("utf-8"), "/"),
                    origin: "test".into(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .expect("register")
            .object
            .id
    }

    /// The object's live row.
    #[must_use]
    pub fn live(&self, id: ObjectId) -> Option<QuarantineRow> {
        store::read(&self.store, |r| r.live_quarantine_item(id)).expect("read")
    }

    /// The object's status.
    #[must_use]
    pub fn status(&self, id: ObjectId) -> Status {
        store::read(&self.store, |r| r.object(id))
            .expect("read")
            .expect("object")
            .status
    }

    /// Step 10 for one object with the store primitives: plan, a `pending`
    /// row, `execute`, then `held` + `quarantined` or `purged` + `cleaned`
    /// (or `abandoned` and back to `active`).
    pub fn clean(
        &self,
        path: &Path,
        type_key: &str,
        mode: DeleteMode,
    ) -> (ObjectId, Result<CleanOutcome, ExecFailure>) {
        let id = self.register(type_key, path);
        let t = self.types.get(type_key).expect("type");
        let loc = t
            .canonicalize(
                &RawLocator::new(path.to_str().expect("utf-8"), "/"),
                &self.svc().ports,
            )
            .expect("canonicalize");
        let mid = store::read(&self.store, |r| r.machine_id()).expect("machine id");
        let plan = t
            .plan_clean(
                &ObjectView {
                    id,
                    locator: &loc,
                    stored: Status::Active,
                    commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                mode,
                &PlanPorts {
                    check: CheckPorts {
                        local: self.svc().ports,
                        at: &self.fs,
                        mounts: &self.mounts,
                        git: &self.git_run,
                        forge: &self.forge,
                        check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
                        delete_mode: Some(mode),
                        env: &self.env,
                    },
                    forge: &self.forge,
                    machine_id: &mid,
                },
            )
            .expect("plan");
        let table = MountTable::read(&self.mounts);
        let manifests: Vec<_> = plan
            .roots
            .iter()
            .map(|r| {
                let parent =
                    OpenDir::open(&self.fs, r.path.parent().expect("parent")).expect("open parent");
                (
                    r.path.clone(),
                    Some(walk(&self.fs, &parent, &r.path, &table).expect("walk")),
                )
            })
            .collect();
        let token = format!("{:032x}", id.0 + 4242);
        let now = format_ts(self.clock.now());
        let n = (mode != DeleteMode::Trash).then(|| {
            store::write(&self.store, |tx| {
                tx.insert_quarantine_item(&NewQuarantineItem {
                    object_id: id,
                    original_path: path.to_string_lossy().into_owned(),
                    quarantine_path: plan.captures[0]
                        .item_path_placeholder(id)
                        .to_string_lossy()
                        .into_owned(),
                    attempt_token: token.clone(),
                    now: now.clone(),
                })
            })
            .expect("pending row")
        });
        let host = PrimHost { w: self, n };
        let ports = self.ports();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: id,
            type_key,
            item: n.map(|n| ClaimedItem {
                id: n,
                attempt_token: &token,
            }),
            clock: &self.clock,
            brot_version: "0.5.0",
            manifests: &manifests,
        };
        let out = t.execute(
            &bitrot_sanitation_core::fakes::approve_plan_for_test(plan.clone(), &[]),
            &cx,
        );
        let now = format_ts(self.clock.now());
        store::write(&self.store, |tx| {
            let (row_state, status) = match &out {
                Ok(o) => match o.end {
                    Some(End::Quarantined) => (Some(QuarantineState::Held), Status::Quarantined),
                    Some(End::Purged) => (Some(QuarantineState::Purged), Status::Cleaned),
                    _ => (None, Status::Cleaned),
                },
                Err(f) if f.keep_claim => return Ok(()),
                Err(_) => (Some(QuarantineState::Abandoned), Status::Active),
            };
            if let (Some(s), Some(n)) = (row_state, n) {
                tx.set_quarantine_state(n, s, &now)?;
            }
            // `finish_tx` appends the `clean` action in the same
            // transaction; the purge's revival rule reads it as the hold's
            // watermark.
            let machine_id = tx.machine_id()?;
            tx.append_action(&ActionRow {
                id: None,
                ts: now.clone(),
                action: Action::Clean,
                object_id: Some(id),
                session_id: None,
                harness: None,
                trust: Source::Human,
                hostname: "h".into(),
                machine_id,
                os_user: "u".into(),
                brot_version: "0.5.0".into(),
                detail: "{}".into(),
            })?;
            tx.set_status(
                id,
                &StatusUpdate {
                    status,
                    reason: "test".into(),
                    needs_validation: false,
                    checked_at: now.clone(),
                    now: now.clone(),
                    planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                        status, &now,
                    ),
                },
            )
        })
        .expect("finish");
        (id, out)
    }

    /// Whether the Trash is offered here.
    #[must_use]
    pub fn trash_supported(&self) -> bool {
        self.trash.supported()
    }
}

fn nix_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

struct PrimHost<'w> {
    w: &'w Real,
    n: Option<QuarantineItemId>,
}

impl ExecHost for PrimHost<'_> {
    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        let now = format_ts(self.w.clock.now());
        let Some(n) = self.n else { return Ok(()) };
        let m = match marker {
            PhaseMarker::Verified => QuarantineMarker::Verified,
            PhaseMarker::DestroyStarted => QuarantineMarker::DestroyStarted,
            PhaseMarker::EffectStarted => return Ok(()),
        };
        store::write(&self.w.store, |tx| {
            tx.set_quarantine_marker(n, m, Some(&now))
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
        bitrot_sanitation_core::ports::SignalPort::pending(&self.w.signals)
    }

    fn checkpoint(&self, at: bitrot_sanitation_core::clean::Checkpoint) {
        for (c, f) in self.w.hooks.lock().expect("hooks").iter() {
            if *c == at {
                f();
            }
        }
    }
}

/// `quarantine purge <ids>` (or by age with no IDs, window zero) with
/// consent given.
pub fn purge(w: &Real, ids: &[ObjectId]) -> bitrot_sanitation_core::service::PurgeReport {
    let confirm = |_: &str| Ok(true);
    w.svc()
        .quarantine_purge(
            &human(),
            &bitrot_sanitation_core::service::PurgeRequest {
                older_than: Some(jiff::SignedDuration::ZERO),
                dry_run: false,
                yes: true,
                no_input: true,
                stdin_tty: false,
                ids,
                retention: jiff::SignedDuration::from_hours(24 * 14),
                max_size_bytes: None,
                confirm: &confirm,
            },
            &w.ports(),
        )
        .expect("purge")
}

/// `object restore`.
///
/// # Errors
/// The service's refusal.
pub fn restore(
    w: &Real,
    id: ObjectId,
) -> Result<bitrot_sanitation_core::service::Restored, BrotError> {
    w.svc().object_restore(&human(), id, &w.ports())
}
