//! P03-T05 through the built binary: `brot blocker evaluate` runs the
//! user's `gh` from `PATH` (here a stub; never the real one) and records the
//! result in a real database.
use crate::support;

use std::path::Path;
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

fn stub_gh(bin: &Path, state: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin).expect("stub dir");
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!("#!/bin/sh\nprintf '%s\\n' '{{\"state\":\"{state}\"}}'\n"),
    )
    .expect("write the stub gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
        .expect("make the stub gh executable");
}

#[test]
fn blocker_evaluate_uses_gh_from_path_and_records_the_result() {
    let dir = support::temp_dir("cli-eval");
    let db = dir.join("brot.db");
    let file = dir.join("out.csv");
    std::fs::write(&file, "a\n").unwrap();
    let bin = dir.join("bin");
    let empty = dir.join("empty");
    std::fs::create_dir(&empty).unwrap();
    let run = |path_dir: &Path, args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(10))
            .args(args)
            .env("BROT_DB", &db)
            .env("PATH", path_dir)
            .env("HOME", &dir)
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .envs(support::config_env())
            .current_dir(support::isolated_cwd());
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd.assert()
    };
    let path = file.to_str().unwrap();
    let pr = "https://github.com/o/x/pull/12";
    run(&empty, &["object", "register", path, "--type", "file"]).success();
    run(
        &empty,
        &[
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "pr-merged-or-closed",
            "--ref",
            pr,
        ],
    )
    .success();

    // No gh at all: unknown, exit 0, nothing satisfied.
    run(&empty, &["blocker", "evaluate", "--all"])
        .success()
        .stdout(contains("blk_1  obj_1  pr-merged-or-closed").and(contains("unknown (")));
    run(&empty, &["blocker", "list", "--all"])
        .success()
        .stdout(contains("checked  open · last check unknown at"));

    stub_gh(&bin, "OPEN");
    run(&bin, &["blocker", "evaluate", "--all"])
        .success()
        .stdout(format!("blk_1  obj_1  pr-merged-or-closed {pr}  false\n"));

    stub_gh(&bin, "MERGED");
    run(&bin, &["blocker", "evaluate", "--all"])
        .success()
        .stdout(format!(
            "blk_1  obj_1  pr-merged-or-closed {pr}  true · satisfied\n"
        ));
    run(&bin, &["object", "list", "--all"])
        .success()
        .stdout(contains("active"));
    // The unattributed registration still shows as validation work.
    run(&bin, &["blocker", "list", "--all"]).success().stdout(
        predicates::str::starts_with(
            "no unresolved blockers in scope\nneeds validation (1):\n  obj_1  file",
        )
        .and(contains(
            "registered outside any session; verify before cleanup",
        )),
    );
    run(&bin, &["object", "view", "obj_1"])
        .success()
        .stdout(contains("blocker-evaluate"));
}

/// P03 F1 through the binary: the fresh-branch warning goes to stderr.
#[test]
fn blocker_add_on_a_branch_already_in_its_base_warns_on_stderr() {
    let dir = support::temp_dir("cli-fresh");
    let repo = dir.join("x");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            // Never the user's or system git config (commit.gpgsign, hooks, …).
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&["branch", "feat"]);
    let db = dir.join("brot.db");
    let run = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(10))
            .current_dir(&repo)
            .args(args)
            .env("BROT_DB", &db)
            .env("HOME", &dir)
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .envs(support::config_env());
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd.assert()
    };
    let path = repo.join("f.txt");
    std::fs::write(&path, "x").unwrap();
    run(&[
        "object",
        "register",
        path.to_str().unwrap(),
        "--type",
        "file",
    ])
    .success();
    run(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "branch-merged",
        "--ref",
        "feat",
        "--base",
        "main",
    ])
    .success()
    .stdout(contains("(already merged) into refs/heads/main"))
    .stderr(
        "warning: refs/heads/feat has no commits beyond refs/heads/main yet; blk_1 stays \
         open until the branch gets commits of its own and a merge commit brings them into \
         refs/heads/main; work fast-forwarded into the base does not count: resolve it by \
         hand, or use a pr-merged-or-closed blocker\n",
    );
    run(&["blocker", "evaluate", "--all"])
        .success()
        .stdout(contains(
            "false (refs/heads/feat: no commits of its own were merged into refs/heads/main)",
        ));
}

/// Review E3 through the binary: SIGTERM during `blocker evaluate` stops
/// the running `gh`, skips the remaining blockers, writes nothing, and
/// exits 143 promptly.
#[test]
fn sigterm_stops_blocker_evaluate_promptly() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;
    let dir = support::temp_dir("cli-sigterm");
    let db = dir.join("brot.db");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\nsleep 4\necho '{\"state\":\"MERGED\"}'\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let file = dir.join("out.csv");
    std::fs::write(&file, "a\n").unwrap();
    let brot = || {
        let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("brot"));
        cmd.env("BROT_DB", &db)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", &dir)
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .envs(support::config_env());
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd
    };
    let ok = |args: &[&str]| {
        let out = brot().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    ok(&[
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ]);
    for n in 1..=3 {
        let pr = format!("https://github.com/o/x/pull/{n}");
        ok(&[
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "pr-merged-or-closed",
            "--ref",
            &pr,
        ]);
    }
    let start = Instant::now();
    let mut child = brot()
        .args(["blocker", "evaluate", "--all"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let elapsed = start.elapsed();
    assert_eq!(status.code(), Some(143), "{status:?}");
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    let listed: serde_json::Value =
        serde_json::from_str(&ok(&["blocker", "list", "--all", "--json"])).unwrap();
    let blockers = listed["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 3, "{listed}");
    for b in blockers {
        assert!(b["last_result"].is_null(), "nothing written: {b}");
    }
}
