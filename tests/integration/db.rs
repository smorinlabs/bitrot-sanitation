//! P03-TS05 through the built binary: `db export` then `db import`
//! round-trips, `db prune --dry-run` lists only `cleaned`/`gone` objects
//! past the date and writes nothing, and a real prune exports first.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(label: &str) -> Self {
        Self {
            root: support::temp_dir(label),
        }
    }

    fn db(&self, name: &str) -> PathBuf {
        self.root.join(name).join("brot.db")
    }

    /// `brot` against database `name`, as agent session `s-1`.
    fn brot(&self, name: &str) -> Command {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(10))
            .current_dir(&self.root)
            .envs(support::config_env())
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("BROT_DB", self.db(name))
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT");
        for key in support::session_env() {
            cmd.env_remove(key);
        }
        cmd.env("CLAUDE_CODE_SESSION_ID", "s-1");
        cmd
    }

    fn ok(&self, name: &str, args: &[&str]) -> Vec<u8> {
        self.brot(name)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone()
    }

    fn json(&self, name: &str, args: &[&str]) -> Value {
        serde_json::from_slice(&self.ok(name, args)).expect("JSON output")
    }

    /// Register `n` files that do not exist and mark them cleaned, plus
    /// one live file; returns the live file's ID.
    fn seed(&self, name: &str, n: usize) -> String {
        for i in 0..n {
            let path = self.root.join(format!("gone-{i}.txt"));
            let reg = self.json(
                name,
                &[
                    "object",
                    "register",
                    path.to_str().unwrap(),
                    "--type",
                    "file",
                    "--json",
                ],
            );
            let id = reg["object"]["id"].as_str().unwrap().to_owned();
            self.ok(name, &["object", "mark-cleaned", &id]);
        }
        let live = self.root.join("live.txt");
        std::fs::write(&live, "x").unwrap();
        let reg = self.json(
            name,
            &[
                "object",
                "register",
                live.to_str().unwrap(),
                "--type",
                "file",
                "--note",
                "keep me",
                "--json",
            ],
        );
        reg["object"]["id"].as_str().unwrap().to_owned()
    }
}

fn tables(export: &Value) -> Value {
    let mut t = export["tables"].clone();
    t.as_object_mut().unwrap().remove("meta");
    t
}

fn ids(report: &Value) -> Vec<String> {
    report["prune"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn export_then_import_round_trips_every_table() {
    let s = Sandbox::new("db-rt");
    s.seed("a", 2);
    let file = s.root.join("backup.json");
    let written = s.json(
        "a",
        &[
            "db",
            "export",
            "--output-file",
            file.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(written["export"]["rows"]["objects"], 3);
    let exported: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(exported["format"], "brot-export");
    assert_eq!(exported["format_version"], 1);

    let imported = s.json(
        "b",
        &["db", "import", "--file", file.to_str().unwrap(), "--json"],
    );
    assert_eq!(imported["import"]["rows"]["objects"], 3);
    let again: Value = serde_json::from_slice(&s.ok("b", &["db", "export"])).unwrap();
    // Everything matches except the import's own action-log entry.
    let mut got = tables(&again);
    let log = got["action_log"].as_array_mut().unwrap();
    let last = log.pop().unwrap();
    assert_eq!(last["action"], "import");
    assert_eq!(got, tables(&exported));
    assert_ne!(
        again["machine_id"], exported["machine_id"],
        "the target keeps its own machine ID"
    );
}

#[test]
fn import_reads_stdin_and_refuses_a_non_empty_database() {
    let s = Sandbox::new("db-stdin");
    s.seed("a", 1);
    let export = s.ok("a", &["db", "export"]);
    s.brot("b")
        .args(["db", "import", "--file", "-"])
        .write_stdin(export.clone())
        .assert()
        .success();
    let out = s
        .brot("b")
        .args(["db", "import", "--file", "-", "--json"])
        .write_stdin(export)
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["code"], "BROT201");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not empty")
    );
}

#[test]
fn import_of_a_non_export_is_a_usage_error() {
    let s = Sandbox::new("db-bad");
    let file = s.root.join("x.json");
    std::fs::write(&file, "{\"hello\":1}").unwrap();
    s.brot("a")
        .args(["db", "import", "--file", file.to_str().unwrap()])
        .assert()
        .code(2);
}

fn export_without_header(s: &Sandbox, name: &str) -> Value {
    let v: Value = serde_json::from_slice(&s.ok(name, &["db", "export"])).unwrap();
    v["tables"].clone()
}

#[test]
fn dry_run_lists_only_cleaned_and_gone_past_the_date_and_writes_nothing() {
    let s = Sandbox::new("db-dry");
    let live = s.seed("a", 2);
    let before = export_without_header(&s, "a");
    let r = s.json(
        "a",
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2999-01-01",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(r["prune"]["dry_run"], true);
    assert_eq!(ids(&r), ["obj_1", "obj_2"]);
    assert!(!ids(&r).contains(&live));
    assert!(r["prune"]["export"].is_null());
    let early = s.json(
        "a",
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2000-01-01",
            "--dry-run",
            "--json",
        ],
    );
    assert!(ids(&early).is_empty());
    assert_eq!(
        export_without_header(&s, "a"),
        before,
        "a dry run writes nothing"
    );
    assert!(backups(&s.db("a")).is_empty(), "no export is written");
    let table = String::from_utf8(s.ok(
        "a",
        &["db", "prune", "--cleaned-before", "2999-01-01", "--dry-run"],
    ))
    .unwrap();
    assert!(
        table.contains("obj_1") && table.contains("would prune"),
        "{table}"
    );
}

#[test]
fn dry_run_skips_objects_with_a_pending_or_held_quarantine_item() {
    let s = Sandbox::new("db-quarantine");
    s.seed("a", 3);
    let conn = rusqlite::Connection::open(s.db("a")).unwrap();
    conn.execute_batch(
        "INSERT INTO quarantine_items (object_id, original_path, quarantine_path, method, state, created_at) \
         VALUES (1, '/x', '/q/x', 'rename', 'pending', '2026-11-01T00:00:00.000Z'), \
                (2, '/y', '/q/y', 'rename', 'held', '2026-11-01T00:00:00.000Z'), \
                (3, '/z', '/q/z', 'rename', 'purged', '2026-11-01T00:00:00.000Z');",
    )
    .unwrap();
    drop(conn);
    let r = s.json(
        "a",
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2999-01-01",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(ids(&r), ["obj_3"]);
    let kept: Vec<(&str, &str)> = r["prune"]["kept"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| (k["id"].as_str().unwrap(), k["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(kept, [("obj_1", "quarantined"), ("obj_2", "quarantined")]);
    // A real prune honors the same rule.
    let r = s.json(
        "a",
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2999-01-01",
            "--yes",
            "--json",
        ],
    );
    assert_eq!(ids(&r), ["obj_3"]);
    let left = s.json(
        "a",
        &["object", "list", "--all", "--status", "cleaned", "--json"],
    );
    assert_eq!(left["objects"].as_array().unwrap().len(), 2);
}

fn backups(db: &Path) -> Vec<PathBuf> {
    support::files_in(&db.with_file_name("backups"))
        .into_iter()
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("brot-export-")
        })
        .collect()
}

#[test]
fn prune_exports_first_then_deletes() {
    let s = Sandbox::new("db-prune");
    let live = s.seed("a", 2);
    let before = export_without_header(&s, "a");
    let r = s.json(
        "a",
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2999-01-01",
            "--yes",
            "--json",
        ],
    );
    assert_eq!(ids(&r), ["obj_1", "obj_2"]);
    let saved = backups(&s.db("a"));
    assert_eq!(saved.len(), 1, "one pre-prune export");
    assert_eq!(r["prune"]["export"], saved[0].to_str().unwrap());
    let export: Value = serde_json::from_slice(&std::fs::read(&saved[0]).unwrap()).unwrap();
    assert_eq!(
        export["tables"], before,
        "the export holds every row as it was"
    );
    let all = s.json(
        "a",
        &[
            "object", "list", "--all", "--status", "cleaned", "--status", "active", "--json",
        ],
    );
    let left: Vec<&str> = all["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(left, [live.as_str()]);
    let view = s.json("a", &["object", "view", &live, "--json"]);
    assert_eq!(view["object"]["notes"].as_array().unwrap().len(), 1);
    // The saved export restores the pruned rows into a new database.
    s.ok("b", &["db", "import", "--file", saved[0].to_str().unwrap()]);
    let restored = s.json(
        "b",
        &["object", "list", "--all", "--status", "cleaned", "--json"],
    );
    assert_eq!(restored["objects"].as_array().unwrap().len(), 2);
}

#[test]
fn a_real_prune_needs_yes() {
    let s = Sandbox::new("db-yes");
    s.seed("a", 1);
    let out = s
        .brot("a")
        .args(["db", "prune", "--cleaned-before", "2999-01-01", "--json"])
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["code"], "BROT205");
    assert!(backups(&s.db("a")).is_empty());
    s.brot("a")
        .args(["db", "prune", "--cleaned-before", "not-a-date", "--dry-run"])
        .assert()
        .code(2);
}

/// A row that breaks the schema is a usage error, like a bad header.
#[test]
fn an_import_row_that_breaks_the_schema_is_brot201() {
    let s = Sandbox::new("db-badrow");
    s.seed("a", 1);
    let mut export: Value = serde_json::from_slice(&s.ok("a", &["db", "export"])).unwrap();
    export["tables"]["objects"][0]["status"] = Value::from("bogus");
    let out = s
        .brot("b")
        .args(["db", "import", "--file", "-", "--json"])
        .write_stdin(serde_json::to_vec(&export).unwrap())
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["code"], "BROT201");
}

/// An export from an older schema whose rows still fit (v1–v13: migrations
/// 2, 3 and 5 add only a trigger and indexes, migration 4 a table and
/// nullable columns, migration 6 widens `sessions.harness` to allow
/// `antigravity`, migration 7 widens `clean_claims.mode` to allow
/// `archive`, `backup-ref`, and `close`, migration 8 adds `backup_refs`,
/// migration 9 adds nullable `size_bytes` and an index on `quarantine_items`,
/// migration 10 adds nullable/defaulted auto-close metadata on `objects` and
/// widens `action_log.action`, migration 11 widens `sessions.harness` to
/// allow `borg1`, migration 12 widens `sessions.harness` to allow `pi`,
/// migration 13 widens `sessions.harness` to allow `deepseek-harness`, and
/// migration 14 adds nullable/defaulted registration idempotency columns, and
/// migration 15 replaces the closed `sessions.harness` enum CHECK with a
/// structural lowercase-slug CHECK) imports into the current one; a newer
/// one is refused.
#[test]
fn an_older_export_imports_and_a_newer_one_is_refused() {
    let s = Sandbox::new("db-versions");
    s.seed("a", 1);
    let export: Value = serde_json::from_slice(&s.ok("a", &["db", "export"])).unwrap();
    assert_eq!(export["schema_version"], 15);
    for (version, ok) in [
        (14, true),
        (13, true),
        (12, true),
        (11, true),
        (10, true),
        (9, true),
        (8, true),
        (7, true),
        (6, true),
        (5, true),
        (4, true),
        (3, true),
        (2, true),
        (1, true),
        (16, false),
    ] {
        let mut old = export.clone();
        old["schema_version"] = Value::from(version);
        let target = format!("v{version}");
        let assert = s
            .brot(&target)
            .args(["db", "import", "--file", "-"])
            .write_stdin(serde_json::to_vec(&old).unwrap())
            .assert();
        if ok {
            assert.success();
        } else {
            assert.code(2);
        }
    }
}

/// Set `dir`'s mode, returning a guard that restores 0o755 when dropped so
/// the temp tree stays removable.
#[cfg(unix)]
fn chmod(dir: &Path, mode: u32) -> impl Drop {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    Restore(dir.to_path_buf())
}

/// The directory sync after an export is best-effort: a directory that can
/// be written but not read (mode 300) still gets its export, and the
/// command succeeds.
#[cfg(unix)]
#[test]
fn export_into_an_unreadable_directory_succeeds() {
    let s = Sandbox::new("db-dir300");
    s.seed("a", 1);
    let out = s.root.join("out");
    std::fs::create_dir(&out).unwrap();
    let file = out.join("e.json");
    {
        let _restore = chmod(&out, 0o300);
        s.brot("a")
            .args(["db", "export", "--output-file", file.to_str().unwrap()])
            .assert()
            .success();
    }
    let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["format"], "brot-export");
}

/// With `backups/` at mode 300 the pre-prune export is still written and
/// the prune proceeds; no stray export is left by a refused prune.
#[cfg(unix)]
#[test]
fn prune_with_an_unreadable_backups_directory_proceeds() {
    let s = Sandbox::new("db-backups300");
    s.seed("a", 1);
    let backups_dir = s.db("a").with_file_name("backups");
    {
        let _restore = chmod(&backups_dir, 0o300);
        let r = s.json(
            "a",
            &[
                "db",
                "prune",
                "--cleaned-before",
                "2999-01-01",
                "--yes",
                "--json",
            ],
        );
        assert_eq!(ids(&r), ["obj_1"]);
    }
    assert_eq!(
        backups(&s.db("a")).len(),
        1,
        "one export, used by the prune"
    );
}
