//! Real terminal input, independent output streams and disposable Git objects.
#![allow(clippy::unwrap_used, reason = "test fixture setup and assertions")]

use crate::p05_support::Lab;
use crate::wts::{Repo, commit_all, git, write};
use std::path::Path;
use std::process::Command;

const KEY: &str = "BROT506:stateful-file";

fn has_python() -> bool {
    if let Err(e) = Command::new("python3").arg("--version").output()
        && e.kind() == std::io::ErrorKind::NotFound
    {
        eprintln!("skipped: python3 is not available for the pseudo-terminal");
        return false;
    }
    true
}

/// Give only stdin a terminal. Leave the two output pipes separate, including
/// when the old full preview is larger than a pipe buffer.
fn interactive(lab: &Lab, args: &[&str], answer: &str, code: i32) -> (String, String) {
    let mut brot = lab.std_cmd(args);
    brot.env_remove("CODEX_THREAD_ID");
    let out = Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(brot.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .current_dir(brot.get_current_dir().unwrap())
        .args([
            "-c",
            r#"
import os, subprocess, sys
master, slave = os.openpty()
os.write(master, (sys.argv[1] + "\n").encode())
sys.exit(subprocess.run(sys.argv[2:], stdin=slave, timeout=30).returncode)
"#,
            answer,
        ])
        .arg(brot.get_program())
        .args(brot.get_args())
        .output()
        .unwrap();
    let prompt = String::from_utf8(out.stderr).unwrap();
    let result = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(code), "{prompt}\n{result}");
    (prompt, result)
}

fn large_worktree(repo: &Repo) -> std::path::PathBuf {
    // 5 rows (root, .git, .gitignore, a.txt and fix.txt), src + 436 files,
    // 23 package roots and 28 ignored paths. The 28 descendants are folded.
    write(&repo.main, ".gitignore", "node_modules/\n.DS_Store\n");
    for i in 0..436 {
        write(&repo.main, &format!("src/file-{i}"), "tracked");
    }
    commit_all(&repo.main, "sources");
    let wt = repo.worktree("fix");
    for i in 0..23 {
        write(&wt, &format!("pkg{i}/node_modules/cache"), "cache");
        if i < 5 {
            write(&wt, &format!("pkg{i}/.DS_Store"), "ignored");
        }
    }
    for name in ["client.pem", "server.pem"] {
        write(&wt, &format!("pkg0/node_modules/{name}"), "synthetic");
    }
    write(&repo.main, "outside", "keep");
    for i in 0..3 {
        std::os::unix::fs::symlink(
            "../../../main/outside",
            wt.join(format!("pkg0/node_modules/link{i}")),
        )
        .unwrap();
    }
    wt
}

#[test]
fn worktree_confirmation_and_receipt() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("clean-output");
    let repo = Repo::new("clean-output");
    let wt = large_worktree(&repo);
    let id = lab.register_path(&wt, "worktree");
    let head = git(&wt, &["rev-parse", "HEAD"]);
    let dry = lab.run(&["object", "clean", &id, "--dry-run"]);
    dry.assert_code(5, KEY);
    assert_eq!(dry.stdout.matches("  path: ").count(), 493);
    assert_eq!(dry.stdout.matches("  ignored, deleted: ").count(), 28);
    assert!(
        dry.stdout
            .contains("refusal: BROT506:stateful-file (blocked)")
    );
    assert!(dry.stdout.contains("policy: auto\n  risk: soft-risk"));
    assert!(
        dry.stdout
            .contains(&format!("path: {}/src/file-435", wt.display()))
    );
    let json = lab.run(&["object", "clean", &id, "--dry-run", "-o", "json"]);
    let jsonl = lab.run(&["object", "clean", &id, "--dry-run", "-o", "jsonl"]);
    let names = lab.run(&["object", "clean", &id, "--dry-run", "-o", "name"]);
    for out in [&dry, &json, &jsonl, &names] {
        assert_eq!(out.code, Some(5));
        assert!(out.stderr.is_empty());
    }
    let doc = json.json();
    let object = &doc["clean"]["objects"][0];
    assert_eq!(object, &jsonl.json());
    assert_eq!(object["plan"]["paths"].as_array().unwrap().len(), 493);
    assert_eq!(object["plan"]["ignored"].as_array().unwrap().len(), 28);
    assert_eq!(object["plan"]["refusals"][0]["cleared"], false);
    assert_eq!(names.stdout, format!("{id}\n"));
    let fp = doc["clean"]["plan_fingerprint"].as_str().unwrap();
    assert!(dry.stdout.contains(&format!("plan_fingerprint: {fp}")));

    let (blocked, stdout) = interactive(&lab, &["object", "clean", &id], "y", 5);
    assert!(stdout.is_empty() && blocked.contains(KEY));
    assert!(!blocked.contains("[y/N]"));
    assert!(blocked.contains("--dry-run"));
    let args = ["object", "clean", &id, "--force", "--override", KEY];
    let (declined, empty) = interactive(&lab, &args, "n", 2);
    assert!(empty.is_empty() && declined.contains("BROT205"));
    assert!(wt.join("pkg0/node_modules/client.pem").is_file());
    let (prompt, result) = interactive(&lab, &args, "y", 0);
    assert!(!wt.exists());
    assert!(repo.main.join("outside").is_file());
    assert!(declined.starts_with(&prompt));
    assert_eq!(
        git(&repo.main, &["rev-parse", "refs/brot/backup/1/1"]),
        head
    );
    assert!((15..=24).contains(&prompt.lines().count()));
    assert!((5..=8).contains(&result.lines().count()));
    let archive = result
        .lines()
        .find_map(|s| s.strip_prefix("  Archive: "))
        .unwrap();
    assert!(Path::new(archive).join("manifest.json").exists());
    let normalize = |text: &str| {
        text.replace(archive, "<archive>")
            .replace(wt.to_str().unwrap(), "/work/fix")
            .replace(&head, "<sha>")
    };
    insta::assert_snapshot!(normalize(prompt.trim_end()), @"
    Archive and remove worktree obj_1 (risk: soft-risk)
      /work/fix
      Branch: refs/heads/fix
      Save HEAD, staged and unstaged patches, and non-ignored untracked files.
      Backup ref: refs/brot/backup/1/1 -> <sha>
      Restore before purge: brot object restore obj_1
      Scope: 493 listed paths
      Permanent loss: 28 ignored paths and their contents. No backup.
        Listed: 23 directories and 5 other paths
        Inside those directories: 28 nested entries beyond the list
      Overridden: BROT506:stateful-file
        At risk of permanent loss: 2 stateful paths
        pkg0/node_modules/client.pem
        pkg0/node_modules/server.pem
      Remove 3 escaping symlinks. Link targets stay intact.
        pkg0/node_modules/link0 -> ../../../main/outside
        pkg0/node_modules/link1 -> ../../../main/outside
        pkg0/node_modules/link2 -> ../../../main/outside
      Full plan for obj_1: rerun this command with --dry-run
    proceed? [y/N]
    ");
    insta::assert_snapshot!(normalize(&result), @"
    obj_1 quarantined: Removed worktree /work/fix
      Archive: <archive>
      Backup ref: refs/brot/backup/1/1 -> <sha>
      Restore: brot object restore obj_1
      Not recoverable from brot: 28 ignored paths and their contents.
    ");
    lab.ok(&["object", "restore", &id]);
    assert!(wt.join("src/file-435").is_file());
    assert!(!wt.join("pkg0/node_modules/client.pem").exists());
}

#[test]
fn branch_confirmation_and_receipt() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("branch-output");
    let repo = Repo::new("branch-output");
    git(&repo.main, &["branch", "topic"]);
    let sha = git(&repo.main, &["rev-parse", "topic"]);
    let id = lab.register("topic", "branch", &["--repo", repo.main.to_str().unwrap()]);
    let (prompt, result) = interactive(&lab, &["object", "clean", &id], "yes", 0);
    assert!((3..=6).contains(&prompt.lines().count()));
    assert!((2..=3).contains(&result.lines().count()));
    let normalize = |text: &str| {
        text.replace(&sha, "<sha>")
            .replace(repo.common().to_str().unwrap(), "/work/main/.git")
    };
    insta::assert_snapshot!(normalize(prompt.trim_end()), @"
    Delete local branch refs/heads/topic (obj_1, risk: low)
      Repository: /work/main/.git
      Save tip <sha> until purge
      Backup ref: refs/brot/backup/1/1 (branch settings excluded)
      Full plan for obj_1: rerun this command with --dry-run
    proceed? [y/N]
    ");
    insta::assert_snapshot!(normalize(&result), @"
    obj_1 cleaned: Deleted local branch refs/heads/topic
      Backup ref: refs/brot/backup/1/1 -> <sha>
      Restore: brot object restore obj_1
    ");
    lab.ok(&["object", "restore", &id]);
    assert_eq!(git(&repo.main, &["rev-parse", "topic"]), sha);
}

#[test]
fn hard_delete_never_offers_the_temporary_capture_for_restore() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("hard-output");
    let file = lab.file("remove", "payload");
    let id = lab.register_path(&file, "file");
    let (prompt, result) = interactive(&lab, &["object", "clean", &id, "--mode", "hard"], "y", 0);
    assert!(prompt.contains("delete permanently"));
    assert!(prompt.contains("Hard deletion: no backup or restore."));
    assert!(!prompt.contains("Capture:"));
    assert!(prompt.contains(file.to_str().unwrap()));
    assert!(result.contains("Permanently deleted"));
    assert!(!file.exists());
    assert!(!result.contains("quarantine") && !result.contains("brot object restore"));
    let failed = lab.run(&["object", "clean", "obj_999"]);
    failed.assert_code(3, "BROT301");
    assert!(failed.stdout.is_empty());
}

#[test]
fn absent_target_with_expected_plan_gets_a_receipt_only_on_execution() {
    let lab = Lab::new("gone-output");
    let file = lab.file("gone", "payload");
    let id = lab.register_path(&file, "file");
    std::fs::remove_file(file).unwrap();
    let dry = lab.ok(&["object", "clean", &id, "--dry-run"]);
    assert!(dry.stdout.contains("will converge"));
    let fp = dry
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("plan_fingerprint: "))
        .unwrap();
    let live = lab.ok(&["object", "clean", &id, "--yes", "--expect-plan", fp]);
    assert_eq!(
        live.stdout,
        format!("{id} already-gone: verified absent, nothing deleted\nplan_fingerprint: {fp}\n")
    );
}
