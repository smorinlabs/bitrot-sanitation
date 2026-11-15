//! P09 (P06 review follow-ups) through the built binary: stderr lines
//! that carry stored values.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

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
    assert_eq!(run["exit"], 127, "{run}");
}
