//! Real terminal input, independent output streams and disposable Git objects.
#![allow(clippy::unwrap_used, reason = "test fixture setup and assertions")]

use crate::p05_support::Lab;
use crate::wts::{Repo, commit_all, git, write};
use std::path::Path;
use std::process::Command;

const KEY: &str = "BROT506:stateful-file";

#[test]
fn batch_keeps_the_refresh_hint_added_after_inspection() {
    let lab = Lab::new("clean-batch-refresh");
    let paths = ["one", "two"].map(|name| lab.w.join(name));
    let [a, b] = paths.each_ref().map(|path| {
        std::fs::write(path, "old").unwrap();
        let id = lab.register_path(path, "file");
        std::fs::remove_file(path).unwrap();
        id
    });
    lab.ok(&["reconcile"]);
    for path in &paths {
        std::fs::write(path, "new").unwrap();
    }
    let dry = lab.run(&["object", "clean", &a, &b, "--dry-run", "-o", "json"]);
    let plan = dry.json();
    let fp = plan["clean"]["plan_fingerprint"].as_str().unwrap();
    let result = lab.run(&["object", "clean", &a, &b, "--expect-plan", fp, "--yes"]);
    result.assert_code(1, "BROT502");
    for id in [a, b] {
        let hint = format!("'brot object clean {id}' without --expect-plan");
        assert_eq!(result.stdout.matches(&hint).count(), 1, "{}", result.text());
    }
}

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
    assert!(dry.stdout.contains("  Paths (493)\n"));
    assert!(
        dry.stdout
            .contains("Permanent loss: ignored paths and contents (28)")
    );
    assert!(
        dry.stdout
            .contains(&format!("Root for relative paths: {}", wt.display()))
    );
    assert_eq!(dry.stdout.matches(KEY).count(), 1);
    assert!(!dry.stdout.contains("common_dir="));
    assert!(
        dry.stdout
            .contains("refusal: BROT506:stateful-file (blocked)")
    );
    assert!(dry.stdout.contains("policy: auto\n  risk: soft-risk"));
    assert!(dry.stdout.contains("    src/file-435\n"));
    assert!(
        !dry.stdout
            .contains(&format!("{}/src/file-435", wt.display()))
    );
    let details = lab.run(&["object", "clean", &id, "--dry-run", "--details"]);
    assert_eq!(details.code, dry.code);
    assert_eq!(details.stdout, dry.stdout);
    assert_eq!(details.stderr, dry.stderr);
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
    assert!(dry.stdout.contains(&format!("plan_fingerprint:\n  {fp}")));
    let inventory = dry.stdout.split_once("  Paths (493)\n").unwrap().1;
    let listed: Vec<_> = inventory
        .lines()
        .take(493)
        .map(|line| line.strip_prefix("    ").unwrap())
        .collect();
    let root = wt.to_str().unwrap();
    let all: Vec<_> = object["plan"]["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| {
            let name = path.as_str().unwrap();
            if name == root {
                "."
            } else {
                name.strip_prefix(root).unwrap().strip_prefix('/').unwrap()
            }
        })
        .collect();
    assert_eq!(listed, all);
    for (format, original) in [("json", &json), ("jsonl", &jsonl), ("name", &names)] {
        let extra = lab.run(&[
            "object",
            "clean",
            &id,
            "--dry-run",
            "--details",
            "--plain",
            "-o",
            format,
        ]);
        assert_eq!(extra.code, original.code);
        assert_eq!(extra.stdout, original.stdout);
        assert_eq!(extra.stderr, original.stderr);
    }

    let (blocked, stdout) = interactive(&lab, &["object", "clean", &id], "y", 5);
    assert!(stdout.is_empty() && blocked.contains(KEY));
    assert!(!blocked.contains("[y/N]"));
    assert!(blocked.contains("--dry-run"));
    assert!(blocked.contains(&format!("--override {KEY}")), "{blocked}");
    let args = ["object", "clean", &id, "--force", "--override", KEY];
    let mut full = args.to_vec();
    full.push("--details");
    let (inspection, empty) = interactive(&lab, &full, "n", 2);
    assert!(empty.is_empty() && inspection.contains("BROT205"));
    assert!(inspection.contains("Paths (493)") && inspection.contains("src/file-435"));
    assert!(inspection.contains(&head));
    assert!(inspection.contains("BROT506:stateful-file (overridden)"));
    assert!(inspection.contains("risk remains"));
    assert!(inspection.contains("Git worktree remove uses --force: no"));
    assert!(inspection.contains("Permanent loss: ignored paths and contents (28)"));
    assert!(inspection.contains("Planned destination"));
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
            .replace(&head[..12], "<short>")
    };
    insta::assert_snapshot!(normalize(prompt.trim_end()), @"
    Archive and remove worktree obj_1 (risk: soft-risk, policy: auto)
      Root: /work/fix
      Branch: refs/heads/fix
      Save HEAD, staged and unstaged patches, and non-ignored untracked files.
      Backup ref: refs/brot/backup/1/1 -> <short>
      Restore before purge: brot object restore obj_1
      Scope: 493 listed paths
      Permanent loss: 28 ignored paths and their contents. No backup.
        Listed: 23 directories and 5 other paths
        Inside those directories: 28 nested entries beyond the list
      Overridden by brot (risk remains): BROT506:stateful-file
        At risk of permanent loss: 2 stateful paths
        pkg0/node_modules/client.pem
        pkg0/node_modules/server.pem
      Remove 3 escaping symlinks. Link targets stay intact.
        pkg0/node_modules/link0 -> ../../../main/outside
        pkg0/node_modules/link1 -> ../../../main/outside
        pkg0/node_modules/link2 -> ../../../main/outside
      Full plan for obj_1: add --dry-run to inspect without cleaning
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
    let (verbose, empty) = interactive(&lab, &["object", "clean", &id, "--verbose"], "n", 2);
    assert!(empty.is_empty() && !verbose.contains(&sha) && verbose.contains(&sha[..12]));
    let (prompt, result) = interactive(&lab, &["object", "clean", &id], "yes", 0);
    assert!((3..=6).contains(&prompt.lines().count()));
    assert!((2..=3).contains(&result.lines().count()));
    let normalize = |text: &str| {
        text.replace(&sha, "<sha>")
            .replace(&sha[..12], "<short>")
            .replace(repo.common().to_str().unwrap(), "/work/main/.git")
    };
    insta::assert_snapshot!(normalize(prompt.trim_end()), @"
    Delete local branch refs/heads/topic (obj_1, risk: low, policy: auto)
      Repository: /work/main/.git
      Save tip <short> until purge
      Backup ref: refs/brot/backup/1/1 (branch settings excluded)
      Full plan for obj_1: add --dry-run to inspect without cleaning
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
    assert!(prompt.contains("Root: ~/w/remove"), "{prompt}");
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
        .split_once("plan_fingerprint:\n  ")
        .unwrap()
        .1
        .trim();
    let live = lab.ok(&["object", "clean", &id, "--yes", "--expect-plan", fp]);
    assert_eq!(
        live.stdout,
        format!("{id} already-gone: verified absent, nothing deleted\nplan_fingerprint:\n  {fp}\n")
    );
}

#[test]
fn detailed_confirmation_and_result_match_the_inspected_branch() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("detailed-branch");
    let repo = Repo::new("detailed-branch");
    git(&repo.main, &["branch", "topic"]);
    let tip = git(&repo.main, &["rev-parse", "topic"]);
    let id = lab.register("topic", "branch", &["--repo", repo.main.to_str().unwrap()]);
    let help = lab.ok(&["object", "clean", "--help"]);
    for example in ["--dry-run", "--details", "--dry-run -o json"] {
        assert!(
            help.stdout
                .contains(&format!("brot object clean obj_12 {example}"))
        );
    }
    let dry = lab.ok(&["object", "clean", &id, "--dry-run"]);
    let (plan, fp) = dry.stdout.split_once("plan_fingerprint:\n  ").unwrap();
    let args = [
        "object",
        "clean",
        &id,
        "--details",
        "--expect-plan",
        fp.trim(),
    ];
    let (prompt, result) = interactive(&lab, &args, "yes", 0);
    let body = plan.strip_prefix("obj_1 planned\n").unwrap();
    assert_eq!(prompt, format!("Plan for {id}\n{body}proceed? [y/N] "));
    assert!(result.contains(&format!("Plan for {id} (actual result above)\n{body}")));
    assert!(result.starts_with("obj_1 cleaned: Deleted local branch"));
    let display = dry
        .stdout
        .replace(repo.common().to_str().unwrap(), "/work/main/.git");
    assert!(display.lines().all(|line| line.len() <= 80), "{display}");
    insta::assert_snapshot!(display.replace(&tip, "<sha>").replace(fp.trim(), "<fingerprint>"), @"
    obj_1 planned
      mode: backup-ref
      policy: auto
      risk: low
      Actions
      - delete the local branch
        Repository: /work/main/.git
        Branch: refs/heads/topic
        Tip: <sha>
        Branch settings are not backed up.
      backup ref: refs/brot/backup/1/1
        Commit: <sha>
      Restore before purge: brot object restore obj_1
    plan_fingerprint:
      <fingerprint>
    ");
    lab.ok(&["object", "restore", &id]);
    assert_eq!(git(&repo.main, &["rev-parse", "topic"]), tip);
}

#[test]
fn detailed_paths_cannot_inject_prompt_or_result_lines() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("detailed-controls");
    let dir = lab.dir("root");
    std::fs::write(dir.join("x\nforged\r\x1b[2J\u{202e}"), b"synthetic").unwrap();
    let id = lab.register_path(&dir, "directory");
    let (prompt, result) = interactive(&lab, &["object", "clean", &id, "--details"], "yes", 0);
    for stream in [&prompt, &result] {
        assert!(stream.contains("x?forged??[2J?"), "{stream:?}");
        assert!(!stream.contains(['\x1b', '\r', '\u{202e}']));
        assert!(stream.contains("Paths (3)"));
    }
    assert!(result.contains("Restore: brot object restore obj_1"));
    lab.ok(&["object", "restore", &id]);
    assert!(dir.join("a").exists());
}

#[test]
fn only_human_results_on_supported_terminals_use_color() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("clean-color");
    let id = lab.register_path(&lab.file("sample", "safe"), "file");
    let args = ["object", "clean", &id, "--dry-run", "--details"];
    let brot = lab.std_cmd(&args);
    let piped = lab.run_env(
        &args,
        &[("TERM", "xterm-256color"), ("LANG", "en_US.UTF-8")],
    );
    assert_eq!(piped.code, Some(0));
    assert!(!piped.stdout.contains('\x1b'));
    // Only stdout is a terminal. Drain while the child writes, including JSON.
    let out = Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(brot.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .current_dir(brot.get_current_dir().unwrap())
        .args([
            "-c",
            r#"
import os, select, subprocess, sys, tty
from concurrent.futures import ThreadPoolExecutor
def run(*args, **settings):
    master, slave = os.openpty()
    tty.setraw(slave)
    env = dict(os.environ, TERM='xterm-256color', LANG='en_US.UTF-8')
    # Python may have coerced LC_CTYPE when it started.
    env.pop('LC_CTYPE', None)
    env.pop('LC_ALL', None)
    env.update(settings)
    # macOS discards unread output on the last slave close.
    data = bytearray()
    with ThreadPoolExecutor(max_workers=1) as pool:
        child = pool.submit(subprocess.run, sys.argv[1:] + list(args),
                            stdout=slave, env=env, timeout=10, check=True)
        while not child.done() or select.select([master], [], [], 0)[0]:
            if select.select([master], [], [], 0.02)[0]:
                data.extend(os.read(master, 4096))
        child.result()
    os.close(slave)
    os.close(master)
    assert data
    return bytes(data)
plain = run('--plain')
assert b'\x1b' not in plain
assert run() == b'\x1b[36mobj_1 planned\x1b[0m' + plain[len(b'obj_1 planned'):]
for settings in [dict(NO_COLOR=''), dict(NO_COLOR='1'), dict(TERM='dumb'),
                 dict(TERM='unknown'), dict(LC_ALL='C'), dict(LANG='C')]:
    assert run(**settings) == plain, settings
for fmt in ['name', 'json', 'jsonl']:
    assert b'\x1b' not in run('-o', fmt)
sys.stdout.buffer.write(plain)
"#,
        ])
        .arg(brot.get_program())
        .args(brot.get_args())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, piped.stdout.as_bytes());
}
