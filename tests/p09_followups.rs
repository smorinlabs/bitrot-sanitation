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
