//! The P05 command surface through the binary (plan §1.3): `object clean`,
//! `object restore`, `quarantine list|purge` and `doctor --fix
//! --assume-lost` parse, and answer "not built" until the lanes build them.
mod support;

use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use support::brot::Sandbox;

const NOT_BUILT: &str = "is not built yet (P05)";

#[test]
fn the_new_commands_parse_and_answer_not_built() {
    let s = Sandbox::new("p05-surface");
    for args in [
        &["object", "clean", "obj_1"][..],
        &[
            "object",
            "clean",
            "obj_1",
            "obj_2",
            "--mode",
            "hard",
            "--yes",
            "--fail-fast",
        ],
        &[
            "object",
            "clean",
            "obj_1",
            "--force-agent",
            "--override",
            "BROT504:no-check",
            "--reason",
            "done",
        ],
        &["object", "restore", "obj_1"],
        &["quarantine", "list"],
        &["quarantine", "purge", "--older-than", "3d", "--yes"],
        &["quarantine", "purge", "obj_1", "--dry-run"],
        &[
            "doctor",
            "--fix",
            "--assume-lost",
            "obj_1",
            "--reason",
            "volume gone",
        ],
    ] {
        s.cmd(args)
            .assert()
            .code(1)
            .stderr(contains("error[BROT000]").and(contains(NOT_BUILT)));
    }
}

/// A dry run never creates a database (design §9.3); with none, nothing
/// is registered.
#[test]
fn a_dry_run_creates_nothing() {
    let s = Sandbox::new("p05-dry-run");
    s.cmd(&["object", "clean", "obj_1", "--dry-run"])
        .assert()
        .code(3)
        .stderr(contains("error[BROT301]"));
    assert!(!s.db.exists() && !s.db.parent().unwrap().exists());
}

#[test]
fn bad_p05_flags_are_usage_errors() {
    let s = Sandbox::new("p05-usage");
    for args in [
        &["object", "clean"][..],
        &["object", "clean", "obj_1", "--override", "BROT504:nope"],
        &["object", "clean", "obj_1", "--force", "--force-agent"],
        &["object", "clean", "obj_1", "--mode", "shred"],
        &["doctor", "--assume-lost", "obj_1", "--reason", "x"],
        &["doctor", "--fix", "--assume-lost", "obj_1"],
        &["quarantine", "purge", "--older-than", "soon"],
    ] {
        s.cmd(args)
            .assert()
            .code(2)
            .stderr(contains("error[BROT201]"));
    }
}
