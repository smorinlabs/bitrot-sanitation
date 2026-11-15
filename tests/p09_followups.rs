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
