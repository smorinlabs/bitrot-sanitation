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
    root: support::TempDirGuard,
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
        for key in support::SESSION_ENV {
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

/// Build an authentic export fixture whose tables and columns match `version`
/// (`1..=15`) with no synthetic relabeling of a v16 export.
fn authentic_legacy_export(version: u32) -> Value {
    let mut obj_live = serde_json::json!({
        "id": 1,
        "type": "file",
        "subtype": null,
        "locator_key": "file:/tmp/legacy-live.txt",
        "locator_json": "{\"path\":\"/tmp/legacy-live.txt\"}",
        "status": if version >= 10 { "ready" } else { "active" },
        "orphaned": 0,
        "needs_validation": 0,
        "status_checked_at": "2026-11-01T00:00:00.000Z",
        "status_reason": "registered",
        "delete_command": null,
        "check_command": null,
        "check_timeout_ms": null,
        "created_at": "2026-11-01T00:00:00.000Z",
        "updated_at": "2026-11-01T00:00:00.000Z",
    });
    let mut obj_cleaned = serde_json::json!({
        "id": 2,
        "type": "file",
        "subtype": null,
        "locator_key": "file:/tmp/legacy-cleaned.txt",
        "locator_json": "{\"path\":\"/tmp/legacy-cleaned.txt\"}",
        "status": "cleaned",
        "orphaned": 0,
        "needs_validation": 0,
        "status_checked_at": "2026-11-01T01:00:00.000Z",
        "status_reason": "cleaned",
        "delete_command": null,
        "check_command": null,
        "check_timeout_ms": null,
        "created_at": "2026-11-01T00:00:00.000Z",
        "updated_at": "2026-11-01T01:00:00.000Z",
    });
    if version >= 10 {
        for o in [&mut obj_live, &mut obj_cleaned] {
            let m = o.as_object_mut().unwrap();
            m.insert("close_verified".to_owned(), Value::Null);
            m.insert("close_rule".to_owned(), Value::Null);
            m.insert("close_prior_status".to_owned(), Value::Null);
            m.insert("close_bypass".to_owned(), Value::from(0));
        }
    }
    if version >= 14 {
        for o in [&mut obj_live, &mut obj_cleaned] {
            let m = o.as_object_mut().unwrap();
            m.insert("revision".to_owned(), Value::from(1));
            m.insert("lifetime".to_owned(), Value::from(1));
        }
    }
    if version >= 15 {
        for o in [&mut obj_live, &mut obj_cleaned] {
            let m = o.as_object_mut().unwrap();
            m.insert("validation_reason".to_owned(), Value::Null);
            m.insert("creation_sha".to_owned(), Value::Null);
            m.insert("repo_common_dir".to_owned(), Value::Null);
            m.insert("creation_proving".to_owned(), Value::from(0));
        }
    }

    let mut reg = serde_json::json!({
        "id": 1,
        "object_id": 1,
        "session_id": 1,
        "source": "agent",
        "origin": "argv:brot object register",
        "created_at": "2026-11-01T00:00:00.000Z",
    });
    if version >= 14 {
        let m = reg.as_object_mut().unwrap();
        m.insert("seen_count".to_owned(), Value::from(1));
        m.insert("last_seen_at".to_owned(), Value::Null);
        m.insert("lifetime".to_owned(), Value::from(1));
    }

    let mut qrow = serde_json::json!({
        "id": 1,
        "object_id": 2,
        "original_path": "/tmp/legacy-cleaned.txt",
        "quarantine_path": "/tmp/q/2",
        "method": "rename",
        "state": "purged",
        "created_at": "2026-11-01T00:30:00.000Z",
        "moved_at": "2026-11-01T00:31:00.000Z",
        "closed_at": "2026-11-01T01:00:00.000Z",
    });
    if version >= 4 {
        let m = qrow.as_object_mut().unwrap();
        m.insert("attempt_token".to_owned(), Value::from("tok-1"));
        m.insert("area_id".to_owned(), Value::from("area-1"));
        m.insert(
            "capture_started_at".to_owned(),
            Value::from("2026-11-01T00:30:01.000Z"),
        );
        m.insert(
            "verified_at".to_owned(),
            Value::from("2026-11-01T00:30:02.000Z"),
        );
        m.insert(
            "destroy_started_at".to_owned(),
            Value::from("2026-11-01T00:59:00.000Z"),
        );
        m.insert("restore_started_at".to_owned(), Value::Null);
    }
    if version >= 9 {
        qrow.as_object_mut()
            .unwrap()
            .insert("size_bytes".to_owned(), Value::from(128));
    }

    let mut hev = serde_json::json!({
        "id": 1,
        "session_id": 1,
        "harness": "claude-code",
        "event": "SessionStart",
        "outcome": "ok",
        "plugin_version": "0.4.0",
        "received_at": "2026-11-01T00:00:00.000Z",
    });
    if version >= 14 {
        hev.as_object_mut()
            .unwrap()
            .insert("delivery_key".to_owned(), Value::Null);
    }

    let mut tbls = serde_json::Map::new();
    tbls.insert(
        "sessions".to_owned(),
        serde_json::json!([{
            "id": 1,
            "harness": "claude-code",
            "harness_session_id": "s-legacy",
            "start_cwd": "/tmp",
            "start_source": "startup",
            "transcript_path": null,
            "harness_pid": null,
            "harness_pid_started": null,
            "liveness": "active",
            "liveness_checked_at": null,
            "end_reason": null,
            "started_at": "2026-11-01T00:00:00.000Z",
            "ended_at": null,
            "last_event_at": null,
            "last_fyi_at": null,
        }]),
    );
    tbls.insert(
        "objects".to_owned(),
        serde_json::json!([obj_live, obj_cleaned]),
    );
    tbls.insert("registrations".to_owned(), serde_json::json!([reg]));
    tbls.insert("quarantine_items".to_owned(), serde_json::json!([qrow]));
    tbls.insert("hook_events".to_owned(), serde_json::json!([hev]));
    if version >= 4 {
        tbls.insert("clean_claims".to_owned(), serde_json::json!([]));
    }
    if version >= 8 {
        tbls.insert(
            "backup_refs".to_owned(),
            serde_json::json!([{
                "id": 1,
                "object_id": 2,
                "quarantine_item_id": 1,
                "repo_common_dir": "/tmp/.git",
                "ref_name": "refs/brot/backup/2/1",
                "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "created_at": "2026-11-01T00:30:05.000Z",
                "state": "purged",
                "closed_at": "2026-11-01T01:00:00.000Z",
            }]),
        );
    }

    serde_json::json!({
        "format": "brot-export",
        "format_version": 1,
        "schema_version": version,
        "brot_version": "0.11.0",
        "exported_at": "2026-11-02T00:00:00.000Z",
        "machine_id": "src-legacy",
        "tables": tbls,
    })
}

/// Authentic exports from every older schema (`v1`..=`v15`) import into both
/// `SqliteStore` (through the CLI) and `InMemoryStore`, upgrading cleanly to
/// schema v16 (`ROWS_FIT_FROM = 1`, ADR-0001 §2.4 item 5). Schema `0` and
/// newer schemas (`17`) are refused with `BROT201`.
#[test]
fn an_older_export_imports_and_a_newer_one_is_refused() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{ObjectId, Source, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let s = Sandbox::new("db-versions");
    s.seed("a", 1);
    let export: Value = serde_json::from_slice(&s.ok("a", &["db", "export"])).unwrap();
    assert_eq!(export["schema_version"], 16);

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    for version in 1..=15_u32 {
        let fixture = authentic_legacy_export(version);
        let bytes = serde_json::to_vec(&fixture).unwrap();
        let target = format!("v{version}");
        s.brot(&target)
            .args(["db", "import", "--file", "-"])
            .write_stdin(bytes.clone())
            .assert()
            .success();
        let reexport: Value = serde_json::from_slice(&s.ok(&target, &["db", "export"])).unwrap();
        assert_eq!(reexport["schema_version"], 16, "v{version}");
        let objs = reexport["tables"]["objects"].as_array().unwrap();
        assert_eq!(objs.len(), 2, "v{version}");
        assert_eq!(
            objs[0]["status"], "active",
            "v{version}: legacy ready/active normalizes to active"
        );
        assert_eq!(objs[0]["ledger_state"], "none", "v{version}");
        assert_eq!(objs[1]["status"], "cleaned", "v{version}");
        assert_eq!(objs[1]["ledger_state"], "disposed", "v{version}");

        // Same authentic fixture imports identically into `InMemoryStore`.
        let dump = Dump::from_json(&bytes).unwrap();
        let mem = InMemoryStore::new();
        Services {
            store: &mem,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .db_import(&human, &dump)
        .unwrap();
        let o1 = read(&mem, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert_eq!(o1.status, Status::Active, "mem v{version}");
        let o2 = read(&mem, |r| r.object(ObjectId(2))).unwrap().unwrap();
        assert_eq!(o2.status, Status::Cleaned, "mem v{version}");
    }

    // Schema 0 (below ROWS_FIT_FROM=1) and schema 17 (future) are refused.
    for bad_ver in [0_u32, 17_u32] {
        let mut bad = export.clone();
        bad["schema_version"] = Value::from(bad_ver);
        let bytes = serde_json::to_vec(&bad).unwrap();
        s.brot(&format!("bad-v{bad_ver}"))
            .args(["db", "import", "--file", "-"])
            .write_stdin(bytes.clone())
            .assert()
            .code(2);
        let dump = Dump::from_json(&bytes).unwrap();
        let mem = InMemoryStore::new();
        let err = Services {
            store: &mem,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .db_import(&human, &dump)
        .unwrap_err();
        assert_eq!(
            err.code,
            bitrot_sanitation_core::ErrorCode::Usage,
            "mem v{bad_ver}"
        );
    }
}

/// Schema v16 multi-lifetime export (cleaned + live + quarantined rows sharing
/// one `(type, locator_key)` in arbitrary row order, with `sessions.instance_id`,
/// an arbitrary future `HarnessSlug`, and `backup_refs.restore_started_at`)
/// round-trips losslessly on both `SqliteStore` and `InMemoryStore`.
#[test]
fn v16_multi_lifetime_export_round_trips_on_both_stores() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{LedgerState, ObjectId, Source, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let s = Sandbox::new("db-v16-multi");
    // Arbitrary row order: cleaned (id=1), live active (id=3), quarantined (id=2).
    let v16_dump = serde_json::json!({
        "format": "brot-export",
        "format_version": 1,
        "schema_version": 16,
        "brot_version": "0.12.0",
        "exported_at": "2026-12-20T00:00:00.000Z",
        "machine_id": "src-v16",
        "tables": {
            "sessions": [{
                "id": 1,
                "harness": "future-agent-harness",
                "harness_session_id": "fah-1",
                "instance_id": "pane-42",
                "start_cwd": "/w",
                "start_source": "startup",
                "liveness": "active",
                "started_at": "2026-12-19T00:00:00.000Z"
            }],
            "objects": [
                {
                    "id": 1, "type": "file", "subtype": null,
                    "locator_key": "file:/w/reused.txt",
                    "locator_json": "{\"path\":\"/w/reused.txt\"}",
                    "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                    "status_checked_at": "2026-12-19T01:00:00.000Z",
                    "status_reason": "cleaned",
                    "created_at": "2026-12-19T00:00:00.000Z",
                    "updated_at": "2026-12-19T01:00:00.000Z",
                    "revision": 2, "lifetime": 1,
                    "intent": "ephemeral", "observed_state": "absent",
                    "observed_confidence": "verified", "observed_fingerprint": null,
                    "observed_reason": "cleaned", "observed_at": "2026-12-19T01:00:00.000Z",
                    "ledger_state": "disposed"
                },
                {
                    "id": 3, "type": "file", "subtype": null,
                    "locator_key": "file:/w/reused.txt",
                    "locator_json": "{\"path\":\"/w/reused.txt\"}",
                    "status": "active", "orphaned": 0, "needs_validation": 0,
                    "status_checked_at": "2026-12-19T03:00:00.000Z",
                    "status_reason": "registered",
                    "created_at": "2026-12-19T03:00:00.000Z",
                    "updated_at": "2026-12-19T03:00:00.000Z",
                    "revision": 0, "lifetime": 0,
                    "intent": "ephemeral", "observed_state": "exists",
                    "observed_confidence": "verified", "observed_fingerprint": "fp-3",
                    "observed_reason": "registered", "observed_at": "2026-12-19T03:00:00.000Z",
                    "ledger_state": "none"
                },
                {
                    "id": 2, "type": "file", "subtype": null,
                    "locator_key": "file:/w/reused.txt",
                    "locator_json": "{\"path\":\"/w/reused.txt\"}",
                    "status": "quarantined", "orphaned": 0, "needs_validation": 0,
                    "status_checked_at": "2026-12-19T02:00:00.000Z",
                    "status_reason": "quarantined",
                    "created_at": "2026-12-19T01:30:00.000Z",
                    "updated_at": "2026-12-19T02:00:00.000Z",
                    "revision": 1, "lifetime": 1,
                    "intent": "ephemeral", "observed_state": "absent",
                    "observed_confidence": "verified", "observed_fingerprint": null,
                    "observed_reason": "quarantined", "observed_at": "2026-12-19T02:00:00.000Z",
                    "ledger_state": "quarantined"
                }
            ],
            "quarantine_items": [{
                "id": 10, "object_id": 2,
                "original_path": "/w/reused.txt", "quarantine_path": "/q/2",
                "method": "rename", "state": "held",
                "created_at": "2026-12-19T01:50:00.000Z",
                "verified_at": "2026-12-19T01:59:00.000Z",
                "moved_at": "2026-12-19T02:00:00.000Z"
            }],
            "backup_refs": [{
                "id": 11, "object_id": 2, "quarantine_item_id": 10,
                "repo_common_dir": "/w/.git", "ref_name": "refs/brot/backup/2/1",
                "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "created_at": "2026-12-19T01:55:00.000Z",
                "state": "held", "closed_at": null,
                "restore_started_at": null
            }]
        }
    });
    let bytes = serde_json::to_vec(&v16_dump).unwrap();

    // SQLite CLI round-trip.
    s.brot("dst")
        .args(["db", "import", "--file", "-"])
        .write_stdin(bytes.clone())
        .assert()
        .success();
    let exported: Value = serde_json::from_slice(&s.ok("dst", &["db", "export"])).unwrap();
    assert_eq!(exported["schema_version"], 16);
    assert_eq!(exported["tables"]["objects"].as_array().unwrap().len(), 3);
    assert_eq!(
        exported["tables"]["sessions"][0]["harness"],
        "future-agent-harness"
    );
    assert_eq!(exported["tables"]["sessions"][0]["instance_id"], "pane-42");

    // InMemoryStore round-trip + live-first lookup parity.
    let dump = Dump::from_json(&bytes).unwrap();
    let mem = InMemoryStore::new();
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };
    Services {
        store: &mem,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &dump)
    .unwrap();
    let live = read(&mem, |r| r.object_by_locator("file", "file:/w/reused.txt"))
        .unwrap()
        .unwrap();
    assert_eq!(live.id, ObjectId(3));
    assert_eq!(live.status, Status::Active);
    let all = read(&mem, |r| {
        r.objects_by_locator_all("file", "file:/w/reused.txt")
    })
    .unwrap();
    assert_eq!(
        all.iter()
            .map(|o| (o.id, o.planes.ledger_state))
            .collect::<Vec<_>>(),
        vec![
            (ObjectId(3), LedgerState::None),
            (ObjectId(2), LedgerState::Quarantined),
            (ObjectId(1), LedgerState::Disposed),
        ]
    );
}

/// Schema v16 semantic integrity checks reject corrupted exports cleanly with
/// `BROT201` on BOTH `SqliteStore` and `InMemoryStore`, leaving the target
/// database completely empty.
#[test]
fn v16_import_rejects_semantically_corrupted_exports_on_both_stores() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::Source;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let s = Sandbox::new("db-v16-corrupt");
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    let base_obj = |id: i64, lk: &str| {
        serde_json::json!({
            "id": id, "type": "file", "subtype": null,
            "locator_key": lk, "locator_json": "{\"path\":\"/w/x\"}",
            "status": "active", "orphaned": 0, "needs_validation": 0,
            "status_checked_at": "2026-12-19T00:00:00.000Z", "status_reason": "registered",
            "created_at": "2026-12-19T00:00:00.000Z", "updated_at": "2026-12-19T00:00:00.000Z",
            "revision": 0, "lifetime": 0,
            "intent": "ephemeral", "observed_state": "unknown",
            "observed_confidence": null, "observed_fingerprint": null,
            "observed_reason": null, "observed_at": null,
            "ledger_state": "none"
        })
    };
    let wrap = |version: u32, tables: Value| {
        serde_json::json!({
            "format": "brot-export", "format_version": 1,
            "schema_version": version, "brot_version": "0.12.0",
            "exported_at": "2026-12-20T00:00:00.000Z", "machine_id": "src-bad",
            "tables": tables
        })
    };

    // 1. M6 violation: observed_state=unknown with non-null confidence.
    let mut m6_unknown = base_obj(1, "file:/w/a");
    m6_unknown["observed_confidence"] = Value::from("verified");

    // 2. M6 violation: observed_state=exists with null confidence.
    let mut m6_exists = base_obj(1, "file:/w/a");
    m6_exists["observed_state"] = Value::from("exists");

    // 3. derive_status mismatch: intent=pinned but status=active.
    let mut derive_bad = base_obj(1, "file:/w/a");
    derive_bad["intent"] = Value::from("pinned");

    // 4. Persisted Status::Ready forbidden in v16.
    let mut ready_bad = base_obj(1, "file:/w/a");
    ready_bad["status"] = Value::from("ready");

    // 5. Duplicate live locator (two active rows sharing (type, locator_key)).
    let dup_live = serde_json::json!({
        "objects": [base_obj(1, "file:/w/dup"), base_obj(2, "file:/w/dup")]
    });

    // 6. Cross-table mismatch: pending quarantine_items on claiming without clean_claims.
    let mut pending_no_claim_obj = base_obj(1, "file:/w/a");
    pending_no_claim_obj["status"] = Value::from("cleaning");
    pending_no_claim_obj["ledger_state"] = Value::from("claiming");
    let pending_no_claim = serde_json::json!({
        "objects": [pending_no_claim_obj],
        "quarantine_items": [{
            "id": 1, "object_id": 1,
            "original_path": "/w/a", "quarantine_path": "/q/1",
            "method": "rename", "state": "pending",
            "created_at": "2026-12-19T00:00:00.000Z"
        }]
    });

    // 6b. Cross-table mismatch: clean_claims row on a non-claiming object.
    let claim_on_active = serde_json::json!({
        "objects": [base_obj(1, "file:/w/a")],
        "clean_claims": [{
            "object_id": 1, "leader_id": 1,
            "prior_status": "active", "prior_reason": "registered",
            "created_at": "2026-12-19T00:00:00.000Z"
        }]
    });

    // 7. Cross-table mismatch: ledger_state=quarantined without held quarantine/backup_ref.
    let mut quar_missing = base_obj(1, "file:/w/a");
    quar_missing["status"] = Value::from("quarantined");
    quar_missing["ledger_state"] = Value::from("quarantined");

    // 8. Cross-table mismatch: ledger_state=restoring without restore_started_at.
    let mut restoring_missing = base_obj(1, "file:/w/a");
    restoring_missing["status"] = Value::from("cleaning");
    restoring_missing["ledger_state"] = Value::from("restoring");

    // 9. Missing plane columns in a v16 export.
    let mut missing_planes = base_obj(1, "file:/w/a");
    missing_planes
        .as_object_mut()
        .unwrap()
        .remove("ledger_state");

    // 10. Pre-v16 export smuggling v16-only plane columns.
    let mut smuggled_v15 = base_obj(1, "file:/w/a");
    smuggled_v15["status"] = Value::from("active");

    let cases: Vec<(&str, Value)> = vec![
        (
            "m6-unknown-non-null",
            wrap(16, serde_json::json!({"objects": [m6_unknown]})),
        ),
        (
            "m6-exists-null",
            wrap(16, serde_json::json!({"objects": [m6_exists]})),
        ),
        (
            "derive-mismatch",
            wrap(16, serde_json::json!({"objects": [derive_bad]})),
        ),
        (
            "persisted-ready",
            wrap(16, serde_json::json!({"objects": [ready_bad]})),
        ),
        ("dup-live-locator", wrap(16, dup_live)),
        ("pending-q-no-claim", wrap(16, pending_no_claim)),
        ("claim-on-active", wrap(16, claim_on_active)),
        (
            "quarantined-no-hold",
            wrap(16, serde_json::json!({"objects": [quar_missing]})),
        ),
        (
            "restoring-no-marker",
            wrap(16, serde_json::json!({"objects": [restoring_missing]})),
        ),
        (
            "v16-missing-plane",
            wrap(16, serde_json::json!({"objects": [missing_planes]})),
        ),
        (
            "v15-smuggled-plane",
            wrap(15, serde_json::json!({"objects": [smuggled_v15]})),
        ),
    ];

    for (label, payload) in cases {
        let bytes = serde_json::to_vec(&payload).unwrap();
        // CLI / SqliteStore refusal (BROT201 -> exit code 2).
        let out = s
            .brot(label)
            .args(["db", "import", "--file", "-", "--json"])
            .write_stdin(bytes.clone())
            .assert()
            .code(2)
            .get_output()
            .stderr
            .clone();
        let err_json: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            err_json["error"]["code"], "BROT201",
            "sqlite {label}: {err_json}"
        );

        // InMemoryStore refusal (ErrorCode::Usage), leaving target empty.
        let dump = Dump::from_json(&bytes).unwrap();
        let mem = InMemoryStore::new();
        let err = Services {
            store: &mem,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .db_import(&human, &dump)
        .expect_err(label);
        assert_eq!(
            err.code,
            bitrot_sanitation_core::ErrorCode::Usage,
            "mem {label}: {err:?}"
        );
        assert!(
            read(&mem, |r| r.snapshot()).unwrap().is_empty(),
            "mem target must stay empty: {label}"
        );
    }
}

/// Real runtime states produced before `L1B-LIFECYCLE` (branch cleaned
/// with `backup-ref` then recreated/re-registered, AND non-worktree file
/// restore interrupted after stamping `restore_started_at`) MUST round-trip
/// cleanly through `brot db export` -> `brot db import` on BOTH `SqliteStore`
/// and `InMemoryStore`.
#[test]
fn v16_runtime_backup_ref_revival_and_interrupted_restore_round_trip() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::Source;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::InMemoryStore;

    let s = Sandbox::new("db-v16-runtime-rt");
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    // Case A: branch cleaned with backup-ref, then recreated and re-registered.
    let repo = support::repo::Repo::init("db-v16-rt-bref");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    repo.git(&["branch", "topic"]);
    repo.push("origin", "topic");
    let repo_str = repo.path.to_str().unwrap().to_owned();
    let reg = s.json(
        "bref-src",
        &[
            "object", "register", "topic", "--type", "branch", "--repo", &repo_str, "--json",
        ],
    );
    let bid = reg["object"]["id"].as_str().unwrap().to_owned();
    s.ok("bref-src", &["object", "validate", &bid]);
    s.ok(
        "bref-src",
        &["object", "clean", &bid, "--mode", "backup-ref"],
    );
    repo.git(&["branch", "topic"]);
    s.ok(
        "bref-src",
        &[
            "object", "register", "topic", "--type", "branch", "--repo", &repo_str,
        ],
    );
    let bref_export = s.ok("bref-src", &["db", "export"]);
    s.brot("bref-dst")
        .args(["db", "import", "--file", "-"])
        .write_stdin(bref_export.clone())
        .assert()
        .success();
    let mem_a = InMemoryStore::new();
    Services {
        store: &mem_a,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &Dump::from_json(&bref_export).unwrap())
    .unwrap();

    // Case B: v16 interrupted restore (`ledger_state = 'restoring'`,
    // `status = 'cleaning'`, held `quarantine_items` with `restore_started_at`).
    let f = s.root.join("interrupted.txt");
    std::fs::write(&f, "hello").unwrap();
    let freg = s.json(
        "rest-src",
        &[
            "object",
            "register",
            f.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
    );
    let fid = freg["object"]["id"].as_str().unwrap().to_owned();
    s.ok("rest-src", &["object", "validate", &fid]);
    s.ok("rest-src", &["object", "clean", &fid]);
    rusqlite::Connection::open(s.db("rest-src"))
        .unwrap()
        .execute_batch(
            "UPDATE quarantine_items SET restore_started_at = '2026-12-20T00:00:00.000Z' WHERE state = 'held';
             UPDATE objects SET ledger_state = 'restoring', status = 'cleaning',
               observed_state = 'unknown', observed_confidence = NULL WHERE id = 1;",
        )
        .unwrap();
    let rest_export = s.ok("rest-src", &["db", "export"]);
    s.brot("rest-dst")
        .args(["db", "import", "--file", "-"])
        .write_stdin(rest_export.clone())
        .assert()
        .success();
    let mem_b = InMemoryStore::new();
    Services {
        store: &mem_b,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &Dump::from_json(&rest_export).unwrap())
    .unwrap();

    // CF-1 tightened invariants: tampered exports violating either tightened
    // L1B invariant MUST be rejected by BOTH SqliteStore and InMemoryStore:
    // (1) held `quarantine_items` with `restore_started_at` on `ledger_state = 'quarantined'`
    let mut bad_restore: Value = serde_json::from_slice(&rest_export).unwrap();
    bad_restore["tables"]["objects"][0]["ledger_state"] = Value::String("quarantined".to_owned());
    bad_restore["tables"]["objects"][0]["status"] = Value::String("quarantined".to_owned());
    let bad_restore_json = serde_json::to_string(&bad_restore).unwrap();
    s.brot("cf1-bad-restore")
        .args(["db", "import", "--file", "-"])
        .write_stdin(bad_restore_json.clone())
        .assert()
        .code(2);
    let mem_bad1 = InMemoryStore::new();
    let err1 = Services {
        store: &mem_bad1,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(
        &human,
        &Dump::from_json(bad_restore_json.as_bytes()).unwrap(),
    )
    .expect_err("quarantined + restore_started_at must be rejected after CF-1");
    assert_eq!(err1.code, bitrot_sanitation_core::ErrorCode::Usage);

    // (2) unlinked held `backup_refs` on `ledger_state = 'none'` (must be 'disposed' or 'restoring')
    let mut bad_bref: Value = serde_json::from_slice(&bref_export).unwrap();
    let bref_obj_id = bad_bref["tables"]["backup_refs"][0]["object_id"]
        .as_i64()
        .unwrap();
    for obj in bad_bref["tables"]["objects"].as_array_mut().unwrap() {
        if obj["id"].as_i64() == Some(bref_obj_id) {
            obj["ledger_state"] = Value::String("none".to_owned());
            obj["status"] = Value::String("active".to_owned());
        } else {
            // Remove live sibling so failure comes specifically from CF-1 backup_refs rule.
            obj["ledger_state"] = Value::String("disposed".to_owned());
            obj["status"] = Value::String("cleaned".to_owned());
        }
    }
    let bad_bref_json = serde_json::to_string(&bad_bref).unwrap();
    s.brot("cf1-bad-bref")
        .args(["db", "import", "--file", "-"])
        .write_stdin(bad_bref_json.clone())
        .assert()
        .code(2);
    let mem_bad2 = InMemoryStore::new();
    let err2 = Services {
        store: &mem_bad2,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &Dump::from_json(bad_bref_json.as_bytes()).unwrap())
    .expect_err("unlinked held backup_ref on ledger_state=none must be rejected after CF-1");
    assert_eq!(err2.code, bitrot_sanitation_core::ErrorCode::Usage);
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
