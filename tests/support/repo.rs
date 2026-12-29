//! Git fixtures for the P05 git tests (design §6.2). Lane C owns it.
//!
//! Throwaway repositories under [`super::temp_dir`], and local bare remotes
//! beside them; nothing reaches the network. Every git command here runs
//! with the user's and the system's git configuration switched off and the
//! repository-selecting variables removed, so a test behaves the same under
//! a git hook or a developer's configuration.
//!
//! A [`Repo`] prints `git --version` when the test that holds it fails, so
//! every `slow` git test failure names the git it ran with.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The variables a fixture's own git calls remove from their environment.
const SELECTING: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
];

/// Full set of Git repository-selection environment variables scrubbed from
/// fixture subprocesses so tests stay isolated even when run under a git hook.
pub const HOOK_ISOLATION_VARS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Scrub inherited Git repository-selection and user/system configuration
/// variables from `cmd` so fixture commands never target or mutate a parent
/// repository (for example, when invoked from a `pre-push` or `pre-commit`
/// hook).
pub fn scrub_git_env(cmd: &mut Command) -> &mut Command {
    for key in HOOK_ISOLATION_VARS {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
}

/// `git -C <dir>` with the test identity and no user or system
/// configuration.
pub fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "user.name=brot-test",
        "-c",
        "user.email=brot@example.invalid",
        "-c",
        "init.defaultBranch=main",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ])
    .arg("-C")
    .arg(dir)
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("LC_ALL", "C");
    for key in SELECTING {
        cmd.env_remove(key);
    }
    cmd
}

/// Run `git -C <dir> <args>`; panic with git's stderr and `git --version`
/// on failure. Returns stdout without the trailing newline.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir).args(args).output().expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}\n{}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr),
        version_line()
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// The installed git's `git --version` line, read once.
pub fn git_version() -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_else(|e| format!("git --version failed: {e}"))
    })
}

fn version_line() -> String {
    format!("git --version: {}", git_version())
}

/// Prints `git --version` to stderr when dropped during a panic. Hold one
/// for the whole test (a [`Repo`] holds one).
#[derive(Debug, Default)]
pub struct VersionOnFailure;

impl Drop for VersionOnFailure {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", version_line());
        }
    }
}

/// A throwaway repository: a work tree on `main` with one commit.
#[derive(Debug)]
pub struct Repo {
    /// The test's own directory; the repository, its bare remotes and its
    /// worktrees live inside it.
    pub root: PathBuf,
    /// The primary work tree.
    pub path: PathBuf,
    _root_guard: Option<Arc<super::TempDirGuard>>,
    _version: VersionOnFailure,
}

impl Repo {
    /// A new repository `<root>/repo` on `main`, with `README` committed.
    /// Copied from an immutable on-disk template to avoid 3 git spawns per test.
    pub fn init(label: &str) -> Self {
        let template = super::acquire_template_dir("repo-init-v1", |staging| {
            let repo = staging.join("repo");
            std::fs::create_dir(&repo).expect("create template repo dir");
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("README"), "init\n").expect("write template README");
            git(&repo, &["add", "--", "README"]);
            git(&repo, &["commit", "-q", "-m", "init"]);
        });
        let guard = Arc::new(super::temp_dir(label));
        let root = guard.to_path_buf();
        let path = root.join("repo");
        super::copy_dir_all(&template.join("repo"), &path);
        Self {
            root,
            path,
            _root_guard: Some(guard),
            _version: VersionOnFailure,
        }
    }

    /// A repository the test made by other means at `path` (inside
    /// `root`), taking ownership of `root`'s RAII cleanup guard.
    pub fn at_guarded(root: super::TempDirGuard, path: &Path) -> Self {
        let root_path = root.to_path_buf();
        Self {
            root: root_path,
            path: std::fs::canonicalize(path).expect("canonicalize repo"),
            _root_guard: Some(Arc::new(root)),
            _version: VersionOnFailure,
        }
    }

    /// A repository the test made by other means at `path` (inside
    /// `root`).
    pub fn at(root: &Path, path: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            path: std::fs::canonicalize(path).expect("canonicalize repo"),
            _root_guard: None,
            _version: VersionOnFailure,
        }
    }

    /// `git <args>` in the primary work tree.
    pub fn git(&self, args: &[&str]) -> String {
        git(&self.path, args)
    }

    /// Write `file` (relative to the work tree), stage it and commit it;
    /// returns the new commit's SHA.
    pub fn commit(&self, file: &str, content: &str, message: &str) -> String {
        let at = self.path.join(file);
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&at, content).expect("write file");
        self.git(&["add", "--", file]);
        self.git(&["commit", "-q", "-m", message]);
        self.head()
    }

    /// HEAD's SHA.
    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The common git directory, absolute.
    pub fn common_dir(&self) -> PathBuf {
        PathBuf::from(self.git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]))
    }

    /// A new bare repository `<root>/<name>.git`, added as remote `name`;
    /// nothing is pushed.
    pub fn add_bare_remote(&self, name: &str) -> PathBuf {
        let bare = self.root.join(format!("{name}.git"));
        std::fs::create_dir(&bare).expect("create bare dir");
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        let url = bare.to_str().expect("UTF-8 temp path");
        self.git(&["remote", "add", name, url]);
        bare
    }

    /// Push `refspec` to the local remote `remote` (a bare repository in
    /// this test's directory; no network).
    pub fn push(&self, remote: &str, refspec: &str) {
        self.git(&["push", "-q", remote, refspec]);
    }

    /// A new linked worktree `<root>/<name>` on a new branch `branch` from
    /// HEAD; returns its path.
    pub fn add_worktree(&self, name: &str, branch: &str) -> PathBuf {
        let wt = self.root.join(name);
        let at = wt.to_str().expect("UTF-8 temp path");
        self.git(&["worktree", "add", "-q", "-b", branch, at]);
        std::fs::canonicalize(&wt).expect("canonicalize worktree")
    }

    /// A clone of this repository at `<root>/<name>`, made with `git clone
    /// <args> file://<path>` (a local transport, so options such as
    /// `--filter` and `--depth` apply; no network). The clone shares this
    /// test's directory.
    pub fn clone_as(&self, name: &str, args: &[&str]) -> Repo {
        self.clone_from(name, args, &format!("file://{}", self.path.display()))
    }

    /// As [`Repo::clone_as`], from the plain path (`--shared` and
    /// `--local` apply only then).
    pub fn clone_local_as(&self, name: &str, args: &[&str]) -> Repo {
        let src = self.path.to_str().expect("UTF-8 temp path").to_owned();
        self.clone_from(name, args, &src)
    }

    fn clone_from(&self, name: &str, args: &[&str], url: &str) -> Repo {
        let path = self.root.join(name);
        let dest = path.to_str().expect("UTF-8 temp path");
        let mut all: Vec<&str> = vec!["clone", "-q"];
        all.extend(args);
        all.extend([url, dest]);
        git(&self.root, &all);
        Repo {
            root: self.root.clone(),
            path: std::fs::canonicalize(&path).expect("canonicalize clone"),
            _root_guard: self._root_guard.clone(),
            _version: VersionOnFailure,
        }
    }
}
