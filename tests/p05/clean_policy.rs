//! P22-TS02 & P22-TS03: clean-plan risk classification (`low`, `soft-risk`,
//! `hard-stop`), `effective_policy` visibility, and stored cleanup policy
//! enforcement through the built `brot` binary.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::Path;

use predicates::str::contains;
use rusqlite::Connection;
use serde_json::Value;
use support::brot::Sandbox;

const CLEAR_NO_CHECK: [&str; 5] = [
    "--force-agent",
    "--override",
    "BROT504:no-check",
    "--reason",
    "done",
];

fn write_user_config(s: &Sandbox, toml: &str) {
    let p = s.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, toml).unwrap();
}

fn agent(s: &Sandbox, args: &[&str]) -> assert_cmd::Command {
    let mut c = s.cmd(args);
    c.env("CODEX_THREAD_ID", "p22-agent");
    c
}

fn register_file(s: &Sandbox, path: &Path) -> String {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"scratch\n").unwrap();
    let out = agent(
        s,
        &[
            "object",
            "register",
            path.to_str().unwrap(),
            "--type",
            "file",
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
    let id = v["object"]["id"].as_str().unwrap().to_owned();
    agent(s, &["object", "validate", &id]).assert().success();
    id
}

fn register_custom(s: &Sandbox, name: &str) -> String {
    let out = agent(
        s,
        &[
            "object",
            "register",
            name,
            "--type",
            "custom",
            "--subtype",
            "job",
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
    let id = v["object"]["id"].as_str().unwrap().to_owned();
    agent(s, &["object", "validate", &id]).assert().success();
    id
}

fn status(s: &Sandbox, id: &str) -> String {
    let n: i64 = id.trim_start_matches("obj_").parse().unwrap();
    Connection::open(&s.db)
        .unwrap()
        .query_row("SELECT status FROM objects WHERE id = ?1", [n], |r| {
            r.get(0)
        })
        .unwrap()
}

/// P22-TS02: every clean plan entry reports `effective_policy` and
/// `risk_class` (`low`, `soft-risk`, `hard-stop`) in both JSON and table
/// output, and each refusal carries its own `risk_class`.
#[test]
fn p22_ts02_dry_run_reports_risk_classes_and_effective_policy() {
    let s = Sandbox::new("p22-risk-classes");
    write_user_config(&s, "[clean]\npolicy = \"auto-low-risk\"\n");
    let f = s.dir.join("work/low.txt");
    let low_id = register_file(&s, &f);
    let custom_id = register_custom(&s, "job-soft");
    // A primary git repo root: always deny-listed (`BROT505`, `hard-stop`).
    let repo = s.dir.join("work/primary-repo");
    std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
    std::fs::create_dir_all(repo.join(".git/refs")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let out = agent(
        &s,
        &[
            "object",
            "register",
            repo.to_str().unwrap(),
            "--type",
            "directory",
            "-o",
            "json",
        ],
    )
    .assert()
    .success()
    .get_output()
    .stdout
    .clone();
    let hard_id = serde_json::from_slice::<Value>(&out).unwrap()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    agent(&s, &["object", "validate", &hard_id])
        .assert()
        .success();

    // 1. Clean quarantined file -> low risk.
    let out = agent(&s, &["object", "clean", &low_id, "--dry-run", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["clean"]["effective_policy"], "auto-low-risk");
    let o = &v["clean"]["objects"][0];
    assert_eq!(o["effective_policy"], "auto-low-risk");
    assert_eq!(o["risk_class"], "low");
    assert_eq!(o["plan"]["effective_policy"], "auto-low-risk");
    assert_eq!(o["plan"]["risk_class"], "low");

    agent(&s, &["object", "clean", &low_id, "--dry-run"])
        .assert()
        .success()
        .stdout(contains("  policy: auto-low-risk\n"))
        .stdout(contains("  risk: low\n"));

    // 2. Irreversible `--mode hard` file -> soft-risk.
    let out = agent(
        &s,
        &[
            "object",
            "clean",
            &low_id,
            "--mode",
            "hard",
            "--dry-run",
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
    assert_eq!(v["clean"]["objects"][0]["risk_class"], "soft-risk");
    assert_eq!(v["clean"]["objects"][0]["plan"]["risk_class"], "soft-risk");

    // 3. Overridable refusal (`BROT504:no-check`), both uncleared and cleared -> soft-risk.
    let out = agent(
        &s,
        &["object", "clean", &custom_id, "--dry-run", "-o", "json"],
    )
    .assert()
    .code(5)
    .get_output()
    .stdout
    .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    let o = &v["clean"]["objects"][0];
    assert_eq!(o["risk_class"], "soft-risk");
    assert_eq!(o["plan"]["risk_class"], "soft-risk");
    assert_eq!(o["plan"]["refusals"][0]["risk_class"], "soft-risk");

    let mut cleared_args = vec!["object", "clean", &custom_id, "--dry-run", "-o", "json"];
    cleared_args.extend(CLEAR_NO_CHECK);
    let out = agent(&s, &cleared_args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["clean"]["objects"][0]["risk_class"], "soft-risk");
    assert_eq!(v["clean"]["objects"][0]["plan"]["risk_class"], "soft-risk");
    assert_eq!(
        v["clean"]["objects"][0]["plan"]["refusals"][0]["cleared"],
        true
    );
    assert_eq!(
        v["clean"]["objects"][0]["plan"]["refusals"][0]["risk_class"],
        "soft-risk"
    );

    // 4. Batch with deny-listed repo root (`BROT505`) -> hard-stop in JSON & table.
    let out = agent(
        &s,
        &[
            "object",
            "clean",
            &hard_id,
            &low_id,
            "--dry-run",
            "-o",
            "json",
        ],
    )
    .assert()
    .code(1)
    .get_output()
    .stdout
    .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["clean"]["objects"][0]["code"], "BROT505");
    assert_eq!(v["clean"]["objects"][0]["risk_class"], "hard-stop");
    assert_eq!(
        v["clean"]["objects"][0]["effective_policy"],
        "auto-low-risk"
    );
    assert_eq!(v["clean"]["objects"][1]["risk_class"], "low");

    agent(&s, &["object", "clean", &hard_id, &low_id, "--dry-run"])
        .assert()
        .code(1)
        .stdout(contains("  risk: hard-stop\n"))
        .stdout(contains("  risk: low\n"));
}

/// P22-TS03: `confirm-each` and `confirm-batch` require explicit user consent
/// for agent callers (refusing autonomous `--yes` with `BROT205` and
/// unattributed callers with `BROT402`), allow `--on-behalf-of user --yes`
/// per single item (`confirm-each`) or batch (`confirm-batch`), and never
/// block `--dry-run`.
#[test]
fn p22_ts03_confirm_each_and_confirm_batch_enforcement() {
    let s = Sandbox::new("p22-confirm-policies");
    let f1 = s.dir.join("work/f1.txt");
    let f2 = s.dir.join("work/f2.txt");
    let f3 = s.dir.join("work/f3.txt");
    let id1 = register_file(&s, &f1);
    let id2 = register_file(&s, &f2);
    let id3 = register_file(&s, &f3);

    // Policy: confirm-each.
    write_user_config(&s, "[clean]\npolicy = \"confirm-each\"\n");

    // Dry run still works for an agent so it can show the plan.
    agent(&s, &["object", "clean", &id1, "--dry-run"])
        .assert()
        .success();

    // Plain agent (even with --yes) -> BROT205, exit 2, file untouched.
    agent(&s, &["object", "clean", &id1, "--yes", "--json"])
        .assert()
        .code(2)
        .stderr(contains("BROT205"));
    assert!(f1.exists());

    // Unattributed caller -> BROT402, exit 4, file untouched.
    s.cmd(&["object", "clean", &id1, "--yes", "--json"])
        .assert()
        .code(4)
        .stderr(contains("BROT402"));
    assert!(f1.exists());

    // Agent with --on-behalf-of user WITHOUT --yes -> BROT205, exit 2.
    agent(
        &s,
        &["object", "clean", &id1, "--on-behalf-of", "user", "--json"],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT205"));
    assert!(f1.exists());

    // Agent with --on-behalf-of user --yes on a BATCH under confirm-each -> BROT205.
    agent(
        &s,
        &[
            "object",
            "clean",
            &id1,
            &id2,
            "--on-behalf-of",
            "user",
            "--yes",
            "-o",
            "json",
        ],
    )
    .assert()
    .code(1)
    .stdout(contains("BROT205"));
    assert!(f1.exists() && f2.exists());

    // Q3.B: `--on-behalf-of user --yes` WITHOUT `--expect-plan` is refused BROT205!
    agent(
        &s,
        &[
            "object",
            "clean",
            &id1,
            "--on-behalf-of",
            "user",
            "--yes",
            "-o",
            "json",
        ],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT205"));
    assert!(f1.exists());

    // Q3.B: preview `--dry-run`, obtain `plan_fingerprint`, then `--expect-plan <fp> --yes` succeeds!
    let dry1: Value = serde_json::from_slice(
        &agent(&s, &["object", "clean", &id1, "--dry-run", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let fp1 = dry1["clean"]["plan_fingerprint"].as_str().unwrap();
    agent(
        &s,
        &[
            "object",
            "clean",
            &id1,
            "--on-behalf-of",
            "user",
            "--expect-plan",
            fp1,
            "--yes",
            "-o",
            "json",
        ],
    )
    .assert()
    .success();
    assert!(!f1.exists());
    assert_eq!(status(&s, &id1), "quarantined");

    // Policy: confirm-batch.
    write_user_config(&s, "[clean]\npolicy = \"confirm-batch\"\n");

    // Plain agent with --yes -> still refused BROT205.
    agent(&s, &["object", "clean", &id2, &id3, "--yes"])
        .assert()
        .code(1)
        .stdout(contains("BROT205"));
    assert!(f2.exists() && f3.exists());

    // Q3.B: `--on-behalf-of user --yes` WITHOUT `--expect-plan` is refused BROT205!
    agent(
        &s,
        &[
            "object",
            "clean",
            &id2,
            &id3,
            "--on-behalf-of",
            "user",
            "--yes",
        ],
    )
    .assert()
    .code(1)
    .stdout(contains("BROT205"));
    assert!(f2.exists() && f3.exists());

    // Q3.B: preview batch `--dry-run`, obtain `plan_fingerprint`, then `--expect-plan <fp> --yes`
    // covers the WHOLE batch!
    let dry_batch: Value = serde_json::from_slice(
        &agent(
            &s,
            &["object", "clean", &id2, &id3, "--dry-run", "-o", "json"],
        )
        .assert()
        .success()
        .get_output()
        .stdout,
    )
    .unwrap();
    let fp_batch = dry_batch["clean"]["plan_fingerprint"].as_str().unwrap();
    agent(
        &s,
        &[
            "object",
            "clean",
            &id2,
            &id3,
            "--on-behalf-of",
            "user",
            "--expect-plan",
            fp_batch,
            "--yes",
            "-o",
            "json",
        ],
    )
    .assert()
    .success();
    assert!(!f2.exists() && !f3.exists());
    assert_eq!(status(&s, &id2), "quarantined");
    assert_eq!(status(&s, &id3), "quarantined");
}

/// P22-TS03: `auto-low-risk` lets agents clean low-risk items autonomously,
/// gates `soft-risk` items (`--mode hard`, overridden refusals) until user
/// confirmation (`--on-behalf-of user --yes`), and never bypasses `hard-stop`.
/// `direct` skips confirmation even with `--no-input` without `--yes`, while
/// still refusing uncleared refusals and `hard-stop` deny-list entries.
#[test]
fn p22_ts03_auto_low_risk_and_direct_enforcement() {
    let s = Sandbox::new("p22-auto-direct");
    let low_file = s.dir.join("work/low.txt");
    let hard_file = s.dir.join("work/hard.txt");
    let direct_file = s.dir.join("work/direct.txt");
    let low_id = register_file(&s, &low_file);
    let hard_id = register_file(&s, &hard_file);
    let direct_id = register_file(&s, &direct_file);
    let custom_id = register_custom(&s, "job-gated");

    // Primary repo root for hard-stop test under `direct`.
    let repo = s.dir.join("work/repo");
    std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
    std::fs::create_dir_all(repo.join(".git/refs")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let out = agent(
        &s,
        &[
            "object",
            "register",
            repo.to_str().unwrap(),
            "--type",
            "directory",
            "-o",
            "json",
        ],
    )
    .assert()
    .success()
    .get_output()
    .stdout
    .clone();
    let denied_id = serde_json::from_slice::<Value>(&out).unwrap()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    agent(&s, &["object", "validate", &denied_id])
        .assert()
        .success();

    // Policy: auto-low-risk.
    write_user_config(&s, "[clean]\npolicy = \"auto-low-risk\"\n");

    // Low-risk quarantined file: agent cleans autonomously.
    agent(&s, &["object", "clean", &low_id]).assert().success();
    assert!(!low_file.exists());
    assert_eq!(status(&s, &low_id), "quarantined");

    // Soft-risk (`--mode hard`): agent without user approval refused BROT205.
    agent(
        &s,
        &["object", "clean", &hard_id, "--mode", "hard", "--yes"],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT205"));
    assert!(hard_file.exists());

    // Soft-risk (overridden `BROT504:no-check`): agent without user approval refused BROT205.
    let mut args = vec!["object", "clean", &custom_id, "--yes"];
    args.extend(CLEAR_NO_CHECK);
    agent(&s, &args)
        .assert()
        .code(2)
        .stderr(contains("BROT205"));
    assert_eq!(status(&s, &custom_id), "active");

    // Q3.B: `--on-behalf-of user --yes` WITHOUT `--expect-plan` is refused BROT205!
    agent(
        &s,
        &[
            "object",
            "clean",
            &hard_id,
            "--mode",
            "hard",
            "--on-behalf-of",
            "user",
            "--yes",
        ],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT205"));
    assert!(hard_file.exists());

    // Q3.B: Soft-risk with `--dry-run` -> `--expect-plan <fp> --yes`: allowed!
    let dry_hard: Value = serde_json::from_slice(
        &agent(
            &s,
            &[
                "object",
                "clean",
                &hard_id,
                "--mode",
                "hard",
                "--dry-run",
                "-o",
                "json",
            ],
        )
        .assert()
        .success()
        .get_output()
        .stdout,
    )
    .unwrap();
    let fp_hard = dry_hard["clean"]["plan_fingerprint"].as_str().unwrap();
    agent(
        &s,
        &[
            "object",
            "clean",
            &hard_id,
            "--mode",
            "hard",
            "--on-behalf-of",
            "user",
            "--expect-plan",
            fp_hard,
            "--yes",
        ],
    )
    .assert()
    .success();
    assert!(!hard_file.exists());
    assert_eq!(status(&s, &hard_id), "cleaned");

    let mut dry_custom_args = vec!["object", "clean", &custom_id, "--dry-run", "-o", "json"];
    dry_custom_args.extend(CLEAR_NO_CHECK);
    let dry_custom: Value = serde_json::from_slice(
        &agent(&s, &dry_custom_args)
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let fp_custom = dry_custom["clean"]["plan_fingerprint"].as_str().unwrap();
    let mut args = vec![
        "object",
        "clean",
        &custom_id,
        "--on-behalf-of",
        "user",
        "--expect-plan",
        fp_custom,
        "--yes",
    ];
    args.extend(CLEAR_NO_CHECK);
    agent(&s, &args).assert().success();
    assert_eq!(status(&s, &custom_id), "cleaned");

    // Policy: direct.
    write_user_config(&s, "[clean]\npolicy = \"direct\"\n");

    // Under `direct`, `--no-input` without `--yes` proceeds directly on a clean object.
    agent(&s, &["object", "clean", &direct_id, "--no-input"])
        .assert()
        .success();
    assert!(!direct_file.exists());
    assert_eq!(status(&s, &direct_id), "quarantined");

    // `hard-stop` (deny-list `BROT505`) is NEVER bypassed even under `direct`.
    agent(&s, &["object", "clean", &denied_id, "--yes"])
        .assert()
        .code(5)
        .stderr(contains("BROT505"));
    assert!(repo.exists());

    // Action log records `policy` and `risk_class` on `clean` actions.
    let detail: String = Connection::open(&s.db)
        .unwrap()
        .query_row(
            "SELECT detail FROM action_log WHERE action = 'clean' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["policy"], "direct", "{detail}");
    assert_eq!(detail["risk_class"], "low", "{detail}");
}
