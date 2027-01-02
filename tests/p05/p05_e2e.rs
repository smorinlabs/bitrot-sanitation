//! End to end through the real binary and real git: the Deliverable
//! transcript of the P05 entry in `PROJECTS.md`.
//!
//! The transcript is a sketch of the output; these tests assert what each
//! of its lines promises, not its wording: the plan's backup ref at HEAD,
//! the `git worktree remove` call, the ignored files listed, the undo
//! command, the checks passed, `cleaned`; for a remote branch, the leased
//! push printed with the tracking ref's SHA, nothing run, and
//! `mark-cleaned` afterwards. Every git call goes through the stub `git`
//! of `tests/fixtures/bin` with `STUB_GIT_REAL`, so its argument vector is
//! logged; every remote is a local bare repository.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;
use crate::wts;

use std::path::{Path, PathBuf};

use p05::{Lab, Out, StubCall};
use support::repo::git;

/// The transcript's repository: a bare `origin`, a clone `x` whose
/// `.gitignore` names `debug.log` and `target/`, and a linked worktree `x-fix`
/// on branch `fix` with one commit pushed with an upstream, holding an
/// ignored `debug.log` and `target/`. (Before P41 the ignored file was a
/// `.env`; a gitignored stateful file now raises `BROT506:stateful-file`,
/// which `p41_stateful_ignored.rs` covers.)
struct Fixture {
    root: support::TempDirGuard,
    origin: PathBuf,
    x: PathBuf,
    wt: PathBuf,
    head: String,
}

fn fixture(label: &str) -> Fixture {
    let root = support::temp_dir(label);
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    let origin = root.join("origin.git");
    git(&root, &["clone", "-q", "origin.git", "x"]);
    let x = root.join("x");
    std::fs::write(x.join(".gitignore"), "debug.log\ntarget/\n").unwrap();
    std::fs::write(x.join("a.txt"), "a\n").unwrap();
    git(&x, &["add", "-A"]);
    git(&x, &["commit", "-q", "-m", "base"]);
    git(&x, &["push", "-q", "origin", "HEAD:main"]);
    let wt = root.join("x-fix");
    git(
        &x,
        &["worktree", "add", "-q", "-b", "fix", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("fix.txt"), "fix\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "fix"]);
    git(&wt, &["push", "-q", "-u", "origin", "fix"]);
    git(&x, &["merge", "-q", "--no-ff", "-m", "merge fix", "fix"]);
    git(&x, &["push", "-q", "origin", "main"]);
    std::fs::write(wt.join("debug.log"), "log\n").unwrap();
    std::fs::create_dir_all(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/out"), "o\n").unwrap();
    let head = git(&wt, &["rev-parse", "HEAD"]);
    Fixture {
        root,
        origin,
        x,
        wt,
        head,
    }
}

/// On a failing test, print what a CI log needs to explain it: the
/// sandbox and log paths (kept on disk), the object's row and claim, the
/// quarantine rows, `git worktree list`, and every stub git call.
struct OnFailure<'a> {
    lab: &'a Lab,
    id: String,
    repo: PathBuf,
    logs: PathBuf,
}

impl Drop for OnFailure<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        eprintln!("=== failure report (paths are kept)");
        eprintln!("sandbox: {}", self.lab.sb.dir.display());
        eprintln!("logs: {}", self.logs.display());
        let db = self.lab.db();
        let row: Result<(String, String, i64), _> = db.query_row(
            "SELECT status, status_reason, needs_validation FROM objects WHERE id = ?1",
            [p05::num(&self.id)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        );
        eprintln!("{}: {row:?}", self.id);
        eprintln!("claims: {}", self.lab.claims(&self.id));
        eprintln!("quarantine row: {:?}", self.lab.qrow(&self.id));
        let wl = support::repo::git_cmd(&self.repo)
            .args(["worktree", "list", "--porcelain"])
            .output();
        if let Ok(o) = wl {
            eprintln!(
                "git worktree list:\n{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
        }
        let actions = self.lab.one::<String>(
            "SELECT coalesce(group_concat(action || ' ' || detail, char(10)), '') FROM action_log",
            [],
        );
        eprintln!("actions:\n{actions}");
        for name in ["dry.log", "clean.log"] {
            for c in p05::stub_calls(&self.logs.join(name)) {
                eprintln!("{name}: git {:?}", c.args);
            }
        }
    }
}

/// Every ref of `dir` with its value.
fn refs(dir: &Path) -> String {
    git(dir, &["for-each-ref", "--format=%(refname) %(objectname)"])
}

/// `brot <args>` through the stub `git` (logging to `log`, running the
/// real git).
fn logged(lab: &Lab, args: &[&str], log: &Path) -> Out {
    let real = p05::real_git();
    let path = p05::path_with(&p05::stub_bin());
    let path = path.to_str().unwrap().to_owned();
    lab.run_env(
        args,
        &[
            ("PATH", &path),
            ("STUB_GIT_LOG", log.to_str().unwrap()),
            ("STUB_GIT_REAL", &real),
        ],
    )
}

fn commands(log: &Path) -> Vec<Vec<String>> {
    p05::stub_calls(log)
        .iter()
        .map(|c: &StubCall| c.command().iter().map(|s| (*s).to_owned()).collect())
        .collect()
}

/// No call of `calls` fetches or pushes.
fn assert_no_network(calls: &[Vec<String>]) {
    for c in calls {
        let verb = c.first().map(String::as_str);
        assert!(
            !matches!(
                verb,
                Some("fetch" | "push" | "pull" | "ls-remote" | "clone")
            ),
            "a network git call: {c:?}"
        );
    }
}

mod slow {
    use super::*;

    /// The Deliverable, worktree half (updated for P28 default `archive` mode):
    /// `brot object clean obj_9 --dry-run` prints the plan (the backup ref at
    /// HEAD, the worktree archive, the worktree removal, the ignored files
    /// that will be deleted, `brot object restore <id>`) and changes nothing;
    /// `brot object clean obj_9` then reports `quarantined`, with the same
    /// plan, after one `git update-ref --stdin` and one
    /// `git -c status.showUntrackedFiles=all worktree remove <path>`; the
    /// branch and the backup ref keep the commit, and `brot object restore`
    /// brings the worktree back.
    #[test]
    #[ignore = "slow: real git, several runs of the binary"]
    fn deliverable_a_worktree_is_planned_then_cleaned() {
        let f = fixture("e2e-wt");
        let lab = Lab::new("e2e-wt");
        let id = lab.register_path(&f.wt, "worktree");
        let logs = support::temp_dir("e2e-wt-logs");
        let _report = OnFailure {
            lab: &lab,
            id: id.clone(),
            repo: f.x.clone(),
            logs: logs.to_path_buf(),
        };
        let n = p05::num(&id);
        let backup = format!("refs/brot/backup/{n}/1");
        let refs_before = refs(&f.x);

        // The dry run.
        let dry_log = logs.join("dry.log");
        let before = lab.snapshot();
        let dry = logged(
            &lab,
            &["object", "clean", &id, "--dry-run", "-o", "json"],
            &dry_log,
        );
        assert_eq!(dry.code, Some(0), "{}", dry.text());
        let dv = dry.json();
        let plan = &dv["clean"]["objects"][0]["plan"];
        assert_eq!(dv["clean"]["objects"][0]["outcome"], "planned", "{dv}");
        assert_eq!(plan["mode"], "archive", "{plan}");
        assert_eq!(
            plan["backup_refs"],
            serde_json::json!([format!("{backup} -> {}", f.head)]),
            "{plan}"
        );
        assert_eq!(
            plan["ignored"],
            serde_json::json!(["debug.log", "target/"]),
            "{plan}"
        );
        assert_eq!(
            plan["restore_command"],
            serde_json::json!(format!("brot object restore {id}")),
            "{plan}"
        );
        let effects: Vec<&str> = plan["effects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["effect"].as_str().unwrap())
            .collect();
        assert_eq!(
            effects,
            ["GitBackupRefs", "GitWorktreeArchive", "GitWorktreeRemove"],
            "{plan}"
        );
        assert_eq!(plan["effects"][2]["force"], false, "{plan}");
        // The table form says the same, with the checks it passed.
        let table = lab.ok(&["object", "clean", &id, "--dry-run"]);
        for needle in [
            format!("{id} planned"),
            format!("backup ref: {backup}\n    Commit: {}", f.head),
            "Permanent loss: ignored paths and contents".to_owned(),
            "    debug.log\n".to_owned(),
            "    target/\n".to_owned(),
            format!("Restore before purge: brot object restore {id}"),
        ] {
            assert!(table.stdout.contains(&needle), "{needle}\n{}", table.text());
        }
        lab.snapshot().assert_same(&before, "the dry run");
        assert_eq!(refs(&f.x), refs_before, "the dry run wrote no ref");
        assert!(f.wt.join("debug.log").is_file() && f.wt.join("target/out").is_file());
        let dry_calls = commands(&dry_log);
        assert!(!dry_calls.is_empty(), "the dry run went through the stub");
        assert!(
            dry_calls
                .iter()
                .all(|c| c.first().map(String::as_str) != Some("update-ref")
                    && !(c.first().map(String::as_str) == Some("worktree")
                        && c.get(1).map(String::as_str) == Some("remove"))),
            "{dry_calls:?}"
        );
        assert_no_network(&dry_calls);

        // The real run.
        let log = logs.join("clean.log");
        let out = logged(&lab, &["object", "clean", &id, "-o", "json"], &log);
        assert_eq!(out.code, Some(0), "{}", out.text());
        let v = out.json();
        assert_eq!(v["clean"]["objects"][0]["outcome"], "quarantined", "{v}");
        let ran = &v["clean"]["objects"][0]["plan"];
        for key in [
            "backup_refs",
            "ignored",
            "effects",
            "restore_command",
            "roots",
        ] {
            assert_eq!(
                ran[key], plan[key],
                "the executed plan's {key} equals the dry run's"
            );
        }
        assert_eq!(lab.status(&id), "quarantined");
        let calls = commands(&log);
        assert_no_network(&calls);
        let update_refs: Vec<_> = calls
            .iter()
            .filter(|c| c.first().map(String::as_str) == Some("update-ref"))
            .collect();
        assert_eq!(update_refs.len(), 1, "{calls:?}");
        assert_eq!(update_refs[0][1], "--stdin", "{calls:?}");
        let raw = p05::stub_calls(&log);
        let removes: Vec<&StubCall> = raw
            .iter()
            .filter(|c| {
                let cmd = c.command();
                cmd.first() == Some(&"worktree") && cmd.get(1) == Some(&"remove")
            })
            .collect();
        assert_eq!(removes.len(), 1, "{calls:?}");
        let rm = removes[0];
        assert!(
            rm.args
                .windows(2)
                .any(|w| w[0] == "-c" && w[1] == "status.showUntrackedFiles=all"),
            "{rm:?}"
        );
        assert_eq!(
            rm.command().last().copied(),
            Some(f.wt.to_str().unwrap()),
            "{rm:?}"
        );
        assert!(!rm.command().contains(&"--force"), "{rm:?}");
        assert!(
            !f.wt.exists(),
            "the worktree and its ignored files are deleted"
        );
        assert_eq!(git(&f.x, &["rev-parse", &backup]), f.head);
        assert_eq!(git(&f.x, &["rev-parse", "refs/heads/fix"]), f.head);
        // A second clean refuses because the worktree is quarantined.
        let again = lab.run(&["object", "clean", &id]);
        again.assert_code(5, "BROT503");
        // "to get it back": `brot object restore` restores the worktree at the
        // branch.
        lab.ok(&["object", "restore", &id]);
        assert_eq!(git(&f.wt, &["rev-parse", "HEAD"]), f.head);
        let _ = (&f.root, &f.origin);
    }

    /// The Deliverable, remote-branch half: `brot object clean obj_14` on a
    /// remote branch prints the leased push, with the tracking ref's SHA and
    /// full ref names, and `then: brot object mark-cleaned obj_14`; it runs
    /// nothing (no push, refs of the clone and of the remote unchanged) and
    /// writes no status. Before the push `mark-cleaned` refuses (the tracking
    /// ref still says the branch exists); after the test runs the printed
    /// push itself, `mark-cleaned` records the object `cleaned`.
    #[test]
    #[ignore = "slow: real git, several runs of the binary"]
    fn deliverable_a_remote_branch_prints_the_leased_push() {
        let f = fixture("e2e-rb");
        let lab = Lab::new("e2e-rb");
        let id = lab.register(
            "fix",
            "branch",
            &["--repo", f.x.to_str().unwrap(), "--remote", "origin"],
        );
        let tracking = git(&f.x, &["rev-parse", "refs/remotes/origin/fix"]);
        assert_eq!(tracking, f.head);
        let (clone_refs, remote_refs) = (refs(&f.x), refs(&f.origin));
        let log_dir = support::temp_dir("e2e-rb-logs");
        let log = log_dir.join("rb.log");
        let out = logged(&lab, &["object", "clean", &id, "-o", "json"], &log);
        assert_eq!(out.code, Some(0), "{}", out.text());
        let v = out.json();
        let o = &v["clean"]["objects"][0];
        assert_eq!(o["outcome"], "printed", "{v}");
        let e = &o["plan"]["effects"][0];
        assert_eq!(e["effect"], "PrintCommand", "{v}");
        assert_eq!(
            e["command"],
            format!(
                "git push '--force-with-lease=refs/heads/fix:{tracking}' origin :refs/heads/fix"
            ),
            "{v}"
        );
        assert!(
            e["then"]
                .as_str()
                .unwrap()
                .starts_with(&format!("brot object mark-cleaned {id}")),
            "{v}"
        );
        let table = lab.ok(&["object", "clean", &id]);
        assert!(
            table.stdout.contains(&format!(
                "git push '--force-with-lease=refs/heads/fix:{tracking}' origin :refs/heads/fix"
            )) && table
                .stdout
                .contains(&format!("then: brot object mark-cleaned {id}")),
            "{}",
            table.text()
        );
        assert_no_network(&commands(&log));
        assert_eq!(refs(&f.x), clone_refs, "brot ran nothing in the clone");
        assert_eq!(
            refs(&f.origin),
            remote_refs,
            "brot ran nothing on the remote"
        );
        assert_eq!(lab.status(&id), "active", "printing writes no status");
        assert_eq!(lab.claims(&id), 0);
        lab.run(&["object", "mark-cleaned", &id])
            .assert_code(5, "BROT503");
        // The person runs the printed push.
        git(
            &f.x,
            &[
                "push",
                "-q",
                &format!("--force-with-lease=refs/heads/fix:{tracking}"),
                "origin",
                ":refs/heads/fix",
            ],
        );
        assert!(!refs(&f.origin).contains("refs/heads/fix"));
        lab.ok(&["object", "mark-cleaned", &id]);
        assert_eq!(lab.status(&id), "cleaned");
    }

    // ---- P05-TS08: a dry run changes nothing (binary level) ------------

    /// `brot <args>` with stdin, stdout and stderr on a pseudo-terminal
    /// (`script`), with the environment of `Lab::run`.
    fn at_tty(lab: &Lab, args: &[&str]) -> Out {
        let brot = env!("CARGO_BIN_EXE_brot");
        let mut c = std::process::Command::new("script");
        #[cfg(target_os = "macos")]
        {
            c.arg("-q").arg("/dev/null").arg(brot).args(args);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let quoted: Vec<String> = std::iter::once(brot)
                .chain(args.iter().copied())
                .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
                .collect();
            c.args(["-q", "-e", "-c", &quoted.join(" "), "/dev/null"]);
        }
        c.env("HOME", &lab.sb.dir)
            .env("XDG_CONFIG_HOME", lab.sb.dir.join("config"))
            .env("XDG_CONFIG_DIRS", lab.sb.dir.join("config-dirs"))
            .env("XDG_DATA_HOME", lab.sb.dir.join("xdg-data"))
            .env("XDG_STATE_HOME", lab.sb.dir.join("state"))
            .env("XDG_CACHE_HOME", lab.sb.dir.join("cache"))
            .env("BROT_DB", &lab.sb.db)
            .env("CODEX_THREAD_ID", p05::AGENT)
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT")
            .current_dir(support::isolated_cwd())
            .stdin(std::process::Stdio::null());
        for key in support::SESSION_ENV
            .into_iter()
            .chain(support::HARNESS_CONFIG_ENV)
        {
            if key != "XDG_DATA_HOME" && key != "CODEX_THREAD_ID" {
                c.env_remove(key);
            }
        }
        let o = c.output().unwrap();
        Out {
            code: o.status.code(),
            signal: None,
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    /// What a dry run must leave as it was, beyond the database and the
    /// sandbox tree: every ref, the worktree's index file, `hook.log`, the
    /// backups directory, and no `FETCH_HEAD`.
    #[derive(Debug, PartialEq)]
    struct GitState {
        refs: String,
        index: Vec<u8>,
        fetch_head: bool,
        hook_log: Option<Vec<u8>>,
        backups: Vec<PathBuf>,
    }

    fn git_state(lab: &Lab, f: &Fixture) -> GitState {
        let entry = PathBuf::from(git(&f.wt, &["rev-parse", "--absolute-git-dir"]));
        GitState {
            refs: refs(&f.x),
            index: std::fs::read(entry.join("index")).unwrap(),
            fetch_head: f.x.join(".git/FETCH_HEAD").exists() || entry.join("FETCH_HEAD").exists(),
            hook_log: std::fs::read(lab.sb.dir.join("state/brot/hook.log")).ok(),
            backups: support::files_in(&lab.sb.db.parent().unwrap().join("backups")),
        }
    }

    /// P05-TS08: with a stale stored status, with `--force-agent
    /// --override …`, with an unknown calling session and at a TTY without
    /// `--yes` (no prompt, no `BROT205`), a dry run of a worktree leaves
    /// the database, the sandbox tree, every git ref, the worktree's index,
    /// `hook.log` and the backups directory as they were, and creates no
    /// `FETCH_HEAD`. The control: the same command without `--dry-run` at
    /// the TTY does prompt and, with no answer, refuses with `BROT205`.
    #[test]
    #[ignore = "slow: real git, a pseudo-terminal"]
    fn ts08_a_dry_run_changes_nothing_in_the_registry_or_the_repository() {
        let f = fixture("e2e-dry");
        let lab = Lab::new("e2e-dry");
        let id = lab.register_path(&f.wt, "worktree");
        std::fs::write(f.wt.join("untracked.txt"), "u\n").unwrap();
        // A stale stored status: `gone` while the worktree exists on disk,
        // so stage 2 would correct it to `active` (needs validation).
        lab.set_status(&id, "gone");
        let check = |what: &str, o: &Out, before: &(p05::Snapshot, GitState)| {
            lab.snapshot().assert_same(&before.0, what);
            assert_eq!(git_state(&lab, &f), before.1, "{what}\n{}", o.text());
        };
        let state = || (lab.snapshot(), git_state(&lab, &f));

        let before = state();
        let o = lab.run(&["object", "clean", &id, "--dry-run"]);
        o.assert_code(5, "BROT502");
        check("stale status", &o, &before);

        lab.set_status(&id, "active");
        let over = [
            "object",
            "clean",
            id.as_str(),
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT504:dirty-tree",
            "--reason",
            "scratch only",
        ];
        let before = state();
        let o = lab.run(&over);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert!(
            o.stdout.contains("untracked.txt"),
            "the plan lists it\n{}",
            o.text()
        );
        check("--force-agent --override", &o, &before);

        let before = state();
        // The override above is valid for the owner only. An unrelated
        // session's refusal is just as read-only as the approved preview.
        let o = lab.run_env(&over, &[("CODEX_THREAD_ID", "never-seen-before")]);
        o.assert_code(4, "BROT402");
        check("an unknown session", &o, &before);

        std::fs::remove_file(f.wt.join("untracked.txt")).unwrap();
        let before = state();
        let o = at_tty(&lab, &["object", "clean", &id, "--dry-run"]);
        assert_eq!(o.code, Some(0), "no prompt, no BROT205\n{}", o.text());
        assert!(!o.stdout.contains("BROT205"), "{}", o.text());
        check("at a TTY", &o, &before);
        // The control: a real run at that TTY prompts and, unanswered,
        // refuses with BROT205; nothing is removed.
        let o = at_tty(&lab, &["object", "clean", &id]);
        assert!(
            o.stdout.contains("BROT205"),
            "the TTY is real\n{}",
            o.text()
        );
        assert!(f.wt.is_dir());
        assert_eq!(lab.status(&id), "active");
    }

    // ---- P05-TS14: real SIGINT and SIGTERM -----------------------------

    /// A file clean held at `point` (`:wait`), sent `sig` by the test, then
    /// let go.
    fn signalled(
        lab: &Lab,
        name: &str,
        mode: &str,
        point: &str,
        sig: rustix::process::Signal,
    ) -> (String, PathBuf, Out) {
        let p = lab.dir(name);
        std::fs::write(p.join("b"), b"b").unwrap();
        let id = lab.register_path(&p, "directory");
        let resume = lab.sb.dir.join(format!("resume-{name}"));
        let run = lab.spawn(
            &["object", "clean", &id, "--mode", mode],
            &[
                ("BROT_TEST_CHECKPOINT", &format!("{point}:wait")),
                ("BROT_TEST_CHECKPOINT_RESUME", resume.to_str().unwrap()),
            ],
        );
        p05::wait_until(std::time::Duration::from_secs(30), "the checkpoint", || {
            lab.status(&id) == "cleaning"
                && lab.lock_held(&id)
                && match point {
                    "after-claim" => true,
                    "after-verified" => lab.q(&id, "verified_at").is_some(),
                    "after-destroy-started" => lab.q(&id, "destroy_started_at").is_some(),
                    _ => unreachable!(),
                }
        });
        run.signal(sig);
        std::fs::write(&resume, b"").unwrap();
        let o = run.wait(std::time::Duration::from_secs(30));
        (id, p, o)
    }

    /// P05-TS14 with real signals: SIGINT and SIGTERM before a point of no
    /// return release (the item back, the prior status) and exit 130 and
    /// 143; after one (`verified_at` committed) the clean finishes step
    /// 10d and then exits 130; during a `hard` deletion the claim ends
    /// `quarantined` with the row `held` and `destroy_started_at` kept,
    /// `object restore` refuses it with `BROT509`, and the next purge
    /// finishes it.
    #[test]
    #[ignore = "slow: signals a running process"]
    fn ts14_real_sigint_and_sigterm() {
        use rustix::process::Signal;
        let lab = Lab::new("e2e-sig");
        for (name, sig, code) in [("int", Signal::INT, 130), ("term", Signal::TERM, 143)] {
            let (id, p, o) = signalled(&lab, name, "quarantine", "after-claim", sig);
            assert_eq!(o.code, Some(code), "{}", o.text());
            assert_eq!(lab.status(&id), "active", "{name}");
            assert_eq!(lab.claims(&id), 0);
            assert_eq!(lab.q(&id, "state").as_deref(), Some("abandoned"));
            assert!(p.join("b").is_file(), "{name}: nothing moved");
            lab.ok(&["object", "clean", &id]);
        }
        let (id, p, o) = signalled(&lab, "late", "quarantine", "after-verified", Signal::INT);
        assert_eq!(o.code, Some(130), "{}", o.text());
        assert_eq!(lab.status(&id), "quarantined");
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        assert!(!p.exists());
        let (id, p, o) = signalled(&lab, "hard", "hard", "after-destroy-started", Signal::TERM);
        assert_eq!(o.code, Some(143), "{}", o.text());
        assert_eq!(lab.status(&id), "quarantined");
        assert_eq!(lab.claims(&id), 0);
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        assert!(lab.q(&id, "destroy_started_at").is_some());
        assert!(!p.exists());
        lab.run(&["object", "restore", &id])
            .assert_code(5, "BROT509");
        let o = lab.ok(&["quarantine", "purge", "--yes"]);
        assert!(o.stdout.contains(&format!("{id} purged")), "{}", o.text());
        assert_eq!(lab.status(&id), "cleaned");
    }

    // ---- P14-T01: the .brot rule (owner decision 2026-11-15) -----------

    /// A worktree whose project checks in `.brot/brot_config.toml` is
    /// cleaned: run from outside it, that `.brot/` is not a config brot
    /// loaded. Run from inside it, its `.brot/` is the loaded one and the
    /// clean refuses with `BROT505`, at the root's walk, with nothing
    /// written.
    #[test]
    #[ignore = "slow: real git, several runs of the binary"]
    fn p14_a_worktree_that_checks_in_dot_brot_is_cleaned_unless_its_config_was_loaded() {
        let f = fixture("e2e-dot-brot");
        let lab = Lab::new("e2e-dot-brot");
        std::fs::create_dir_all(f.wt.join(".brot")).unwrap();
        std::fs::write(
            f.wt.join(".brot/brot_config.toml"),
            "# the project's checked-in brot config\n",
        )
        .unwrap();
        git(&f.wt, &["add", "-A"]);
        git(&f.wt, &["commit", "-q", "-m", "check in .brot"]);
        git(&f.wt, &["push", "-q", "origin", "fix"]);
        git(
            &f.x,
            &["merge", "-q", "--no-ff", "-m", "merge dot-brot", "fix"],
        );
        git(&f.x, &["push", "-q", "origin", "main"]);
        let id = lab.register_path(&f.wt, "worktree");
        // From inside the worktree: the run loads its project config.
        let before = lab.snapshot();
        let o = lab.run_in(&f.wt, &["object", "clean", &id]);
        o.assert_code(5, "BROT505");
        assert!(o.text().contains(".brot"), "{}", o.text());
        assert!(
            o.text().contains(
                "run it from outside this project directory (its .brot/ is this run's project config)"
            ),
            "{}",
            o.text()
        );
        lab.snapshot().assert_same(&before, "the refused clean");
        assert!(f.wt.join(".brot/brot_config.toml").exists());
        // From the primary checkout: the plan names the unloaded config
        // before cleanup. The receipt reports the completed archive.
        let plan = lab.run_in(&f.x, &["object", "clean", &id, "--dry-run"]);
        assert_eq!(plan.code, Some(0), "{}", plan.text());
        assert!(
            plan.stdout.contains(&format!(
                "note: {} is a brot project config this run did not load; it will be \
                 cleaned with the object",
                f.wt.join(".brot/brot_config.toml").display()
            )),
            "{}",
            plan.text()
        );
        assert!(f.wt.join(".brot/brot_config.toml").exists());
        let o = lab.run_in(&f.x, &["object", "clean", &id]);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert!(o.stdout.contains("quarantined"), "{}", o.text());
        assert!(o.stdout.contains("Archive: "), "{}", o.text());
        assert!(!o.stdout.contains("will be cleaned"), "{}", o.text());
        assert!(!f.wt.exists());
        assert_eq!(lab.status(&id), "quarantined");
    }

    // ---- P05-TS01 C6, every built-in type --------------------------------

    /// `brot object clean <id> <extra>`; the exit code and needle.
    fn clean_code(lab: &Lab, id: &str, extra: &[&str], code: i32, needle: &str) {
        let mut args = vec!["object", "clean", id];
        args.extend(extra);
        let before = lab.snapshot();
        let o = lab.run(&args);
        o.assert_code(code, needle);
        if code != 0 {
            lab.snapshot()
                .assert_same(&before, &format!("brot {args:?}"));
        }
    }

    fn agent_override(key: &str) -> [&str; 5] {
        ["--force-agent", "--override", key, "--reason", "C6"]
    }

    /// Contract case C6 through the binary for each built-in type: a check
    /// that refuses stops `object clean` (`BROT504` or `BROT506`, nothing
    /// written) unless an override names that key and the key is
    /// overridable; naming a key that is never overridable is `BROT201`;
    /// and the deny list stops the clean even with an override given.
    #[test]
    #[ignore = "slow: real git, many runs"]
    fn c6_a_refusal_stops_the_clean_unless_an_overridable_key_is_named() {
        let lab = Lab::new("e2e-c6");
        let f = fixture("e2e-c6");
        // file: the deny list (the database file itself) is not cleared by
        // any override.
        let dbf = lab.register_path(&lab.sb.db, "file");
        clean_code(
            &lab,
            &dbf,
            &agent_override("BROT506:escaping-symlink"),
            5,
            "BROT505",
        );
        // directory: a nested repository (overridable); a primary
        // repository root (deny list) even with the override.
        let d = lab.dir("d");
        git(&d, &["init", "-q", "nested"]);
        let did = lab.register_path(&d, "directory");
        clean_code(&lab, &did, &[], 5, "BROT506:nested-repository");
        clean_code(
            &lab,
            &did,
            &agent_override("BROT506:nested-repository"),
            0,
            "quarantined",
        );
        let root = lab.register_path(&f.x, "directory");
        clean_code(
            &lab,
            &root,
            &agent_override("BROT506:nested-repository"),
            5,
            "BROT505",
        );
        // worktree: dirty-tree (overridable), locked (never).
        std::fs::write(f.wt.join("scratch.txt"), "s\n").unwrap();
        let wid = lab.register_path(&f.wt, "worktree");
        clean_code(&lab, &wid, &[], 5, "BROT504:dirty-tree");
        git(&f.x, &["worktree", "lock", f.wt.to_str().unwrap()]);
        clean_code(
            &lab,
            &wid,
            &agent_override("BROT504:dirty-tree"),
            5,
            "BROT504:locked",
        );
        clean_code(&lab, &wid, &agent_override("BROT504:locked"), 2, "BROT201");
        git(&f.x, &["worktree", "unlock", f.wt.to_str().unwrap()]);
        clean_code(
            &lab,
            &wid,
            &agent_override("BROT504:dirty-tree"),
            0,
            "quarantined",
        );
        assert!(!f.wt.exists());
        // branch: unmerged (overridable), checked-out (never).
        let x = f.x.to_str().unwrap();
        git(&f.x, &["branch", "local-only"]);
        git(&f.x, &["checkout", "-q", "local-only"]);
        std::fs::write(f.x.join("l.txt"), "l\n").unwrap();
        git(&f.x, &["add", "-A"]);
        git(&f.x, &["commit", "-q", "-m", "local"]);
        let bid = lab.register("local-only", "branch", &["--repo", x]);
        clean_code(
            &lab,
            &bid,
            &agent_override("BROT504:unmerged"),
            5,
            "BROT504:checked-out",
        );
        clean_code(
            &lab,
            &bid,
            &agent_override("BROT504:checked-out"),
            2,
            "BROT201",
        );
        git(&f.x, &["checkout", "-q", "main"]);
        clean_code(&lab, &bid, &[], 5, "BROT504:unmerged");
        clean_code(
            &lab,
            &bid,
            &agent_override("BROT504:unmerged"),
            0,
            "cleaned",
        );
        // remote branch: a symbolic tracking ref (never overridable).
        git(
            &f.x,
            &[
                "symbolic-ref",
                "refs/remotes/origin/alias",
                "refs/remotes/origin/main",
            ],
        );
        let rid = lab.register("alias", "branch", &["--repo", x, "--remote", "origin"]);
        clean_code(&lab, &rid, &[], 5, "BROT504:symbolic-ref");
        clean_code(
            &lab,
            &rid,
            &agent_override("BROT504:symbolic-ref"),
            2,
            "BROT201",
        );
        // custom: no-check (overridable).
        let cid = lab.register("job", "custom", &["--subtype", "job"]);
        clean_code(&lab, &cid, &[], 5, "BROT504:no-check");
        clean_code(
            &lab,
            &cid,
            &agent_override("BROT504:no-check"),
            0,
            "cleaned",
        );
        // pr: open PR refuses with BROT504:pr-open (overridable, P27);
        // clearing it closes the PR; a merged PR cleans without an override.
        let pid = lab.register("https://github.com/example/repo/pull/9", "pr", &[]);
        let path = p05::path_with(&p05::stub_bin());
        let o = lab.run_env(
            &["object", "clean", &pid],
            &[("PATH", path.to_str().unwrap()), ("STUB_GH_STATE", "OPEN")],
        );
        o.assert_code(5, "BROT504:pr-open");
        assert_eq!(lab.status(&pid), "active");
        let o = lab.run_env(
            &[
                "object",
                "clean",
                &pid,
                "--force-agent",
                "--override",
                "BROT504:pr-open",
                "--reason",
                "done",
            ],
            &[("PATH", path.to_str().unwrap()), ("STUB_GH_STATE", "OPEN")],
        );
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert_eq!(lab.status(&pid), "cleaned");
        let mid = lab.register("https://github.com/example/repo/pull/10", "pr", &[]);
        let o = lab.run_env(
            &["object", "clean", &mid],
            &[
                ("PATH", path.to_str().unwrap()),
                ("STUB_GH_STATE", "MERGED"),
            ],
        );
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert_eq!(lab.status(&mid), "cleaned");
    }

    // ---- P14: a remote branch whose tracking ref is gone ----------------

    /// P05-TS30's no-tracking-ref line through the binary: a remote branch
    /// registered while `refs/remotes/origin/fix` existed, whose tracking
    /// ref was then deleted, refuses with `BROT502` (exit 5). Stage 2
    /// reads its existence as unknown (checking the remote needs the
    /// network), so the plan's own no-tracking-ref refusal is not reached;
    /// nothing is run, pushed or written.
    #[test]
    #[ignore = "slow: real git, several runs of the binary"]
    fn p14_a_remote_branch_without_its_tracking_ref_refuses_with_brot502() {
        let f = fixture("e2e-no-tracking");
        let lab = Lab::new("e2e-no-tracking");
        let x = f.x.to_str().unwrap();
        let id = lab.register("fix", "branch", &["--repo", x, "--remote", "origin"]);
        git(&f.x, &["update-ref", "-d", "refs/remotes/origin/fix"]);
        let origin_refs = refs(&f.origin);
        let before = lab.snapshot();
        let o = lab.run(&["object", "clean", &id]);
        o.assert_code(5, "BROT502");
        assert!(o.text().contains("no remote-tracking ref"), "{}", o.text());
        // The fetch that creates the ref (design §6.2, P05-TS30).
        assert!(
            o.text().contains(&format!(
                "git -C {x}/.git fetch origin refs/heads/fix:refs/remotes/origin/fix"
            )),
            "{}",
            o.text()
        );
        lab.snapshot().assert_same(&before, "the refused clean");
        assert_eq!(refs(&f.origin), origin_refs, "nothing was pushed");
        assert!(
            git(&f.x, &["for-each-ref", "refs/brot"]).is_empty(),
            "no backup ref"
        );
        assert_eq!(lab.claims(&id), 0);
        assert_eq!(lab.status(&id), "active");
    }

    // ---- R3-M1: a live worktree with a checked-out submodule -------------

    /// A primary clone whose `main` has a submodule `lib` (a local bare
    /// remote), initialized in the primary work tree too, and a linked
    /// worktree `wt` on its own pushed branch with `lib` initialized
    /// there: git keeps that copy at `<common>/worktrees/wt/modules/lib`
    /// and `wt/lib/.git` is a file naming it. With `nested`, `lib` itself
    /// has a submodule `inner`, initialized recursively in both.
    fn submodule_fixture(label: &str, nested: bool) -> (wts::Repo, PathBuf) {
        let r = wts::Repo::new(label);
        let lib = r.sub_remote("lib");
        if nested {
            let inner = r.sub_remote("inner");
            let src = r.root.join("lib-src");
            wts::git(
                &src,
                &["submodule", "add", "-q", inner.to_str().unwrap(), "inner"],
            );
            wts::commit_all(&src, "add inner");
            wts::git(&src, &["push", "-q", "origin", "main"]);
        }
        wts::git(
            &r.main,
            &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"],
        );
        wts::git(
            &r.main,
            &["submodule", "update", "-q", "--init", "--recursive"],
        );
        wts::commit_all(&r.main, "add lib");
        wts::git(&r.main, &["push", "-q", "origin", "main"]);
        let wt = r.worktree("wt");
        wts::git(&wt, &["submodule", "update", "-q", "--init", "--recursive"]);
        assert!(wt.join("lib/.git").is_file(), "lib is checked out in wt");
        if nested {
            assert!(
                wt.join("lib/inner/.git").is_file(),
                "inner is checked out in wt/lib"
            );
        }
        assert!(
            wts::git(&wt, &["status", "--porcelain"]).is_empty(),
            "the worktree is clean"
        );
        (r, wt)
    }

    fn submodule_override() -> [&'static str; 5] {
        [
            "--force-agent",
            "--override",
            "BROT504:submodules",
            "--reason",
            "R3-M1",
        ]
    }

    /// Cases 1, 2 and 4 of the R3-M1 brief: a live worktree with a
    /// checked-out submodule (and, nested, a submodule inside it) is
    /// refused with `BROT504` naming `submodules`, never `BROT505`, and
    /// nothing is removed; with `--override BROT504:submodules` the dry
    /// run is `planned` and the real run removes the worktree, ends
    /// `cleaned` with its backup ref, and leaves the primary work tree's
    /// own submodule repositories (`.git/modules/lib`) untouched.
    #[test]
    #[ignore = "slow: real git with submodules"]
    fn r3m1_a_worktree_with_a_checked_out_submodule_is_cleaned_under_its_key() {
        for nested in [false, true] {
            let (r, wt) = submodule_fixture(&format!("e2e-sub-{nested}"), nested);
            let lab = Lab::new("e2e-sub");
            let id = lab.register_path(&wt, "worktree");
            let modules = r.main.join(".git/modules");
            let modules_before = wts::tree(&modules);
            assert!(
                modules_before.iter().any(|p| p == "lib"),
                "{modules_before:?}"
            );

            let before = lab.snapshot();
            let o = lab.run(&["object", "clean", &id]);
            assert!(
                !o.stderr.contains("BROT505"),
                "nested={nested}: never the deny list\n{}",
                o.text()
            );
            o.assert_code(5, "BROT504:submodules");
            lab.snapshot().assert_same(&before, "the refused clean");
            assert!(wt.join("lib/.git").is_file());

            let mut dry = vec!["object", "clean", id.as_str(), "--dry-run"];
            dry.extend(submodule_override());
            let o = lab.run(&dry);
            assert_eq!(o.code, Some(0), "nested={nested}\n{}", o.text());
            assert!(o.stdout.contains(&format!("{id} planned")), "{}", o.text());

            let mut real = vec!["object", "clean", id.as_str()];
            real.extend(submodule_override());
            let o = lab.run(&real);
            assert_eq!(o.code, Some(0), "nested={nested}\n{}", o.text());
            assert_eq!(lab.status(&id), "quarantined");
            assert!(!wt.exists(), "nested={nested}: the worktree is removed");
            let n = p05::num(&id);
            let backups = wts::git(
                &r.main,
                &["for-each-ref", "--format=%(refname)", "refs/brot/backup/"],
            );
            assert!(
                backups
                    .lines()
                    .any(|l| l == format!("refs/brot/backup/{n}/1")),
                "{backups}"
            );
            assert_eq!(
                wts::tree(&modules),
                modules_before,
                "the primary's submodule repositories"
            );
            assert!(r.main.join("lib/.git").is_file() && r.main.join("lib/s.txt").is_file());
        }
    }

    /// Case 3: the submodule holds a commit on no remote-tracking branch
    /// (the superproject committed and pushed, so it stays clean).
    /// Design §9.2: `submodule-unpushed-commits` is overridable, raised
    /// only beside `submodules`, which selects the `--force`, "so both keys
    /// must be named". Without overrides both keys refuse; with only
    /// `submodules` the clean still refuses, naming the other key, and
    /// nothing is removed; with both the worktree is removed.
    #[test]
    #[ignore = "slow: real git with submodules"]
    fn r3m1_a_submodule_commit_on_no_remote_needs_its_own_key() {
        let (r, wt) = submodule_fixture("e2e-sub-unpushed", false);
        let lib = wt.join("lib");
        wts::git(&lib, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        wts::commit_all(&wt, "move lib");
        wts::git(&wt, &["push", "-q"]);
        let sha = wts::git(&wt, &["rev-parse", "HEAD"]);
        wts::git(
            &r.main,
            &["merge", "-q", "--no-ff", "-m", "merge move lib", &sha],
        );
        wts::git(&r.main, &["push", "-q", "origin", "main"]);
        let lab = Lab::new("e2e-sub-unpushed");
        let id = lab.register_path(&wt, "worktree");
        let before = lab.snapshot();
        let o = lab.run(&["object", "clean", &id]);
        o.assert_code(5, "BROT504:submodule-unpushed-commits");
        assert!(o.stderr.contains("BROT504:submodules"), "{}", o.text());
        assert!(!o.stderr.contains("BROT505"), "{}", o.text());
        let mut one = vec!["object", "clean", id.as_str()];
        one.extend(submodule_override());
        let o = lab.run(&one);
        o.assert_code(5, "BROT504:submodule-unpushed-commits");
        lab.snapshot().assert_same(&before, "the refused cleans");
        assert!(lib.join(".git").is_file());
        let o = lab.run(&[
            "object",
            "clean",
            &id,
            "--force-agent",
            "--override",
            "BROT504:submodules",
            "--override",
            "BROT504:submodule-unpushed-commits",
            "--reason",
            "R3-M1",
        ]);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert_eq!(lab.status(&id), "quarantined");
        assert!(!wt.exists());
    }

    /// P15-TS01: a live worktree whose checked-out submodule (and, nested,
    /// a submodule inside it) is paused in `git rebase -i --autostash`
    /// with a dirty tree refuses with `BROT504:operation-in-progress`
    /// under `--override BROT504:submodules`, naming the submodule and the
    /// operation; nothing changes and the autostash commit still resolves.
    #[test]
    #[ignore = "slow: real git with submodules"]
    fn p15_a_submodule_paused_in_a_rebase_with_autostash_refuses() {
        for nested in [false, true] {
            let (r, wt) = submodule_fixture(&format!("e2e-sub-paused-{nested}"), nested);
            let (sub, shown) = if nested {
                (wt.join("lib/inner"), "lib/inner")
            } else {
                (wt.join("lib"), "lib")
            };
            let autostash = r.pause_rebase_with_autostash(&sub, "s.txt");
            let lab = Lab::new("e2e-sub-paused");
            let id = lab.register_path(&wt, "worktree");
            let before = lab.snapshot();
            let o = lab.run(&[
                "object",
                "clean",
                &id,
                "--force-agent",
                "--reason",
                "x",
                "--override",
                "BROT504:submodules",
            ]);
            o.assert_code(5, "BROT504:operation-in-progress");
            assert!(
                o.stderr.contains(&format!("submodule {shown} ")),
                "nested={nested}: names the submodule\n{}",
                o.text()
            );
            assert!(
                o.stderr.contains("a rebase with an autostash"),
                "nested={nested}: names the operation\n{}",
                o.text()
            );
            lab.snapshot().assert_same(&before, "the refused clean");
            assert!(wt.join("lib/.git").is_file(), "nested={nested}");
            assert!(
                wts::git_try(&sub, &["cat-file", "-e", &autostash])
                    .status
                    .success(),
                "nested={nested}: the autostash {autostash} still resolves"
            );
        }
    }

    /// Case 5: a `directory` object at `wt/lib`, the submodule checkout
    /// inside the worktree. Design §9.1 step 6d: a primary repository root
    /// is a directory whose `.git` is a directory; a linked-worktree root
    /// has a `.git` file naming a git directory with `commondir`, "a
    /// submodule's git directory holds none, so a submodule is not one";
    /// and the as-built repository roots (§9.1 "As built (P05)") add a
    /// `--separate-git-dir` work tree only when its repository "is not a
    /// submodule's git directory". So no deny rule names `wt/lib`, and its
    /// dry run is `planned`.
    #[test]
    #[ignore = "slow: real git with submodules"]
    fn r3m1_a_directory_object_at_a_submodule_checkout_is_not_a_repository_root() {
        let (_r, wt) = submodule_fixture("e2e-sub-dir", false);
        let lab = Lab::new("e2e-sub-dir");
        let id = lab.register_path(&wt.join("lib"), "directory");
        let o = lab.run(&["object", "clean", &id, "--dry-run"]);
        assert!(!o.stderr.contains("BROT505"), "{}", o.text());
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert!(o.stdout.contains(&format!("{id} planned")), "{}", o.text());
    }

    /// Case 6, updated for P25 D-F: a `--separate-git-dir` work tree inside a
    /// directory object stays hard `BROT505` in every mode; a nested bare
    /// repository stays hard `BROT505` under `--mode hard` and raises
    /// `BROT506:nested-repository` under reversible `quarantine` (refusing
    /// without an explicit `BROT506:nested-repository` override).
    #[test]
    #[ignore = "slow: real git"]
    fn r3m1_separate_git_dir_and_bare_repositories_stay_protected() {
        let lab = Lab::new("e2e-sep");
        let root = support::temp_dir("e2e-sep-repos");
        let sep = lab.dir("sep");
        git(
            &root,
            &[
                "init",
                "-q",
                "--separate-git-dir",
                root.join("sep.git").to_str().unwrap(),
                sep.join("work").to_str().unwrap(),
            ],
        );
        std::fs::write(sep.join("work/x"), "x").unwrap();
        let sep_id = lab.register_path(&sep, "directory");
        let before_sep = lab.snapshot();
        for extra in [
            vec![],
            vec![
                "--force-agent",
                "--override",
                "BROT506:nested-repository",
                "--reason",
                "r",
            ],
        ] {
            let mut args = vec!["object", "clean", sep_id.as_str()];
            args.extend(extra);
            let o = lab.run(&args);
            o.assert_code(5, "BROT505");
            assert!(o.stderr.contains("sep/work"), "{}", o.text());
        }
        lab.snapshot()
            .assert_same(&before_sep, "a separate-git-dir stays hard BROT505");

        let bare = lab.dir("bare");
        git(&bare, &["init", "-q", "--bare", "b.git"]);
        let bare_id = lab.register_path(&bare, "directory");
        let before_bare = lab.snapshot();
        // Hard mode stays hard BROT505, override or not.
        let o = lab.run(&[
            "object",
            "clean",
            &bare_id,
            "--mode",
            "hard",
            "--force-agent",
            "--override",
            "BROT506:nested-repository",
            "--reason",
            "r",
        ]);
        o.assert_code(5, "BROT505");
        assert!(o.stderr.contains("bare/b.git"), "{}", o.text());
        // Default reversible quarantine raises BROT506:nested-repository and
        // ignores unrelated overrides.
        let o = lab.run(&["object", "clean", &bare_id]);
        o.assert_code(5, "BROT506:nested-repository");
        lab.run(&[
            "object",
            "clean",
            &bare_id,
            "--force-agent",
            "--override",
            "BROT506:escaping-symlink",
            "--reason",
            "r",
        ])
        .assert_code(5, "BROT506:nested-repository");
        lab.snapshot()
            .assert_same(&before_bare, "untouched without matching override");
    }

    /// P25-TS07: SwiftPM-shaped multi-worktree fixture with `git clone --mirror`,
    /// `git clone --shared` (creating real `objects/info/alternates` across 3
    /// worktrees), and an initialized nested submodule (`GRDB/SQLiteCustom/src`):
    /// - cleaning the provider worktree alone refuses with hard `BROT505` naming
    ///   both surviving borrowing worktrees (with structured JSON `details`);
    /// - batch `--dry-run` reorders borrowers before provider and exits 0 with
    ///   `--override BROT506:ignored-repository`;
    /// - real batch clean reorders borrowers first, cleans all 3 worktrees
    ///   without Git `--force`, and unblocks cleaning all 3 companion branches.
    #[test]
    #[ignore = "slow: real git"]
    fn p25_ts07_swiftpm_worktrees_shared_alternates_batch_reorder_and_branches() {
        let lab = Lab::new("e2e-p25-swiftpm");
        let root = support::temp_dir("e2e-p25-swiftpm-repos");

        // 1. Create an upstream package repo with a real nested submodule.
        let sub_upstream = root.join("sqlite-src");
        std::fs::create_dir_all(&sub_upstream).unwrap();
        git(&sub_upstream, &["init", "-q", "-b", "main"]);
        std::fs::write(sub_upstream.join("sqlite.c"), "/* c */\n").unwrap();
        git(&sub_upstream, &["add", "-A"]);
        git(&sub_upstream, &["commit", "-q", "-m", "sqlite init"]);

        let pkg_upstream = root.join("grdb-upstream");
        std::fs::create_dir_all(&pkg_upstream).unwrap();
        git(&pkg_upstream, &["init", "-q", "-b", "main"]);
        std::fs::write(pkg_upstream.join("Package.swift"), "// swift\n").unwrap();
        git(&pkg_upstream, &["add", "-A"]);
        git(&pkg_upstream, &["commit", "-q", "-m", "pkg init"]);
        git(
            &pkg_upstream,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_upstream.to_str().unwrap(),
                "SQLiteCustom/src",
            ],
        );
        git(
            &pkg_upstream,
            &["commit", "-q", "-m", "add sqlite submodule"],
        );

        // 2. Create outer app repo + bare origin + 3 pushed linked worktrees.
        git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git(&root, &["clone", "-q", "origin.git", "app"]);
        let app = root.join("app");
        std::fs::write(app.join(".gitignore"), ".build/\n").unwrap();
        std::fs::write(app.join("README.md"), "app\n").unwrap();
        git(&app, &["add", "-A"]);
        git(&app, &["commit", "-q", "-m", "init"]);
        git(&app, &["push", "-q", "origin", "HEAD:main"]);

        let mut wts = Vec::new();
        for i in 1..=3 {
            let wt = root.join(format!("app-wt{i}"));
            let br = format!("feat-{i}");
            git(
                &app,
                &["worktree", "add", "-q", "-b", &br, wt.to_str().unwrap()],
            );
            std::fs::write(wt.join(format!("f{i}.txt")), "ok\n").unwrap();
            git(&wt, &["add", "-A"]);
            git(&wt, &["commit", "-q", "-m", &format!("work {i}")]);
            git(&wt, &["push", "-q", "-u", "origin", &br]);
            git(
                &app,
                &["merge", "-q", "--no-ff", "-m", &format!("merge {br}"), &br],
            );
            git(&app, &["push", "-q", "origin", "main"]);
            wts.push((wt, br));
        }

        // 3. Populate SwiftPM `.build/SourcePackages/`:
        //    wt1 holds the bare mirror AND a shared checkout + nested submodule;
        //    wt2 and wt3 hold shared checkouts whose `objects/info/alternates`
        //    borrow from wt1's bare mirror!
        let mirror = wts[0]
            .0
            .join(".build/SourcePackages/repositories/GRDB-abc123");
        std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
        git(
            &root,
            &[
                "clone",
                "-q",
                "--mirror",
                pkg_upstream.to_str().unwrap(),
                mirror.to_str().unwrap(),
            ],
        );
        for (idx, (wt, _)) in wts.iter().enumerate() {
            let checkout = wt.join(".build/SourcePackages/checkouts/GRDB");
            std::fs::create_dir_all(checkout.parent().unwrap()).unwrap();
            git(
                &root,
                &[
                    "clone",
                    "-q",
                    "--shared",
                    mirror.to_str().unwrap(),
                    checkout.to_str().unwrap(),
                ],
            );
            if idx == 0 {
                git(
                    &checkout,
                    &[
                        "-c",
                        "protocol.file.allow=always",
                        "submodule",
                        "update",
                        "--init",
                        "--recursive",
                        "-q",
                    ],
                );
            }
        }
        assert!(
            wts[1]
                .0
                .join(".build/SourcePackages/checkouts/GRDB/.git/objects/info/alternates")
                .is_file()
        );

        // 4. Register all 3 worktrees (provider first!) and their 3 branches.
        let mut wt_ids = Vec::new();
        let mut br_ids = Vec::new();
        for (wt, br) in &wts {
            let o = lab.run(&[
                "object",
                "register",
                wt.to_str().unwrap(),
                "--type",
                "worktree",
                "-o",
                "json",
            ]);
            assert_eq!(o.code, Some(0), "{}", o.text());
            let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
            wt_ids.push(v["object"]["id"].as_str().unwrap().to_owned());

            let o = lab.run(&[
                "object",
                "register",
                &format!("refs/heads/{br}"),
                "--type",
                "branch",
                "--repo",
                app.join(".git").to_str().unwrap(),
                "-o",
                "json",
            ]);
            assert_eq!(o.code, Some(0), "{}", o.text());
            let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
            br_ids.push(v["object"]["id"].as_str().unwrap().to_owned());
        }

        // 5. Cleaning provider wt1 alone refuses with hard BROT505 naming wt2 & wt3,
        //    even with `--override BROT506:ignored-repository`, and carries JSON `details`.
        let o = lab.run(&[
            "object",
            "clean",
            &wt_ids[0],
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            "try provider first",
            "--yes",
            "-o",
            "json",
        ]);
        assert_eq!(o.code, Some(5), "{}", o.text());
        let env: serde_json::Value = serde_json::from_str(&o.stderr).unwrap();
        assert_eq!(env["error"]["code"], "BROT505", "{env}");
        let msg = env["error"]["message"].as_str().unwrap();
        assert!(msg.contains("app-wt2"), "{msg}");
        assert!(msg.contains("app-wt3"), "{msg}");
        let reasons = env["error"]["details"]["reasons"].as_array().unwrap();
        assert!(reasons.iter().any(|r| r == "alternates-borrower"), "{env}");
        assert!(wts[0].0.is_dir(), "provider untouched");

        // 6. Dry-run of wt2 alone reports BROT506:ignored-repository (no BROT505).
        let o = lab.run(&["object", "clean", &wt_ids[1], "--dry-run"]);
        o.assert_code(5, "BROT506:ignored-repository");

        // 7. Batch `--dry-run` with provider first reorders borrowers first (`wt2, wt3, wt1`).
        let o = lab.run(&[
            "object",
            "clean",
            &wt_ids[0],
            &wt_ids[1],
            &wt_ids[2],
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            "batch preview",
            "-o",
            "json",
        ]);
        assert_eq!(o.code, Some(0), "{}", o.text());
        let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
        assert_eq!(
            v["clean"]["reordered"],
            serde_json::json!([wt_ids[1], wt_ids[2], wt_ids[0]]),
            "{v}"
        );
        // Provider's nested_repositories includes mirror AND checkout with nested submodule!
        let p_repos = v["clean"]["objects"][2]["plan"]["nested_repositories"]
            .as_array()
            .unwrap();
        assert_eq!(p_repos.len(), 2, "{p_repos:?}");
        assert_eq!(
            p_repos[0]["submodules"],
            serde_json::json!(["SQLiteCustom/src"])
        );
        assert!(wts[0].0.is_dir() && wts[1].0.is_dir() && wts[2].0.is_dir());

        // 8. Real batch clean reorders borrowers first and cleans all 3 worktrees
        //    cleanly (without `--force`)!
        let o = lab.run(&[
            "object",
            "clean",
            &wt_ids[0],
            &wt_ids[1],
            &wt_ids[2],
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            "swiftpm cleanup",
            "--yes",
            "-o",
            "json",
        ]);
        o.assert_code(0, "");
        for (wt, _) in &wts {
            assert!(!wt.exists(), "{} removed", wt.display());
        }
        // Verify the override action on the provider recorded no `--force` and
        // persisted the exact approved `nested_repositories` inventory.
        let db = lab.db();
        let detail_json: String = db
            .query_row(
                "SELECT detail FROM action_log WHERE object_id = ?1 AND action = 'override' \
                 ORDER BY id DESC LIMIT 1",
                [p05::num(&wt_ids[0])],
                |r| r.get(0),
            )
            .unwrap();
        let detail: serde_json::Value = serde_json::from_str(&detail_json).unwrap();
        assert_eq!(
            detail["variant"],
            serde_json::json!(["GitBackupRefs", "GitWorktreeArchive", "GitWorktreeRemove"]),
            "plain git worktree remove (no --force) with default archive mode: {detail}"
        );
        assert_eq!(
            detail["nested_repositories"].as_array().unwrap().len(),
            2,
            "{detail}"
        );

        // 9. All 3 companion branches now clean cleanly (no longer BROT504:checked-out).
        let o = lab.run(&[
            "object", "clean", &br_ids[0], &br_ids[1], &br_ids[2], "--yes",
        ]);
        assert_eq!(o.code, Some(0), "{}", o.text());
    }

    /// P25-TS07: real-git `reftable` nested repository inside a gitignored
    /// directory: clean reftable -> `BROT506:ignored-repository`; paused
    /// cherry-pick (stored only in reftable, no flat `CHERRY_PICK_HEAD` file)
    /// -> hard `BROT505` (`repository-hazard`) even with override.
    #[test]
    #[ignore = "slow: real git"]
    fn p25_ts07_real_reftable_clean_vs_paused_nested_repository() {
        let lab = Lab::new("e2e-p25-reftable");
        let root = support::temp_dir("e2e-p25-reftable-repos");
        git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git(&root, &["clone", "-q", "origin.git", "app"]);
        let app = root.join("app");
        std::fs::write(app.join(".gitignore"), ".build/\n").unwrap();
        std::fs::write(app.join("a.txt"), "a\n").unwrap();
        git(&app, &["add", "-A"]);
        git(&app, &["commit", "-q", "-m", "init"]);
        git(&app, &["push", "-q", "origin", "HEAD:main"]);

        let wt = root.join("app-rt");
        git(
            &app,
            &["worktree", "add", "-q", "-b", "rt", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("r.txt"), "r\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "rt"]);
        git(&wt, &["push", "-q", "-u", "origin", "rt"]);
        git(&app, &["merge", "-q", "--no-ff", "-m", "merge rt", "rt"]);
        git(&app, &["push", "-q", "origin", "main"]);

        // Create a real reftable nested repository inside `.build/rt-pkg`.
        let nested = wt.join(".build/rt-pkg");
        std::fs::create_dir_all(&nested).unwrap();
        git(
            &nested,
            &["init", "-q", "--ref-format=reftable", "-b", "main"],
        );
        assert!(nested.join(".git/reftable").is_dir());
        std::fs::write(nested.join("f.txt"), "base\n").unwrap();
        git(&nested, &["add", "-A"]);
        git(&nested, &["commit", "-q", "-m", "base"]);
        git(&nested, &["checkout", "-q", "-b", "side"]);
        std::fs::write(nested.join("f.txt"), "side\n").unwrap();
        git(&nested, &["commit", "-q", "-am", "side"]);
        let side_sha = git(&nested, &["rev-parse", "HEAD"]);
        git(&nested, &["checkout", "-q", "main"]);
        std::fs::write(nested.join("f.txt"), "main\n").unwrap();
        git(&nested, &["commit", "-q", "-am", "main"]);

        let o = lab.run(&[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
            "-o",
            "json",
        ]);
        assert_eq!(o.code, Some(0), "{}", o.text());
        let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
        let wt_id = v["object"]["id"].as_str().unwrap().to_owned();

        // 1. Clean reftable nested repo -> BROT506:ignored-repository (NOT BROT505).
        let o = lab.run(&["object", "clean", &wt_id, "--dry-run"]);
        o.assert_code(5, "BROT506:ignored-repository");

        // 2. Start a conflicting cherry-pick so `CHERRY_PICK_HEAD` lives ONLY in
        //    the reftable store (not as a flat file).
        let cp_out = support::repo::git_cmd(&nested)
            .args(["cherry-pick", &side_sha])
            .output()
            .unwrap();
        assert!(!cp_out.status.success(), "cherry-pick must conflict");
        assert!(
            !nested.join(".git/CHERRY_PICK_HEAD").exists(),
            "reftable stores CHERRY_PICK_HEAD in ref store, not flat file"
        );

        let o = lab.run(&[
            "object",
            "clean",
            &wt_id,
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            "must still block",
            "--yes",
            "-o",
            "json",
        ]);
        assert_eq!(o.code, Some(5), "{}", o.text());
        let env: serde_json::Value = serde_json::from_str(&o.stderr).unwrap();
        assert_eq!(env["error"]["code"], "BROT505", "{env}");
        assert!(
            env["error"]["message"]
                .as_str()
                .unwrap()
                .contains("CHERRY_PICK_HEAD"),
            "{env}"
        );
        assert!(wt.is_dir(), "worktree untouched while reftable paused");

        // 3. Abort the cherry-pick -> now cleanable with `--override BROT506:ignored-repository`!
        git(&nested, &["cherry-pick", "--abort"]);
        let o = lab.run(&[
            "object",
            "clean",
            &wt_id,
            "--force-agent",
            "--override",
            "BROT506:ignored-repository",
            "--reason",
            "reftable clean now",
            "--yes",
        ]);
        assert_eq!(o.code, Some(0), "{}", o.text());
        assert!(!wt.exists(), "worktree cleaned cleanly");
    }
}
