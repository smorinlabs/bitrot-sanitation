//! Integration-side store contract cases (ADR-0001 §3.2): hook dispatcher
//! delivery-key rollback/retry parity and `doctor_hooks` sections over any
//! [`Store`] implementation (`InMemoryStore` and `SqliteStore`).

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::ErrorCode;
use crate::harness_config::{
    Declaration, FakeHarnessConfig, HookConfig, HookSource, SourceScope, Trust,
};
use crate::hook::dispatch::{Applied, HookDispatcher, HookRequest, handle};
use crate::hook::{HookEnv, HookEvent, IgnoreReason};
use crate::model::{Harness, HookEventRow, HookOutcome};
use crate::service::sections_for_store;
use crate::store::{Store, StoreResult, StoreTx, read, write};

/// Run integration-side store contract cases against stores produced by `make`.
///
/// # Panics
/// On the first contract violation.
pub fn assert_integration_store_contract<S: Store>(make: impl Fn() -> S) {
    v13_failed_dispatcher_retry_with_same_delivery_key(&make());
    doctor_hooks_sections_read_without_writing(&make());
}

/// P1: a failing dispatcher transaction rolls back without claiming
/// `delivery_key`, so a subsequent retry with the same `call_id` succeeds.
fn v13_failed_dispatcher_retry_with_same_delivery_key(store: &dyn Store) {
    struct FailOnce {
        failed_once: AtomicBool,
    }
    impl HookDispatcher for FailOnce {
        type Facts = ();
        fn gather(&self, _event: &HookEvent) {}
        fn apply(
            &self,
            _tx: &mut dyn StoreTx,
            _event: &HookEvent,
            _facts: &(),
            _now: &str,
        ) -> StoreResult<Applied> {
            if !self.failed_once.swap(true, Ordering::SeqCst) {
                return Err(crate::BrotError::new(ErrorCode::Io, "transient boom"));
            }
            Ok(Applied::default())
        }
    }

    let dispatcher = FailOnce {
        failed_once: AtomicBool::new(false),
    };
    let payload = br#"{"session_id":"s-retry","tool_use_id":"toolu_retry_1","tool_name":"Bash","tool_input":{"command":"touch /w/a"},"tool_response":{"stdout":""}}"#;
    let env = HookEnv::default();
    let req = HookRequest {
        harness: Harness::ClaudeCode,
        event: "post-tool-use",
        payload,
        env: &env,
        plugin_version: None,
        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
    };

    let first = handle(Some(store), &dispatcher, &req);
    assert_eq!(first.outcome, HookOutcome::Error);
    assert!(first.recorded);

    // Retry with the exact same `tool_use_id` must succeed because the failed
    // transaction rolled back without claiming `delivery_key`.
    let second = handle(Some(store), &dispatcher, &req);
    assert_eq!(second.outcome, HookOutcome::Ok);
    assert!(second.recorded);

    // Third delivery is now properly deduplicated.
    let third = handle(Some(store), &dispatcher, &req);
    assert_eq!(third.outcome, HookOutcome::Ignored);
    assert_eq!(third.ignored, Some(IgnoreReason::DuplicateDelivery));
}

/// `doctor_hooks::sections_for_store` reports declared hook configuration,
/// firing counts, and attribution without writing any rows to the store.
fn doctor_hooks_sections_read_without_writing(store: &dyn Store) {
    write(store, |tx| {
        tx.insert_hook_event(&HookEventRow {
            id: None,
            session_id: None,
            harness: Harness::ClaudeCode.slug(),
            event: "post-tool-use".to_owned(),
            outcome: HookOutcome::Error,
            plugin_version: Some("0.4.0".to_owned()),
            received_at: "2026-11-14T08:59:00.000Z".to_owned(),
            delivery_key: None,
        })
        .map(|_| ())
    })
    .expect("seed hook event");

    let config = FakeHarnessConfig::new();
    config.set(
        Harness::ClaudeCode,
        HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: vec![HookSource {
                path: "/c/plugins/brot/hooks/hooks.json".to_owned(),
                raw_path: std::path::PathBuf::from("/c/plugins/brot/hooks/hooks.json"),
                scope: SourceScope::User,
                plugin: Some("brot@t4".to_owned()),
                version: Some("0.4.0".to_owned()),
                events: vec!["session-start".to_owned()],
                trust: Trust::Trusted,
                trust_reason: "enabled".to_owned(),
            }],
            read: Vec::new(),
            plugin_files_read: 0,
            hooks_disabled: None,
        },
    );

    let before = read(store, |r| r.snapshot())
        .expect("before snapshot")
        .tables;
    let now: jiff::Timestamp = "2026-11-14T09:00:00Z".parse().expect("timestamp");
    let (hooks, attribution) =
        sections_for_store(store, &config, now, false).expect("doctor hook sections");
    let claude = &hooks.harnesses[0];
    assert_eq!(claude.harness, Harness::ClaudeCode);
    assert_eq!(claude.declaration, Declaration::Declared);
    assert_eq!((claude.events, claude.errors), (1, 1));
    assert_eq!(attribution.harnesses[0].harness, Harness::ClaudeCode);

    let after = read(store, |r| r.snapshot())
        .expect("after snapshot")
        .tables;
    assert_eq!(
        before, after,
        "doctor_hooks::sections_for_store must write zero rows"
    );
}
