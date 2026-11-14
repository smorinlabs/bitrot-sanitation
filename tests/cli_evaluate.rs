//! P03-T05 through the built binary: `brot blocker evaluate` runs the
//! user's `gh` from `PATH` (here a stub; never the real one) and records the
//! result in a real database.
#![cfg(unix)]
mod support;

use std::path::Path;
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

const SESSION_ENV: [&str; 4] = [
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
];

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
            .env_remove("BROT_OUTPUT");
        for key in SESSION_ENV {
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
    run(&empty, &["blocker", "evaluate"])
        .success()
        .stdout(contains("blk_1  obj_1  pr-merged-or-closed").and(contains("unknown (")));
    run(&empty, &["blocker", "list"])
        .success()
        .stdout(contains("checked  open · as of"));

    stub_gh(&bin, "OPEN");
    run(&bin, &["blocker", "evaluate"])
        .success()
        .stdout(format!("blk_1  obj_1  pr-merged-or-closed {pr}  false\n"));

    stub_gh(&bin, "MERGED");
    run(&bin, &["blocker", "evaluate"])
        .success()
        .stdout(format!(
            "blk_1  obj_1  pr-merged-or-closed {pr}  true · satisfied\n"
        ));
    run(&bin, &["object", "list"])
        .success()
        .stdout(contains("active"));
    run(&bin, &["blocker", "list"])
        .success()
        .stdout("no unresolved blockers in scope\n");
    run(&bin, &["object", "view", "obj_1"])
        .success()
        .stdout(contains("blocker-evaluate"));
}
