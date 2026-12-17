//! The P05 command surface through the binary (plan §1.3): `object clean`,
//! `object restore`, `quarantine list|purge` and `doctor --fix
//! --assume-lost` parse. What each one answers is tested by its lane.
use crate::support;

use predicates::str::contains;
use support::brot::Sandbox;

/// Each command line is accepted by the parser: whatever the command then
/// answers in an empty sandbox, it is not a usage error.
#[test]
fn the_new_commands_parse() {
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
        let out = s.cmd(args).output().expect("run brot");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(!stderr.contains("error[BROT201]"), "{args:?}: {stderr}");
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
