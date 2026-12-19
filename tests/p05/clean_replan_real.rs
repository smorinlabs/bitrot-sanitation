//! Review finding B2 through the real binary and real git: a private ref
//! created in a worktree after the stage-5 plan (here at `after-lock`,
//! which comes after the stage-9 prompt) refuses the clean with `BROT509`,
//! and nothing is removed; and the step-10b repeat under `--force`, which
//! runs after brot's own backup-ref transaction, still passes.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;
use crate::wts;

mod slow {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::Value;

    use super::support::brot::Sandbox;
    use super::wts::{GitVersionOnFailure, Repo, git, write};

    fn agent(s: &Sandbox, args: &[&str]) -> assert_cmd::Command {
        let mut c = s.cmd(args);
        c.env("CODEX_THREAD_ID", "lane-d-replan");
        c
    }

    fn register(s: &Sandbox, wt: &Path) -> String {
        let out = agent(
            s,
            &[
                "object",
                "register",
                wt.to_str().unwrap(),
                "--type",
                "worktree",
                "-o",
                "json",
            ],
        )
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
        let v: Value = serde_json::from_slice(&out).unwrap();
        let id = v["object"]["id"]
            .as_str()
            .or_else(|| v["id"].as_str())
            .unwrap()
            .to_owned();
        agent(s, &["object", "validate", &id]).assert().success();
        id
    }

    /// The reviewer's reproduction: the ref appears inside the window.
    #[test]
    #[ignore = "slow: real git"]
    fn b2_a_private_ref_created_after_the_plan_refuses_and_nothing_is_removed() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("b2-real");
        let wt = repo.worktree("wt");
        let s = Sandbox::new("b2-real");
        let id = register(&s, &wt);
        let resume = s.dir.join("resume");
        let lock =
            s.db.parent()
                .unwrap()
                .join("locks")
                .join(format!("{id}.lock"));
        let child = Command::new(env!("CARGO_BIN_EXE_brot"))
            .args(["object", "clean", &id, "-o", "json"])
            .env("HOME", &s.dir)
            .env("XDG_CONFIG_HOME", s.dir.join("config"))
            .env("XDG_CONFIG_DIRS", s.dir.join("config-dirs"))
            .env("XDG_DATA_HOME", s.dir.join("xdg-data"))
            .env("XDG_STATE_HOME", s.dir.join("state"))
            .env("XDG_CACHE_HOME", s.dir.join("cache"))
            .env("BROT_DB", &s.db)
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_SESSION")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("MUSE_SESSION_ID")
            .env_remove("OPENCODE_SESSION_ID")
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env_remove("BORG1_SESSION_ID")
            .env_remove("PI_SESSION_ID")
            .env_remove("DSH_SESSION_ID")
            .env("CODEX_THREAD_ID", "lane-d-replan")
            .env("BROT_TEST_CHECKPOINT", "after-lock:wait")
            .env("BROT_TEST_CHECKPOINT_RESUME", &resume)
            .current_dir(&s.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start brot");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !lock.exists() {
            assert!(
                Instant::now() < deadline,
                "the clean never reached step 10a"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // A commit on no other ref, kept only by a new private ref.
        let tree = git(&wt, &["rev-parse", "HEAD^{tree}"]);
        let late = git(
            &wt,
            &["commit-tree", tree.trim(), "-p", "HEAD", "-m", "late"],
        );
        git(&wt, &["update-ref", "refs/worktree/late", late.trim()]);
        std::fs::write(&resume, b"").unwrap();
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(5), "{stderr}");
        assert!(stderr.contains("BROT509"), "{stderr}");
        assert!(stderr.contains("refs/worktree/late"), "{stderr}");
        assert!(wt.is_dir(), "the worktree is not removed");
        assert_eq!(
            git(&wt, &["rev-parse", "refs/worktree/late"]).trim(),
            late.trim()
        );
        let backups = git(&repo.main, &["for-each-ref", "refs/brot/backup/"]);
        assert!(
            backups.trim().is_empty(),
            "no backup ref was written: {backups}"
        );
    }

    /// No world change: the repeat of step 10b under `--force` plans again
    /// after this clean's own backup refs exist, where the next free
    /// attempt number is one higher. That is brot's numbering, not a
    /// change; the clean goes through.
    #[test]
    #[ignore = "slow: real git"]
    fn b2_the_repeat_after_the_backup_refs_passes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("b2-repeat");
        let wt = repo.worktree("wt");
        write(&wt, "scratch.txt", "untracked\n");
        let s = Sandbox::new("b2-repeat");
        let id = register(&s, &wt);
        agent(
            &s,
            &[
                "object",
                "clean",
                &id,
                "--yes",
                "--force-agent",
                "--override",
                "BROT504:dirty-tree",
                "--reason",
                "scratch only",
            ],
        )
        .assert()
        .success();
        assert!(!wt.exists());
        let n = id.trim_start_matches("obj_");
        let backups = git(
            &repo.main,
            &["for-each-ref", "--format=%(refname)", "refs/brot/backup/"],
        );
        assert!(
            backups
                .lines()
                .any(|l| l == format!("refs/brot/backup/{n}/1")),
            "{backups}"
        );
    }
}
