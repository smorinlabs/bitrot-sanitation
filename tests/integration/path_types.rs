//! FR-OBJ-8 against the real filesystem: on a case-insensitive volume a
//! case variant of an existing path names the same object.
use crate::support;

use std::os::unix::fs::symlink;

use bitrot_sanitation::adapters::{GitCli, SystemFs};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::types::{RawLocator, builtin_registry};

#[test]
fn case_variants_share_a_key_on_case_insensitive_volumes() {
    let dir = support::temp_dir("case");
    std::fs::write(dir.join("probe"), "").unwrap();
    if std::fs::symlink_metadata(dir.join("PROBE")).is_err() {
        eprintln!("skipped: {} is on a case-sensitive volume", dir.display());
        return;
    }
    std::fs::write(dir.join("f.txt"), "").unwrap();
    symlink(dir.join("f.txt"), dir.join("link")).unwrap();

    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    let reg = builtin_registry();
    let key = |input: &str| {
        reg.get("file")
            .unwrap()
            .canonicalize(&RawLocator::new(input, &dir), &ports)
            .unwrap()
            .key
    };
    let d = dir.display();
    assert_eq!(key("F.TXT"), format!("file:{d}/f.txt"));
    assert_eq!(key("f.txt"), format!("file:{d}/f.txt"));
    assert_eq!(key("LINK"), format!("file:{d}/link"));
    assert_eq!(key("New.txt"), format!("file:{d}/New.txt"));
}

#[test]
fn a_path_under_a_non_searchable_parent_still_registers() {
    use std::os::unix::fs::PermissionsExt;
    let dir = support::temp_dir("locked");
    let locked = dir.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("f.txt"), "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let probe = std::fs::symlink_metadata(locked.join("f.txt"));
    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    let got = builtin_registry()
        .get("file")
        .unwrap()
        .canonicalize(&RawLocator::new("locked/f.txt", &dir), &ports)
        .map(|l| l.key);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if probe.is_ok() {
        eprintln!("skipped: permissions are not enforced here (running as root?)");
        return;
    }
    assert_eq!(got.unwrap(), format!("file:{}/locked/f.txt", dir.display()));
}

/// Register `typed` in a fresh directory holding `stored`, when the volume
/// says the two spellings name one file; `None` (skipped) otherwise.
fn key_for_variant(label: &str, stored: &str, typed: &str) -> Option<(String, String)> {
    let dir = support::temp_dir(label);
    std::fs::write(dir.join(stored), "").expect("write the stored name");
    if std::fs::symlink_metadata(dir.join(typed)).is_err() {
        eprintln!(
            "skipped: {} does not treat {stored:?} and {typed:?} as one name",
            dir.display()
        );
        return None;
    }
    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    let key = builtin_registry()
        .get("file")
        .and_then(|t| t.canonicalize(&RawLocator::new(typed, &dir), &ports))
        .expect("canonicalize")
        .key;
    Some((key, format!("file:{}/{stored}", dir.display())))
}

#[test]
fn folding_beyond_lowercase_shares_a_key() {
    if let Some((got, want)) = key_for_variant("fold", "straße.txt", "STRASSE.TXT") {
        assert_eq!(got, want);
    }
}

#[test]
fn normalization_variants_share_a_key() {
    if let Some((got, want)) = key_for_variant("nfd", "caf\u{e9}.txt", "cafe\u{301}.txt") {
        assert_eq!(got, want);
    }
}
