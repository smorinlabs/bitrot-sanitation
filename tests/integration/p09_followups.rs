//! P09 (P06 review follow-ups) through the built binary: stderr lines
//! that carry stored values.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use support::brot::Sandbox;

/// P09-T03 (P06 review F8 on stderr): a `BROT503` message that carries a
/// stored locator with a newline and an escape sequence is one `error`
/// line plus its `hint` line; the newline and ESC are shown as `?`.
#[test]
fn an_error_line_on_stderr_replaces_a_stored_newline_and_escape() {
    let s = Sandbox::new("p09-stderr");
    let path = s.dir.join("a\nerror[BROT000]: forged\u{1b}[2Jb");
    std::fs::write(&path, "x").unwrap();
    s.cmd(&[
        "object",
        "register",
        path.to_str().unwrap(),
        "--type",
        "file",
    ])
    .assert()
    .success();
    let out = s
        .cmd(&["object", "mark-cleaned", "obj_1"])
        .assert()
        .code(5)
        .get_output()
        .clone();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(!err.chars().any(|c| c.is_control() && c != '\n'), "{err:?}");
    assert!(err.contains("a?error[BROT000]: forged?[2Jb"), "{err:?}");
    assert!(
        err.lines()
            .all(|l| l.starts_with("error[BROT503]") || l.starts_with("hint: ")),
        "{err:?}"
    );
}

/// P09-T09: after `db import` the object's source label reads `imported
/// by <importer>`, consistent with `set by: imported by …`, and never the
/// imported registration row's own trust (here edited to `human`).
#[test]
fn an_imported_object_is_labelled_imported_by_its_importer() {
    let s = Sandbox::new("p09-import-label");
    let file = s.dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let agent = |args: &[&str], db: &std::path::Path| {
        let mut c = s.cmd(args);
        c.env("BROT_DB", db).env("CLAUDE_CODE_SESSION_ID", "s-1");
        c.assert().success().get_output().stdout.clone()
    };
    agent(
        &[
            "object",
            "register",
            file.to_str().unwrap(),
            "--type",
            "file",
        ],
        &s.db,
    );
    let export = s.dir.join("export.json");
    agent(
        &["db", "export", "--output-file", export.to_str().unwrap()],
        &s.db,
    );
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&export).unwrap()).unwrap();
    for row in doc["tables"]["registrations"].as_array_mut().unwrap() {
        row["source"] = serde_json::json!("human");
    }
    std::fs::write(&export, serde_json::to_vec(&doc).unwrap()).unwrap();
    let other = s.dir.join("other").join("brot.db");
    agent(
        &["db", "import", "--file", export.to_str().unwrap()],
        &other,
    );
    let list = String::from_utf8(agent(&["object", "list", "--all"], &other)).unwrap();
    assert!(
        list.contains("(imported by agent, session ses_1, at "),
        "{list}"
    );
    assert!(!list.contains("human"), "{list}");
    let json: serde_json::Value =
        serde_json::from_slice(&agent(&["object", "view", "obj_1", "--json"], &other)).unwrap();
    assert_eq!(json["object"]["trust"], serde_json::Value::Null);
    assert_eq!(json["object"]["imported_by"]["trust"], "agent");
}

/// Register `gcp/p/r/t/x` as an agent with a delete command, then write a
/// check command into the database file with no `update` action: brot
/// refuses to run it ("not recorded", P06 review round 2, F3).
fn cloud_with_unrecorded_check(s: &Sandbox) {
    let mut c = s.cmd(&[
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        r#"["/bin/echo","delete"]"#,
    ]);
    c.env("CLAUDE_CODE_SESSION_ID", "s-1").assert().success();
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    conn.execute(
        "UPDATE objects SET check_command = '[\"/usr/bin/false\"]' WHERE id = 1",
        [],
    )
    .unwrap();
}

/// P09-T07: `doctor --fix` and `object mark-cleaned` say on screen that a
/// check command was refused, and why, instead of only `ok` and
/// `[not verifiable]`.
#[test]
fn a_refused_check_command_is_reported_on_screen() {
    let s = Sandbox::new("p09-refused");
    cloud_with_unrecorded_check(&s);
    let out = s
        .cmd(&["doctor", "--fix", "--object", "obj_1"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doctor = String::from_utf8(out).unwrap();
    assert!(
        doctor.contains("  note: its check command was refused: the check command of obj_1 was not set through brot on this machine"),
        "{doctor}"
    );
    let out = s
        .cmd(&["object", "mark-cleaned", "obj_1"])
        .env("CLAUDE_CODE_SESSION_ID", "s-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let marked = String::from_utf8(out).unwrap();
    assert!(marked.contains("[not verifiable]"), "{marked}");
    assert!(
        marked.contains("  note: its check command was refused: the check command of obj_1 was not set through brot on this machine"),
        "{marked}"
    );
}

/// P09-T04 (decision): a check command runs with its working directory
/// fixed to `/`, so a relative script argument never resolves against the
/// caller's directory. Here `./check.sh` in the caller's directory would
/// exit 1 ("gone"); from `/` it is not found, so the result is unknown,
/// and the `check-run` row records `cwd: "/"`.
#[test]
fn a_check_command_runs_in_the_root_directory() {
    let s = Sandbox::new("p09-cwd");
    let caller_dir = s.dir.join("caller");
    std::fs::create_dir_all(&caller_dir).unwrap();
    std::fs::write(caller_dir.join("check.sh"), "exit 1\n").unwrap();
    let mut c = s.cmd(&[
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        r#"["/bin/echo","delete"]"#,
    ]);
    c.env("CLAUDE_CODE_SESSION_ID", "s-1").assert().success();
    support::set_check_as_human(&s.db, 1, r#"["/bin/sh","./check.sh"]"#);
    let out = s
        .cmd_in(Some(&caller_dir))
        .args(["object", "mark-cleaned", "obj_1", "--json"])
        .env("CLAUDE_CODE_SESSION_ID", "s-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(doc["verified"], "unverifiable", "{doc}");
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    let detail: String = conn
        .query_row(
            "SELECT detail FROM action_log WHERE action = 'check-run'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let run: serde_json::Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(run["cwd"], "/", "{run}");
    // The script is not found from `/`. The shell's status for that differs
    // (127 from macOS's sh, 2 from dash, Linux's /bin/sh); what matters is
    // that it is not 1 ("gone") and the answer is unknown.
    assert_ne!(run["exit"], 1, "{run}");
    assert_eq!(run["result"], "unknown", "{run}");
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

/// P09-T01 (P06 review F13): the database, its `-wal` and `-shm` files,
/// the migration backup, an export file and a prune's export backup are
/// created with mode 0600: they hold every check command's argument vector
/// and its bounded output.
#[test]
fn the_database_its_backups_and_exports_are_private() {
    let s = Sandbox::new("p09-modes");
    let file = s.dir.join("gone.txt");
    let agent = |args: &[&str]| {
        let mut c = s.cmd(args);
        c.env("CLAUDE_CODE_SESSION_ID", "s-1").assert().success();
    };
    agent(&[
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ]);
    agent(&["object", "mark-cleaned", "obj_1"]);
    // An open connection keeps `-wal` and `-shm` in place to look at.
    let conn = rusqlite::Connection::open(&s.db).unwrap();
    conn.query_row("SELECT count(*) FROM objects", [], |r| r.get::<_, i64>(0))
        .unwrap();
    let side = |suffix: &str| {
        let mut p = s.db.as_os_str().to_owned();
        p.push(suffix);
        std::path::PathBuf::from(p)
    };
    for path in [s.db.clone(), side("-wal"), side("-shm")] {
        assert_eq!(mode(&path), 0o600, "{}", path.display());
    }
    drop(conn);
    let export = s.dir.join("export.json");
    agent(&["db", "export", "--output-file", export.to_str().unwrap()]);
    agent(&["db", "prune", "--cleaned-before", "2999-01-01", "--yes"]);
    let backups = support::files_in(&s.db.parent().unwrap().join("backups"));
    assert!(
        backups
            .iter()
            .any(|b| b.to_string_lossy().contains("brot-v0-"))
            && backups
                .iter()
                .any(|b| b.to_string_lossy().contains("brot-export-")),
        "{backups:?}"
    );
    for path in backups.iter().chain([&export]) {
        assert_eq!(mode(path), 0o600, "{}", path.display());
    }
}

/// P09-T10 through the binary: a cloud object wrongly marked `gone` gets
/// out. `object clean` refuses it and names `object mark-cleaned`;
/// `mark-cleaned` runs the check command, which says it exists, so the
/// object is active again (`BROT503`, exit 5, pointing to `object clean`);
/// `object clean` then prints its plan.
#[test]
fn a_cloud_object_wrongly_marked_gone_gets_out() {
    let s = Sandbox::new("p09-gone");
    let mut c = s.cmd(&[
        "object",
        "register",
        "gcp/p/r/t/x",
        "--type",
        "cloud",
        "--delete-command",
        r#"["/bin/echo","delete"]"#,
    ]);
    c.env("CLAUDE_CODE_SESSION_ID", "s-1").assert().success();
    support::set_check_as_human(&s.db, 1, r#"["/usr/bin/true"]"#);
    rusqlite::Connection::open(&s.db)
        .unwrap()
        .execute("UPDATE objects SET status = 'gone' WHERE id = 1", [])
        .unwrap();
    let stderr = |args: &[&str], code: i32| {
        let out = s.cmd(args).assert().code(code).get_output().clone();
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (_, err) = stderr(&["object", "clean", "obj_1"], 5);
    assert!(err.contains("obj_1 is gone"), "{err}");
    assert!(
        err.contains("hint: if it still exists, run 'brot object mark-cleaned obj_1'"),
        "{err}"
    );
    // An agent's revival: one by an unattributed caller (stdin not a
    // terminal, no session) would also set needs_validation (P09 review m4).
    let out = s
        .cmd(&["object", "mark-cleaned", "obj_1"])
        .env("CLAUDE_CODE_SESSION_ID", "s-1")
        .assert()
        .code(5)
        .get_output()
        .clone();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("it is active again"), "{err}");
    assert!(err.contains("brot object clean obj_1"), "{err}");
    let (out, _) = stderr(&["object", "clean", "obj_1"], 0);
    assert!(out.contains("run: /bin/echo delete"), "{out}");
}

/// P09 review M1: an existing database is never opened for writing just to
/// make sure it exists. A database left mode 0400 is still listed, as in
/// v0.6.0, and a new one is still created 0600.
#[test]
fn a_database_behind_a_dangling_symlink_is_created_private() {
    let s = Sandbox::new("p09-dangling");
    let real = s.dir.join("real.db");
    let link = s.dir.join("link.db");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    s.cmd(&["doctor", "--fix"])
        .env("BROT_DB", &link)
        .assert()
        .success();
    assert_eq!(mode(&real), 0o600);
}

#[test]
fn a_read_only_database_is_still_listed() {
    use std::os::unix::fs::PermissionsExt;
    let s = Sandbox::new("p09-readonly");
    let file = s.dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    s.cmd(&[
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ])
    .assert()
    .success();
    assert_eq!(mode(&s.db), 0o600);
    std::fs::set_permissions(&s.db, std::fs::Permissions::from_mode(0o400)).unwrap();
    let out = s
        .cmd(&["object", "list", "--all"])
        .assert()
        .success()
        .get_output()
        .clone();
    std::fs::set_permissions(&s.db, std::fs::Permissions::from_mode(0o600)).unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("obj_1"), "{stdout}");
}
