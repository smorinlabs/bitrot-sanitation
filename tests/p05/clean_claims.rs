//! P05-TS24 on `SqliteStore`: random clean, release, recovery and crash
//! sequences keep a `clean_claims` row exactly while its object is
//! `cleaning`, and a claim group gains and loses its rows in one
//! transaction. The same checker runs on `InMemoryStore` in core.
use crate::support;

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::clean::End;
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
use bitrot_sanitation_core::model::Source;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{ClaimOp, HostFacts, RegisterRequest, Services};
use bitrot_sanitation_core::types::{RawLocator, builtin_registry};
use proptest::prelude::*;

const N: usize = 4;

fn op() -> impl Strategy<Value = ClaimOp> {
    let members = proptest::collection::vec(0..N, 0..3);
    let end = prop_oneof![
        Just(End::Cleaned),
        Just(End::Quarantined),
        Just(End::Purged)
    ];
    prop_oneof![
        (0..N, members.clone(), any::<bool>()).prop_map(|(leader, members, quarantine)| {
            ClaimOp::Claim {
                leader,
                members,
                quarantine,
            }
        }),
        (0..N, members).prop_map(|(leader, members)| ClaimOp::CrashInClaim { leader, members }),
        (0..N).prop_map(|leader| ClaimOp::Verify { leader }),
        (0..N, end).prop_map(|(leader, end)| ClaimOp::Finish { leader, end }),
        (0..N).prop_map(|leader| ClaimOp::Release { leader }),
        (0..N).prop_map(|leader| ClaimOp::Recover { leader }),
        (0..N).prop_map(|object| ClaimOp::Revive { object }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn claim_rows_track_cleaning_on_sqlite(ops in proptest::collection::vec(op(), 1..30)) {
        let db = support::fresh_migrated_db("claims");
        let store = SqliteStore::open(&db).expect("open");
        let fs = FakeFs::new();
        fs.dir("/w");
        let git = FakeGit::new();
        let clock = FixedClock::default_start();
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.5.0".to_owned(),
        };
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let who = Caller { session: None, source: Source::Human };
        let ids: Vec<_> = (0..N)
            .map(|k| {
                svc.register(
                    &who,
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(format!("o{k}"), "/w"),
                        origin: "argv:test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .expect("register")
                .object
                .id
            })
            .collect();
        svc.assert_claim_sequence(&ids, &ops);
    }
}
