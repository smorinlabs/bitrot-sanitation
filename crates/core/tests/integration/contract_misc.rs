//! P05-TS01 (design §6.3) for `custom` and `cloud`, the two types the
//! foundation builds in full.

use bitrot_sanitation_core::clean::RefusalKey;
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::model::ConditionKind;
use bitrot_sanitation_core::types::contract::{
    CleanCase, ContractWorld, Post, TypeFixtures, assert_object_type_contract,
};
use bitrot_sanitation_core::types::{CloudType, CustomType, RawLocator};

fn custom(value: &str) -> RawLocator {
    let mut raw = RawLocator::new(value, "/w");
    raw.subtype = Some("ticket".to_owned());
    raw
}

/// `no-check` is the only refusal; cleared, the clean is a `MarkOnly`
/// that changes nothing (C7, C9).
#[test]
fn custom_meets_the_object_type_contract() {
    assert_object_type_contract(
        "custom",
        || CustomType,
        &TypeFixtures {
            world: ContractWorld::default,
            raws: vec![custom("JIRA-1"), custom("a b/c")],
            references: Vec::new(),
            cleans: vec![CleanCase {
                label: "no-check cleared",
                world: ContractWorld::default,
                raw: custom("JIRA-1"),
                mode: DeleteMode::Quarantine,
                cleared: vec![RefusalKey::NoCheck],
                post: Post::Unchanged,
                commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
            }],
        },
    );
}

/// No check; the plan only prints the stored delete command (design §11),
/// takes no claim and changes nothing.
#[test]
fn cloud_meets_the_object_type_contract() {
    let raw = || RawLocator::new("gcp/proj/us-central1/run.service/api", "/w");
    assert_object_type_contract(
        "cloud",
        || CloudType,
        &TypeFixtures {
            world: ContractWorld::default,
            raws: vec![
                raw(),
                RawLocator::new("aws/1234/eu-west-1/s3/bucket/a/b", "/w"),
            ],
            references: vec![(
                ConditionKind::CloudGone,
                "gcp/proj/us-central1/run.service/api".to_owned(),
            )],
            cleans: vec![CleanCase {
                label: "print only",
                world: ContractWorld::default,
                raw: raw(),
                mode: DeleteMode::Quarantine,
                cleared: Vec::new(),
                post: Post::Unchanged,
                commands: bitrot_sanitation_core::model::ObjectCommands {
                    delete_command: Some(
                        r#"["gcloud","run","services","delete","api"]"#.to_owned(),
                    ),
                    ..bitrot_sanitation_core::model::ObjectCommands::NONE
                },
            }],
        },
    );
}
