//! P03-T04 and P03-TS02 through the built binary and a real database: a
//! report-only `brot doctor` never creates, converts, or migrates the
//! database and appends exactly one action row; `--fix` migrates and writes
//! the corrections. `gh` is never the real one (an empty `PATH`).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rusqlite::Connection;

struct Env {
    dir: support::TempDirGuard,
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
        self.run_env(args, &[])
    }

    /// `run` with extra environment variables, set after the removals.
    fn run_env(&self, args: &[&str], vars: &[(&str, &Path)]) -> assert_cmd::assert::Assert {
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
        for key in support::SESSION_ENV
            .into_iter()
            .chain(support::HARNESS_CONFIG_ENV)
        {
            cmd.env_remove(key);
        }
        cmd.envs(vars.iter().copied());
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

/// P26-T08 (F8): a machine with no database still gets the hook report,
/// and the report-only run creates nothing.
#[test]
fn doctor_without_database_still_reports_hooks() {
    let e = Env::new("doctor-nodb-hooks");
    let out = e.run(&["doctor"]).success().get_output().stdout.clone();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.starts_with(&format!(
            "no database at {} yet: run 'brot doctor --fix' to create it; hooks record nothing until it exists\n",
            e.db.display()
        )),
        "{out}"
    );
    assert!(
        out.contains("\nhooks per harness (machine-wide):\n"),
        "{out}"
    );
    assert!(!out.contains("events since"), "{out}");
    assert!(out.contains("no events recorded yet"), "{out}");
    // Final review W3: no event measurements without a database.
    assert!(!out.contains("no event seen"), "{out}");
    assert!(!out.contains("24h:"), "{out}");
    assert!(!out.contains("start a new"), "{out}");
    assert!(!e.db.exists(), "report-only never creates the database");
    assert!(!e.db.parent().unwrap().exists());

    let json = e
        .run(&["doctor", "-o", "json"])
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert!(v["doctor"]["hooks"].is_object(), "{v}");
    assert_eq!(v["doctor"]["checked"], false);
    assert!(!e.db.exists());
}

/// P26-T09 (F9): `--fix` on a machine with no database words the creation
/// as a creation and counts it as a change; an existing database that was
/// migrated, including an empty schema-v0 file, is still a migration.
#[test]
fn doctor_fix_words_creation() {
    let e = Env::new("doctor-fix-creation");
    let out = e
        .run(&["doctor", "--fix"])
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.starts_with("created the database (schema v16)\n"),
        "{out}"
    );
    assert!(!out.contains("schema migrated"), "{out}");
    assert_eq!(out.lines().last(), Some("1 change applied"), "{out}");

    let out = e
        .run(&["doctor", "--fix"])
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(!out.contains("created the database"), "{out}");
    assert_eq!(out.lines().last(), Some("no changes"), "{out}");

    // A v8 database: still a migration.
    Connection::open(&e.db)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF; \
             DROP INDEX sessions_instance_cwd; \
             CREATE TABLE sessions_v15 (\
               id INTEGER PRIMARY KEY, \
               harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','antigravity','borg1','pi','deepseek-harness','other')), \
               harness_session_id TEXT NOT NULL, \
               start_cwd TEXT, \
               start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
               transcript_path TEXT, \
               harness_pid INTEGER, \
               harness_pid_started TEXT, \
               liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
               liveness_checked_at TEXT, \
               end_reason TEXT, \
               started_at TEXT NOT NULL, \
               ended_at TEXT, \
               last_event_at TEXT, \
               last_fyi_at TEXT, \
               UNIQUE (harness, harness_session_id)\
             ) STRICT; \
             INSERT INTO sessions_v15 SELECT id, harness, harness_session_id, start_cwd, start_source, transcript_path, harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason, started_at, ended_at, last_event_at, last_fyi_at FROM sessions; \
             DROP TABLE sessions; \
             ALTER TABLE sessions_v15 RENAME TO sessions; \
             ALTER TABLE backup_refs DROP COLUMN restore_started_at; \
             DROP INDEX objects_live_locator; \
             DROP INDEX objects_locator_history; \
             DROP INDEX objects_unverified_absent; \
             DROP INDEX objects_live_status; \
             CREATE TABLE objects_v15 (\
               id INTEGER PRIMARY KEY, \
               type TEXT NOT NULL, \
               subtype TEXT, \
               locator_key TEXT NOT NULL, \
               locator_json TEXT NOT NULL, \
               status TEXT NOT NULL CHECK (status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
               orphaned INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)), \
               needs_validation INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)), \
               status_checked_at TEXT NOT NULL, \
               status_reason TEXT NOT NULL, \
               delete_command TEXT, \
               check_command TEXT, \
               check_timeout_ms INTEGER, \
               created_at TEXT NOT NULL, \
               updated_at TEXT NOT NULL, \
               close_verified TEXT CHECK (close_verified IN ('verified','unverified')), \
               close_rule TEXT, \
               close_prior_status TEXT CHECK (close_prior_status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
               close_bypass INTEGER NOT NULL DEFAULT 0 CHECK (close_bypass IN (0,1)), \
               revision INTEGER NOT NULL DEFAULT 0 CHECK (typeof(revision) = 'integer' AND revision >= 0), \
               lifetime INTEGER NOT NULL DEFAULT 0 CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0), \
               validation_reason TEXT CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived')), \
               creation_sha TEXT, \
               repo_common_dir TEXT, \
               creation_proving INTEGER NOT NULL DEFAULT 0 CHECK (creation_proving IN (0,1)), \
               UNIQUE (type, locator_key)\
             ) STRICT; \
             INSERT INTO objects_v15 SELECT id, type, subtype, locator_key, locator_json, status, orphaned, needs_validation, status_checked_at, status_reason, delete_command, check_command, check_timeout_ms, created_at, updated_at, close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, validation_reason, creation_sha, repo_common_dir, creation_proving FROM objects; \
             DROP TABLE objects; \
             ALTER TABLE objects_v15 RENAME TO objects; \
             CREATE INDEX objects_status ON objects(status); \
             CREATE INDEX objects_close_unverified ON objects(status, close_verified, updated_at); \
             CREATE INDEX objects_close_bypass ON objects(close_bypass, updated_at); \
             CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir); \
             PRAGMA foreign_keys = ON; \
             DROP INDEX objects_repo_common_dir; \
             ALTER TABLE objects DROP COLUMN validation_reason; \
             ALTER TABLE objects DROP COLUMN creation_sha; \
             ALTER TABLE objects DROP COLUMN repo_common_dir; \
             ALTER TABLE objects DROP COLUMN creation_proving; \
             DROP INDEX hook_events_delivery_key; \
             ALTER TABLE hook_events DROP COLUMN delivery_key; \
             ALTER TABLE registrations DROP COLUMN lifetime; \
             ALTER TABLE registrations DROP COLUMN last_seen_at; \
             ALTER TABLE registrations DROP COLUMN seen_count; \
             ALTER TABLE objects DROP COLUMN lifetime; \
             ALTER TABLE objects DROP COLUMN revision; \
             DROP INDEX objects_close_unverified; \
             DROP INDEX objects_close_bypass; \
             ALTER TABLE objects DROP COLUMN close_verified; \
             ALTER TABLE objects DROP COLUMN close_rule; \
             ALTER TABLE objects DROP COLUMN close_prior_status; \
             ALTER TABLE objects DROP COLUMN close_bypass; \
             DROP INDEX quarantine_items_state_moved; \
             ALTER TABLE quarantine_items DROP COLUMN size_bytes; \
             PRAGMA user_version = 8;",
        )
        .unwrap();
    let out = e
        .run(&["doctor", "--fix"])
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(out.starts_with("schema migrated (v8 → v16)\n"), "{out}");
    assert!(!out.contains("created the database"), "{out}");

    // An existing empty schema-v0 file: still a migration.
    let e = Env::new("doctor-fix-empty-file");
    std::fs::create_dir_all(e.db.parent().unwrap()).unwrap();
    std::fs::File::create(&e.db).unwrap();
    let out = e
        .run(&["doctor", "--fix"])
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(out.starts_with("schema migrated (v0 → v16)\n"), "{out}");
    assert!(!out.contains("created the database"), "{out}");
}

#[test]
fn report_only_never_creates_or_migrates_and_fix_does() {
    // No database yet: reported, and nothing is created.
    let e = Env::new("doctor-missing");
    e.run(&["doctor"]).success().stdout(contains(format!(
        "no database at {} yet: run 'brot doctor --fix' to create it; hooks record nothing until it exists",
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
            "PRAGMA foreign_keys = OFF; \
             DROP INDEX sessions_instance_cwd; \
             CREATE TABLE sessions_v5 (\
               id INTEGER PRIMARY KEY, \
               harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','other')), \
               harness_session_id TEXT NOT NULL, \
               start_cwd TEXT, \
               start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
               transcript_path TEXT, \
               harness_pid INTEGER, \
               harness_pid_started TEXT, \
               liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
               liveness_checked_at TEXT, \
               end_reason TEXT, \
               started_at TEXT NOT NULL, \
               ended_at TEXT, \
               last_event_at TEXT, \
               last_fyi_at TEXT, \
               UNIQUE (harness, harness_session_id)\
             ) STRICT; \
             INSERT INTO sessions_v5 SELECT id, harness, harness_session_id, start_cwd, start_source, transcript_path, harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason, started_at, ended_at, last_event_at, last_fyi_at FROM sessions; \
             DROP TABLE sessions; \
             ALTER TABLE sessions_v5 RENAME TO sessions; \
             DROP INDEX objects_live_locator; \
             DROP INDEX objects_locator_history; \
             DROP INDEX objects_unverified_absent; \
             DROP INDEX objects_live_status; \
             CREATE TABLE objects_v15 (\
               id INTEGER PRIMARY KEY, \
               type TEXT NOT NULL, \
               subtype TEXT, \
               locator_key TEXT NOT NULL, \
               locator_json TEXT NOT NULL, \
               status TEXT NOT NULL CHECK (status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
               orphaned INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)), \
               needs_validation INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)), \
               status_checked_at TEXT NOT NULL, \
               status_reason TEXT NOT NULL, \
               delete_command TEXT, \
               check_command TEXT, \
               check_timeout_ms INTEGER, \
               created_at TEXT NOT NULL, \
               updated_at TEXT NOT NULL, \
               close_verified TEXT CHECK (close_verified IN ('verified','unverified')), \
               close_rule TEXT, \
               close_prior_status TEXT CHECK (close_prior_status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
               close_bypass INTEGER NOT NULL DEFAULT 0 CHECK (close_bypass IN (0,1)), \
               revision INTEGER NOT NULL DEFAULT 0 CHECK (typeof(revision) = 'integer' AND revision >= 0), \
               lifetime INTEGER NOT NULL DEFAULT 0 CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0), \
               validation_reason TEXT CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived')), \
               creation_sha TEXT, \
               repo_common_dir TEXT, \
               creation_proving INTEGER NOT NULL DEFAULT 0 CHECK (creation_proving IN (0,1)), \
               UNIQUE (type, locator_key)\
             ) STRICT; \
             INSERT INTO objects_v15 SELECT id, type, subtype, locator_key, locator_json, status, orphaned, needs_validation, status_checked_at, status_reason, delete_command, check_command, check_timeout_ms, created_at, updated_at, close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, validation_reason, creation_sha, repo_common_dir, creation_proving FROM objects; \
             DROP TABLE objects; \
             ALTER TABLE objects_v15 RENAME TO objects; \
             CREATE INDEX objects_status ON objects(status); \
             CREATE INDEX objects_close_unverified ON objects(status, close_verified, updated_at); \
             CREATE INDEX objects_close_bypass ON objects(close_bypass, updated_at); \
             CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir); \
             PRAGMA foreign_keys = ON; \
             DROP INDEX objects_repo_common_dir; \
             ALTER TABLE objects DROP COLUMN validation_reason; \
             ALTER TABLE objects DROP COLUMN creation_sha; \
             ALTER TABLE objects DROP COLUMN repo_common_dir; \
             ALTER TABLE objects DROP COLUMN creation_proving; \
             DROP INDEX hook_events_delivery_key; \
             ALTER TABLE hook_events DROP COLUMN delivery_key; \
             ALTER TABLE registrations DROP COLUMN lifetime; \
             ALTER TABLE registrations DROP COLUMN last_seen_at; \
             ALTER TABLE registrations DROP COLUMN seen_count; \
             ALTER TABLE objects DROP COLUMN lifetime; \
             ALTER TABLE objects DROP COLUMN revision; \
             DROP INDEX objects_close_unverified; \
             DROP INDEX objects_close_bypass; \
             ALTER TABLE objects DROP COLUMN close_verified; \
             ALTER TABLE objects DROP COLUMN close_rule; \
             ALTER TABLE objects DROP COLUMN close_prior_status; \
             ALTER TABLE objects DROP COLUMN close_bypass; \
             DROP INDEX quarantine_items_state_moved; \
             ALTER TABLE quarantine_items DROP COLUMN size_bytes; \
             DROP TABLE backup_refs; \
             DROP INDEX action_log_action_id; \
             DROP INDEX quarantine_items_one_live; DROP TABLE clean_claims; \
             ALTER TABLE quarantine_items DROP COLUMN attempt_token; \
             ALTER TABLE quarantine_items DROP COLUMN area_id; \
             ALTER TABLE quarantine_items DROP COLUMN capture_started_at; \
             ALTER TABLE quarantine_items DROP COLUMN verified_at; \
             ALTER TABLE quarantine_items DROP COLUMN destroy_started_at; \
             ALTER TABLE quarantine_items DROP COLUMN restore_started_at; \
             DROP TRIGGER action_log_no_replace; DROP INDEX notes_object_id; \
             DROP INDEX object_links_dst; DROP INDEX quarantine_items_object_id; \
             PRAGMA user_version = 1;",
        )
        .unwrap();
    std::fs::remove_dir_all(data.join("backups")).unwrap();
    std::fs::remove_file(data.join("migrate.lock")).unwrap();
    let (schema, bytes) = (schema_sql(&e.db), std::fs::read(&e.db).unwrap());

    e.run(&["doctor"]).success().stdout(
        "schema behind (v1 → v16); objects were not checked; run 'brot doctor --fix' to migrate\n",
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
        .stdout(contains("schema migrated (v1 → v16)\n").and(contains("no objects in scope")));
    assert_eq!(user_version(&e.db), 16);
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
        predicates::str::starts_with(
            "obj_1  stored=active  computed=active  ok\n\
             obj_2  stored=active  computed=gone  (found missing by doctor)  fix recommended\n\
             hooks per harness (machine-wide; ",
        )
        .and(predicates::str::ends_with(
            "1 change; run 'brot doctor --fix' to apply\n",
        )),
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

/// Every file under `dir` (not following symlinks) with its bytes and mode:
/// a created, removed or changed file shows up.
fn tree(dir: &Path) -> std::collections::BTreeMap<PathBuf, (Vec<u8>, u32)> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let meta = std::fs::symlink_metadata(&p).unwrap();
            let mode = meta.permissions().mode();
            if meta.is_dir() {
                out.insert(p.clone(), (Vec::new(), mode));
                stack.push(p);
            } else {
                out.insert(p.clone(), (std::fs::read(&p).unwrap_or_default(), mode));
            }
        }
    }
    out
}

/// Copy `tests/fixtures/harness-config` under `dir`, with each harness's
/// `{{ROOT}}` placeholder replaced by its copy's path.
fn harness_fixtures(dir: &Path) -> PathBuf {
    fn copy(from: &Path, to: &Path, root: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let dst = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &dst, root);
            } else {
                let text = std::fs::read_to_string(e.path()).unwrap();
                std::fs::write(&dst, text.replace("{{ROOT}}", &root.display().to_string()))
                    .unwrap();
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/harness-config");
    let root = dir.join("harness-config");
    for h in ["claude-code", "codex", "opencode", "pi", "deepseek-harness"] {
        copy(&src.join(h), &root.join(h), &root.join(h));
    }
    // Muse lives at `$XDG_CONFIG_HOME/muse` and `$XDG_DATA_HOME/muse`.
    copy(
        &src.join("muse/config"),
        &root.join("xdg-config/muse"),
        &root,
    );
    copy(&src.join("muse/data"), &root.join("xdg-data/muse"), &root);
    // Antigravity lives at `$HOME/.gemini/config`.
    copy(
        &src.join("antigravity"),
        &dir.join(".gemini/config"),
        &dir.join(".gemini/config"),
    );
    // Borg One lives at `$HOME/.borg1`.
    copy(&src.join("borg1"), &dir.join(".borg1"), &dir.join(".borg1"));
    root
}

/// P04-T05: a report-only `doctor` with the hook sections reads the
/// fixture harness configuration, appends exactly one action row, and
/// leaves every fixture file byte-identical; `--fix` changes none of them
/// either. No network: `PATH` is empty.
#[test]
fn hook_sections_read_harness_config_and_write_nothing() {
    let e = Env::new("doctor-hooks");
    let root = harness_fixtures(&e.dir);
    let (claude, codex, opencode, pi, dsh) = (
        root.join("claude-code"),
        root.join("codex"),
        root.join("opencode"),
        root.join("pi"),
        root.join("deepseek-harness"),
    );
    let (xdg_config, xdg_data) = (root.join("xdg-config"), root.join("xdg-data"));
    let vars: [(&str, &Path); 7] = [
        ("CLAUDE_CONFIG_DIR", &claude),
        ("CODEX_HOME", &codex),
        ("OPENCODE_CONFIG_DIR", &opencode),
        ("PI_CODING_AGENT_DIR", &pi),
        ("DSH_HOME", &dsh),
        ("XDG_CONFIG_HOME", &xdg_config),
        ("XDG_DATA_HOME", &xdg_data),
    ];
    e.run(&["object", "list"]).success();
    Connection::open(&e.db)
        .unwrap()
        .execute_batch(
            "INSERT INTO hook_events (harness, event, outcome, plugin_version, received_at) VALUES \
             ('claude-code', 'session-start', 'ok', '0.4.0', strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour')), \
             ('muse', 'post-tool-use', 'error', NULL, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours'));",
        )
        .unwrap();
    let files = tree(&root);
    let agy_files = tree(&e.dir.join(".gemini/config"));
    let borg1_files = tree(&e.dir.join(".borg1"));
    let before = e.export_tables();

    let out = e
        .run_env(&["doctor", "-o", "json"], &vars)
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let hooks = v["doctor"]["hooks"]["harnesses"].as_array().unwrap();
    let state: Vec<(&str, &str, &str)> = hooks
        .iter()
        .map(|h| {
            (
                h["harness"].as_str().unwrap(),
                h["declaration"].as_str().unwrap(),
                h["trust"].as_str().unwrap_or("-"),
            )
        })
        .collect();
    assert_eq!(
        state,
        [
            ("claude-code", "declared", "trusted"),
            ("codex", "declared", "unknown"),
            ("muse", "declared", "trusted"),
            ("opencode", "declared", "not-applicable"),
            ("antigravity", "declared", "not-applicable"),
            ("borg1", "declared", "not-applicable"),
            ("pi", "declared", "not-applicable"),
            ("deepseek-harness", "declared", "not-applicable"),
        ]
    );
    assert_eq!(hooks[0]["events"], 1);
    assert_eq!(hooks[0]["plugin_version"], "0.4.0");
    assert_eq!(
        hooks[0]["plugin_files_read"], 2,
        "brot's and the other plugin's hooks.json, counted, not named"
    );
    assert!(!String::from_utf8_lossy(&out).contains("lint"));
    assert_eq!(hooks[2]["errors"], 1);
    assert!(
        !String::from_utf8_lossy(&out).contains("fixture-secret-do-not-print"),
        "no file content in the report"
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
    assert_eq!(new.len(), old.len() + 1, "exactly one new action row");
    assert_eq!(new[old.len()]["action"], "doctor");
    assert_eq!(tree(&root), files, "the harness configuration is unchanged");
    assert_eq!(
        tree(&e.dir.join(".gemini/config")),
        agy_files,
        "Antigravity configuration is unchanged"
    );
    assert_eq!(
        tree(&e.dir.join(".borg1")),
        borg1_files,
        "Borg One configuration is unchanged"
    );

    // The table form, and `--fix`: still nothing written to the fixtures.
    e.run_env(&["doctor"], &vars)
        .success()
        .stdout(contains("  claude-code  declared, trusted  last event "));
    e.run_env(&["doctor", "--fix", "--all"], &vars)
        .success()
        .stdout(contains("  note: machine-wide: --object, --type, --session and --all do not apply to this section\n"));
    assert_eq!(tree(&root), files, "--fix changes no harness configuration");
    assert_eq!(
        tree(&e.dir.join(".gemini/config")),
        agy_files,
        "--fix changes no Antigravity configuration"
    );
    assert_eq!(
        tree(&e.dir.join(".borg1")),
        borg1_files,
        "--fix changes no Borg One configuration"
    );
}
