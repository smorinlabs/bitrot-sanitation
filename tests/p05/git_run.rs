//! P05-TS23 (the `GitCli` rules of design §6.2), the environment lines of
//! P05-TS17 that concern the runner, and plan choice O10 (the minimum git
//! version), against `bitrot_sanitation::git_run` and a stub `git` that
//! `tests/fixtures/bin` puts first on `PATH`. The stub logs its arguments,
//! environment, process group and descriptors (see its header).
use crate::support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bitrot_sanitation::git_run::{BoundedGit, GitRunner, Limits, REPO_SELECTION_VARS};
use bitrot_sanitation_core::ports::{GitCall, GitClass, GitEnd, GitRunPort};

fn stub_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bin")
}

/// One logged call of the stub.
#[derive(Debug, Default)]
struct Logged {
    pid: i32,
    pgid: i32,
    cwd: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    fd: Option<String>,
    grandchild: Option<i32>,
}

impl Logged {
    fn env(&self, key: &str) -> Option<&str> {
        self.env.get(key).map(String::as_str)
    }

    /// The arguments after the global options.
    fn command(&self) -> Vec<&str> {
        let mut rest: &[String] = &self.args;
        loop {
            match rest.first().map(String::as_str) {
                Some("-c" | "-C") => rest = &rest[2..],
                Some(a) if a.starts_with("--git-dir=") => rest = &rest[1..],
                _ => break,
            }
        }
        rest.iter().map(String::as_str).collect()
    }
}

/// A runner on the stub, with a parent environment of `PATH` (the stub
/// first), the log variable and `extra`.
struct Stub {
    _guard: Option<support::TempDirGuard>,
    dir: PathBuf,
    log: PathBuf,
    env: Vec<(OsString, OsString)>,
}

impl Stub {
    fn new(label: &str, extra: &[(&str, &str)]) -> Self {
        let guard = support::temp_dir(label);
        let dir = guard.to_path_buf();
        let log = dir.join("git.log");
        let mut path = OsString::from(stub_dir());
        if let Some(p) = std::env::var_os("PATH") {
            path.push(":");
            path.push(p);
        }
        let mut env: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), path),
            ("STUB_GIT_LOG".into(), log.clone().into()),
        ];
        env.extend(extra.iter().map(|(k, v)| (k.into(), v.into())));
        Self {
            _guard: Some(guard),
            dir,
            log,
            env,
        }
    }

    fn runner(&self) -> BoundedGit {
        BoundedGit::system().with_env(self.env.clone())
    }

    fn calls(&self) -> Vec<Logged> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let mut out: Vec<Logged> = Vec::new();
        for line in text.lines() {
            let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
            match tag {
                "call" => out.push(Logged::default()),
                "grandchild" => {
                    out.last_mut().expect("a call line first").grandchild = rest.parse().ok()
                }
                "end" => {}
                _ => {
                    let c = out.last_mut().expect("a call line first");
                    match tag {
                        "pid" => c.pid = rest.parse().expect("a pid"),
                        "pgid" => c.pgid = rest.parse().expect("a pgid"),
                        "cwd" => c.cwd = PathBuf::from(rest),
                        "arg" => c.args.push(rest.to_owned()),
                        "env" => {
                            let (k, v) = rest.split_once('=').unwrap_or((rest, ""));
                            c.env.insert(k.to_owned(), v.to_owned());
                        }
                        "fd" => c.fd = Some(rest.to_owned()),
                        other => panic!("unexpected log line {other:?}"),
                    }
                }
            }
        }
        out
    }

    /// The logged calls whose command starts with `prefix`.
    fn calls_of(&self, prefix: &[&str]) -> Vec<Logged> {
        self.calls()
            .into_iter()
            .filter(|c| c.command().starts_with(prefix))
            .collect()
    }
}

fn call<'a>(cwd: &'a Path, class: GitClass, args: &'a [&'a str]) -> GitCall<'a> {
    GitCall {
        cwd,
        git_dir: None,
        config: &[],
        args,
        stdin: None,
        class,
    }
}

const ALL: [GitClass; 4] = [
    GitClass::Read,
    GitClass::Completeness,
    GitClass::Write,
    GitClass::WorktreeRemove,
];

/// Whether a process with this PID still exists (a zombie does).
fn alive(pid: i32) -> bool {
    let pid = rustix::process::Pid::from_raw(pid).expect("a positive pid");
    rustix::process::test_kill_process(pid).is_ok()
}

/// P05-TS23: the six repository-selection variables set in the parent do
/// not reach the child; for every class but `Completeness` nothing else is
/// removed (P05-TS17, "every other git call ... and no more").
#[test]
fn ts23_repo_selection_variables_do_not_reach_the_child() {
    let mut extra: Vec<(&str, &str)> = REPO_SELECTION_VARS
        .iter()
        .map(|k| (*k, "/elsewhere"))
        .collect();
    extra.extend([
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.commitGraph"),
        ("GIT_CONFIG_VALUE_0", "true"),
        ("GIT_GRAFT_FILE", "/g"),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "/alt"),
    ]);
    let stub = Stub::new("gr-select", &extra);
    let runner = stub.runner();
    for class in [GitClass::Read, GitClass::Write, GitClass::WorktreeRemove] {
        let out = runner.run(&call(&stub.dir, class, &["status"])).unwrap();
        assert!(out.success(), "{class:?}: {out:?}");
    }
    let calls = stub.calls_of(&["status"]);
    assert_eq!(calls.len(), 3);
    for c in &calls {
        for k in REPO_SELECTION_VARS {
            assert_eq!(c.env(k), None, "{k} reached the child: {c:?}");
        }
        for k in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_GRAFT_FILE",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        ] {
            assert!(c.env(k).is_some(), "{k} was removed: {c:?}");
        }
        assert_eq!(c.cwd, stub.dir);
    }
    assert!(runner.alternates_env_set());
}

/// P05-TS23: `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C` and `GIT_NO_LAZY_FETCH=1`
/// on every call of every class, over the parent's own values; read-only
/// classes also carry `GIT_OPTIONAL_LOCKS=0`.
#[test]
fn ts23_prompt_locale_and_lazy_fetch_on_every_call() {
    let stub = Stub::new(
        "gr-fixed",
        &[
            ("LC_ALL", "fr_FR.UTF-8"),
            ("GIT_NO_LAZY_FETCH", "0"),
            ("GIT_TERMINAL_PROMPT", "1"),
        ],
    );
    let runner = stub.runner();
    for class in ALL {
        let out = runner.run(&call(&stub.dir, class, &["probe"])).unwrap();
        assert!(out.success(), "{class:?}: {out:?}");
    }
    // The version check and the `--local-env-vars` read are git calls too.
    let calls = stub.calls();
    assert!(calls.len() >= 6, "{calls:?}");
    for c in &calls {
        assert_eq!(c.env("GIT_TERMINAL_PROMPT"), Some("0"), "{c:?}");
        assert_eq!(c.env("LC_ALL"), Some("C"), "{c:?}");
        assert_eq!(c.env("GIT_NO_LAZY_FETCH"), Some("1"), "{c:?}");
    }
    let probes = stub.calls_of(&["probe"]);
    let locks: Vec<Option<&str>> = probes.iter().map(|c| c.env("GIT_OPTIONAL_LOCKS")).collect();
    assert_eq!(locks, [Some("0"), Some("0"), None, None]);
}

/// P05-TS23: every call carries `-c core.fsmonitor=false -c gc.auto=0 -c
/// maintenance.auto=false`; `--git-dir` comes first and the call's own
/// `-c` options last, just before its arguments (P05-TS17's exact walk).
#[test]
fn ts23_every_call_carries_the_three_config_options() {
    let stub = Stub::new("gr-config", &[]);
    let runner = stub.runner();
    let git_dir = stub.dir.join("admin");
    let walk = GitCall {
        cwd: &stub.dir,
        git_dir: Some(&git_dir),
        config: &[("core.commitGraph", "false")],
        args: &["rev-list", "--objects", "--missing=error", "0123abcd"],
        stdin: None,
        class: GitClass::Completeness,
    };
    assert!(runner.run(&walk).unwrap().success());
    for class in [GitClass::Read, GitClass::Write, GitClass::WorktreeRemove] {
        assert!(
            runner
                .run(&call(&stub.dir, class, &["x"]))
                .unwrap()
                .success()
        );
    }
    let fixed = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ];
    let calls = stub.calls();
    for c in &calls {
        let args: Vec<&str> = c.args.iter().map(String::as_str).collect();
        let from = usize::from(args.first().is_some_and(|a| a.starts_with("--git-dir=")));
        assert_eq!(&args[from..from + 6], fixed, "{args:?}");
    }
    let walked = stub.calls_of(&["rev-list"]);
    let args: Vec<&str> = walked[0].args.iter().map(String::as_str).collect();
    let mut want = vec![format!("--git-dir={}", git_dir.display())];
    want.extend(fixed.iter().map(|s| (*s).to_owned()));
    want.extend(
        [
            "-c",
            "core.commitGraph=false",
            "rev-list",
            "--objects",
            "--missing=error",
            "0123abcd",
        ]
        .map(str::to_owned),
    );
    assert_eq!(args, want);
}

/// P05-TS23: a call that exits non-zero with empty stdout is never a pass;
/// a death by signal is a non-zero exit too.
#[test]
fn ts23_nonzero_exit_with_empty_stdout_is_not_a_pass() {
    let stub = Stub::new("gr-exit", &[("STUB_GIT_EXIT", "128")]);
    let runner = stub.runner();
    let out = runner
        .run(&call(&stub.dir, GitClass::Read, &["rev-list", "HEAD"]))
        .unwrap();
    assert_eq!(out.end, GitEnd::Exit(128));
    assert!(out.stdout.is_empty());
    assert!(!out.success());

    let stub = Stub::new("gr-signal", &[("STUB_GIT_SIGNAL", "KILL")]);
    let out = stub
        .runner()
        .run(&call(&stub.dir, GitClass::Read, &["status"]))
        .unwrap();
    assert_eq!(out.end, GitEnd::Exit(128 + 9));
}

/// Stdin bytes reach the child (`update-ref --stdin`), and stdout and
/// stderr come back whole.
#[test]
fn stdin_and_output_pass_through() {
    let stub = Stub::new("gr-stdin", &[]);
    let got = stub.dir.join("stdin");
    let big = 200_000;
    let mut env = stub.env.clone();
    env.extend([
        ("STUB_GIT_STDIN".into(), got.clone().into()),
        ("STUB_GIT_STDOUT_BYTES".into(), big.to_string().into()),
        ("STUB_GIT_STDERR".into(), "warn".into()),
    ]);
    let runner = BoundedGit::system().with_env(env);
    let text = "start\ndelete refs/heads/a 0123\nprepare\ncommit\n".repeat(5_000);
    let c = GitCall {
        stdin: Some(text.as_bytes()),
        ..call(&stub.dir, GitClass::Write, &["update-ref", "--stdin"])
    };
    let out = runner.run(&c).unwrap();
    assert!(out.success());
    assert_eq!(out.stdout.len(), big);
    assert!(out.stdout.iter().all(|b| *b == b'x'));
    assert_eq!(out.stderr, b"warn");
    assert_eq!(std::fs::read_to_string(&got).unwrap(), text);
}

/// P05-TS23 and TS15: the child runs in its own process group.
#[test]
fn ts23_child_runs_in_its_own_process_group() {
    let stub = Stub::new("gr-group", &[]);
    assert!(
        stub.runner()
            .run(&call(&stub.dir, GitClass::Read, &["status"]))
            .unwrap()
            .success()
    );
    let c = &stub.calls_of(&["status"])[0];
    assert_eq!(c.pgid, c.pid, "the child leads its own group: {c:?}");
    assert_ne!(c.pgid, rustix::process::getpgrp().as_raw_nonzero().get());
    assert!(!alive(c.pid), "the child was reaped");
}

/// P05-TS23 and TS15: no child inherits the lock file's descriptor. The
/// stub reads the descriptor number itself; a descriptor whose
/// close-on-exec flag is cleared shows the check sees an inherited one. A
/// grandchild
/// that outlives git leaves the lock free.
#[test]
fn ts23_no_child_inherits_the_lock_descriptor() {
    use std::os::fd::AsRawFd;

    let stub = Stub::new("gr-lock", &[]);
    let lock_path = stub.dir.join("obj_1.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock.try_lock().unwrap();
    // Written through another descriptor: the lock's offset stays at 0.
    std::fs::write(&lock_path, "brot-lock-token\n").unwrap();
    // The same file opened again, with close-on-exec cleared: a child
    // inherits it (its own open file description, so its own offset).
    let inherited = std::fs::File::open(&lock_path).unwrap();
    rustix::io::fcntl_setfd(&inherited, rustix::io::FdFlags::empty()).unwrap();

    let probe = |fd: i32, linger: bool| {
        let mut env = stub.env.clone();
        env.extend([
            ("STUB_GIT_FD".into(), fd.to_string().into()),
            ("STUB_GIT_FD_TOKEN".into(), "brot-lock-token".into()),
        ]);
        if linger {
            env.push(("STUB_GIT_LINGER".into(), "5".into()));
        }
        let runner = BoundedGit::system().with_env(env);
        assert!(
            runner
                .run(&call(&stub.dir, GitClass::Write, &["probe"]))
                .unwrap()
                .success()
        );
        stub.calls_of(&["probe"]).pop().unwrap()
    };
    assert_eq!(
        probe(inherited.as_raw_fd(), false).fd.as_deref(),
        Some("open")
    );
    drop(inherited);
    let c = probe(lock.as_raw_fd(), true);
    assert_eq!(c.fd.as_deref(), Some("closed"));

    // The grandchild still runs; the lock is free once brot lets go.
    let grandchild = c.grandchild.unwrap();
    assert!(alive(grandchild));
    drop(lock);
    let again = std::fs::File::open(&lock_path).unwrap();
    // A sibling test in this process may fork a child while `lock` is
    // open; that child keeps a copy of the close-on-exec descriptor, and so
    // the lock, until its exec. Retry for up to 2 s, below the grandchild's
    // 5 s `STUB_GIT_LINGER` (P09 review m7).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while let Err(e) = again.try_lock() {
        assert!(
            std::time::Instant::now() < deadline,
            "a git descendant holds the lock: {e:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Retaken while the grandchild still runs: it does not hold the lock.
    assert!(alive(grandchild), "the grandchild ended before the retake");
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(grandchild).unwrap(),
        rustix::process::Signal::KILL,
    );
}

/// P05-TS17: the environment of the four tests holds none of the names
/// `git rev-parse --local-env-vars` prints, except `GIT_NO_REPLACE_OBJECTS=1`,
/// and holds `GIT_NO_LAZY_FETCH=1`. The list comes from the installed git:
/// a name only the stub's list has is removed too. Other classes keep them.
#[test]
fn ts17_completeness_env_clears_gits_local_vars() {
    let local = [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_FUTURE_LOCAL",
    ];
    let mut extra: Vec<(&str, &str)> = local.iter().map(|k| (*k, "set")).collect();
    extra.push(("STUB_GIT_EXTRA_LOCAL_VAR", "GIT_FUTURE_LOCAL"));
    let stub = Stub::new("gr-local", &extra);
    let runner = stub.runner();
    for _ in 0..2 {
        let walk = call(
            &stub.dir,
            GitClass::Completeness,
            &["rev-list", "--objects"],
        );
        assert!(runner.run(&walk).unwrap().success());
    }
    assert!(
        runner
            .run(&call(&stub.dir, GitClass::Read, &["status"]))
            .unwrap()
            .success()
    );

    let walks = stub.calls_of(&["rev-list"]);
    assert_eq!(walks.len(), 2);
    for c in &walks {
        for k in local {
            if k == "GIT_NO_REPLACE_OBJECTS" {
                assert_eq!(c.env(k), Some("1"));
            } else {
                assert_eq!(c.env(k), None, "{k}: {c:?}");
            }
        }
        assert_eq!(c.env("GIT_NO_LAZY_FETCH"), Some("1"));
        assert_eq!(c.env("GIT_OPTIONAL_LOCKS"), Some("0"));
    }
    // Read once per runner.
    assert_eq!(stub.calls_of(&["rev-parse", "--local-env-vars"]).len(), 1);
    let status = &stub.calls_of(&["status"])[0];
    for k in local {
        assert_eq!(
            status.env(k),
            Some("set"),
            "{k} is kept outside the four tests"
        );
    }
}

/// P05-TS17: when git's list cannot be read, a call of class
/// `Completeness` fails (the clean then refuses with `partial-clone`), and
/// the failure is not remembered.
#[test]
fn ts17_unreadable_local_env_vars_list_fails_the_call() {
    let stub = Stub::new("gr-nolist", &[("STUB_GIT_LOCAL_VARS_FAIL", "1")]);
    let runner = stub.runner();
    let walk = call(
        &stub.dir,
        GitClass::Completeness,
        &["rev-list", "--objects"],
    );
    let err = runner.run(&walk).unwrap_err();
    assert!(err.to_string().contains("--local-env-vars"), "{err}");
    assert!(runner.run(&walk).is_err());
    assert_eq!(stub.calls_of(&["rev-parse", "--local-env-vars"]).len(), 2);
    assert!(stub.calls_of(&["rev-list"]).is_empty(), "no walk ran");
    // A read-only call does not need the list.
    assert!(
        runner
            .run(&call(&stub.dir, GitClass::Read, &["status"]))
            .unwrap()
            .success()
    );
}

/// Plan choice O10: below git 2.45.0 every clean call is refused before it
/// runs; an unrecognised version is refused too. The version is read once.
#[test]
fn o10_a_git_older_than_the_floor_is_refused() {
    for (version, ok) in [
        ("2.44.1", false),
        ("2.39.4", false),
        ("2.45.0", true),
        ("2.54.0 (Apple Git-157)", true),
        ("unknown", false),
    ] {
        let stub = Stub::new("gr-version", &[("STUB_GIT_VERSION", version)]);
        let runner = stub.runner();
        for _ in 0..2 {
            let got = runner.run(&call(&stub.dir, GitClass::Read, &["status"]));
            assert_eq!(got.is_ok(), ok, "{version}: {got:?}");
            if !ok {
                let msg = got.unwrap_err().to_string();
                assert!(
                    msg.contains("2.45.0") || msg.contains("cannot tell the git version"),
                    "{msg}"
                );
            }
        }
        assert_eq!(stub.calls_of(&["status"]).len(), if ok { 2 } else { 0 });
        let reads = stub.calls_of(&["--version"]).len();
        assert_eq!(reads, if version == "unknown" { 2 } else { 1 }, "{version}");
    }
}

/// The installed git: its `--local-env-vars` list is read and applied, and
/// the version floor passes (the gate's `git --version` is printed on
/// failure).
#[test]
fn real_git_passes_the_floor_and_lists_local_vars() {
    let repo = support::repo::Repo::init("gr-real");
    let head = repo.head();
    let args = ["rev-list", "--objects", "--missing=error", &head];
    let walk = GitCall {
        config: &[("core.commitGraph", "false")],
        ..call(&repo.path, GitClass::Completeness, &args)
    };
    let out = GitRunner.run(&walk).unwrap();
    assert!(out.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        out.stdout.is_empty(),
        "the walk's stdout is drained, not kept"
    );
    let v = bitrot_sanitation::git_run::system().version().unwrap();
    assert!(v >= bitrot_sanitation::git_run::MIN_GIT_VERSION, "{v}");
}

/// The binary's semantic `GitCli` reads run through the runner: with the
/// stub first on `PATH` (forwarding to the real git), `brot object
/// register` of a worktree makes only calls with the fixed options and
/// variables.
#[test]
fn ts23_brot_git_calls_follow_the_rules_with_a_stub_on_path() {
    let repo = support::repo::Repo::init("gr-binary");
    let wt = repo.add_worktree("wt", "topic");
    let sandbox = support::brot::Sandbox::new("gr-binary-home");
    let log = sandbox.dir.join("git.log");
    let real = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_owned();
    let mut path = OsString::from(stub_dir());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    sandbox
        .cmd(&[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
        ])
        .env("PATH", path)
        .env("STUB_GIT_LOG", &log)
        .env("STUB_GIT_REAL", &real)
        .env("GIT_DIR", "/nowhere")
        .env("GIT_WORK_TREE", "/nowhere")
        .env("LC_ALL", "fr_FR.UTF-8")
        .assert()
        .success();
    let stub = Stub {
        _guard: None,
        dir: sandbox.dir.clone(),
        log,
        env: Vec::new(),
    };
    let calls = stub.calls();
    assert!(!calls.is_empty(), "brot ran git through the stub");
    for c in &calls {
        assert!(
            c.args
                .windows(2)
                .any(|w| w == ["-c", "core.fsmonitor=false"]),
            "{c:?}"
        );
        assert_eq!(c.env("GIT_DIR"), None);
        assert_eq!(c.env("GIT_WORK_TREE"), None);
        assert_eq!(c.env("LC_ALL"), Some("C"));
        assert_eq!(c.env("GIT_NO_LAZY_FETCH"), Some("1"));
        assert_eq!(c.env("GIT_OPTIONAL_LOCKS"), Some("0"));
        assert_eq!(c.pgid, c.pid);
    }
}

/// A `gh` for one test: a wrapper in the test's own directory that sets
/// the stub's variables and runs `tests/fixtures/bin/gh`.
fn gh_stub(label: &str, vars: &[(&str, &str)]) -> (support::TempDirGuard, PathBuf, PathBuf) {
    let dir = support::temp_dir(label);
    let log = dir.join("gh.log");
    let mut text = String::from("#!/bin/sh\n");
    for (k, v) in vars {
        text.push_str(&format!("{k}='{v}'; export {k}\n"));
    }
    text.push_str(&format!(
        "STUB_GH_LOG='{}'; export STUB_GH_LOG\nexec '{}' \"$@\"\n",
        log.display(),
        stub_dir().join("gh").display()
    ));
    let wrapper = dir.join("gh");
    std::fs::write(&wrapper, text).expect("gh stub fixture");
    std::fs::set_permissions(
        &wrapper,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("gh stub fixture");
    (dir, wrapper, log)
}

fn gh_log(log: &Path) -> Vec<(i32, i32, Vec<String>, Option<i32>)> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut out: Vec<(i32, i32, Vec<String>, Option<i32>)> = Vec::new();
    for line in text.lines() {
        let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
        match tag {
            "call" => out.push((0, 0, Vec::new(), None)),
            "pid" => {
                out.last_mut().expect("gh stub fixture").0 = rest.parse().expect("gh stub fixture")
            }
            "pgid" => {
                out.last_mut().expect("gh stub fixture").1 = rest.parse().expect("gh stub fixture")
            }
            "arg" => out
                .last_mut()
                .expect("gh stub fixture")
                .2
                .push(rest.to_owned()),
            "grandchild" => out.last_mut().expect("gh stub fixture").3 = rest.parse().ok(),
            _ => {}
        }
    }
    out
}

const PR: &str = "https://github.com/o/r/pull/7";

/// The clean's `gh pr view` and `gh pr close`: their argument vectors, the
/// three states, and each call in its own process group.
#[test]
fn ts23_gh_effects_read_and_close() {
    use bitrot_sanitation::adapters::GhCli;
    use bitrot_sanitation_core::ports::{ForgeEffects, PrState};
    for (state, want) in [
        ("OPEN", PrState::Open),
        ("MERGED", PrState::Merged),
        ("CLOSED", PrState::Closed),
    ] {
        let (_dir, gh, log) = gh_stub("gh-state", &[("STUB_GH_STATE", state)]);
        assert_eq!(GhCli::with_program(&gh).pr_view(PR).unwrap(), want);
        let calls = gh_log(&log);
        assert_eq!(calls[0].2, ["pr", "view", "--json", "state", "--", PR]);
        assert_eq!(calls[0].0, calls[0].1, "gh leads its own process group");
    }
    let (_dir, gh, log) = gh_stub("gh-close", &[]);
    GhCli::with_program(&gh).pr_close(PR).unwrap();
    assert_eq!(gh_log(&log)[0].2, ["pr", "close", "--", PR]);

    let (_dir, gh, _) = gh_stub("gh-nostate", &[]);
    let e = GhCli::with_program(&gh).pr_view(PR).unwrap_err();
    assert_eq!(e.code(), bitrot_sanitation_core::ErrorCode::ExternalTool);
}

/// P30-TS02: `GhCli::prs_for_branch` runs `gh pr list --repo <o/r> --head <branch>
/// --state all --json number,url,state,headRefOid,mergedAt --limit 10` in its own
/// process group, parses all states, handles empty/invalid responses, defends against
/// leading-dash branch names, and preserves auth/network/tool failure classification.
#[test]
fn p30_ts02_gh_prs_for_branch_args_parsing_and_failures() {
    use bitrot_sanitation::adapters::GhCli;
    use bitrot_sanitation_core::ErrorCode;
    use bitrot_sanitation_core::ports::{BranchPrInfo, ForgeEffects, PrState};

    let sha1 = "a".repeat(40);
    let sha2 = "b".repeat(40);
    let sha3 = "c".repeat(40);
    let payload = format!(
        r#"[
            {{"number":42,"url":"https://github.com/o/r/pull/42","state":"MERGED","headRefOid":"{sha1}","mergedAt":"2026-12-17T10:00:00Z","isCrossRepository":false}},
            {{"number":41,"url":"https://github.com/o/r/pull/41","state":"CLOSED","headRefOid":"{sha2}","mergedAt":null,"isCrossRepository":false}},
            {{"number":43,"url":"https://github.com/o/r/pull/43","state":"OPEN","headRefOid":"{sha3}","mergedAt":null,"isCrossRepository":false}}
        ]"#
    );
    let (_dir, gh, log) = gh_stub("gh-branch-prs", &[("STUB_GH_PR_LIST", &payload)]);
    let prs = GhCli::with_program(&gh)
        .prs_for_branch("o/r", "feat/topic")
        .unwrap();
    assert_eq!(
        prs,
        vec![
            BranchPrInfo {
                number: 42,
                url: "https://github.com/o/r/pull/42".to_owned(),
                state: PrState::Merged,
                head_ref_oid: sha1,
                merged_at: Some("2026-12-17T10:00:00Z".to_owned()),
                is_cross_repository: Some(false),
                head_repo_owner: None,
            },
            BranchPrInfo {
                number: 41,
                url: "https://github.com/o/r/pull/41".to_owned(),
                state: PrState::Closed,
                head_ref_oid: sha2,
                merged_at: None,
                is_cross_repository: Some(false),
                head_repo_owner: None,
            },
            BranchPrInfo {
                number: 43,
                url: "https://github.com/o/r/pull/43".to_owned(),
                state: PrState::Open,
                head_ref_oid: sha3,
                merged_at: None,
                is_cross_repository: Some(false),
                head_repo_owner: None,
            },
        ]
    );
    let calls = gh_log(&log);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, calls[0].1, "gh leads its own process group");
    assert_eq!(
        calls[0].2,
        [
            "pr",
            "list",
            "--repo",
            "o/r",
            "--head",
            "feat/topic",
            "--state",
            "all",
            "--json",
            "number,url,state,headRefOid,mergedAt,isCrossRepository,headRepositoryOwner",
            "--limit",
            "101",
        ]
    );

    // Empty array parses to empty vec.
    let (_dir, gh, _) = gh_stub("gh-branch-prs-empty", &[("STUB_GH_PR_LIST", "[]")]);
    assert_eq!(
        GhCli::with_program(&gh)
            .prs_for_branch("o/r", "none")
            .unwrap(),
        Vec::new()
    );

    // Leading-dash branch name uses `--head=<branch>` so pflag cannot treat it as a flag.
    let (_dir, gh, log) = gh_stub("gh-branch-prs-dash", &[("STUB_GH_PR_LIST", "[]")]);
    GhCli::with_program(&gh)
        .prs_for_branch("o/r", "-odd")
        .unwrap();
    assert_eq!(
        gh_log(&log)[0].2,
        [
            "pr",
            "list",
            "--repo",
            "o/r",
            "--head=-odd",
            "--state",
            "all",
            "--json",
            "number,url,state,headRefOid,mergedAt,isCrossRepository,headRepositoryOwner",
            "--limit",
            "101",
        ]
    );

    // Invalid JSON -> ExternalTool.
    let (_dir, gh, _) = gh_stub("gh-branch-prs-bad", &[("STUB_GH_PR_LIST", "not-json")]);
    assert_eq!(
        GhCli::with_program(&gh)
            .prs_for_branch("o/r", "topic")
            .unwrap_err()
            .code(),
        ErrorCode::ExternalTool
    );

    // Unauthenticated / network / tool failures keep their classifications.
    for (vars, code) in [
        (
            vec![
                ("STUB_GH_EXIT", "4"),
                ("STUB_GH_STDERR", "please run: gh auth login"),
            ],
            ErrorCode::GhUnauthenticated,
        ),
        (
            vec![
                ("STUB_GH_EXIT", "1"),
                ("STUB_GH_STDERR", "error connecting to api.github.com"),
            ],
            ErrorCode::Transport,
        ),
        (
            vec![("STUB_GH_EXIT", "1"), ("STUB_GH_STDERR", "HTTP 404")],
            ErrorCode::ExternalTool,
        ),
    ] {
        let (_dir, gh, _) = gh_stub("gh-branch-prs-fail", &vars);
        assert_eq!(
            GhCli::with_program(&gh)
                .prs_for_branch("o/r", "topic")
                .unwrap_err()
                .code(),
            code,
            "{vars:?}"
        );
    }
}

/// P05-TS17: when git's `--local-env-vars` list cannot be read, the
/// completeness check refuses with `partial-clone` (not `BROT103`); a git
/// below the version floor is `BROT103`.
#[test]
fn ts17_an_unreadable_list_refuses_and_an_old_git_is_brot103() {
    use bitrot_sanitation::adapters::{GitCli, SystemFs};
    use bitrot_sanitation::fs::SystemFsAt;
    use bitrot_sanitation::mounts::SystemMounts;
    use bitrot_sanitation_core::clean::git::completeness;
    use bitrot_sanitation_core::clean::{CleanEnv, RefusalKey};
    use bitrot_sanitation_core::fakes::FakeForgeEffects;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::types::CheckPorts;

    let check = |stub: &Stub| {
        std::fs::create_dir_all(stub.dir.join("objects")).expect("objects dir");
        let at = SystemFsAt::new();
        let forge = FakeForgeEffects::new();
        let env = CleanEnv {
            db_dir: "/nonexistent/db".into(),
            db_file: "/nonexistent/db/brot.db".into(),
            uid: 0,
            home: "/nonexistent/home".into(),
            data_dir: "/nonexistent/data".into(),
            config_paths: Vec::new(),
        };
        let git = stub.runner();
        let ports = CheckPorts {
            local: Ports {
                fs: &SystemFs,
                git: &GitCli,
            },
            at: &at,
            mounts: &SystemMounts,
            git: &git,
            forge: &forge,
            check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &env,
        };
        completeness::check(&stub.dir, &["a".repeat(40).as_str()], &ports)
    };

    let stub = Stub::new(
        "gr-c-nolist",
        &[("STUB_GIT_EXIT", "1"), ("STUB_GIT_LOCAL_VARS_FAIL", "1")],
    );
    let r = check(&stub).unwrap().expect("refused");
    assert_eq!(r.key, RefusalKey::PartialClone);
    assert!(r.message.contains("--local-env-vars"), "{}", r.message);
    assert!(stub.calls_of(&["rev-list"]).is_empty());

    let stub = Stub::new(
        "gr-c-old",
        &[("STUB_GIT_EXIT", "1"), ("STUB_GIT_VERSION", "2.44.0")],
    );
    let e = check(&stub).unwrap_err();
    assert_eq!(e.code, bitrot_sanitation_core::ErrorCode::ExternalTool);
    assert!(e.message.contains("2.45.0"), "{}", e.message);
}

/// A child that exits 0 without reading its stdin does not pass: the
/// transaction it was given was not taken whole.
#[test]
fn a_child_that_ignores_its_stdin_does_not_pass() {
    let stub = Stub::new("gr-nostdin", &[]);
    let big = "x".repeat(1 << 20);
    let c = GitCall {
        stdin: Some(big.as_bytes()),
        ..call(&stub.dir, GitClass::Write, &["update-ref", "--stdin"])
    };
    let e = stub.runner().run(&c).unwrap_err();
    assert!(e.to_string().contains("stdin"), "{e}");
}

/// The completeness walk's stdout is read to its end but not kept: 50 MB
/// of output comes back empty and the call passes; git's stderr is kept,
/// and a walk that prints and then fails still fails.
#[test]
fn the_walk_output_is_drained_not_kept() {
    let stub = Stub::new("gr-drain", &[("STUB_GIT_STDOUT_BYTES", "50000000")]);
    let walk = call(
        &stub.dir,
        GitClass::Completeness,
        &["rev-list", "--objects"],
    );
    let out = stub.runner().run(&walk).unwrap();
    assert!(out.success());
    assert!(out.stdout.is_empty());

    // Another class keeps it.
    let read = call(&stub.dir, GitClass::Read, &["rev-list", "--objects"]);
    assert_eq!(stub.runner().run(&read).unwrap().stdout.len(), 50_000_000);

    let stub = Stub::new(
        "gr-drain-fail",
        &[
            ("STUB_GIT_STDOUT_BYTES", "1000000"),
            ("STUB_GIT_STDERR", "fatal: missing blob object 'abc'"),
            ("STUB_GIT_EXIT", "128"),
        ],
    );
    let out = stub.runner().run(&walk_in(&stub)).unwrap();
    assert_eq!(out.end, GitEnd::Exit(128));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"fatal: missing blob object 'abc'");
}

fn walk_in(stub: &Stub) -> GitCall<'_> {
    call(
        &stub.dir,
        GitClass::Completeness,
        &["rev-list", "--objects"],
    )
}

/// The time-limit tests: each waits for a 2 s limit, long enough that a
/// stub on a loaded machine has started its grandchild before the limit.
mod slow {
    use super::*;

    /// P05-TS23 and TS15: a call that exceeds its time limit is killed with its
    /// whole process group (a grandchild that holds the output pipes too) and
    /// reaped before `run` returns; `git worktree remove` has its own, longer
    /// limit.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts23_time_limit_kills_the_whole_group_and_reaps() {
        let _v = support::repo::VersionOnFailure;
        let limits = Limits {
            call: Duration::from_millis(500),
            worktree_remove: Duration::from_secs(10),
        };
        let stub = Stub::new("gr-limit", &[("STUB_GIT_SLEEP", "30")]);
        let runner = stub.runner().with_limits(limits);
        let started = Instant::now();
        let out = runner
            .run(&call(&stub.dir, GitClass::Read, &["status"]))
            .unwrap();
        let took = started.elapsed();
        assert_eq!(out.end, GitEnd::TimedOut);
        assert!(took < Duration::from_secs(10), "took {took:?}");
        let c = &stub.calls_of(&["status"])[0];
        assert!(!alive(c.pid), "the child is reaped when run returns");
        let grandchild = c.grandchild.expect("the stub logged its grandchild");
        let gone_by = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(grandchild),
            "the grandchild was killed with the group"
        );

        // A child that exits at once while its grandchild keeps the pipes open
        // has not finished: the whole group is stopped at the limit.
        let stub = Stub::new("gr-hold", &[("STUB_GIT_HOLD", "30")]);
        let out = stub
            .runner()
            .with_limits(limits)
            .run(&call(&stub.dir, GitClass::Read, &["status"]))
            .unwrap();
        assert_eq!(out.end, GitEnd::TimedOut);
        let grandchild = stub.calls_of(&["status"])[0].grandchild.unwrap();
        let gone_by = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(grandchild));

        // `git worktree remove` gets its own limit; the same sleep under the
        // class `Write` limit is stopped.
        let stub = Stub::new("gr-remove", &[("STUB_GIT_SLEEP", "1")]);
        let runner = stub.runner().with_limits(limits);
        let out = runner
            .run(&call(
                &stub.dir,
                GitClass::WorktreeRemove,
                &["worktree", "remove", "w"],
            ))
            .unwrap();
        assert_eq!(out.end, GitEnd::Exit(0));
        let out = runner
            .run(&call(
                &stub.dir,
                GitClass::Write,
                &["update-ref", "-d", "x"],
            ))
            .unwrap();
        assert_eq!(out.end, GitEnd::TimedOut);
    }

    /// P05-TS23: a `gh` call that exceeds its time limit is killed with its
    /// whole process group and is `BROT102`; a login request is `BROT401`; a
    /// connection failure `BROT102`; any other failure `BROT103`.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts23_gh_failures_and_the_time_limit() {
        use bitrot_sanitation::adapters::GhCli;
        use bitrot_sanitation_core::ErrorCode;
        use bitrot_sanitation_core::ports::ForgeEffects;

        let (_dir, gh, log) = gh_stub("gh-slow", &[("STUB_GH_SLEEP", "30")]);
        let started = Instant::now();
        let e = GhCli::with_program(&gh)
            .with_effects_timeout(Duration::from_millis(500))
            .pr_close(PR)
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(e.code(), ErrorCode::Transport, "{e:?}");
        let call = &gh_log(&log)[0];
        assert!(!alive(call.0), "gh is reaped");
        let grandchild = call.3.unwrap();
        let gone_by = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(grandchild), "the whole group was killed");

        for (vars, code) in [
            (
                vec![
                    ("STUB_GH_EXIT", "4"),
                    (
                        "STUB_GH_STDERR",
                        "To get started with GitHub CLI, please run:  gh auth login",
                    ),
                ],
                ErrorCode::GhUnauthenticated,
            ),
            (
                vec![
                    ("STUB_GH_EXIT", "1"),
                    ("STUB_GH_STDERR", "error connecting to api.github.com"),
                ],
                ErrorCode::Transport,
            ),
            (
                vec![
                    ("STUB_GH_EXIT", "1"),
                    (
                        "STUB_GH_STDERR",
                        "GraphQL: Could not resolve to a PullRequest",
                    ),
                ],
                ErrorCode::ExternalTool,
            ),
        ] {
            let (_dir, gh, _) = gh_stub("gh-fail", &vars);
            let cli = GhCli::with_program(&gh);
            assert_eq!(cli.pr_view(PR).unwrap_err().code(), code, "{vars:?}");
            assert_eq!(cli.pr_close(PR).unwrap_err().code(), code, "{vars:?}");
        }
    }
}
