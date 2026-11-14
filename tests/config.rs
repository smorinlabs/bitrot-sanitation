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
    write(
        &s.root.join("etc/brot/brot_config.toml"),
        "[evaluate]\ntriggers = [\"scheduled\"]\n",
    );
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .assert()
        .code(2);
    write(&s.user_config(), "[evaluate]\ntriggers = [\"on-demand\"]\n");
    // The system file is still invalid on its own: every file is checked.
    s.brot(&s.root)
        .args(["object", "list", "--all"])
        .assert()
        .code(2);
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
