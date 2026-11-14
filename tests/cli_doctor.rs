//! P03-T04 and P03-TS02 through the built binary and a real database: a
//! report-only `brot doctor` never creates, converts, or migrates the
//! database and appends exactly one action row; `--fix` migrates and writes
//! the corrections. `gh` is never the real one (an empty `PATH`).
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rusqlite::Connection;

struct Env {
    dir: PathBuf,
    db: PathBuf,
    empty: PathBuf,
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = support::temp_dir(label);
        let empty = dir.join("empty-path");
        std::fs::create_dir(&empty).unwrap();
        Self {
            db: dir.join("data").join("brot.db"),
            dir,
            empty,
        }
    }

    fn run(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(20))
            .args(args)
            .env("BROT_DB", &self.db)
            .env("PATH", &self.empty)
            .env("HOME", &self.dir)
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .envs(support::config_env())
            .current_dir(support::isolated_cwd());
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd.assert()
    }

    fn export_tables(&self) -> serde_json::Value {
        let out = self
            .run(&["db", "export"])
            .success()
            .get_output()
            .stdout
            .clone();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        v["tables"].clone()
    }
}

fn user_version(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

fn schema_sql(db: &Path) -> Vec<String> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT type || ' ' || name || ' ' || coalesce(sql, '') FROM sqlite_schema ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn report_only_never_creates_or_migrates_and_fix_does() {
    // No database yet: reported, and nothing is created.
    let e = Env::new("doctor-missing");
    e.run(&["doctor"]).success().stdout(contains(format!(
        "no database at {} yet (v0 → v3); run 'brot doctor --fix' to create it",
        e.db.display()
    )));
    assert!(!e.db.parent().unwrap().exists(), "not even the directory");

    // A v1 database, as 0.2.0 left it.
    let e = Env::new("doctor-v1");
    e.run(&["object", "list"]).success();
    let data = e.db.parent().unwrap();
    Connection::open(&e.db)
        .unwrap()
        .execute_batch(
            "DROP TRIGGER action_log_no_replace; DROP INDEX notes_object_id; \
             DROP INDEX object_links_dst; DROP INDEX quarantine_items_object_id; \
             PRAGMA user_version = 1;",
        )
        .unwrap();
    std::fs::remove_dir_all(data.join("backups")).unwrap();
    std::fs::remove_file(data.join("migrate.lock")).unwrap();
    let (schema, bytes) = (schema_sql(&e.db), std::fs::read(&e.db).unwrap());

    e.run(&["doctor"]).success().stdout(
        "schema behind (v1 → v3); objects were not checked; run 'brot doctor --fix' to migrate\n",
    );
    let out = e
        .run(&["doctor", "-o", "json"])
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["doctor"]["database"]["schema"]["state"], "behind");
    assert_eq!(v["doctor"]["checked"], false);
    assert_eq!(user_version(&e.db), 1, "never migrated");
    assert_eq!(schema_sql(&e.db), schema);
    assert_eq!(
        std::fs::read(&e.db).unwrap(),
        bytes,
        "the file is unchanged"
    );
    assert!(!data.join("backups").exists(), "no backup taken");
    assert!(
        !data.join("migrate.lock").exists(),
        "no migration lock taken"
    );

    e.run(&["doctor", "--fix"])
        .success()
        .stdout(contains("schema migrated (v1 → v3)\n").and(contains("no objects in scope")));
    assert_eq!(user_version(&e.db), 3);
    let backups = support::files_in(&data.join("backups"));
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(
        backups[0]
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v1-")
    );
}

#[test]
fn report_only_appends_one_action_and_fix_writes_the_corrections() {
    let e = Env::new("doctor-fix");
    let kept = e.dir.join("kept.txt");
    let gone = e.dir.join("gone.txt");
    std::fs::write(&kept, "k").unwrap();
    std::fs::write(&gone, "g").unwrap();
    e.run(&[
        "object",
        "register",
        kept.to_str().unwrap(),
        "--type",
        "file",
    ])
    .success();
    e.run(&[
        "object",
        "register",
        gone.to_str().unwrap(),
        "--type",
        "file",
    ])
    .success();
    std::fs::remove_file(&gone).unwrap();

    let before = e.export_tables();
    e.run(&["doctor"]).success().stdout(
        "obj_1  stored=active  computed=active  ok\n\
         obj_2  stored=active  computed=gone  (found missing by doctor)  fix recommended\n\
         1 change; run 'brot doctor --fix' to apply\n",
    );
    let after = e.export_tables();
    for (table, rows) in before.as_object().unwrap() {
        if table != "action_log" {
            assert_eq!(rows, &after[table], "{table} changed");
        }
    }
    let (old, new) = (
        before["action_log"].as_array().unwrap(),
        after["action_log"].as_array().unwrap(),
    );
    assert_eq!(new.len(), old.len() + 1);
    assert_eq!(new[..old.len()], old[..]);
    assert_eq!(new[old.len()]["action"], "doctor");

    e.run(&["doctor", "--fix"]).success().stdout(contains(
        "obj_2  stored=active  computed=gone  (found missing by doctor)  fixed\n",
    ));
    e.run(&["object", "list", "--status", "gone", "-o", "name"])
        .success()
        .stdout("obj_2\n");
    e.run(&["doctor"])
        .success()
        .stdout(contains("no changes\n"));
}

/// P03-T05 with a real config file: `blocker evaluate` refuses with
/// `BROT203`; `doctor` skips evaluation, says so, and still reports.
#[test]
fn without_on_demand_evaluate_refuses_and_doctor_skips_evaluation() {
    let e = Env::new("doctor-triggers");
    let config = e.dir.join("brot_config.toml");
    std::fs::write(&config, "[evaluate]\ntriggers = [\"session-start\"]\n").unwrap();
    let file = e.dir.join("out.csv");
    std::fs::write(&file, "a").unwrap();
    let path = file.to_str().unwrap();
    let cfg = config.to_str().unwrap();
    e.run(&["object", "register", path, "--type", "file"])
        .success();
    e.run(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "pr-merged-or-closed",
        "--ref",
        "https://github.com/o/x/pull/12",
    ])
    .success();
    e.run(&["--config", cfg, "blocker", "evaluate"])
        .code(2)
        .stderr(contains(
            "error[BROT203]: evaluate.triggers does not include 'on-demand'",
        ));
    e.run(&["--config", cfg, "doctor", "--all"])
        .success()
        .stderr(predicates::str::is_empty())
        .stdout(
            contains("blocker evaluation skipped: evaluate.triggers does not include on-demand")
                .and(contains("obj_1  stored=blocked  computed=blocked  ok")),
        );
    // With the default triggers, --all warns before its network call
    // (gh is missing: the result is unknown, exit 0).
    e.run(&["doctor", "--all"]).success().stderr(contains(
        "warning: evaluating 1 checked blocker; this makes network calls",
    ));
}
