//! Configuration loading through the built binary (design §13; P03-T05).
mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;

/// A sandbox: XDG dirs, `BROT_DB`, and cwd all inside one temp dir.
struct Sandbox {
    root: PathBuf,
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
    for dir in [support::temp_dir("walk"), support::isolated_cwd()] {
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
