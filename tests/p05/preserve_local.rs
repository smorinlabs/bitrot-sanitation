//! Deliberately synthetic histories. Never use a live forge.
#![allow(clippy::unwrap_used, reason = "test setup and assertions")]
use super::p30_branch_pr_merge::run_with_gh_stub;
use crate::p05_support::Lab;
use crate::support::repo::{Repo, git};
use serde_json::{Value, json};
use std::path::Path;

fn preview(lab: &Lab, id: &str) -> Value {
    lab.ok(&[
        "object",
        "clean",
        id,
        "--preserve-local",
        "--dry-run",
        "-o",
        "json",
    ])
    .json()["clean"]
        .clone()
}
fn branch(lab: &Lab, repo: &Repo) -> String {
    lab.register("topic", "branch", &["--repo", repo.path.to_str().unwrap()])
}

#[test]
fn drift_and_damaged_bundle_never_delete_a_branch() {
    let lab = Lab::new("drift");
    let repo = Repo::init("drift");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("draft", "one", "one");
    repo.git(&["switch", "-q", "main"]);
    let id = branch(&lab, &repo);
    let plan = preview(&lab, &id);
    let execute = |p: &Value| {
        lab.run(&[
            "object",
            "clean",
            &id,
            "--preserve-local",
            "--yes",
            "--expect-plan",
            p["plan_fingerprint"].as_str().unwrap(),
        ])
    };
    repo.git(&["switch", "-q", "topic"]);
    let tip = repo.commit("draft", "two", "two");
    repo.git(&["switch", "-q", "main"]);
    execute(&plan).assert_code(5, "BROT509");
    let plan = preview(&lab, &id);
    assert_eq!(
        plan["objects"][0]["preservation"]["retention"], "protected",
        "{plan}"
    );
    let file = Path::new(
        plan["objects"][0]["preservation"]["bundle"]
            .as_str()
            .unwrap(),
    );
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        file.parent().unwrap(),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::write(file, "corrupted").unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    execute(&plan).assert_code(5, "cannot verify independent recovery");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "corrupted");
    assert_eq!(repo.git(&["rev-parse", "topic"]), tip);
}

#[test]
fn recreated_steps_get_normal_retention_but_missing_experiment_is_protected() {
    for extra in [false, true] {
        let lab = Lab::new("trees");
        let repo = Repo::init("trees");
        repo.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("file", "one", "first");
        if extra {
            repo.commit("file", "experiment", "local only");
            repo.commit("file", "one", "undo");
        }
        let original = repo.commit("file", "two", "second");
        repo.git(&["switch", "-q", "main"]);
        for (content, message) in [("one", "first"), ("two", "second")] {
            std::fs::write(repo.path.join("file"), content).unwrap();
            repo.git(&["add", "file"]);
            let result = crate::support::repo::git_cmd(&repo.path)
                .env("GIT_AUTHOR_DATE", "2001-02-03T04:05:06Z")
                .env("GIT_COMMITTER_DATE", "2001-02-03T04:05:06Z")
                .args(["commit", "-qm", message])
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        }
        let published = repo.head();
        assert_eq!(
            repo.git(&["rev-list", "--count", "main", "--not", "topic"]),
            "2"
        );
        assert_eq!(
            repo.git(&["rev-parse", "main^{tree}"]),
            repo.git(&["rev-parse", "topic^{tree}"])
        );
        assert_ne!(original, published);
        let id = branch(&lab, &repo);
        let prs=json!([{"number":8,"url":"https://github.com/o/r/pull/8","state":"MERGED","headRefOid":published,
            "isCrossRepository":false,"mergedAt":"2026-10-12T00:00:00Z"}]).to_string();
        let run = |args: &[&str]| {
            let (o, _) = run_with_gh_stub(&lab, args, &[("STUB_GH_PR_LIST", &prs)], None);
            assert_eq!(o.code, Some(0), "{}", o.text());
            o.json()["clean"].clone()
        };
        let p = run(&[
            "object",
            "clean",
            &id,
            "--preserve-local",
            "--dry-run",
            "-o",
            "json",
        ]);
        let r = &p["objects"][0]["preservation"];
        assert_eq!(
            r["retention"],
            if extra { "protected" } else { "normal" },
            "{p}"
        );
        assert_eq!(
            r["evidence"]["steps"].as_array().unwrap().len(),
            if extra { 0 } else { 2 },
            "{p}"
        );
        let done = run(&[
            "object",
            "clean",
            &id,
            "--preserve-local",
            "--yes",
            "--expect-plan",
            p["plan_fingerprint"].as_str().unwrap(),
            "-o",
            "json",
        ]);
        assert_eq!(done["objects"][0]["outcome"], "cleaned");
        assert_eq!(
            lab.ok(&["quarantine", "list", "-o", "json"]).json()["backup_refs"][0]["sha"],
            original
        );
    }
}

#[test]
fn open_pr_dirty_detached_in_use_and_hard_modes_refuse() {
    let lab = Lab::new("active");
    let repo = Repo::init("active");
    let wt = repo.add_worktree("linked", "topic");
    let id = lab.register_path(&wt, "worktree");
    let args = ["object", "clean", &id, "--preserve-local", "--dry-run"];
    lab.run(&[
        "object",
        "clean",
        &id,
        "--preserve-local",
        "--mode",
        "hard",
        "--dry-run",
    ])
    .assert_code(2, "reversible");
    assert_ne!(lab.run_in(&wt, &args).code, Some(0));
    std::fs::write(wt.join("notes"), "important").unwrap();
    assert_ne!(lab.run(&args).code, Some(0));
    git(&wt, &["add", "notes"]);
    assert_ne!(lab.run(&args).code, Some(0));
    git(&wt, &["commit", "-qm", "notes"]);
    git(&wt, &["switch", "--detach", "-q"]);
    assert_ne!(lab.run(&args).code, Some(0));
    git(&wt, &["switch", "-q", "topic"]);
    repo.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    let prs=json!([{"number":7,"url":"https://github.com/o/r/pull/7","state":"OPEN","headRefOid":git(&wt,&["rev-parse","HEAD"]),"isCrossRepository":false}]).to_string();
    let (o, _) = run_with_gh_stub(&lab, &args, &[("STUB_GH_PR_LIST", &prs)], None);
    o.assert_code(5, "pr-open");
    assert!(wt.join("notes").exists());
}

fn terminal(lab: &Lab, args: &[&str]) -> Value {
    // A real terminal on stdin, stdout kept separate for JSON.
    let template = lab.std_cmd(args);
    let mut cmd = std::process::Command::new("python3");
    cmd.arg("-c").arg("import os,pty,sys; m,s=pty.openpty(); os.set_inheritable(m,True); os.dup2(s,0); os.execv(sys.argv[1],sys.argv[1:])")
        .arg(template.get_program()).args(template.get_args()).current_dir(template.get_current_dir().unwrap());
    for (key, value) in template.get_envs() {
        if let Some(v) = value {
            cmd.env(key, v);
        } else {
            cmd.env_remove(key);
        }
    }
    let output = cmd.env_remove("CODEX_THREAD_ID").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn terminal_delegation_is_revocable_scoped_and_spent_on_claim() {
    if !crate::p05_support::has_python() {
        return;
    }
    let lab = Lab::new("worker");
    let repo = Repo::init("delegation");
    repo.git(&["branch", "topic"]);
    let object = terminal(
        &lab,
        &[
            "object",
            "register",
            "topic",
            "--type",
            "branch",
            "--repo",
            repo.path.to_str().unwrap(),
            "-o",
            "json",
        ],
    );
    let id = object["object"]["id"].as_str().unwrap();
    lab.register_path(&lab.file("anchor", "one"), "file");
    let worker: String = format!(
        "ses_{}",
        lab.one::<i64>(
            "SELECT id FROM sessions WHERE harness_session_id=?1",
            [crate::p05_support::AGENT]
        )
    );
    let preview_args = ["object", "clean", id, "--preserve-local", "--dry-run"];
    lab.run(&preview_args).assert_code(4, "BROT402");
    let grant = || {
        let p = terminal(
            &lab,
            &[
                "object",
                "clean",
                id,
                "--preserve-local",
                "--delegate-to",
                &worker,
                "--dry-run",
                "-o",
                "json",
            ],
        );
        let fp = p["clean"]["plan_fingerprint"].as_str().unwrap();
        terminal(
            &lab,
            &[
                "object",
                "clean",
                id,
                "--preserve-local",
                "--delegate-to",
                &worker,
                "--yes",
                "--expect-plan",
                fp,
                "-o",
                "json",
            ],
        );
        fp.to_owned()
    };
    let fp = grant();
    assert_eq!(preview(&lab, id)["plan_fingerprint"], fp);
    lab.run_env(&preview_args, &[("CODEX_THREAD_ID", "another-worker")])
        .assert_code(4, "BROT402");
    lab.run(&["object", "clean", id, "--dry-run"])
        .assert_code(4, "BROT402");
    terminal(
        &lab,
        &[
            "object",
            "clean",
            id,
            "--preserve-local",
            "--revoke-delegation",
            "--yes",
            "-o",
            "json",
        ],
    );
    lab.run(&preview_args).assert_code(4, "BROT402");
    grant();
    lab.db()
        .execute(
            "UPDATE meta SET value=json_set(value,'$.expires',0) WHERE key=?1",
            [format!("preserve.grant.{id}")],
        )
        .unwrap();
    lab.run(&preview_args).assert_code(4, "BROT402");
    let fp = grant();
    lab.ok(&[
        "object",
        "clean",
        id,
        "--preserve-local",
        "--yes",
        "--expect-plan",
        &fp,
    ]);
    assert!(repo.git(&["branch", "--list", "topic"]).is_empty());
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM meta WHERE key LIKE 'preserve.grant.%' AND value LIKE 'claimed:%'"
        ),
        1
    );
}

#[test]
fn crash_after_branch_transaction_preserves_original_and_recovers_hold() {
    let lab = Lab::new("park-crash");
    let repo = Repo::init("park-crash");
    repo.git(&["switch", "-qc", "topic"]);
    let tip = repo.commit("work", "unfinished", "work");
    repo.git(&["switch", "-q", "main"]);
    let id = branch(&lab, &repo);
    let p = preview(&lab, &id);
    lab.crash(
        &[
            "object",
            "clean",
            &id,
            "--preserve-local",
            "--yes",
            "--expect-plan",
            p["plan_fingerprint"].as_str().unwrap(),
        ],
        "after-ref-transaction",
    );
    let file = p["objects"][0]["preservation"]["bundle"].as_str().unwrap();
    assert!(Path::new(file).is_file());
    lab.run_plain(&["doctor", "--fix", "-o", "json"])
        .assert_code(0, "recovery");
    let held = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    assert_eq!(held["backup_refs"][0]["protected_bundle"], file, "{held}");
    assert_eq!(held["backup_refs"][0]["sha"], tip);
}

#[test]
fn checkout_after_branch_preview_stops_execution() {
    let lab = Lab::new("checkout-race");
    let repo = Repo::init("checkout-race");
    repo.git(&["branch", "topic"]);
    let id = branch(&lab, &repo);
    let p = preview(&lab, &id);
    repo.git(&["switch", "topic"]);
    let out = lab.run(&[
        "object",
        "clean",
        &id,
        "--preserve-local",
        "--yes",
        "--expect-plan",
        p["plan_fingerprint"].as_str().unwrap(),
    ]);
    out.assert_code(5, "checked-out");
    assert_eq!(repo.git(&["branch", "--show-current"]), "topic");
    assert_eq!(lab.count("SELECT COUNT(*) FROM backup_refs"), 0);
}

#[test]
fn ignored_state_and_unknown_files_remain_outside_archive_authority() {
    let lab = Lab::new("ignored");
    let repo = Repo::init("ignored");
    repo.commit(".gitignore", ".env\nunknown.bin\n", "ignore");
    let wt = repo.add_worktree("linked", "topic");
    let id = lab.register_path(&wt, "worktree");
    for file in ["unknown.bin", ".env"] {
        let path = wt.join(file);
        std::fs::write(&path, "keep").unwrap();
        let out = lab.run(&["object", "clean", &id, "--preserve-local", "--dry-run"]);
        assert_ne!(out.code, Some(0), "{}", out.text());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn protected_bundle_metadata_survives_import_without_transferring_grants() {
    let lab = Lab::new("export-hold");
    let repo = Repo::init("export-hold");
    repo.git(&["branch", "topic"]);
    let id = branch(&lab, &repo);
    let p = preview(&lab, &id);
    let planned = lab.ok(&["object", "clean", &id, "--preserve-local", "--dry-run"]);
    let bundle = p["objects"][0]["preservation"]["bundle"].as_str().unwrap();
    assert!(
        planned
            .stdout
            .contains(&format!("Planned bundle destination: {bundle}"))
    );
    assert!(!planned.stdout.contains("local recovery bundle"));
    assert!(!Path::new(bundle).exists());
    let result = lab.ok(&[
        "object",
        "clean",
        &id,
        "--preserve-local",
        "--yes",
        "--expect-plan",
        p["plan_fingerprint"].as_str().unwrap(),
    ]);
    assert!(Path::new(bundle).is_file());
    assert!(
        result.stdout.contains("protected retention"),
        "{}",
        result.text()
    );
    assert!(
        result
            .stdout
            .contains(&format!("Verified local recovery bundle: {bundle}"))
    );
    assert!(
        result
            .stdout
            .contains(&format!("Restore: brot object restore {id}"))
    );
    lab.db()
        .execute(
            "INSERT INTO meta(key,value) VALUES ('preserve.grant.obj_42','must-stay-local')",
            [],
        )
        .unwrap();
    let dump = lab.ok(&["db", "export"]).stdout;
    assert!(!dump.contains("must-stay-local"));
    let file = lab.file("dump.json", &dump);
    let target = Lab::new("import-hold");
    target.ok(&["db", "import", "--file", file.to_str().unwrap()]);
    let list = target.ok(&["quarantine", "list", "-o", "json"]).json();
    assert_eq!(list["backup_refs"][0]["protected_bundle"], bundle, "{list}");
    let result = target
        .ok(&[
            "quarantine",
            "purge",
            "--dry-run",
            "--older-than",
            "0s",
            "-o",
            "json",
        ])
        .json();
    assert_eq!(result["purge"]["purged_backup_refs"], json!([]));
}

#[test]
fn ordinary_reclean_does_not_inherit_a_reused_backup_name() {
    let lab = Lab::new("reuse");
    let repo = Repo::init("reuse");
    repo.git(&["branch", "topic"]);
    let id = branch(&lab, &repo);
    let p = preview(&lab, &id);
    lab.ok(&[
        "object",
        "clean",
        &id,
        "--preserve-local",
        "--yes",
        "--expect-plan",
        p["plan_fingerprint"].as_str().unwrap(),
    ]);
    let held = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    lab.ok(&["object", "restore", &id]);
    let tip = repo.commit("new", "content", "new base");
    repo.git(&["branch", "-f", "topic", &tip]);
    lab.ok(&["object", "clean", &id, "--yes"]);
    let new = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    assert_eq!(
        held["backup_refs"][0]["ref_name"],
        new["backup_refs"][0]["ref_name"]
    );
    assert_eq!(new["backup_refs"][0]["sha"], tip);
    assert!(
        new["backup_refs"][0].get("protected_bundle").is_none(),
        "{new}"
    );
}

#[test]
fn refuse_bundle_storage_inside_primary_checkout() {
    let mut lab = Lab::new("nested-db");
    let repo = Repo::init("nested-db");
    lab.sb.db = repo.path.join(".brot/brot.db");
    repo.git(&["branch", "topic"]);
    let id = branch(&lab, &repo);
    lab.run(&["object", "clean", &id, "--preserve-local", "--dry-run"])
        .assert_code(5, "outside");
    assert!(!repo.path.join(".brot/preserved").exists());
}

#[test]
fn nested_selector_must_match_a_native_session() {
    let lab = Lab::new("park-nested");
    let repo = Repo::init("park-nested");
    repo.git(&["branch", "topic"]);
    let id = branch(&lab, &repo);
    let args = [
        "object",
        "clean",
        &id,
        "--preserve-local",
        "--dry-run",
        "-o",
        "json",
    ];
    let worker = format!("codex:{}", crate::p05_support::AGENT);
    let outer = ("CLAUDE_CODE_SESSION_ID", "other");
    let selected = ("BROT_SESSION", worker.as_str());
    let expected = preview(&lab, &id)["plan_fingerprint"].clone();
    for output in [
        lab.run_env(&args, &[outer, selected]),
        lab.run_env(
            &[&["--session", worker.as_str()][..], &args].concat(),
            &[outer],
        ),
    ] {
        assert_eq!(output.code, Some(0), "{}", output.text());
        assert_eq!(output.json()["clean"]["plan_fingerprint"], expected);
    }
    for env in [
        vec![outer],
        vec![outer, selected, ("CODEX_THREAD_ID", "")],
        vec![selected, ("CODEX_THREAD_ID", "")],
    ] {
        assert_eq!(lab.run_env(&args, &env).code, Some(4));
    }
}

#[test]
fn open_pr_on_differently_named_upstream_stops_preservation() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new("park-alias");
    let repo = Repo::init("park-alias");
    repo.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    repo.git(&["switch", "-qc", "topic"]);
    let tip = repo.commit("file", "draft", "draft");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["config", "branch.topic.remote", "origin"]);
    repo.git(&["config", "branch.topic.merge", "refs/heads/published-name"]);
    let id = branch(&lab, &repo);
    let prs = json!([{"number":7,"url":"https://github.com/o/r/pull/7","state":"OPEN","headRefOid":tip,"isCrossRepository":false}]);
    let gh = lab.file(
        "bin/gh",
        &format!(
            r#"#!/bin/sh
case " $* " in
  *" --head published-name "*) echo '{prs}' ;;
  *) echo '[]' ;;
esac
"#
        ),
    );
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = crate::p05_support::path_with(gh.parent().unwrap());
    lab.run_env(
        &["object", "clean", &id, "--preserve-local", "--dry-run"],
        &[("PATH", path.to_str().unwrap())],
    )
    .assert_code(5, "pr-open");
    assert_eq!(repo.git(&["rev-parse", "topic"]), tip);
}

#[test]
fn signal_during_final_bundle_verification_leaves_branch_live() {
    let lab = Lab::new("park-signal");
    let repo = Repo::init("park-signal");
    repo.git(&["switch", "-qc", "topic"]);
    let tip = repo.commit("file", "draft", "draft");
    repo.git(&["switch", "-q", "main"]);
    let id = branch(&lab, &repo);
    let p = preview(&lab, &id);
    // Only signal this test's brot child, during its second verification.
    // The first import uses a temporary file named history.bundle.
    use std::os::unix::fs::PermissionsExt;
    let git = lab.file(
        "bin/git",
        r#"#!/bin/sh
case " $* " in
  *" bundle unbundle "*/preserved/obj_*.bundle" ") kill -TERM "$PPID" ;;
esac
exec "$STUB_GIT_REAL" "$@"
"#,
    );
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = crate::p05_support::path_with(git.parent().unwrap());
    let real = crate::p05_support::real_git();
    let o = lab.run_env(
        &[
            "object",
            "clean",
            &id,
            "--preserve-local",
            "--yes",
            "--expect-plan",
            p["plan_fingerprint"].as_str().unwrap(),
        ],
        &[("PATH", path.to_str().unwrap()), ("STUB_GIT_REAL", &real)],
    );
    assert_eq!(o.code, Some(143), "{}", o.text());
    assert_eq!(repo.git(&["rev-parse", "topic"]), tip);
    assert_eq!(lab.count("SELECT count(*) FROM clean_claims"), 0);
}
