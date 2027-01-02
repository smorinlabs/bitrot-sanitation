//! Real terminal input, independent output streams and disposable Git objects.
#![allow(clippy::unwrap_used, reason = "test fixture setup and assertions")]

use crate::p05_support::{Lab, has_python};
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

/// Give only stdin a terminal. Leave the two output pipes separate, including
/// when the old full preview is larger than a pipe buffer.
fn interactive(lab: &Lab, args: &[&str], answer: &str, code: i32) -> (String, String) {
    terminal(lab, args, answer, code, 0)
}

fn terminal(lab: &Lab, args: &[&str], answer: &str, code: i32, columns: u16) -> (String, String) {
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
import fcntl, os, select, signal, struct, subprocess, sys, termios, time, tty
master, slave = os.openpty()
answer, columns = sys.argv[1], int(sys.argv[2])
if not columns:
    os.write(master, (answer + "\n").encode())
    sys.exit(subprocess.run(sys.argv[3:], stdin=slave, timeout=30).returncode)
# Independent terminals, no echo mixed into either stream. Keep slaves
# open until both output buffers have been drained (including on macOS).
out, stdout = os.openpty()
err, stderr = os.openpty()
for fd in (stdout, stderr):
    tty.setraw(fd)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 25, columns, 0, 0))
data = {out: bytearray(), err: bytearray()}
with subprocess.Popen(sys.argv[3:], stdin=slave, stdout=stdout, stderr=stderr) as child:
    try:
        deadline = time.monotonic() + 30
        if answer.startswith('SIG'):
            os.write(master, b'd\n')
        elif answer == 'interrupt_second':
            os.write(master, b'y\nd\n')
        else:
            os.write(master, (answer if answer.endswith('\x04') else answer + '\n').encode())
        while child.poll() is None or select.select([out, err], [], [], 0)[0]:
            assert time.monotonic() < deadline, data
            for fd in select.select([out, err], [], [], 0.02)[0]:
                data[fd].extend(os.read(fd, 4096))
            if answer == 'interrupt_second' and data[err].count(b'[y/N]') == 3:
                child.send_signal(signal.SIGINT)
                answer = ''
            if answer.startswith('SIG') and data[err].count(b'[y/N]') == 2:
                child.send_signal(getattr(signal, answer))
                answer = ''
    finally:
        if child.poll() is None:
            child.kill()
sys.stdout.buffer.write(data[out])
sys.stderr.buffer.write(data[err])
sys.exit(child.returncode)
"#,
            answer,
            &columns.to_string(),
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
    proceed? (d for details) [y/N]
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
    proceed? (d for details) [y/N]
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
    assert_eq!(
        prompt,
        format!("Plan for {id}\n{body}proceed? (d for details) [y/N] ")
    );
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

fn policy(lab: &Lab, name: &str) {
    let path = lab.sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("[clean]\npolicy = \"{name}\"\n")).unwrap();
}

#[test]
fn inspect_again_then_decline_or_consent_to_one_bound_batch() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("inspect-batch");
    policy(&lab, "confirm-batch");
    let files = ["alpha", "beta"].map(|name| lab.file(name, "original"));
    let [a, b] = files.each_ref().map(|f| lab.register_path(f, "file"));
    let dry = lab
        .ok(&["object", "clean", &a, &b, "--dry-run", "-o", "json"])
        .json();
    let fp = dry["clean"]["plan_fingerprint"].as_str().unwrap();
    let args = ["object", "clean", &a, &b, "--expect-plan", fp];
    let (prompt, result) = interactive(&lab, &args, "d\nd\nn", 1);
    assert_eq!(prompt.matches("Approve 2 objects?").count(), 3, "{prompt}");
    for id in [&a, &b] {
        assert_eq!(prompt.matches(&format!("Plan for {id}\n")).count(), 2);
        assert!(result.contains(&format!("{id} refused BROT205")));
    }
    assert!(files.iter().all(|f| f.exists()));
    assert!(result.contains("2 without consent"), "{result}");
    let (prompt, result) = interactive(&lab, &args, "d\nyes", 0);
    assert_eq!(prompt.matches("[y/N]").count(), 2);
    assert!(
        result.contains("2 quarantined") && result.contains(fp),
        "{result}"
    );
    assert!(files.iter().all(|f| !f.exists()));
    for id in [&a, &b] {
        assert!(result.contains(&format!("Restore: brot object restore {id}")));
        lab.ok(&["object", "restore", id]);
    }
    assert!(files.iter().all(|f| f.exists()));
}

#[test]
fn confirm_each_asks_separately_and_reports_partial_failure() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("inspect-each");
    policy(&lab, "confirm-each");
    let files = ["one", "two"].map(|name| lab.file(name, "original"));
    let [a, b] = files.each_ref().map(|f| lab.register_path(f, "file"));
    let args = ["object", "clean", &a, "obj_999", &b, &a];
    let (prompt, result) = interactive(&lab, &args, "d\nn\nd\ny", 1);
    assert_eq!(prompt.matches("[y/N]").count(), 4, "{prompt}");
    assert_eq!(prompt.matches("Approve obj_1?").count(), 2);
    assert_eq!(prompt.matches("Approve obj_2?").count(), 2);
    assert!(files[0].exists() && !files[1].exists());
    assert!(
        result.contains("Partial failure: 3 total, 1 failed, 1 quarantined, 1 without consent"),
        "{result}"
    );
    assert!(!result.contains("restore obj_1"));
    assert!(result.contains("Restore: brot object restore obj_2"));
}

#[test]
fn batch_preview_excludes_refusals_and_fail_fast_identifies_all_skips() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("batch-skips");
    policy(&lab, "confirm-batch");
    let dir = lab.dir("parent");
    let parent = lab.register_path(&dir, "directory");
    let child = lab.register_path(&dir.join("a"), "file");
    let file = lab.file("independent", "ready");
    let ready = lab.register_path(&file, "file");
    let args = [
        "object",
        "clean",
        &ready,
        &parent,
        &child,
        &ready,
        "--fail-fast",
    ];
    let (prompt, result) = interactive(&lab, &args, "y", 5);
    assert!(prompt.is_empty(), "{prompt}");
    assert!(
        result.contains("obj_3 skipped") && result.contains("obj_2 skipped"),
        "{result}"
    );
    assert!(result.contains("3 total, 1 blocked, 2 skipped"));
    assert!(result.find("obj_3 skipped").unwrap() < result.find("obj_1 refused").unwrap());
    assert!(file.exists() && dir.join("a").exists());

    let mut dry = args.to_vec();
    dry.push("--dry-run");
    let preview = lab.run(&dry);
    assert!(
        preview
            .stdout
            .contains("Batch: 3 total, 1 blocked, 1 planned, 1 skipped"),
        "{preview:?}"
    );
    dry.extend(["-o", "json"]);
    let data = lab.run(&dry).json();
    let fp = data["clean"]["plan_fingerprint"].as_str().unwrap();
    let mut bound = args.to_vec();
    bound.extend(["--expect-plan", fp]);
    let (prompt, _) = interactive(&lab, &bound, "d\nn", 2);
    assert_eq!(prompt.matches("Approve 1 object?").count(), 2, "{prompt}");
    assert_eq!(prompt.matches("obj_2: not planned").count(), 2, "{prompt}");
    assert!(!prompt.contains("Plan for obj_2"));
    assert!(file.exists() && dir.join("a").exists());

    let (prompt, result) = interactive(
        &lab,
        &["object", "clean", &ready, &parent, "obj_999"],
        "d\ny",
        1,
    );
    assert_eq!(prompt.matches("Approve 1 object?").count(), 2, "{prompt}");
    assert!(
        prompt.contains("obj_1: blocked BROT503") && prompt.contains("obj_999: blocked BROT301")
    );
    assert!(prompt.contains("Plan for obj_3") && !prompt.contains("Plan for obj_1"));
    assert!(
        result.contains("3 total, 1 blocked, 1 failed, 1 quarantined"),
        "{result}"
    );
    assert!(!file.exists() && dir.join("a").exists());
}

#[test]
fn clean_uses_the_output_terminals_and_keeps_full_unicode_and_commands() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("width");
    policy(&lab, "confirm-batch");
    let [a, b] = [
        "日本語/long name/e\u{301}-west",
        "日本語/long name/e\u{301}-east",
    ]
    .map(|name| lab.register_path(&lab.file(name, "ok"), "file"));
    let args = ["object", "clean", &a, &b, "--plain"];
    for width in [40, 80, 200] {
        let (prompt, result) = terminal(&lab, &args, "y", 0, width);
        for name in [
            "日本語/long name/e\u{301}-west",
            "日本語/long name/e\u{301}-east",
        ] {
            assert!(
                prompt.contains(name) && result.contains(name),
                "{prompt}\n{result}"
            );
        }
        assert!(prompt.contains("move to quarantine"), "{prompt}");
        assert_eq!(
            prompt.contains("  Risk: low\n  Policy: confirm-batch"),
            width == 40,
            "{prompt}"
        );
        assert_eq!(
            result.contains("obj_1 quarantined  low        Moved"),
            width == 200,
            "{result}"
        );
        assert!(!result.contains('\x1b'));
        for id in [&a, &b] {
            assert!(
                result.contains(&format!("brot object restore {id}")),
                "{result}"
            );
            lab.ok(&["object", "restore", id]);
        }
    }
}

#[test]
fn interrupted_inspection_and_nonaffirmative_answers_cannot_clean() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("inspect-stop");
    let file = lab.file("keep", "safe");
    let id = lab.register_path(&file, "file");
    let args = ["object", "clean", &id];
    for (answer, code) in [
        ("SIGINT", 130),
        ("SIGTERM", 143),
        ("SIGHUP", 129),
        ("d\n", 2),
        ("d\nyes please", 2),
        ("d\n\x04", 2),
        ("d\ny\x04\x04", 2),
    ] {
        let (prompt, result) = terminal(&lab, &args, answer, code, 40);
        assert_eq!(prompt.matches("[y/N]").count(), 2, "{prompt}");
        assert!(result.is_empty() && file.exists() && lab.claims(&id) == 0);
    }
    let (prompt, _) = interactive(&lab, &["object", "clean", &id, "--no-input"], "yes", 2);
    assert!(!prompt.contains("[y/N]") && file.exists());
    let (prompt, _) = interactive(&lab, &["object", "clean", &id, "--yes"], "n", 0);
    assert!(prompt.is_empty() && !file.exists());
}

#[test]
fn print_only_item_is_outside_batch_consent() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("batch-print");
    policy(&lab, "confirm-batch");
    let cloud = lab.register(
        "gcp/proj/us/vm/example",
        "cloud",
        &[
            "--delete-command",
            r#"["echo","a long argument to be copied as one single command"]"#,
        ],
    );
    let file = lab.file("keep", "original");
    let id = lab.register_path(&file, "file");
    let (prompt, result) = terminal(&lab, &["object", "clean", &cloud, &id], "d\nn", 1, 40);
    assert!(
        prompt.contains("obj_1: print only") && !prompt.contains("Plan for obj_1"),
        "{prompt}"
    );
    assert_eq!(prompt.matches("Approve 1 object?").count(), 2);
    assert!(
        result.contains("echo 'a long argument to be copied as one single command'"),
        "{result}"
    );
    assert!(result.contains("1 printed") && result.contains("1 without consent"));
    assert!(file.is_file());
}

#[test]
fn skipped_ids_and_totals_are_only_in_human_output() {
    let lab = Lab::new("batch-script");
    let file = lab.file("keep", "unchanged");
    let id = lab.register_path(&file, "file");
    let repeated = lab.run(&["object", "clean", &id, &id, "--dry-run"]);
    assert!(
        repeated.stdout.contains("1 total, 1 planned"),
        "{repeated:?}"
    );
    assert!(!repeated.stdout.contains("Target: unavailable"));
    let args = ["object", "clean", "obj_999", &id, "--fail-fast", "--yes"];
    let plain = lab.run(&args);
    assert!(plain.stdout.contains("obj_1 skipped"));
    for format in ["name", "jsonl", "json"] {
        let mut command = args.to_vec();
        command.extend(["-o", format]);
        let out = lab.run(&command);
        command.extend(["--details", "--plain"]);
        let again = lab.run_env(&command, &[("COLUMNS", "40"), ("TERM", "xterm")]);
        assert_eq!(out.code, Some(3));
        assert_eq!(out.code, again.code);
        assert_eq!(out.stdout, again.stdout);
        assert!(out.stderr.is_empty() && again.stderr.is_empty());
        match format {
            "name" => assert_eq!(out.stdout, "obj_999\n"),
            "jsonl" => assert_eq!(out.json()["id"], "obj_999"),
            _ => {
                let data = out.json();
                let clean = &data["clean"];
                assert!(clean.get("batch_targets").is_none());
                assert_eq!(clean["objects"].as_array().unwrap().len(), 1);
                assert_eq!(clean["objects"][0]["code"], "BROT301");
            }
        }
    }
    assert!(file.is_file());
}

#[test]
fn interrupt_after_one_success_keeps_its_receipt_and_marks_the_rest() {
    if !has_python() {
        return;
    }
    let lab = Lab::new("batch-interrupt");
    policy(&lab, "confirm-each");
    let files = ["a", "b", "c"].map(|name| lab.file(name, "keep"));
    let [a, b, c] = files.each_ref().map(|f| lab.register_path(f, "file"));
    let (prompt, result) = terminal(
        &lab,
        &["object", "clean", &a, &b, &c],
        "interrupt_second",
        130,
        80,
    );
    assert!(prompt.contains("Plan for obj_2") && !prompt.contains("Approve obj_3"));
    assert!(
        result.contains("Restore: brot object restore obj_1"),
        "{result}"
    );
    assert!(
        result.contains("obj_2 refused BROT901") && result.contains("obj_3 skipped"),
        "{result}"
    );
    assert!(!result.contains("nothing was cleaned"));
    assert!(!files[0].exists() && files[1].exists() && files[2].exists());
}
