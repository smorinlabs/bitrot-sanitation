//! `GitRunner`: the bounded git child of design §6.2 ("GitCli rules").
//!
//! Every git child that brot starts goes through [`BoundedGit`]:
//! - an argument vector, never a shell; the working directory is the
//!   call's `cwd` and `git_dir` is passed as `--git-dir=<dir>`;
//! - the environment of [`child_spec`]: the six repository-selection
//!   variables removed, `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C` and
//!   `GIT_NO_LAZY_FETCH=1` set, `GIT_OPTIONAL_LOCKS=0` for read-only
//!   classes, and for class `Completeness` every name that
//!   `git rev-parse --local-env-vars` prints removed and
//!   `GIT_NO_REPLACE_OBJECTS=1` set;
//! - `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false`
//!   before the call's own `-c` options;
//! - its own process group, and a time limit per class (120 s; 600 s for
//!   `git worktree remove`). At the limit the whole group is killed while
//!   the child is still unreaped, and the child is then reaped before
//!   anything else happens. A call ends only when the child has exited and
//!   both output pipes reached end of file, so no output is cut short;
//! - no inherited descriptor: std opens every file with `O_CLOEXEC`, so the
//!   object lock (and every other descriptor brot holds) closes at `exec`.
//!
//! A call through [`GitRunPort`] also requires git [`MIN_GIT_VERSION`]
//! (plan choice O10): an older or unrecognised git is refused before the
//! first clean call runs. The semantic `GitCli` reads of P02 (and the hook)
//! run through [`BoundedGit::run_legacy`], which applies the same rules but
//! no version floor.

#[cfg(unix)]
mod recovery;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bitrot_sanitation_core::ports::{GitCall, GitClass, GitEnd, GitOutput, GitRunPort};

/// The variables that select a repository, removed from every child
/// (design §6.2). `GIT_ALTERNATE_OBJECT_DIRECTORIES` is deliberately kept.
pub const REPO_SELECTION_VARS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
];

/// The `-c` options every call carries, before the call's own.
pub const COMMON_CONFIG: [(&str, &str); 3] = [
    ("core.fsmonitor", "false"),
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
];

/// The time limit of every `git` call but `git worktree remove`.
pub const CALL_LIMIT: Duration = Duration::from_secs(120);

/// The time limit of `git worktree remove`, which deletes a whole tree.
pub const WORKTREE_REMOVE_LIMIT: Duration = Duration::from_secs(600);

/// A git version, `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitVersion {
    /// The major number.
    pub major: u32,
    /// The minor number.
    pub minor: u32,
    /// The patch number (0 when git prints none).
    pub patch: u32,
}

impl std::fmt::Display for GitVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The oldest git a clean runs with (plan choice O10). The binding
/// requirement is `GIT_NO_LAZY_FETCH`, which every git from 2.45.0 on
/// honours (commit `e6d5479e7a`, "git: extend --no-lazy-fetch to work
/// across subprocesses"). Every other command of design §6.2 is older:
/// `rev-list --missing=error` 2.16, `rev-parse --path-format` 2.31,
/// `worktree list -z` 2.36, `update-ref --stdin` `start`/`prepare`/
/// `commit` 2.27.
pub const MIN_GIT_VERSION: GitVersion = GitVersion {
    major: 2,
    minor: 45,
    patch: 0,
};

/// Parse the first line of `git --version` (`git version 2.54.0 (Apple
/// Git-157)`, `git version 2.45.0.windows.1`, `git version 2.46.0.rc0`).
/// `None` for anything else.
#[must_use]
pub fn parse_git_version(text: &str) -> Option<GitVersion> {
    let rest = text.lines().next()?.trim().strip_prefix("git version ")?;
    let word = rest.split_whitespace().next()?;
    let mut parts = word.split('.');
    let number = |p: Option<&str>| -> Option<u32> {
        let digits: String = p?.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let major = number(parts.next())?;
    let minor = number(parts.next())?;
    let patch = number(parts.next()).unwrap_or(0);
    Some(GitVersion {
        major,
        minor,
        patch,
    })
}

/// The time limits of the classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Every class but `WorktreeRemove`.
    pub call: Duration,
    /// `WorktreeRemove`.
    pub worktree_remove: Duration,
}

impl Limits {
    /// The limits of design §6.2.
    pub const DESIGN: Self = Self {
        call: CALL_LIMIT,
        worktree_remove: WORKTREE_REMOVE_LIMIT,
    };

    /// The limit of a call of `class`.
    #[must_use]
    pub fn for_class(self, class: GitClass) -> Duration {
        match class {
            GitClass::WorktreeRemove => self.worktree_remove,
            GitClass::Read | GitClass::Completeness | GitClass::Write => self.call,
        }
    }
}

/// The argument vector (after the program) and the complete environment of
/// one git child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSpec {
    /// The arguments after `git`.
    pub args: Vec<OsString>,
    /// The child's whole environment (the parent's is not inherited).
    pub env: BTreeMap<OsString, OsString>,
}

/// The child of `call` under a parent environment (design §6.2 "GitCli
/// rules"). `local_env_vars` is what `git rev-parse --local-env-vars`
/// printed; it is used only for class `Completeness`, whose caller must
/// have read it.
pub fn child_spec(
    call: &GitCall<'_>,
    parent_env: impl IntoIterator<Item = (OsString, OsString)>,
    local_env_vars: &[String],
) -> ChildSpec {
    let mut env: BTreeMap<OsString, OsString> = parent_env.into_iter().collect();
    for name in REPO_SELECTION_VARS {
        env.remove(OsStr::new(name));
    }
    if call.class == GitClass::Completeness {
        for name in local_env_vars {
            env.remove(OsStr::new(name));
        }
        env.insert("GIT_NO_REPLACE_OBJECTS".into(), "1".into());
    }
    env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    env.insert("LC_ALL".into(), "C".into());
    env.insert("GIT_NO_LAZY_FETCH".into(), "1".into());
    if matches!(call.class, GitClass::Read | GitClass::Completeness) {
        env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
    }

    let mut args: Vec<OsString> = Vec::new();
    if let Some(dir) = call.git_dir {
        let mut flag = OsString::from("--git-dir=");
        flag.push(dir.as_os_str());
        args.push(flag);
    }
    for (key, value) in COMMON_CONFIG.iter().chain(call.config) {
        args.push("-c".into());
        args.push(format!("{key}={value}").into());
    }
    args.extend(call.args.iter().map(OsString::from));
    ChildSpec { args, env }
}

/// The configurable runner behind [`GitRunner`] and `GitCli`: a program, a
/// parent environment and the time limits. Tests point it at a stub `git`.
#[derive(Debug)]
pub struct BoundedGit {
    program: Option<PathBuf>,
    env: Option<Vec<(OsString, OsString)>>,
    limits: Limits,
    local_env_vars: OnceLock<Vec<String>>,
    version: OnceLock<GitVersion>,
}

impl Default for BoundedGit {
    fn default() -> Self {
        Self::system()
    }
}

impl BoundedGit {
    /// `git` from `PATH`, the process environment, the design's limits.
    #[must_use]
    pub const fn system() -> Self {
        Self {
            program: None,
            env: None,
            limits: Limits::DESIGN,
            local_env_vars: OnceLock::new(),
            version: OnceLock::new(),
        }
    }

    /// Run `program` in place of `git` from `PATH`.
    #[must_use]
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = Some(program.into());
        self
    }

    /// Use `env` as the parent environment in place of the process's
    /// (`PATH` in it also decides which `git` runs).
    #[must_use]
    pub fn with_env(mut self, env: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        self.env = Some(env.into_iter().collect());
        self
    }

    /// Use other time limits.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    fn parent_env(&self) -> Vec<(OsString, OsString)> {
        self.env
            .clone()
            .unwrap_or_else(|| std::env::vars_os().collect())
    }

    /// One child under the §6.2 rules, without the version floor.
    ///
    /// For network-facing git subcommands (`ls-remote`, `fetch`, `push`),
    /// enforces non-interactive SSH (`SSH_ASKPASS_REQUIRE=never` and
    /// `BatchMode=yes`) without clobbering a user's `core.sshCommand` or
    /// custom SSH wrapper script (`P36`).
    ///
    /// # Errors
    /// The child could not start or be waited for, or (class
    /// `Completeness`) git's `--local-env-vars` list could not be read.
    pub fn run_unchecked(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        let local = if call.class == GitClass::Completeness {
            self.local_env_vars(call.cwd)?
        } else {
            Vec::new()
        };
        let mut spec = child_spec(call, self.parent_env(), &local);
        if is_remote_git_command(call.args) {
            spec.env
                .insert("SSH_ASKPASS_REQUIRE".into(), "never".into());
            let has_env_ssh = spec
                .env
                .get(OsStr::new("GIT_SSH_COMMAND"))
                .is_some_and(|v| !v.is_empty());
            let has_env_git_ssh = spec
                .env
                .get(OsStr::new("GIT_SSH"))
                .is_some_and(|v| !v.is_empty());
            if has_env_ssh {
                if let Some(existing) = spec
                    .env
                    .get(OsStr::new("GIT_SSH_COMMAND"))
                    .and_then(|v| v.to_str())
                    .map(str::to_owned)
                    && let Some(hardened) = append_batch_mode_if_ssh(&existing)
                {
                    spec.env.insert("GIT_SSH_COMMAND".into(), hardened.into());
                }
            } else if has_env_git_ssh {
                // Respect caller's `GIT_SSH` wrapper (setting `GIT_SSH_COMMAND`
                // would silently override `GIT_SSH`); `SSH_ASKPASS_REQUIRE=never`
                // remains enforced above.
            } else {
                match self.configured_core_ssh_command(call.cwd, call.git_dir) {
                    None => {
                        spec.env
                            .insert("GIT_SSH_COMMAND".into(), "ssh -o BatchMode=yes".into());
                    }
                    Some(existing) => {
                        if let Some(hardened) = append_batch_mode_if_ssh(&existing) {
                            // Inject before the subcommand args (without touching
                            // GIT_SSH_COMMAND when a custom wrapper script is configured).
                            let insert_at = spec.args.len().saturating_sub(call.args.len());
                            spec.args.splice(
                                insert_at..insert_at,
                                [
                                    OsString::from("-c"),
                                    OsString::from(format!("core.sshCommand={hardened}")),
                                ],
                            );
                        }
                    }
                }
            }
        }
        let stdout = if discards_stdout(call) {
            Keep::Discard
        } else {
            Keep::All
        };
        self.spawn(
            &spec,
            Some(call.cwd),
            call.stdin,
            self.limits.for_class(call.class),
            stdout,
        )
    }

    /// Best-effort read of `git config --get core.sshCommand` in `cwd`/`git_dir`
    /// so remote git commands never clobber a configured SSH wrapper (`P36`).
    fn configured_core_ssh_command(&self, cwd: &Path, git_dir: Option<&Path>) -> Option<String> {
        let probe = GitCall {
            cwd,
            git_dir,
            config: &[],
            args: &["config", "--get", "core.sshCommand"],
            stdin: None,
            class: GitClass::Read,
        };
        let spec = child_spec(&probe, self.parent_env(), &[]);
        let out = self
            .spawn(&spec, Some(cwd), None, self.limits.call, Keep::All)
            .ok()?;
        if !out.success() {
            return None;
        }
        let s = String::from_utf8(out.stdout).ok()?;
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    /// A read-only call spelled `git -C <dir> <args>`, for the semantic
    /// `GitCli` reads (P02, the hook): the §6.2 rules of class `Read`, no
    /// version floor, and git itself reports a missing `<dir>`.
    ///
    /// # Errors
    /// The child could not start or be waited for.
    pub fn run_legacy(&self, dir: &Path, args: &[&str]) -> io::Result<GitOutput> {
        let call = GitCall {
            cwd: dir,
            git_dir: None,
            config: &[],
            args,
            stdin: None,
            class: GitClass::Read,
        };
        let mut spec = child_spec(&call, self.parent_env(), &[]);
        spec.args
            .splice(0..0, [OsString::from("-C"), dir.as_os_str().to_owned()]);
        self.spawn(&spec, None, None, self.limits.call, Keep::All)
    }

    /// The installed git's version, read once.
    ///
    /// # Errors
    /// `git --version` failed or printed something unrecognised.
    pub fn version(&self) -> io::Result<GitVersion> {
        if let Some(v) = self.version.get() {
            return Ok(*v);
        }
        let call = GitCall {
            cwd: Path::new("/"),
            git_dir: None,
            config: &[],
            args: &["--version"],
            stdin: None,
            class: GitClass::Read,
        };
        let out = self.run_unchecked(&call)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let version = out
            .success()
            .then(|| parse_git_version(&text))
            .flatten()
            .ok_or_else(|| {
                io::Error::other(format!(
                    "cannot tell the git version: `git --version` printed {:?}",
                    text.trim()
                ))
            })?;
        Ok(*self.version.get_or_init(|| version))
    }

    /// Refuse a git older than [`MIN_GIT_VERSION`].
    fn check_version(&self) -> io::Result<()> {
        let v = self.version()?;
        if v < MIN_GIT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "git {v} is older than {MIN_GIT_VERSION}, the oldest git brot cleans with \
                     (it needs GIT_NO_LAZY_FETCH)"
                ),
            ));
        }
        Ok(())
    }

    /// What `git rev-parse --local-env-vars` prints, read once per runner
    /// and never cached on failure.
    fn local_env_vars(&self, cwd: &Path) -> io::Result<Vec<String>> {
        if let Some(list) = self.local_env_vars.get() {
            return Ok(list.clone());
        }
        let call = GitCall {
            cwd,
            git_dir: None,
            config: &[],
            args: &["rev-parse", "--local-env-vars"],
            stdin: None,
            class: GitClass::Read,
        };
        let out = self.run_unchecked(&call)?;
        let cannot = |why: &str| {
            io::Error::other(format!(
                "cannot read git's repository-local variables \
                 (`git rev-parse --local-env-vars`): {why}"
            ))
        };
        match out.end {
            GitEnd::Exit(0) => {}
            GitEnd::Exit(code) => {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(cannot(&format!(
                    "exit {code}: {}",
                    err.lines().next().unwrap_or("")
                )));
            }
            GitEnd::TimedOut => return Err(cannot("it did not finish")),
        }
        let text = String::from_utf8(out.stdout).map_err(|_| cannot("not UTF-8"))?;
        let list: Vec<String> = text.lines().map(str::to_owned).collect();
        let valid = |n: &String| {
            !n.is_empty()
                && n.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        };
        if list.is_empty() || !list.iter().all(valid) {
            return Err(cannot("unexpected output"));
        }
        Ok(self.local_env_vars.get_or_init(|| list).clone())
    }

    /// Start the child, feed stdin, drain stdout and stderr to end of file,
    /// and wait, all within `limit`. At the limit the child's process group
    /// is killed while the child is unreaped, then the child is reaped.
    fn spawn(
        &self,
        spec: &ChildSpec,
        cwd: Option<&Path>,
        stdin: Option<&[u8]>,
        limit: Duration,
        stdout: Keep,
    ) -> io::Result<GitOutput> {
        let program = self.program.as_deref().unwrap_or(Path::new("git"));
        let mut cmd = Command::new(program);
        cmd.args(&spec.args).env_clear().envs(&spec.env);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        run_bounded_keeping(&mut cmd, stdin, limit, stdout).map_err(|e| {
            let at = cwd
                .map(|d| format!(" in {}", d.display()))
                .unwrap_or_default();
            io::Error::new(e.kind(), format!("running {}{at}: {e}", program.display()))
        })
    }
}

/// Run `cmd` bounded (design §6.2): in its own process group, stdin fed
/// from `stdin` (or null), stdout and stderr drained to end of file, and
/// within `limit`. At the limit the whole group is killed while the child
/// is unreaped, then the child is reaped before this returns `TimedOut`.
/// `cmd`'s program, arguments, environment and directory are the
/// caller's; this sets its stdio and process group.
///
/// # Errors
/// The child could not start or be waited for.
pub fn run_bounded(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    limit: Duration,
) -> io::Result<GitOutput> {
    run_bounded_keeping(cmd, stdin, limit, Keep::All)
}

/// Whether a child's stdout is kept or only read to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Every byte is returned.
    All,
    /// Read to end of file and dropped (a read error still fails the
    /// call); the returned stdout is empty.
    Discard,
}

/// Whether `args` invokes a network-facing git subcommand that may use SSH.
fn is_remote_git_command(args: &[&str]) -> bool {
    matches!(
        args.first().copied(),
        Some("ls-remote" | "fetch" | "push" | "pull")
    )
}

/// When `cmd` invokes `ssh` (or `/…/ssh`) directly and does not already specify
/// `BatchMode`, append `-o BatchMode=yes` while preserving all existing flags.
/// Returns `None` for custom scripts/wrappers (leaving them untouched).
fn append_batch_mode_if_ssh(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().contains("batchmode") {
        return None;
    }
    let first = trimmed.split_whitespace().next()?;
    let bin = Path::new(first).file_name().and_then(OsStr::to_str)?;
    if bin == "ssh" {
        Some(format!("{trimmed} -o BatchMode=yes"))
    } else {
        None
    }
}

/// Whether the runner drops `call`'s stdout: only the completeness walk
/// (class `Completeness`, `rev-list`), whose outcome is its exit status
/// alone and whose output grows with the history (design §6.2 "the
/// direct check … reads only the exit status"). Its stderr is kept: it
/// carries git's missing-object line.
#[must_use]
pub fn discards_stdout(call: &GitCall<'_>) -> bool {
    call.class == GitClass::Completeness && call.args.first() == Some(&"rev-list")
}

/// [`run_bounded`], keeping stdout or only draining it.
///
/// # Errors
/// As [`run_bounded`].
pub fn run_bounded_keeping(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    limit: Duration,
    keep_stdout: Keep,
) -> io::Result<GitOutput> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let start = Instant::now();
    let mut child = cmd.spawn()?;

    let (tx, rx) = mpsc::channel::<()>();
    let stdout = drain(child.stdout.take(), keep_stdout, tx.clone());
    let stderr = drain(child.stderr.take(), Keep::All, tx);
    let writer = match (stdin, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => {
            let bytes = bytes.to_vec();
            // Dropping the pipe at the end closes the child's stdin.
            Some(std::thread::spawn(move || pipe.write_all(&bytes)))
        }
        _ => None,
    };

    let deadline = start + limit;
    let mut open_pipes = 2_u8;
    let mut nap = Duration::from_micros(100);
    // The child is reaped only after both pipes reached end of file, so
    // at the limit the leader is always unreaped (running or a zombie)
    // and its process group ID cannot have been reused.
    let end = loop {
        let now = Instant::now();
        if open_pipes == 0 {
            match child.try_wait() {
                Ok(Some(s)) => break GitEnd::Exit(exit_code(s)),
                Ok(None) => {}
                Err(e) => {
                    kill_group(&child);
                    let _ = child.wait();
                    return Err(e);
                }
            }
        }
        if now >= deadline {
            kill_group(&child);
            child.wait()?;
            break GitEnd::TimedOut;
        }
        if open_pipes == 0 {
            // Both pipes closed; the exit follows within moments.
            std::thread::sleep(nap.min(deadline - now));
            nap = (nap * 2).min(Duration::from_millis(5));
            continue;
        }
        match rx.recv_timeout(deadline - now) {
            Ok(()) => open_pipes -= 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => open_pipes = 0,
        }
    };
    if end == GitEnd::TimedOut {
        // The group is dead; give the readers a moment to see the end.
        let grace = Instant::now() + Duration::from_millis(200);
        while open_pipes > 0 {
            let now = Instant::now();
            if now >= grace || rx.recv_timeout(grace - now).is_err() {
                break;
            }
            open_pipes -= 1;
        }
    }
    let out = finish(end, take(&stdout), take(&stderr))?;
    if out.end == GitEnd::TimedOut {
        return Ok(out);
    }
    // The child exited: its stdin is closed, so the writer ends at once
    // (a grandchild that holds it open is waited for up to the limit). A
    // child that exited 0 without taking the whole stdin never passes; a
    // non-zero exit is a failure already and keeps its message.
    if let Some(w) = writer
        && out.success()
    {
        while !w.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let written = if w.is_finished() {
            w.join()
                .unwrap_or_else(|_| Err(io::Error::other("the stdin writer panicked")))
        } else {
            Err(io::Error::other(
                "stdin was not taken before the time limit",
            ))
        };
        written.map_err(|e| {
            io::Error::new(e.kind(), format!("writing the child's stdin failed: {e}"))
        })?;
    }
    Ok(out)
}

impl GitRunPort for BoundedGit {
    fn run(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        self.check_version()?;
        self.run_unchecked(call)
    }

    fn alternates_env_set(&self) -> bool {
        self.parent_env()
            .iter()
            .any(|(k, v)| k == "GIT_ALTERNATE_OBJECT_DIRECTORIES" && !v.is_empty())
    }
}

/// What one pipe reader leaves: `None` until it has finished.
type Slot = Arc<Mutex<Option<io::Result<Vec<u8>>>>>;

/// Read `reader` to end of file. `Interrupted` is retried; any other read
/// error is returned, so a short read is never taken for the whole output.
///
/// # Errors
/// The first read error that is not `Interrupted`.
pub fn collect(reader: impl Read) -> io::Result<Vec<u8>> {
    collect_keeping(reader, Keep::All)
}

/// [`collect`], keeping the bytes or dropping them as they are read.
///
/// # Errors
/// As [`collect`].
pub fn collect_keeping(mut reader: impl Read, keep: Keep) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if keep == Keep::All {
                    out.extend_from_slice(&chunk[..n]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Read `pipe` with [`collect`] on its own thread, put the result in the
/// slot, then signal `done`.
fn drain(pipe: Option<impl Read + Send + 'static>, keep: Keep, done: mpsc::Sender<()>) -> Slot {
    let slot: Slot = Arc::default();
    let into = Arc::clone(&slot);
    std::thread::spawn(move || {
        let result = match pipe {
            Some(p) => collect_keeping(p, keep),
            None => Err(io::Error::other("the output pipe was not opened")),
        };
        // A poisoned slot stays empty, which `finish` refuses.
        if let Ok(mut s) = into.lock() {
            *s = Some(result);
        }
        let _ = done.send(());
    });
    slot
}

/// What a reader left: its result, or `None` when it has not finished or
/// its slot is poisoned.
fn take(slot: &Slot) -> Option<io::Result<Vec<u8>>> {
    slot.lock().ok().and_then(|mut s| s.take())
}

/// The call's result from how the child ended and what each reader left
/// (design §6.2: "a call passes only on exit status 0 and the expected
/// output"). A child that exited counts only when both readers reached end
/// of file cleanly; otherwise the call fails, so a short read is never
/// returned as a normal output. A stop at the time limit is reported as
/// such, with whatever output was read whole.
///
/// # Errors
/// A reader that failed or did not finish, for a child that exited.
pub fn finish(
    end: GitEnd,
    stdout: Option<io::Result<Vec<u8>>>,
    stderr: Option<io::Result<Vec<u8>>>,
) -> io::Result<GitOutput> {
    if end == GitEnd::TimedOut {
        return Ok(GitOutput {
            end,
            stdout: stdout.and_then(Result::ok).unwrap_or_default(),
            stderr: stderr.and_then(Result::ok).unwrap_or_default(),
        });
    }
    let whole = |r: Option<io::Result<Vec<u8>>>, which: &str| match r {
        Some(Ok(bytes)) => Ok(bytes),
        Some(Err(e)) => Err(io::Error::new(
            e.kind(),
            format!("reading the child's {which} failed: {e}"),
        )),
        None => Err(io::Error::other(format!(
            "the child's {which} was not read to its end"
        ))),
    };
    Ok(GitOutput {
        end,
        stdout: whole(stdout, "stdout")?,
        stderr: whole(stderr, "stderr")?,
    })
}

/// The exit code; a death by signal `n` reads as `128 + n`, never 0.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        128 + status.signal().unwrap_or(0)
    }
    #[cfg(not(unix))]
    {
        128
    }
}

/// SIGKILL the child's process group (its ID is the child's PID, from
/// `process_group(0)`).
fn kill_group(child: &std::process::Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process, kill_process_group};
        let pid = Pid::from_child(child);
        // If the group cannot be signalled, at least the child itself is,
        // so the wait that follows cannot outlast the limit.
        if kill_process_group(pid, Signal::KILL).is_err() {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child;
    }
}

/// The process-wide runner of `GitRunner` and `GitCli`.
static SYSTEM: BoundedGit = BoundedGit::system();

/// The process-wide [`BoundedGit`] (`git` from `PATH`, the process
/// environment, the design's limits).
#[must_use]
pub fn system() -> &'static BoundedGit {
    &SYSTEM
}

/// The clean pipeline's git: [`BoundedGit::system`] with the version floor.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitRunner;

impl GitRunPort for GitRunner {
    #[cfg(unix)]
    fn preserve_bundle(
        &self,
        cwd: &Path,
        path: &Path,
        refs: &[(String, String)],
        create: bool,
    ) -> io::Result<()> {
        recovery::bundle(self, cwd, path, refs, create)
    }

    fn run(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        SYSTEM.run(call)
    }

    fn alternates_env_set(&self) -> bool {
        SYSTEM.alternates_env_set()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call<'a>(class: GitClass, args: &'a [&'a str]) -> GitCall<'a> {
        GitCall {
            cwd: Path::new("/repo"),
            git_dir: None,
            config: &[],
            args,
            stdin: None,
            class,
        }
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    fn get<'a>(spec: &'a ChildSpec, key: &str) -> Option<&'a str> {
        spec.env.get(OsStr::new(key)).and_then(|v| v.to_str())
    }

    const ALL: [GitClass; 4] = [
        GitClass::Read,
        GitClass::Completeness,
        GitClass::Write,
        GitClass::WorktreeRemove,
    ];

    /// P05-TS23: the six repository-selection variables never reach the
    /// child, and the classes other than `Completeness` remove no more.
    #[test]
    fn ts23_repo_selection_variables_are_removed_and_no_more() {
        let mut parent: Vec<(&str, &str)> =
            REPO_SELECTION_VARS.iter().map(|k| (*k, "/x")).collect();
        parent.extend([
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "/alt"),
            ("GIT_GRAFT_FILE", "/g"),
            ("HOME", "/home/u"),
        ]);
        for class in ALL {
            let spec = child_spec(
                &call(class, &["status"]),
                env(&parent),
                &["GIT_GRAFT_FILE".into()],
            );
            for k in REPO_SELECTION_VARS {
                assert_eq!(get(&spec, k), None, "{class:?} {k}");
            }
            if class == GitClass::Completeness {
                continue;
            }
            for k in [
                "GIT_CONFIG_COUNT",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_GRAFT_FILE",
                "HOME",
            ] {
                assert!(get(&spec, k).is_some(), "{class:?} keeps {k}");
            }
        }
    }

    /// P05-TS23: prompt, locale and lazy fetch are set on every call, over
    /// the parent's values; `GIT_OPTIONAL_LOCKS=0` on read-only classes.
    #[test]
    fn ts23_fixed_variables_on_every_class() {
        let parent = env(&[
            ("LC_ALL", "fr_FR.UTF-8"),
            ("GIT_NO_LAZY_FETCH", "0"),
            ("GIT_TERMINAL_PROMPT", "1"),
        ]);
        for class in ALL {
            let spec = child_spec(&call(class, &["x"]), parent.clone(), &[]);
            assert_eq!(get(&spec, "GIT_TERMINAL_PROMPT"), Some("0"), "{class:?}");
            assert_eq!(get(&spec, "LC_ALL"), Some("C"), "{class:?}");
            assert_eq!(get(&spec, "GIT_NO_LAZY_FETCH"), Some("1"), "{class:?}");
            let read_only = matches!(class, GitClass::Read | GitClass::Completeness);
            assert_eq!(
                get(&spec, "GIT_OPTIONAL_LOCKS"),
                read_only.then_some("0"),
                "{class:?}"
            );
        }
    }

    /// P05-TS17: the environment of the four tests: every name of
    /// `--local-env-vars` is removed, then `GIT_NO_REPLACE_OBJECTS=1` set.
    #[test]
    fn ts17_completeness_removes_the_local_env_vars() {
        let local: Vec<String> = [
            "GIT_CONFIG_COUNT",
            "GIT_GRAFT_FILE",
            "GIT_NO_REPLACE_OBJECTS",
            "GIT_SHALLOW_FILE",
            "GIT_FUTURE",
        ]
        .map(String::from)
        .to_vec();
        let parent = env(&[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_GRAFT_FILE", "/g"),
            ("GIT_NO_REPLACE_OBJECTS", "0"),
            ("GIT_SHALLOW_FILE", "/dev/null"),
            ("GIT_FUTURE", "x"),
            ("PATH", "/bin"),
        ]);
        let spec = child_spec(&call(GitClass::Completeness, &["rev-list"]), parent, &local);
        for k in [
            "GIT_CONFIG_COUNT",
            "GIT_GRAFT_FILE",
            "GIT_SHALLOW_FILE",
            "GIT_FUTURE",
        ] {
            assert_eq!(get(&spec, k), None, "{k}");
        }
        assert_eq!(get(&spec, "GIT_NO_REPLACE_OBJECTS"), Some("1"));
        assert_eq!(get(&spec, "GIT_NO_LAZY_FETCH"), Some("1"));
        assert_eq!(get(&spec, "PATH"), Some("/bin"));
    }

    /// P05-TS23 and TS17: `--git-dir`, the three fixed options, the call's
    /// own `-c` options, then its arguments.
    #[test]
    fn ts23_argument_vector_order() {
        let c = GitCall {
            cwd: Path::new("/repo"),
            git_dir: Some(Path::new("/repo/.git/worktrees/w")),
            config: &[("core.commitGraph", "false")],
            args: &["rev-list", "--objects", "--missing=error", "abc"],
            stdin: None,
            class: GitClass::Completeness,
        };
        let spec = child_spec(&c, Vec::new(), &[]);
        let args: Vec<&str> = spec.args.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--git-dir=/repo/.git/worktrees/w",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "core.commitGraph=false",
                "rev-list",
                "--objects",
                "--missing=error",
                "abc"
            ]
        );
    }

    #[test]
    fn limits_per_class() {
        let two_minutes = Duration::from_secs(120);
        for class in [GitClass::Read, GitClass::Write, GitClass::Completeness] {
            assert_eq!(Limits::DESIGN.for_class(class), two_minutes);
        }
        assert_eq!(
            Limits::DESIGN.for_class(GitClass::WorktreeRemove),
            Duration::from_secs(600)
        );
    }

    /// Plan choice O10: version strings.
    #[test]
    fn o10_git_version_parses() {
        let v = |major, minor, patch| GitVersion {
            major,
            minor,
            patch,
        };
        let cases = [
            ("git version 2.54.0 (Apple Git-157)\n", Some(v(2, 54, 0))),
            ("git version 2.43.0", Some(v(2, 43, 0))),
            ("git version 2.45.0.windows.1", Some(v(2, 45, 0))),
            ("git version 2.46.0.rc0", Some(v(2, 46, 0))),
            ("git version 2.46", Some(v(2, 46, 0))),
            ("git version 3.0.0-rc1", Some(v(3, 0, 0))),
            ("git version x", None),
            ("git version 2", None),
            ("hub version 2.54.0", None),
            ("", None),
        ];
        for (text, want) in cases {
            assert_eq!(parse_git_version(text), want, "{text:?}");
        }
        assert!(v(2, 44, 9) < MIN_GIT_VERSION);
        assert!(v(2, 45, 0) >= MIN_GIT_VERSION);
    }

    /// A reader that answers each `read` from a script, then end of file.
    struct Scripted(std::collections::VecDeque<io::Result<Vec<u8>>>);

    impl Read for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                None => Ok(0),
                Some(Err(e)) => Err(e),
                Some(Ok(bytes)) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
            }
        }
    }

    fn scripted(steps: Vec<io::Result<&[u8]>>) -> Scripted {
        Scripted(steps.into_iter().map(|r| r.map(<[u8]>::to_vec)).collect())
    }

    fn broken() -> io::Error {
        io::Error::other("read failed")
    }

    /// A read error before the first byte, or after one complete line of a
    /// two-line listing, is an error, never a short output.
    #[test]
    fn a_failed_read_is_an_error_not_end_of_file() {
        assert!(collect(scripted(vec![Err(broken())])).is_err());
        let after_a_line = scripted(vec![Ok(b"worktree /r\n"), Err(broken())]);
        assert!(collect(after_a_line).is_err());
    }

    /// `Interrupted` is retried and the output is whole.
    #[test]
    fn an_interrupted_read_is_retried() {
        let r = scripted(vec![
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(b"line one\n"),
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(b"line two\n"),
        ]);
        assert_eq!(collect(r).unwrap(), b"line one\nline two\n");
    }

    /// A child that exited 0 passes only when both readers reached end of
    /// file: a reader error, or a reader that did not finish, on stdout or
    /// on stderr, fails the call.
    #[test]
    fn exit_zero_with_a_broken_reader_fails_the_call() {
        let ok = || Some(Ok(b"x".to_vec()));
        let bad = || Some(Err(broken()));
        for (stdout, stderr) in [(bad(), ok()), (ok(), bad()), (None, ok()), (ok(), None)] {
            assert!(finish(GitEnd::Exit(0), stdout, stderr).is_err());
        }
        // The same through the readers themselves: an error after a
        // complete-looking first line, on each pipe.
        let partial = || collect(scripted(vec![Ok(b"refs/a\n"), Err(broken())]));
        assert!(finish(GitEnd::Exit(0), Some(partial()), ok()).is_err());
        assert!(finish(GitEnd::Exit(0), ok(), Some(partial())).is_err());
        let out = finish(GitEnd::Exit(0), ok(), Some(Ok(Vec::new()))).unwrap();
        assert!(out.success());
        assert_eq!(out.stdout, b"x");
        // A stop at the limit stays a stop, whatever the readers did.
        let out = finish(GitEnd::TimedOut, bad(), None).unwrap();
        assert_eq!(out.end, GitEnd::TimedOut);
    }

    /// A discarded pipe is still read to its end, returns nothing, and a
    /// read error still fails it.
    #[test]
    fn a_discarded_pipe_is_read_to_its_end() {
        let r = scripted(vec![Ok(b"aaa\n"), Ok(b"bbb\n")]);
        assert_eq!(collect_keeping(r, Keep::Discard).unwrap(), b"");
        let r = scripted(vec![Ok(b"aaa\n"), Err(broken())]);
        assert!(collect_keeping(r, Keep::Discard).is_err());
    }

    /// Only the completeness walk drops its stdout.
    #[test]
    fn only_the_walk_discards_stdout() {
        assert!(discards_stdout(&call(
            GitClass::Completeness,
            &["rev-list", "--objects"]
        )));
        assert!(!discards_stdout(&call(
            GitClass::Completeness,
            &["rev-parse", "--is-shallow-repository"]
        )));
        assert!(!discards_stdout(&call(
            GitClass::Read,
            &["rev-list", "HEAD"]
        )));
    }

    /// `BoundedGit::run_unchecked` respects `GIT_SSH` without overriding it
    /// with `GIT_SSH_COMMAND`, while still setting `SSH_ASKPASS_REQUIRE=never`.
    #[test]
    fn remote_git_preserves_git_ssh_wrapper_env() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "brot-git-ssh-test-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_git = dir.join("fake-git");
        std::fs::write(
            &fake_git,
            "#!/bin/sh\nprintf 'GIT_SSH=%s\\nGIT_SSH_COMMAND=%s\\nSSH_ASKPASS_REQUIRE=%s\\n' \"$GIT_SSH\" \"$GIT_SSH_COMMAND\" \"$SSH_ASKPASS_REQUIRE\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let parent = vec![(
            OsString::from("GIT_SSH"),
            OsString::from("/usr/local/bin/my-ssh"),
        )];
        let runner = BoundedGit::system()
            .with_program(&fake_git)
            .with_env(parent);
        let c = GitCall {
            cwd: &dir,
            git_dir: None,
            config: &[],
            class: GitClass::Read,
            args: &["ls-remote", "origin", "refs/heads/main"],
            stdin: None,
        };
        let out = runner.run_unchecked(&c).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("GIT_SSH=/usr/local/bin/my-ssh\n"), "{text}");
        assert!(
            text.contains("GIT_SSH_COMMAND=\n"),
            "must not clobber GIT_SSH: {text}"
        );
        assert!(text.contains("SSH_ASKPASS_REQUIRE=never\n"), "{text}");
    }
}
