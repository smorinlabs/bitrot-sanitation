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
#[path = "support/p05.rs"]
mod p05;
mod support;

use std::path::{Path, PathBuf};

use p05::{Lab, Out, StubCall};
use support::repo::git;

/// The transcript's repository: a bare `origin`, a clone `x` whose
/// `.gitignore` names `.env` and `target/`, and a linked worktree `x-fix`
/// on branch `fix` with one commit pushed with an upstream, holding an
/// ignored `.env` and `target/`.
struct Fixture {
    root: PathBuf,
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
    std::fs::write(x.join(".gitignore"), ".env\ntarget/\n").unwrap();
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
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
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

    /// The Deliverable, worktree half: `brot object clean obj_9 --dry-run`
    /// prints the plan (the backup ref at HEAD, the worktree removal, the
    /// ignored files that will be deleted, the undo command; a plan and exit
    /// 0 are the checks passed) and changes nothing; `brot object clean obj_9` then reports
    /// `cleaned`, with the same plan, after one `git update-ref --stdin` and
    /// one `git -c status.showUntrackedFiles=all worktree remove <path>`; the
    /// branch and the backup ref keep the commit, and the printed undo works.
    #[test]
    #[ignore = "slow: real git, several runs of the binary"]
    fn deliverable_a_worktree_is_planned_then_cleaned() {
        let f = fixture("e2e-wt");
        let lab = Lab::new("e2e-wt");
        let id = lab.register_path(&f.wt, "worktree");
        let n = p05::num(&id);
        let backup = format!("refs/brot/backup/{n}/1");
        let refs_before = refs(&f.x);

        // The dry run.
        let logs = support::temp_dir("e2e-wt-logs");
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
        assert_eq!(
            plan["backup_refs"],
            serde_json::json!([format!("{backup} -> {}", f.head)]),
            "{plan}"
        );
        assert_eq!(
            plan["ignored"],
            serde_json::json!([".env", "target/"]),
            "{plan}"
        );
        let undo = plan["restore_command"].as_str().unwrap();
        assert!(
            undo.ends_with(&format!("worktree add {} fix", f.wt.display())),
            "{undo}"
        );
        let effects: Vec<&str> = plan["effects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["effect"].as_str().unwrap())
            .collect();
        assert_eq!(effects, ["GitBackupRefs", "GitWorktreeRemove"], "{plan}");
        assert_eq!(plan["effects"][1]["force"], false, "{plan}");
        // The table form says the same, with the checks it passed.
        let table = lab.ok(&["object", "clean", &id, "--dry-run"]);
        for needle in [
            format!("{id} planned"),
            format!("backup ref: {backup} -> {}", f.head),
            "ignored, deleted: .env".to_owned(),
            "ignored, deleted: target/".to_owned(),
            format!("worktree add {} fix", f.wt.display()),
        ] {
            assert!(table.stdout.contains(&needle), "{needle}\n{}", table.text());
        }
        lab.snapshot().assert_same(&before, "the dry run");
        assert_eq!(refs(&f.x), refs_before, "the dry run wrote no ref");
        assert!(f.wt.join(".env").is_file() && f.wt.join("target/out").is_file());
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
        assert_eq!(v["clean"]["objects"][0]["outcome"], "cleaned", "{v}");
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
        assert_eq!(lab.status(&id), "cleaned");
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
        // The table result line of the transcript.
        let again = lab.run(&["object", "clean", &id]);
        again.assert_code(5, "BROT503");
        // "to get it back": the printed undo restores the worktree at the
        // branch.
        git(&f.x, &["worktree", "add", f.wt.to_str().unwrap(), "fix"]);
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
        let log = support::temp_dir("e2e-rb-logs").join("rb.log");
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
}
