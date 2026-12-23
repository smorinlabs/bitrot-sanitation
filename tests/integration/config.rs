//! Configuration loading through the built binary (design §13; P03-T05).
use crate::support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;

/// A sandbox: XDG dirs, `BROT_DB`, and cwd all inside one temp dir.
struct Sandbox {
    root: support::TempDirGuard,
}

impl Sandbox {
    fn new(label: &str) -> Self {
        Self {
            root: support::temp_dir(label),
        }
    }

    fn user_config(&self) -> PathBuf {
        self.root.join("config/brot/brot_config.toml")
    }

    fn db(&self) -> PathBuf {
        self.root.join("data/brot/brot.db")
    }

    fn brot(&self, cwd: &Path) -> Command {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(10))
            .current_dir(cwd)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_CONFIG_DIRS", self.root.join("etc"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("BROT_DB", self.db())
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT");
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create dir");
    std::fs::write(path, text).expect("write file");
}

fn envelope(out: &[u8]) -> serde_json::Value {
    serde_json::from_slice(out).unwrap_or_else(|e| {
        panic!(
            "not a JSON envelope ({e}): {}",
            String::from_utf8_lossy(out)
        )
    })
}

#[test]
fn no_config_files_is_fine() {
    let s = Sandbox::new("cfg-none");
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .assert()
        .success();
}

#[test]
fn a_project_file_setting_evaluate_triggers_is_brot203_exit_2() {
    let s = Sandbox::new("cfg-project");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    write(
        &repo.join(".brot/brot_config.toml"),
        "[evaluate]\ntriggers = [\"on-demand\", \"session-start\"]\n",
    );
    let out = s
        .brot(&repo)
        .args(["object", "list", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("evaluate.triggers"), "{message}");
    assert!(message.contains("project"), "{message}");
    assert!(
        !s.db().exists(),
        "a config failure must not open the database"
    );
}

#[test]
fn scheduled_is_rejected_as_not_available_in_v1() {
    let s = Sandbox::new("cfg-scheduled");
    write(&s.user_config(), "[evaluate]\ntriggers = [\"scheduled\"]\n");
    let out = s
        .brot(&s.root)
        .args(["object", "list", "--json"])
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not available in v1")
    );
}

#[test]
fn unknown_keys_and_parse_errors_have_their_codes() {
    let s = Sandbox::new("cfg-codes");
    write(&s.user_config(), "[evaluate]\ntrigers = []\n");
    let out = s
        .brot(&s.root)
        .args(["object", "list", "--json"])
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    assert_eq!(envelope(&out)["error"]["code"], "BROT203");

    write(&s.user_config(), "[evaluate\n");
    let out = s
        .brot(&s.root)
        .args(["object", "list", "--json"])
        .assert()
        .code(2)
        .get_output()
        .stderr
        .clone();
    assert_eq!(envelope(&out)["error"]["code"], "BROT202");
}

#[test]
fn system_files_are_read_and_the_user_file_overrides_them() {
    let s = Sandbox::new("cfg-system");
    // A session with no PID whose transcript was written 2 hours ago: dead
    // under a 1 h window, alive under 100 h (design §10.4).
    s.brot(&s.root)
        .args([
            "object",
            "register",
            "x.txt",
            "--type",
            "file",
            "--session",
            "claude-code:s1",
        ])
        .assert()
        .success();
    let transcript = s.root.join("t.jsonl");
    write(&transcript, "{}\n");
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .expect("open transcript")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 3600))
        .expect("set mtime");
    rusqlite::Connection::open(s.db())
        .expect("open db")
        .execute(
            "UPDATE sessions SET transcript_path = ?1, harness_pid = NULL",
            [transcript.to_str().expect("utf-8 path")],
        )
        .expect("record transcript");
    let liveness = |s: &Sandbox| {
        let out = s
            .brot(&s.root)
            .args(["session", "list", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let v: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        v["sessions"][0]["liveness"]
            .as_str()
            .expect("liveness")
            .to_owned()
    };
    // The system file alone applies: 1 h, so the session is judged dead.
    write(
        &s.root.join("etc/brot/brot_config.toml"),
        "[liveness]\nstale-after = \"1h\"\n",
    );
    write(&s.user_config(), "[liveness]\nstale-after = \"100h\"\n");
    assert_eq!(
        liveness(&s),
        "active",
        "the user file's 100h overrides the system file's 1h"
    );
    std::fs::remove_file(s.user_config()).expect("remove user file");
    assert_eq!(
        liveness(&s),
        "presumed-dead",
        "with the system file alone, 1h applies"
    );
}

#[test]
fn config_flag_and_env_replace_the_user_file() {
    let s = Sandbox::new("cfg-explicit");
    write(&s.user_config(), "[evaluate\n");
    let good = s.root.join("good.toml");
    write(&good, "[evaluate]\ntriggers = [\"on-demand\"]\n");
    s.brot(&s.root)
        .args(["object", "list", "--all", "--config"])
        .arg(&good)
        .assert()
        .success();
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .env("BROT_CONFIG", &good)
        .assert()
        .success();
    let out = s
        .brot(&s.root)
        .args(["object", "list", "--json", "--config"])
        .arg(s.root.join("absent.toml"))
        .assert()
        .code(1)
        .get_output()
        .stderr
        .clone();
    assert_eq!(envelope(&out)["error"]["code"], "BROT104");
}

/// R6: every binary test's working directory sits under a sandbox whose own
/// `.git` ends the project-config walk, so a `.brot/brot_config.toml` at the
/// repository root (this checkout holds `target/`) is never read.
#[test]
fn test_directories_end_the_project_walk_inside_the_sandbox() {
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let walk = support::temp_dir("walk");
    let cwd = support::isolated_cwd();
    for dir in [walk.path(), cwd.as_path()] {
        let root = dir
            .ancestors()
            .find(|d| d.join(".git").exists())
            .expect("a root marker");
        assert!(
            root.starts_with(std::fs::canonicalize(&tmp).expect("tmp")),
            "{} walks up to {}, outside the sandbox",
            dir.display(),
            root.display()
        );
    }
}

/// An empty `BROT_CONFIG=` behaves as unset, for every command.
#[test]
fn an_empty_brot_config_is_unset() {
    let s = Sandbox::new("cfg-empty-env");
    s.brot(&s.root)
        .arg("--version")
        .env("BROT_CONFIG", "")
        .assert()
        .success();
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .env("BROT_CONFIG", "")
        .assert()
        .success();
    // The user file is still read in its place.
    write(&s.user_config(), "[evaluate\n");
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .env("BROT_CONFIG", "")
        .assert()
        .code(2);
}

/// A `BROT_CONFIG` that is not UTF-8 is used as the path it names, exactly
/// as `--config` would use it, never ignored as if unset.
#[cfg(unix)]
#[test]
fn a_non_utf8_brot_config_behaves_like_the_flag() {
    use std::os::unix::ffi::OsStrExt;
    let s = Sandbox::new("cfg-non-utf8");
    let mut raw = s.root.as_os_str().as_bytes().to_vec();
    raw.extend_from_slice(b"/conf-\xff.toml");
    let path = std::ffi::OsStr::from_bytes(&raw);
    let code = |cmd: &mut Command| {
        let out = cmd
            .args(["object", "list", "--all", "--json"])
            .output()
            .expect("run");
        let v: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap_or_default();
        (out.status.code(), v["error"]["code"].clone())
    };
    let by_flag = code(s.brot(&s.root).arg("--config").arg(path));
    let by_env = code(s.brot(&s.root).env("BROT_CONFIG", path));
    assert_eq!(
        by_flag.0,
        Some(1),
        "the flag names a missing file: {by_flag:?}"
    );
    assert_eq!(by_env, by_flag);
}

/// P22-TS01: `[clean] policy` accepts the 5-value spectrum, rejects invalid
/// values (`BROT203`), allows project-layer tightening, and refuses
/// project-layer loosening (`BROT203`, exit 2) without opening the database.
#[test]
fn p22_ts01_clean_policy_parsing_and_layer_safety() {
    let s = Sandbox::new("cfg-clean-policy");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Invalid policy value -> BROT203, exit 2.
    write(&s.user_config(), "[clean]\npolicy = \"reckless\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("clean.policy"),
        "{v}"
    );
    assert!(!s.db().exists());

    // User sets `auto-low-risk`; project trying to loosen to `auto` -> BROT203.
    write(&s.user_config(), "[clean]\npolicy = \"auto-low-risk\"\n");
    write(
        &repo.join(".brot/brot_config.toml"),
        "[clean]\npolicy = \"auto\"\n",
    );
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("clean.policy"),
        "{v}"
    );

    // Project tightening from `auto-low-risk` to `confirm-each` -> allowed.
    write(
        &repo.join(".brot/brot_config.toml"),
        "[clean]\npolicy = \"confirm-each\"\n",
    );
    let out = s
        .brot(&repo)
        .args(["config", "validate", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["effective_policy"], "confirm-each");
    assert!(!s.db().exists(), "config validate must not create a DB");
}

/// P22-TS04: `brot config view [--show-origin]` reports effective policy,
/// layer source, origin path, and safety defaults in table and JSON formats
/// without opening the database.
#[test]
fn p22_ts04_config_view_reports_effective_policy_layer_and_defaults() {
    let s = Sandbox::new("cfg-view");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Defaults only.
    let out = s
        .brot(&repo)
        .args(["config", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["clean"]["policy"], "auto");
    assert_eq!(v["config"]["delete"]["mode"], "quarantine");
    assert_eq!(v["config"]["delete"]["quarantine_retention"], "14d");
    assert_eq!(v["config"]["origins"]["clean.policy"]["layer"], "default");
    assert_eq!(
        v["config"]["origins"]["clean.policy"]["path"],
        serde_json::Value::Null
    );

    // Layered user + project tightening.
    write(&s.user_config(), "[clean]\npolicy = \"auto-low-risk\"\n");
    let project_path = repo.join(".brot/brot_config.toml");
    write(&project_path, "[clean]\npolicy = \"confirm-batch\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "view", "--show-origin", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["clean"]["policy"], "confirm-batch");
    assert_eq!(v["config"]["origins"]["clean.policy"]["layer"], "project");
    assert_eq!(
        v["config"]["origins"]["clean.policy"]["path"],
        project_path.display().to_string()
    );

    let table = s
        .brot(&repo)
        .args(["config", "view", "--show-origin"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let table = String::from_utf8(table).unwrap();
    assert!(
        table.contains("clean.policy = confirm-batch"),
        "missing effective policy: {table}"
    );
    assert!(
        table.contains(&format!("project: {}", project_path.display())),
        "missing origin path: {table}"
    );
    assert!(
        table.contains("delete.mode = quarantine"),
        "missing safety default: {table}"
    );
    assert!(!s.db().exists(), "config view must not create a DB");
}

/// P24-TS02: `[guard] mode` (`off` | `warn` | `block`, default `off`) rejects
/// invalid values (`BROT203`), rejects project-layer weakening (`BROT203`),
/// allows project-layer tightening (`off -> warn -> block`), and surfaces in
/// `brot config view [--show-origin]` and `brot config validate` without
/// opening the database.
#[test]
fn p24_ts02_guard_mode_parsing_layer_safety_and_config_view() {
    let s = Sandbox::new("cfg-guard-mode");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Default is `off`.
    let out = s
        .brot(&repo)
        .args(["config", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["guard"]["mode"], "off");
    assert_eq!(v["config"]["origins"]["guard.mode"]["layer"], "default");
    assert_eq!(
        v["config"]["origins"]["guard.mode"]["path"],
        serde_json::Value::Null
    );

    // Invalid guard mode value -> BROT203, exit 2.
    write(&s.user_config(), "[guard]\nmode = \"strict\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("guard.mode"),
        "{v}"
    );

    // Unknown key in [guard] -> BROT203, exit 2.
    write(&s.user_config(), "[guard]\nunknown_key = true\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    assert_eq!(envelope(&out)["error"]["code"], "BROT203");

    // Project tightening from default `off` -> `warn` is allowed.
    std::fs::remove_file(s.user_config()).unwrap();
    let project_path = repo.join(".brot/brot_config.toml");
    write(&project_path, "[guard]\nmode = \"warn\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "view", "--show-origin", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["guard"]["mode"], "warn");
    assert_eq!(v["config"]["origins"]["guard.mode"]["layer"], "project");
    assert_eq!(
        v["config"]["origins"]["guard.mode"]["path"],
        project_path.display().to_string()
    );

    // User `warn` -> project `block` tightening is allowed.
    write(&s.user_config(), "[guard]\nmode = \"warn\"\n");
    write(&project_path, "[guard]\nmode = \"block\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["effective_guard_mode"], "block");
    assert_eq!(v["guard_mode_layer"], "project");

    // Project weakening (`warn -> off`, `block -> warn`, `block -> off`) -> BROT203.
    for (user_mode, project_mode) in [("warn", "off"), ("block", "warn"), ("block", "off")] {
        write(
            &s.user_config(),
            &format!("[guard]\nmode = \"{user_mode}\"\n"),
        );
        write(
            &project_path,
            &format!("[guard]\nmode = \"{project_mode}\"\n"),
        );
        let out = s
            .brot(&repo)
            .args(["config", "validate", "--json"])
            .assert()
            .code(2)
            .stdout("")
            .get_output()
            .stderr
            .clone();
        let v = envelope(&out);
        assert_eq!(
            v["error"]["code"], "BROT203",
            "user={user_mode} project={project_mode}: {v}"
        );
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("guard.mode"),
            "{v}"
        );
    }

    assert!(!s.db().exists(), "config commands must never create a DB");
}

/// P30-TS01: `[clean] check-pr-merge` (`auto` | `never`, default `auto`)
/// rejects invalid values (`BROT203`), allows project-layer tightening
/// (`auto -> never`), refuses project-layer loosening (`never -> auto`,
/// `BROT203`), and surfaces in `brot config view [--show-origin]` without
/// creating a database.
#[test]
fn p30_ts01_check_pr_merge_config_and_layer_rules() {
    let s = Sandbox::new("cfg-check-pr-merge");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Default is `auto`.
    let out = s
        .brot(&repo)
        .args(["config", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["clean"]["check_pr_merge"], "auto");
    assert_eq!(
        v["config"]["origins"]["clean.check-pr-merge"]["layer"],
        "default"
    );
    assert_eq!(
        v["config"]["origins"]["clean.check-pr-merge"]["path"],
        serde_json::Value::Null
    );

    // Invalid value -> BROT203, exit 2.
    write(&s.user_config(), "[clean]\ncheck-pr-merge = \"always\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("clean.check-pr-merge"),
        "{v}"
    );

    // Project tightening (`auto -> never`) is allowed.
    std::fs::remove_file(s.user_config()).unwrap();
    let project_path = repo.join(".brot/brot_config.toml");
    write(&project_path, "[clean]\ncheck-pr-merge = \"never\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "view", "--show-origin", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["clean"]["check_pr_merge"], "never");
    assert_eq!(
        v["config"]["origins"]["clean.check-pr-merge"]["layer"],
        "project"
    );
    assert_eq!(
        v["config"]["origins"]["clean.check-pr-merge"]["path"],
        project_path.display().to_string()
    );

    let table = s
        .brot(&repo)
        .args(["config", "view", "--show-origin"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let table = String::from_utf8(table).unwrap();
    assert!(
        table.contains("clean.check-pr-merge = never"),
        "missing clean.check-pr-merge in table:\n{table}"
    );

    // Project loosening (`user: never` -> `project: auto`) -> BROT203.
    write(&s.user_config(), "[clean]\ncheck-pr-merge = \"never\"\n");
    write(&project_path, "[clean]\ncheck-pr-merge = \"auto\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203", "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("clean.check-pr-merge"),
        "{v}"
    );

    assert!(!s.db().exists(), "config commands must never create a DB");
}

/// P29-TS01: `delete.auto-purge`, `delete.quarantine-max-size`, and
/// `delete.notify-when-non-tty` defaults, user overrides, `config view`
/// rendering, invalid values, and project-layer `BROT203` refusals without
/// opening the database.
#[test]
fn p29_ts01_delete_auto_purge_and_max_size_config_cli() {
    let s = Sandbox::new("cfg-p29-auto-purge");
    let repo = s.root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    // Defaults only.
    let out = s
        .brot(&repo)
        .args(["config", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["delete"]["auto_purge"], "notify");
    assert_eq!(v["config"]["delete"]["quarantine_max_size"], "10GiB");
    assert_eq!(v["config"]["delete"]["notify_when_non_tty"], false);
    assert_eq!(
        v["config"]["origins"]["delete.auto-purge"]["layer"],
        "default"
    );
    assert_eq!(
        v["config"]["origins"]["delete.quarantine-max-size"]["layer"],
        "default"
    );
    assert_eq!(
        v["config"]["origins"]["delete.notify-when-non-tty"]["layer"],
        "default"
    );

    // User config overrides (`on-write` and legacy alias `background`) show up
    // in both JSON and table output.
    write(
        &s.user_config(),
        "[delete]\nauto-purge = \"background\"\nquarantine-max-size = \"512MiB\"\nnotify-when-non-tty = true\n",
    );
    let out = s
        .brot(&repo)
        .args(["config", "view", "--show-origin", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["delete"]["auto_purge"], "on-write");
    assert_eq!(v["config"]["delete"]["quarantine_max_size"], "512MiB");
    assert_eq!(v["config"]["delete"]["notify_when_non_tty"], true);
    assert_eq!(v["config"]["origins"]["delete.auto-purge"]["layer"], "user");
    assert_eq!(
        v["config"]["origins"]["delete.quarantine-max-size"]["layer"],
        "user"
    );
    assert_eq!(
        v["config"]["origins"]["delete.notify-when-non-tty"]["layer"],
        "user"
    );

    let table = String::from_utf8(
        s.brot(&repo)
            .args(["config", "view", "--show-origin"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(table.contains("delete.auto-purge = on-write"), "{table}");
    assert!(
        table.contains("delete.quarantine-max-size = 512MiB"),
        "{table}"
    );
    assert!(
        table.contains("delete.notify-when-non-tty = true"),
        "{table}"
    );

    // Canonical `on-write` parses identically.
    write(&s.user_config(), "[delete]\nauto-purge = \"on-write\"\n");
    let out = s
        .brot(&repo)
        .args(["config", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["config"]["delete"]["auto_purge"], "on-write");

    // Invalid byte size -> BROT203, exit 2.
    write(
        &s.user_config(),
        "[delete]\nquarantine-max-size = \"10G\"\n",
    );
    let out = s
        .brot(&repo)
        .args(["config", "validate", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let v = envelope(&out);
    assert_eq!(v["error"]["code"], "BROT203", "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("delete.quarantine-max-size"),
        "{v}"
    );

    // Project layer refuses every P29 key with BROT203, exit 2.
    std::fs::remove_file(s.user_config()).unwrap();
    let project_path = repo.join(".brot/brot_config.toml");
    for (key, body) in [
        ("delete.auto-purge", "[delete]\nauto-purge = \"off\"\n"),
        (
            "delete.quarantine-max-size",
            "[delete]\nquarantine-max-size = \"1KiB\"\n",
        ),
        (
            "delete.notify-when-non-tty",
            "[delete]\nnotify-when-non-tty = true\n",
        ),
    ] {
        write(&project_path, body);
        let out = s
            .brot(&repo)
            .args(["config", "validate", "--json"])
            .assert()
            .code(2)
            .stdout("")
            .get_output()
            .stderr
            .clone();
        let v = envelope(&out);
        assert_eq!(v["error"]["code"], "BROT203", "key={key}: {v}");
        assert!(
            v["error"]["message"].as_str().unwrap().contains(key),
            "key={key}: {v}"
        );
    }

    assert!(!s.db().exists(), "config commands must never create a DB");
}
