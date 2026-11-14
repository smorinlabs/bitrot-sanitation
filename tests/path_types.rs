//! FR-OBJ-8 against the real filesystem: on a case-insensitive volume a
//! case variant of an existing path names the same object.
mod support;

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
