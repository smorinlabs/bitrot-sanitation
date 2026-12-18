//! P05-TS01 (design §6.3) for `file` and `directory`: C1 to C5, C7, C8 and
//! C9 against the recording fakes, in every delete mode, in the central
//! area and in a beside-item area on another volume.

use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::model::ConditionKind;
use bitrot_sanitation_core::types::contract::{
    CleanCase, ContractWorld, Post, TypeFixtures, assert_object_type_contract,
};
use bitrot_sanitation_core::types::{PathType, RawLocator};

fn raw(p: &str) -> RawLocator {
    RawLocator::new(p, "/w")
}

fn file_world() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.write("/w/f.txt", b"hello");
    w.fs.symlink("/w/link", "/w/f.txt");
    w
}

fn dir_world() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir("/w/job/empty").dir("/w/job/sub");
    w.fs.write("/w/job/a", b"a").write("/w/job/sub/b", b"bb");
    w.fs.symlink("/w/job/sub/l", "../a");
    w
}

/// `/v` is another volume than `/db`: the beside-item area.
fn other_volume_world() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.volume("/v", 7);
    w.fs.dir("/v/job/d").write("/v/job/d/x", b"x");
    w.fs.write("/v/f", b"f");
    w
}

fn case(label: &'static str, world: fn() -> ContractWorld, p: &str, mode: DeleteMode) -> CleanCase {
    CleanCase {
        label,
        world,
        raw: raw(p),
        mode,
        cleared: Vec::new(),
        post: Post::Gone,
        commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
    }
}

#[test]
fn file_meets_the_object_type_contract() {
    assert_object_type_contract(
        "file",
        || PathType::FILE,
        &TypeFixtures {
            world: file_world,
            raws: vec![
                raw("/w/f.txt"),
                raw("f.txt"),
                raw("/w/missing"),
                raw("/w/link"),
            ],
            references: vec![(ConditionKind::PathAbsent, "/w/f.txt".to_owned())],
            cleans: vec![
                case("quarantine", file_world, "/w/f.txt", DeleteMode::Quarantine),
                case("hard", file_world, "/w/f.txt", DeleteMode::Hard),
                case("trash", file_world, "/w/f.txt", DeleteMode::Trash),
                case(
                    "a symlink, quarantined as the link",
                    file_world,
                    "/w/link",
                    DeleteMode::Quarantine,
                ),
                case("a symlink, hard", file_world, "/w/link", DeleteMode::Hard),
                case(
                    "beside-item quarantine",
                    other_volume_world,
                    "/v/f",
                    DeleteMode::Quarantine,
                ),
                case(
                    "beside-item hard",
                    other_volume_world,
                    "/v/f",
                    DeleteMode::Hard,
                ),
            ],
        },
    );
}

#[test]
fn directory_meets_the_object_type_contract() {
    assert_object_type_contract(
        "directory",
        || PathType::DIRECTORY,
        &TypeFixtures {
            world: dir_world,
            raws: vec![raw("/w/job"), raw("job/sub/.."), raw("/w/gone")],
            references: vec![(ConditionKind::PathAbsent, "/w/job".to_owned())],
            cleans: vec![
                case("quarantine", dir_world, "/w/job", DeleteMode::Quarantine),
                case("hard", dir_world, "/w/job", DeleteMode::Hard),
                case("trash", dir_world, "/w/job", DeleteMode::Trash),
                case(
                    "beside-item quarantine",
                    other_volume_world,
                    "/v/job",
                    DeleteMode::Quarantine,
                ),
                case(
                    "beside-item hard",
                    other_volume_world,
                    "/v/job",
                    DeleteMode::Hard,
                ),
            ],
        },
    );
}
