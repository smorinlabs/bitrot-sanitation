//! Real-git fixtures and a type-level clean runner for lane C2's tests
//! (`clean_worktree.rs`, `clean_worktree_removal.rs`,
//! `contract_real_git.rs`). Every repository lives under
//! `support::temp_dir(..)`, every remote is a local bare repository, and
//! nothing reaches the network.
#![allow(dead_code, reason = "each test crate uses a different subset")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

use bitrot_sanitation::adapters::{GitCli, SystemFs};
use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation::git_run::GitRunner;
use bitrot_sanitation::mounts::SystemMounts;
use bitrot_sanitation_core::clean::{
    ApprovedPlan, Checkpoint, CleanEnv, CleanOutcome, CleanPlan, ExecFailure, PhaseMarker,
    RefusalKey, TypeCheck,
};
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::fakes::{
    FakeCheckpoints, FakeForgeEffects, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
};
use bitrot_sanitation_core::model::{ObjectId, Status};
use bitrot_sanitation_core::ports::{CleanPorts, Ports};
use bitrot_sanitation_core::types::{
    CheckPorts, ExecCx, ExecHost, Locator, ObjectType, ObjectView, PlanPorts, RawLocator,
    WorktreeType,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Prints `git --version` when the test it guards fails (the fixtures
/// were observed on Apple git 2.54.0 only).
pub struct GitVersionOnFailure;

impl Drop for GitVersionOnFailure {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let v = Command::new("git").arg("--version").output();
            eprintln!(
                "git --version: {}",
                v.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                    .unwrap_or_else(|e| e.to_string())
            );
        }
    }
}

/// A fixture git command: no global or system configuration, a fixed
/// identity, no repository variables inherited.
pub fn git_cmd(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.args([
        "-c",
        "user.name=brot-test",
        "-c",
        "user.email=brot@example.invalid",
        "-c",
        "init.defaultBranch=main",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "advice.detachedHead=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ])
    .current_dir(dir);
    for v in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        c.env_remove(v);
    }
    c.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C");
    c
}

/// Run git in `dir`; it must succeed. Returns stdout, trimmed.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_try(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Run git in `dir` and return what happened.
pub fn git_try(dir: &Path, args: &[&str]) -> Output {
    git_cmd(dir).args(args).output().expect("git runs")
}

/// Write `content` to `dir/name`, creating parents.
pub fn write(dir: &Path, name: &str, content: &str) {
    let p = dir.join(name);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(p, content).expect("write file");
}

/// Commit everything in `dir` with `msg`; returns the new HEAD.
pub fn commit_all(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A primary clone of a local bare remote, with one pushed commit on
/// `main`.
pub struct Repo {
    /// The temp directory holding everything.
    pub root: PathBuf,
    /// The bare remote.
    pub origin: PathBuf,
    /// The primary checkout.
    pub main: PathBuf,
    _root_guard: std::sync::Arc<crate::support::TempDirGuard>,
}

impl Repo {
    /// A fresh fixture (copied from an immutable template and retargeted to
    /// its own copied bare `origin.git` to avoid 6 git spawns per test).
    pub fn new(label: &str) -> Self {
        const PLACEHOLDER: &str = "__BROT_TEMPLATE_ORIGIN_URL__";
        let template = crate::support::acquire_template_dir("wts-repo-v1", |staging| {
            git(staging, &["init", "-q", "--bare", "origin.git"]);
            git(staging, &["clone", "-q", "origin.git", "main"]);
            let main = staging.join("main");
            write(&main, "a.txt", "a\n");
            write(&main, ".gitignore", ".env\nbuild/\n");
            commit_all(&main, "base");
            git(&main, &["push", "-q", "origin", "main"]);
            git(&main, &["remote", "set-url", "origin", PLACEHOLDER]);
        });
        let root = bitrot_sanitation_test_support_temp_dir(label);
        let origin = root.join("origin.git");
        let main = root.join("main");
        crate::support::copy_dir_all(&template.join("origin.git"), &origin);
        crate::support::copy_dir_all(&template.join("main"), &main);
        crate::support::retarget_git_config_placeholder(
            &main.join(".git/config"),
            PLACEHOLDER,
            origin.to_str().expect("utf-8 origin"),
        );
        let guard = std::sync::Arc::new(crate::support::TempDirGuard::new(root.clone()));
        Self {
            root,
            origin,
            main,
            _root_guard: guard,
        }
    }

    /// The common git directory.
    pub fn common(&self) -> PathBuf {
        self.main.join(".git")
    }

    /// A linked worktree `<root>/<name>` on a new branch `<name>`, with
    /// one commit pushed with an upstream: clean and pushed.
    pub fn worktree(&self, name: &str) -> PathBuf {
        let wt = self.root.join(name);
        git(
            &self.main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                wt.to_str().expect("utf-8"),
            ],
        );
        write(&wt, &format!("{name}.txt"), "work\n");
        commit_all(&wt, name);
        git(&wt, &["push", "-q", "-u", "origin", name]);
        // P36 Q2 (Pushed != Done): a cleanable worktree fixture is merged into `main`.
        git(
            &self.main,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                &format!("merge {name}"),
                name,
            ],
        );
        git(&self.main, &["push", "-q", "origin", "main"]);
        wt
    }

    /// A bare remote `<root>/<name>.git` with one commit on `main`, for a
    /// submodule.
    pub fn sub_remote(&self, name: &str) -> PathBuf {
        let bare = self.root.join(format!("{name}.git"));
        git(
            &self.root,
            &["init", "-q", "--bare", &format!("{name}.git")],
        );
        let src = self.root.join(format!("{name}-src"));
        git(
            &self.root,
            &[
                "clone",
                "-q",
                &format!("{name}.git"),
                &format!("{name}-src"),
            ],
        );
        write(&src, "s.txt", "s\n");
        commit_all(&src, "sub base");
        git(&src, &["push", "-q", "origin", "main"]);
        bare
    }

    /// Add an initialized submodule `sub` to the worktree `wt`, committed
    /// and pushed: the superproject stays clean and pushed.
    pub fn add_submodule(&self, wt: &Path) -> PathBuf {
        let remote = self.sub_remote("sub");
        git(
            wt,
            &[
                "submodule",
                "add",
                "-q",
                remote.to_str().expect("utf-8"),
                "sub",
            ],
        );
        commit_all(wt, "add sub");
        git(wt, &["push", "-q"]);
        let sha = git(wt, &["rev-parse", "HEAD"]);
        git(
            &self.main,
            &["merge", "-q", "--no-ff", "-m", "merge sub", &sha],
        );
        git(&self.main, &["push", "-q", "origin", "main"]);
        wt.join("sub")
    }

    /// Pause `dir` in `git rebase -i --autostash HEAD`, stopped at `break`
    /// with HEAD unchanged; returns the autostash commit.
    pub fn pause_rebase_with_autostash(&self, dir: &Path, file: &str) -> String {
        write(dir, file, "modified for the autostash\n");
        let editor = r#"f() { printf 'break\n' | cat - "$1" > "$1.n" && mv "$1.n" "$1"; }; f"#;
        let out = git_cmd(dir)
            .env("GIT_SEQUENCE_EDITOR", editor)
            .args(["rebase", "-q", "-i", "--autostash", "HEAD"])
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let path = git(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "rebase-merge/autostash",
            ],
        );
        std::fs::read_to_string(path)
            .expect("an autostash")
            .trim()
            .to_owned()
    }

    /// The administrative entry of `wt` (`git rev-parse --git-dir`).
    pub fn entry(&self, wt: &Path) -> PathBuf {
        PathBuf::from(git(wt, &["rev-parse", "--absolute-git-dir"]))
    }

    /// A linked worktree at a detached HEAD.
    pub fn detached(&self, name: &str, at: &str) -> PathBuf {
        let wt = self.root.join(name);
        git(
            &self.main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt.to_str().expect("utf-8"),
                at,
            ],
        );
        wt
    }

    /// Every ref of the repository with its value.
    pub fn refs(&self) -> Vec<String> {
        let out = git(
            &self.main,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        );
        out.lines().map(str::to_owned).collect()
    }

    /// The entries of `<common>/worktrees/`.
    pub fn entries(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.common().join("worktrees"))
            .map(|it| {
                it.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Whether `git worktree list` still names `wt`.
    pub fn lists(&self, wt: &Path) -> bool {
        git(&self.main, &["worktree", "list", "--porcelain"])
            .lines()
            .any(|l| l == format!("worktree {}", wt.display()))
    }
}

/// `support::temp_dir`, reached from this module.
fn bitrot_sanitation_test_support_temp_dir(label: &str) -> PathBuf {
    crate::support::temp_dir(label)
}

/// Every path under `dir`, relative and sorted, `.git` directories
/// included.
pub fn tree(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(it) = std::fs::read_dir(dir) else {
            return;
        };
        for e in it.flatten() {
            let p = e.path();
            out.push(
                p.strip_prefix(base)
                    .expect("under base")
                    .display()
                    .to_string(),
            );
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(base, &p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// The real adapters, plus fakes for the ports a worktree clean does not
/// use.
pub struct World {
    fs: SystemFs,
    git: GitCli,
    at: SystemFsAt,
    mounts: SystemMounts,
    run: GitRunner,
    forge: FakeForgeEffects,
    trash: FakeTrash,
    locks: FakeLocks,
    signals: FakeSignals,
    tokens: FixedTokens,
    checkpoints: FakeCheckpoints,
    env: CleanEnv,
    clock: FixedClock,
}

impl Default for World {
    fn default() -> Self {
        Self {
            fs: SystemFs,
            git: GitCli,
            at: SystemFsAt::new(),
            mounts: SystemMounts,
            run: GitRunner,
            forge: FakeForgeEffects::new(),
            trash: FakeTrash::new(),
            locks: FakeLocks::new(),
            signals: FakeSignals::new(),
            tokens: FixedTokens::new(),
            checkpoints: FakeCheckpoints::new(),
            env: CleanEnv::default(),
            clock: FixedClock::default_start(),
        }
    }
}

/// The ID every test object has.
pub const ID: ObjectId = ObjectId(7);

impl World {
    /// The P02 ports.
    pub fn ports(&self) -> Ports<'_> {
        Ports {
            fs: &self.fs,
            git: &self.git,
        }
    }

    /// The check ports.
    pub fn check_ports(&self) -> CheckPorts<'_> {
        CheckPorts {
            local: self.ports(),
            at: &self.at,
            mounts: &self.mounts,
            git: &self.run,
            forge: &self.forge,
            check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &self.env,
        }
    }

    /// The plan ports.
    pub fn plan_ports(&self) -> PlanPorts<'_> {
        PlanPorts {
            check: self.check_ports(),
            forge: &self.forge,
            machine_id: "m1",
        }
    }

    fn clean_ports(&self) -> CleanPorts<'_> {
        CleanPorts {
            at: &self.at,
            fs: &self.at,
            mounts: &self.mounts,
            git: &self.run,
            forge: &self.forge,
            trash: &self.trash,
            locks: &self.locks,
            signals: &self.signals,
            tokens: &self.tokens,
            checkpoints: &self.checkpoints,
            env: &self.env,
        }
    }

    /// The canonical locator of the worktree at `path` (it must exist).
    pub fn locator(&self, path: &Path) -> Locator {
        WorktreeType
            .canonicalize(
                &RawLocator::new(path.to_str().expect("utf-8"), path),
                &self.ports(),
            )
            .expect("canonicalize the worktree")
    }

    /// The type check.
    pub fn check(&self, loc: &Locator) -> Result<TypeCheck, BrotError> {
        WorktreeType.check(&view(loc), &self.check_ports())
    }

    /// The plan (type-level P05 removal tests use `backup-ref` mode).
    pub fn plan(&self, loc: &Locator) -> Result<CleanPlan, BrotError> {
        WorktreeType.plan_clean(&view(loc), DeleteMode::BackupRef, &self.plan_ports())
    }

    /// Stage 4, stage 7 with `cleared`, stage 5, then `execute`: what the
    /// pipeline does, at type level. Refuses (`Err` of the check) like
    /// stage 7 when a refusal is not cleared.
    pub fn clean(&self, loc: &Locator, cleared: &[RefusalKey], host: &Host) -> Cleaned {
        let check = match self.check(loc) {
            Ok(c) => c,
            Err(e) => {
                return Cleaned {
                    plan: CleanPlan::default(),
                    refused: Vec::new(),
                    stopped: Some(e),
                    result: None,
                };
            }
        };
        let uncleared: Vec<RefusalKey> = check
            .keys()
            .into_iter()
            .filter(|k| {
                !cleared.contains(k)
                    || k.never_overridable()
                    || (check.stale_entry && *k == RefusalKey::Submodules)
            })
            .collect();
        let plan = self.plan(loc).expect("the plan");
        if !uncleared.is_empty() {
            return Cleaned {
                plan,
                refused: uncleared,
                stopped: None,
                result: None,
            };
        }
        host.arm(loc, cleared);
        let before = host.before_execute.lock().expect("host").take();
        if let Some(f) = before {
            f();
        }
        let approved = plan.clone().approve(cleared);
        let result = self.execute(&approved, host);
        Cleaned {
            plan,
            refused: Vec::new(),
            stopped: None,
            result: Some(result),
        }
    }

    /// `execute` of an approved plan.
    pub fn execute(
        &self,
        approved: &ApprovedPlan,
        host: &Host,
    ) -> Result<CleanOutcome, ExecFailure> {
        let ports = self.clean_ports();
        let manifests = Vec::new();
        let cx = ExecCx {
            ports: &ports,
            host,
            object: ID,
            type_key: "worktree",
            item: None,
            clock: &self.clock,
            brot_version: "0.5.0",
            manifests: &manifests,
        };
        WorktreeType.execute(approved, &cx)
    }
}

fn view(loc: &Locator) -> ObjectView<'_> {
    ObjectView {
        id: ID,
        locator: loc,
        stored: Status::Active,
        commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
    }
}

/// What [`World::clean`] did.
pub struct Cleaned {
    /// The plan stage 5 made.
    pub plan: CleanPlan,
    /// The keys stage 7 would stop on (nothing ran).
    pub refused: Vec<RefusalKey>,
    /// The check's error: the run stopped at stage 4 with nothing written.
    pub stopped: Option<BrotError>,
    /// `execute`'s result, when it ran.
    pub result: Option<Result<CleanOutcome, ExecFailure>>,
}

impl Cleaned {
    /// The outcome; panics on a refusal or a failure.
    pub fn outcome(self) -> CleanOutcome {
        assert!(self.stopped.is_none(), "stopped: {:?}", self.stopped);
        assert!(self.refused.is_empty(), "refused: {:?}", self.refused);
        self.result
            .expect("execute ran")
            .unwrap_or_else(|e| panic!("execute failed: {e:?}"))
    }

    /// The failure; panics when execute did not run or succeeded.
    pub fn failure(self) -> ExecFailure {
        assert!(self.stopped.is_none(), "stopped: {:?}", self.stopped);
        assert!(self.refused.is_empty(), "refused: {:?}", self.refused);
        match self.result.expect("execute ran") {
            Ok(o) => panic!("execute succeeded: {o:?}"),
            Err(e) => e,
        }
    }
}

type Hook = Box<dyn FnOnce() + Send>;

/// An [`ExecHost`] for type-level runs: markers always commit, the
/// step-10b repeat runs the real type check and refuses an uncleared key
/// with `BROT509` (the walk compare of step 10b is lane D's and is not
/// repeated here), and closures run at chosen checkpoints.
#[derive(Default)]
pub struct Host {
    world: Mutex<Option<(Locator, Vec<RefusalKey>)>>,
    calls: Mutex<Vec<String>>,
    at: Mutex<Vec<(Checkpoint, Hook)>>,
    before_reverify: Mutex<Option<Hook>>,
    before_execute: Mutex<Option<Hook>>,
}

impl Host {
    /// Run `f` when the run reaches `at`.
    pub fn at(&self, at: Checkpoint, f: impl FnOnce() + Send + 'static) -> &Self {
        self.at.lock().expect("host").push((at, Box::new(f)));
        self
    }

    /// Run `f` just before the step-10b repeat.
    pub fn before_reverify(&self, f: impl FnOnce() + Send + 'static) -> &Self {
        *self.before_reverify.lock().expect("host") = Some(Box::new(f));
        self
    }

    /// Run `f` after the plan, before `execute` (between step 10b and the
    /// backup transaction).
    pub fn before_execute(&self, f: impl FnOnce() + Send + 'static) -> &Self {
        *self.before_execute.lock().expect("host") = Some(Box::new(f));
        self
    }

    fn arm(&self, loc: &Locator, cleared: &[RefusalKey]) {
        *self.world.lock().expect("host") = Some((loc.clone(), cleared.to_vec()));
    }

    /// Every call, in order (`mark:<m>`, `reverify`, `checkpoint:<c>`).
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("host").clone()
    }
}

impl ExecHost for Host {
    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        self.calls
            .lock()
            .expect("host")
            .push(format!("mark:{marker:?}"));
        Ok(())
    }

    fn capture_started(&self, _: &str, _: &Path) -> Result<(), BrotError> {
        unreachable!("a worktree is never captured")
    }

    fn reverify(&self) -> Result<TypeCheck, BrotError> {
        self.calls.lock().expect("host").push("reverify".into());
        if let Some(f) = self.before_reverify.lock().expect("host").take() {
            f();
        }
        let (loc, cleared) = self.world.lock().expect("host").clone().expect("armed");
        let w = World::default();
        let check = w.check(&loc)?;
        let uncleared: Vec<String> = check
            .keys()
            .into_iter()
            .filter(|k| !cleared.contains(k))
            .map(|k| k.to_string())
            .collect();
        if uncleared.is_empty() {
            Ok(check)
        } else {
            Err(BrotError::new(
                ErrorCode::TargetChanged,
                format!("step 10b repeat: {}", uncleared.join(", ")),
            ))
        }
    }

    fn interrupted(&self) -> Option<ErrorCode> {
        None
    }

    fn checkpoint(&self, at: Checkpoint) {
        self.calls
            .lock()
            .expect("host")
            .push(format!("checkpoint:{at}"));
        let mut hooks = self.at.lock().expect("host");
        if let Some(i) = hooks.iter().position(|(c, _)| *c == at) {
            let (_, f) = hooks.remove(i);
            drop(hooks);
            f();
        }
    }
}
