//! P06 review F1: the line `object clean` prints for a cloud object, when
//! pasted into a real shell, runs exactly the stored argument vector. Each
//! case registers a delete command `[STUB, <arg>]`, takes the printed line,
//! runs it through `/bin/sh`, `/bin/bash` (history expansion on) and, on
//! macOS or when present, `/bin/zsh`, and compares what the stub received.
//! An argument no single line can carry (any character outside printable
//! ASCII, 0x20 to 0x7E)
//! gets no paste line, only a pointer to `-o json`, whose array stays exact.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;

struct Env {
    dir: support::TempDirGuard,
    db: PathBuf,
    stub: String,
    out: PathBuf,
}

impl Env {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = support::temp_dir("paste");
        let out = dir.join("received");
        let stub = dir.join("stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done > '{}'\n",
                out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Files a glob could match, as in the review.
        for f in ["src", "doc", "aXb", "crYhere", "x1"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        Self {
            db: dir.join("data/brot/brot.db"),
            stub: stub.to_str().unwrap().to_owned(),
            out,
            dir,
        }
    }

    fn brot(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(30))
            .current_dir(support::isolated_cwd())
            .env("BROT_DB", &self.db)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .envs(support::config_env())
            .env("BROT_SESSION", "claude-code:S1")
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG");
        for key in &support::SESSION_ENV[1..] {
            cmd.env_remove(key);
        }
        let out = cmd.args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        out
    }

    /// Register `obj_<n>` with delete command `[stub, arg]`; return the
    /// table output of `object clean`.
    fn clean(&self, n: usize, arg: &str) -> String {
        let delete = serde_json::to_string(&[self.stub.as_str(), arg]).unwrap();
        let locator = format!("gcp/p/r/t/x{n}");
        self.brot(&[
            "object",
            "register",
            &locator,
            "--type",
            "cloud",
            "--delete-command",
            &delete,
        ]);
        String::from_utf8(self.brot(&["object", "clean", &format!("obj_{n}")]).stdout).unwrap()
    }

    fn received(&self) -> Vec<String> {
        let bytes = std::fs::read(&self.out).unwrap_or_default();
        let _ = std::fs::remove_file(&self.out);
        bytes
            .split(|b| *b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect::<Vec<_>>()
            .split_last()
            .map(|(_, rest)| rest.to_vec())
            .unwrap_or_default()
    }
}

/// The shells every case runs through: (name, program, arguments, whether
/// the line goes on stdin after a first command, for history expansion).
fn shells() -> Vec<(&'static str, &'static str, Vec<&'static str>, bool)> {
    for required in ["/bin/sh", "/bin/bash"] {
        assert!(Path::new(required).exists(), "{required} is required");
    }
    let mut v = vec![
        ("sh", "/bin/sh", vec!["-c"], false),
        (
            "bash",
            "/bin/bash",
            vec!["--norc", "--noprofile", "-c"],
            false,
        ),
        // Interactive, so `!!` would expand from the history; `+m` disables
        // job-control `tcsetpgrp` so non-foreground PTY runners never hang on SIGTTOU.
        (
            "bash -i",
            "/bin/bash",
            vec!["--norc", "--noprofile", "+m", "-i"],
            true,
        ),
    ];
    let zsh = Path::new("/bin/zsh").exists();
    assert!(
        zsh || !cfg!(target_os = "macos"),
        "/bin/zsh is required on macOS"
    );
    if zsh {
        v.push(("zsh", "/bin/zsh", vec!["-f", "-c"], false));
        // `+Z` disables ZLE and `+m` disables job control while keeping `-i` (`BANG_HIST`),
        // preventing `/dev/tty` SIGTTIN/SIGTTOU stalls in non-foreground PTY runners.
        v.push(("zsh -i", "/bin/zsh", vec!["-f", "-i", "+Z", "+m"], true));
    }
    v
}

fn run_line(dir: &Path, program: &str, args: &[&str], stdin: bool, line: &str) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if stdin {
        use std::io::Write;
        cmd.stdin(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("true\n{line}\nexit\n").as_bytes())
            .unwrap();
        child.wait().unwrap();
    } else {
        cmd.arg(line).stdin(Stdio::null()).status().unwrap();
    }
}

const PASTEABLE: &[&str] = &[
    "svc{a,b}",
    "x{1..3}",
    "!!",
    "~",
    "~root/x",
    "=ls",
    "",
    "it's",
    "$HOME",
    "`id`",
    "a b",
    "*",
    "?",
    "x[1]",
    "a;b|c&d",
    "^x",
    "%1",
    "#c",
    "plain-1.2_3:4,5@6%7+8/9",
];

#[test]
fn every_printed_line_runs_the_stored_argv_in_every_shell() {
    let env = Env::new();
    let shells = shells();
    for (n, arg) in PASTEABLE.iter().enumerate() {
        let out = env.clean(n + 1, arg);
        let line = out.lines().nth(4).unwrap();
        let line = line
            .strip_prefix("  run: ")
            .unwrap_or_else(|| panic!("{out}"));
        for (name, program, args, stdin) in &shells {
            run_line(&env.dir, program, args, *stdin, line);
            assert_eq!(
                env.received(),
                vec![(*arg).to_owned()],
                "{name}: stored {arg:?}, printed {line:?}"
            );
        }
    }
}

#[test]
fn an_argument_no_line_can_carry_gets_no_paste_line() {
    let env = Env::new();
    let cases = [
        "\u{1}\u{1}\u{1}",
        "a\u{1b}b",
        "cr\rhere",
        "line1\nline2",
        "tab\there",
        "rtl\u{202e}x",
        "zw\u{200b}x",
        "ls\u{2028}x",
        "bom\u{feff}x",
        // Round 2: any character outside printable ASCII, whatever the
        // locale (N2, N3, the F14 additions).
        "ünïcode",
        "soft\u{ad}hyphen",
        "hangul\u{3164}filler",
        "tag\u{e0041}x",
        "vs\u{fe0f}x",
        "del\u{7f}x",
        "iso\u{2066}x",
    ];
    for (n, arg) in cases.iter().enumerate() {
        let id = format!("obj_{}", n + 1);
        let out = env.clean(n + 1, arg);
        let (head, rest) =
            out.split_at(out.find("  set by: agent, session ses_1, at ").unwrap_or(0));
        assert!(
            rest.ends_with(&format!("\n  then: brot object mark-cleaned {id}\n")),
            "{out}"
        );
        assert_eq!(
            head,
            format!(
                "{id} printed\n  mode: not applicable\n  policy: auto\n  risk: low\n  run: cannot be shown on one line \
                 (an argument holds a character outside printable ASCII); the exact argument \
                 vector is `argv` in -o json\n"
            ),
            "{arg:?}"
        );
        assert!(!out.chars().any(|c| c.is_control() && c != '\n'));
        let json: serde_json::Value =
            serde_json::from_slice(&env.brot(&["object", "clean", &id, "-o", "json"]).stdout)
                .unwrap();
        let effect = &json["clean"]["objects"][0]["plan"]["effects"][0];
        assert_eq!(effect["argv"][1], *arg, "exact in JSON");
        assert_eq!(effect["command"], serde_json::Value::Null);
    }
}
