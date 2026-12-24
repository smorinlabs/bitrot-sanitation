//! The hook dispatcher: the extension point later lanes implement, and
//! [`handle`], which parses, dispatches, and records every event in
//! `hook_events` (design §10.1; FR-HOOK-8, 9).
//!
//! A dispatcher works in three phases, so it never does process or network
//! I/O inside a transaction (design §5):
//!
//! 1. [`HookDispatcher::gather`]: facts from ports, outside any transaction
//!    (the harness PID and its start time, `git rev-parse`, `realpath`).
//! 2. [`HookDispatcher::apply`]: inside the one `BEGIN IMMEDIATE`
//!    transaction that also writes the `hook_events` row: sessions, links,
//!    registrations. Returns the session the event belongs to and the
//!    output to print.
//! 3. [`HookDispatcher::after_commit`]: after the commit, never failing (the
//!    detached background evaluation, FR-STAT-6).
//!
//! Later lanes extend this: session start and end, subagents, compaction
//! and PID capture (P04-T03); recognizer registrations (P04-T02); the
//! session-start context and background evaluation (P04-T04).
//! [`RecordOnly`] is this lane's dispatcher. The lanes compose into one
//! dispatcher whose `Facts` is a struct of each lane's facts, and whose
//! `apply` runs each lane's in-transaction step in turn (sessions first, so
//! registrations can name the session).
//!
//! **Do not call a [`crate::service::Services`] method from `apply`.** Each
//! opens its own `store.write`, and the store is already inside this
//! transaction: SQLite's connection mutex (and the fake's) would deadlock.
//! The in-transaction halves take `&mut dyn StoreTx` instead
//! (`Services::record_registration`); `brot hook` runs
//! [`crate::service::hook::HookHandler`].

use super::event::{HookEvent, IgnoreReason, Parsed};
use super::output::HookOutput;
use super::{HookEnv, MAX_NAME, bounded, parse};
use crate::model::{Harness, HookEventRow, HookOutcome, SessionId};
use crate::store::{Store, StoreResult, StoreTx};

/// What [`HookDispatcher::apply`] decided.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    /// The brot session the event belongs to, stored as
    /// `hook_events.session_id`.
    pub session: Option<SessionId>,
    /// What to print on stdout.
    pub output: HookOutput,
    /// Whether `after_commit` starts the detached background refresh of
    /// the session's checked blockers (FR-STAT-6).
    pub refresh: bool,
    /// Work skipped without failing the event, for `hook.log` (an error
    /// code and fixed text, never payload-derived).
    pub skipped: Option<String>,
    /// When set, the dispatcher accepted the event as a clean no-op and
    /// `handle` records `HookOutcome::Ignored` instead of `Ok` (for example
    /// a `SessionEnd` for a session `brot` has never seen, P20).
    pub ignored: Option<IgnoreReason>,
}

/// Handles parsed events. Every method must be fast (design §10.1 budgets)
/// and must not write to any process stream.
pub trait HookDispatcher {
    /// What [`gather`](Self::gather) collects for [`apply`](Self::apply).
    type Facts;

    /// Collect facts through ports, before any transaction.
    fn gather(&self, event: &HookEvent) -> Self::Facts;

    /// Act on the event inside the recording transaction. An error rolls
    /// the whole transaction back; `handle` then records the event as
    /// `error` in a second transaction.
    ///
    /// # Errors
    /// Any store or rule failure.
    fn apply(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        facts: &Self::Facts,
        now: &str,
    ) -> StoreResult<Applied>;

    /// Run after the commit. Never fails and never blocks on the network.
    fn after_commit(&self, _event: &HookEvent, _applied: &Applied) {}
}

/// This lane's dispatcher: records the event and does nothing else. The
/// event's session is linked only when a session row already exists; none
/// is ever created here.
#[derive(Debug, Clone, Copy, Default)]
pub struct RecordOnly;

impl HookDispatcher for RecordOnly {
    type Facts = ();

    fn gather(&self, _event: &HookEvent) {}

    fn apply(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        (): &(),
        _now: &str,
    ) -> StoreResult<Applied> {
        Ok(Applied {
            session: tx
                .session_by_harness(&event.harness.slug(), &event.session)?
                .map(|s| s.id),
            output: HookOutput::Nothing,
            refresh: false,
            skipped: None,
            ignored: None,
        })
    }
}

/// One hook invocation's inputs.
#[derive(Debug, Clone)]
pub struct HookRequest<'a> {
    /// The harness named on the command line.
    pub harness: Harness,
    /// The event named on the command line.
    pub event: &'a str,
    /// The stdin bytes read (at most [`super::MAX_PAYLOAD`] + 1).
    pub payload: &'a [u8],
    /// The environment view.
    pub env: &'a HookEnv,
    /// The plugin's version, when the facade could read it.
    pub plugin_version: Option<String>,
    /// When the event was received.
    pub received_at: String,
}

/// What happened, for the facade to log and print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReport {
    /// The outcome recorded (or that would have been).
    pub outcome: HookOutcome,
    /// Why it was ignored, when it was.
    pub ignored: Option<IgnoreReason>,
    /// Whether a `hook_events` row was committed.
    pub recorded: bool,
    /// What went wrong, for `hook.log`: an error code and fixed text only,
    /// never an error's own message (which can hold a path) and never a
    /// value from the payload (H1).
    pub problem: Option<String>,
    /// What to print.
    pub output: HookOutput,
}

impl HookReport {
    /// Whether this invocation earns a `hook.log` line: an error, an event
    /// that could not be recorded, or work the dispatcher skipped. Ignored
    /// events, including event names `brot` does not handle (which the
    /// contract invites plugins to declare), have their `ignored` row and
    /// no line (E6).
    #[must_use]
    pub fn needs_log(&self) -> bool {
        self.outcome == HookOutcome::Error || !self.recorded || self.problem.is_some()
    }
}

/// Feed canonical JSON bytes (sorted object keys, no insignificant whitespace)
/// into an FNV-1a 64-bit accumulator so retries with reordered JSON keys or
/// formatting differences hash identically while distinct inputs (e.g. two
/// `Write` calls to the same path with different `content`) hash differently.
fn fnv1a_json(hash: &mut u64, v: &serde_json::Value) {
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    match v {
        serde_json::Value::Null => feed(hash, b"n"),
        serde_json::Value::Bool(b) => feed(hash, if *b { b"t" } else { b"f" }),
        serde_json::Value::Number(n) => {
            feed(hash, b"#");
            feed(hash, n.to_string().as_bytes());
            feed(hash, b";");
        }
        serde_json::Value::String(s) => {
            feed(hash, b"\"");
            feed(hash, &(s.len() as u64).to_le_bytes());
            feed(hash, s.as_bytes());
            feed(hash, b"\"");
        }
        serde_json::Value::Array(items) => {
            feed(hash, b"[");
            for item in items {
                fnv1a_json(hash, item);
                feed(hash, b",");
            }
            feed(hash, b"]");
        }
        serde_json::Value::Object(map) => {
            feed(hash, b"{");
            let mut entries: Vec<(&str, &serde_json::Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|(k, _)| *k);
            for (k, val) in entries {
                feed(hash, &(k.len() as u64).to_le_bytes());
                feed(hash, k.as_bytes());
                feed(hash, b":");
                fnv1a_json(hash, val);
                feed(hash, b",");
            }
            feed(hash, b"}");
        }
    }
}

/// Stable versioned 64-bit FNV-1a invocation fingerprint combining the
/// normalized `ToolUse` with canonicalized pre-normalization inputs from the
/// raw JSON payload (zero raw paths, contents, or arguments persisted in
/// `hook_events.delivery_key`, H1).
///
/// - For `"v": 2` structured envelopes (ADR-0001 §3.2, #9), hashes the
///   explicit pre-normalization envelope inputs: `v`, `event`, `call_id`,
///   canonicalized `evidence`, and structured `harness_fields` keys.
/// - For `v1` payloads (omitted `"v"` or `"v": 1`), hashes the existing
///   legacy `INVOCATION_KEYS` subtrees unchanged.
///
/// Guards against harnesses or model providers that reuse sequential tool-call
/// IDs (`call_1`, `toolu_1`) across distinct invocations—even when lossy
/// normalization maps both calls to the same `ToolUse` (for example two
/// `Write` calls to the same path with different file contents, MA07)—while
/// remaining invariant to outer retry metadata, JSON whitespace/key order, and
/// `MUSE_SESSION_ID` env toggles (M5, F11).
fn tool_fingerprint(
    tool: &super::event::ToolUse,
    bounded_event: &str,
    call_id: &str,
    raw_payload: &[u8],
) -> Option<String> {
    const INVOCATION_KEYS: &[&str] = &[
        "args",
        "arguments",
        "content",
        "error",
        "exitCode",
        "input",
        "isError",
        "is_error",
        "output",
        "response",
        "result",
        "structuredContent",
        "tool",
        "toolCall",
        "toolInput",
        "toolName",
        "toolResponse",
        "tool_info",
        "tool_input",
        "tool_name",
        "tool_response",
    ];
    let bytes = serde_json::to_vec(tool).ok()?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, data: &[u8]| {
        for &b in data {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let parsed_root = serde_json::from_slice::<serde_json::Value>(raw_payload)
        .ok()
        .and_then(|v| match v {
            serde_json::Value::Object(map) => Some(map),
            _ => None,
        });
    if let Some(ref root) = parsed_root
        && root.get("v").and_then(serde_json::Value::as_u64) == Some(super::v2::ENVELOPE_V2)
    {
        let empty_obj = serde_json::Value::Object(serde_json::Map::new());
        let fallback_event = serde_json::Value::String(bounded_event.to_owned());
        let fallback_call_id = serde_json::Value::String(call_id.to_owned());
        let non_null = |key: &str, fallback| match root.get(key) {
            Some(v) if !v.is_null() => v,
            _ => fallback,
        };
        feed(&mut hash, b"brot-delivery-envelope-v2\0");
        feed(&mut hash, &bytes);
        feed(&mut hash, b"\0");
        for (key, val) in [
            ("v", root.get("v").unwrap_or(&serde_json::Value::Null)),
            ("event", non_null("event", &fallback_event)),
            ("call_id", non_null("call_id", &fallback_call_id)),
            ("evidence", non_null("evidence", &empty_obj)),
            ("harness_fields", non_null("harness_fields", &empty_obj)),
        ] {
            feed(&mut hash, key.as_bytes());
            feed(&mut hash, b"=");
            fnv1a_json(&mut hash, val);
            feed(&mut hash, b"\0");
        }
        return Some(format!("{hash:016x}"));
    }

    feed(&mut hash, b"brot-delivery-fp-v2\0");
    feed(&mut hash, &bytes);
    feed(&mut hash, b"\0");
    if let Some(root) = parsed_root {
        for &key in INVOCATION_KEYS {
            if let Some(val) = root.get(key) {
                feed(&mut hash, key.as_bytes());
                feed(&mut hash, b"=");
                fnv1a_json(&mut hash, val);
                feed(&mut hash, b"\0");
            }
        }
    }
    Some(format!("{hash:016x}"))
}

/// Construct an injective exact-once delivery key for committed `ToolUsed`
/// events that carry a tool-call identifier (schema v14).
///
/// - Keyed on `[harness, acting_session, bounded_event, call_id, tool_fingerprint]`
///   where `acting_session = subagent.unwrap_or(session)`. Using the acting
///   session keeps Muse deliveries stable even when `MUSE_SESSION_ID` toggles
///   between retries while isolating sibling subagents (F11).
/// - Omitted for pre-tool events (guards must always evaluate live state) and
///   for `ToolUse::Shell { pending: true, .. }` (Muse `background_running` /
///   DeepSeek `background`/`promoted`) so a later completion delivery with the
///   same `call_id` is not suppressed.
fn delivery_key(event: &HookEvent, bounded_event: &str, raw_payload: &[u8]) -> Option<String> {
    let super::event::EventKind::ToolUsed { ref tool } = event.kind else {
        return None;
    };
    if matches!(tool, super::event::ToolUse::Shell { pending: true, .. }) {
        return None;
    }
    let call_id = event.call_id.as_deref()?;
    let acting_session = event.subagent.as_deref().unwrap_or(&event.session);
    let fingerprint = tool_fingerprint(tool, bounded_event, call_id, raw_payload)?;
    serde_json::to_string(&[
        event.harness.as_str(),
        acting_session,
        bounded_event,
        call_id,
        fingerprint.as_str(),
    ])
    .ok()
}

/// Parse, dispatch, and record one event. Never fails: every failure is in
/// the report. `store` is `None` when the facade found no usable database
/// (missing, behind, locked at open); the event is then parsed and
/// reported but not recorded.
pub fn handle<D: HookDispatcher>(
    store: Option<&dyn Store>,
    dispatcher: &D,
    req: &HookRequest<'_>,
) -> HookReport {
    let bounded_event = bounded(req.event, MAX_NAME);
    let row = |outcome, session, key| HookEventRow {
        id: None,
        session_id: session,
        harness: req.harness.slug(),
        event: bounded_event.clone(),
        outcome,
        plugin_version: req.plugin_version.clone(),
        received_at: req.received_at.clone(),
        delivery_key: key,
    };
    let mut report = HookReport {
        outcome: HookOutcome::Ok,
        ignored: None,
        recorded: false,
        problem: None,
        output: HookOutput::Nothing,
    };
    let event = match parse(req.harness, req.event, req.payload, req.env) {
        Err(e) => {
            report.outcome = HookOutcome::Error;
            // The adapters' messages are fixed text naming a field.
            report.problem = Some(format!("{}: {}", e.code, e.message));
            None
        }
        Ok(Parsed::Ignored(i)) => {
            report.outcome = HookOutcome::Ignored;
            report.ignored = Some(i.reason);
            None
        }
        Ok(Parsed::Event(e)) => Some(e),
    };
    let Some(store) = store else {
        return report;
    };
    let Some(event) = event else {
        match crate::store::write(store, |tx| {
            tx.insert_hook_event(&row(report.outcome, None, None))
        }) {
            Ok(_) => report.recorded = true,
            Err(e) => report.problem = Some(not_recorded(report.problem.take(), e.code)),
        }
        return report;
    };

    // Fast read-only duplicate delivery pre-check: skips `gather` (git/FS I/O)
    // completely when this exact tool-call delivery was already committed.
    let key = delivery_key(&event, &bounded_event, req.payload);
    let actor_session_key = event.subagent.as_deref().unwrap_or(&event.session);
    if let Some(ref k) = key
        && crate::store::read(store, |r| r.has_delivery_key(k)).unwrap_or(false)
    {
        report.outcome = HookOutcome::Ignored;
        report.ignored = Some(IgnoreReason::DuplicateDelivery);
        match crate::store::write(store, |tx| {
            let sid = tx
                .session_by_harness(&event.harness.slug(), actor_session_key)?
                .map(|s| s.id);
            tx.insert_hook_event(&row(HookOutcome::Ignored, sid, None))
        }) {
            Ok(_) => report.recorded = true,
            Err(e) => report.problem = Some(not_recorded(None, e.code)),
        }
        return report;
    }

    let facts = dispatcher.gather(&event);
    let mut applied_ran = false;
    let result = crate::store::write(store, |tx| {
        applied_ran = true;
        // Atomic re-check inside `BEGIN IMMEDIATE` so concurrent duplicate
        // deliveries never both apply side effects.
        if let Some(ref k) = key
            && tx.has_delivery_key(k)?
        {
            let sid = tx
                .session_by_harness(&event.harness.slug(), actor_session_key)?
                .map(|s| s.id);
            tx.insert_hook_event(&row(HookOutcome::Ignored, sid, None))?;
            return Ok(Applied {
                session: sid,
                ignored: Some(IgnoreReason::DuplicateDelivery),
                ..Applied::default()
            });
        }
        let applied = dispatcher.apply(tx, &event, &facts, &req.received_at)?;
        let outcome = if applied.ignored.is_some() {
            HookOutcome::Ignored
        } else {
            HookOutcome::Ok
        };
        let persisted_key = (outcome == HookOutcome::Ok).then(|| key.clone()).flatten();
        tx.insert_hook_event(&row(outcome, applied.session, persisted_key))?;
        Ok(applied)
    });
    match result {
        Ok(applied) => {
            report.recorded = true;
            if let Some(reason) = applied.ignored.clone() {
                report.outcome = HookOutcome::Ignored;
                report.ignored = Some(reason);
            }
            if applied.ignored != Some(IgnoreReason::DuplicateDelivery) {
                dispatcher.after_commit(&event, &applied);
            }
            report.problem = applied.skipped;
            report.output = applied.output;
        }
        Err(e) if applied_ran => {
            // The dispatcher (or the row) failed and rolled back; record the
            // failure in a second short transaction.
            report.outcome = HookOutcome::Error;
            report.problem = Some(format!(
                "{}: the event could not be handled and was rolled back",
                e.code
            ));
            if crate::store::write(store, |tx| {
                tx.insert_hook_event(&row(HookOutcome::Error, None, None))
            })
            .is_ok()
            {
                report.recorded = true;
            }
        }
        // The transaction never started (a lock held past the hook's busy
        // wait): retrying would wait again, so the event goes to the log.
        Err(e) => report.problem = Some(not_recorded(None, e.code)),
    }
    report
}

fn not_recorded(earlier: Option<String>, code: crate::ErrorCode) -> String {
    let why = format!("not recorded: {code}: the database write failed");
    match earlier {
        Some(p) => format!("{p}; {why}"),
        None => why,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::StartSource;
    use crate::store::{InMemoryStore, read, write};

    fn req<'a>(event: &'a str, payload: &'a [u8], env: &'a HookEnv) -> HookRequest<'a> {
        HookRequest {
            harness: Harness::ClaudeCode,
            event,
            payload,
            env,
            plugin_version: Some("0.4.0".to_owned()),
            received_at: "2026-11-14T09:00:00.000Z".to_owned(),
        }
    }

    const START: &[u8] = br#"{"session_id":"c-1","source":"startup"}"#;

    #[test]
    fn records_ok_ignored_and_error_rows() {
        let store = InMemoryStore::new();
        let env = HookEnv::default();
        let ok = handle(
            Some(&store),
            &RecordOnly,
            &req("session-start", START, &env),
        );
        let ign = handle(
            Some(&store),
            &RecordOnly,
            &req("user-prompt-submit", b"x", &env),
        );
        let err = handle(Some(&store), &RecordOnly, &req("session-start", b"{", &env));
        assert_eq!(
            (ok.outcome, ok.recorded, ok.needs_log()),
            (HookOutcome::Ok, true, false)
        );
        assert_eq!(
            (ign.outcome, ign.recorded, ign.needs_log()),
            (HookOutcome::Ignored, true, false)
        );
        assert_eq!(
            (err.outcome, err.recorded, err.needs_log()),
            (HookOutcome::Error, true, true)
        );
        let rows = read(&store, |r| r.hook_events()).unwrap();
        let got: Vec<(&str, HookOutcome)> =
            rows.iter().map(|r| (r.event.as_str(), r.outcome)).collect();
        assert_eq!(
            got,
            [
                ("session-start", HookOutcome::Ok),
                ("user-prompt-submit", HookOutcome::Ignored),
                ("session-start", HookOutcome::Error)
            ]
        );
        assert_eq!(rows[0].plugin_version.as_deref(), Some("0.4.0"));
        assert!(
            read(&store, |r| r.sessions()).unwrap().is_empty(),
            "no session created"
        );
    }

    #[test]
    fn links_an_existing_session_only() {
        let store = InMemoryStore::new();
        let s = write(&store, |tx| {
            tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "c-1",
                StartSource::Startup,
                "t",
            )
        })
        .unwrap();
        handle(
            Some(&store),
            &RecordOnly,
            &req("session-start", START, &HookEnv::default()),
        );
        let rows = read(&store, |r| r.hook_events()).unwrap();
        assert_eq!(rows[0].session_id, Some(s));
    }

    #[test]
    fn without_a_store_nothing_is_recorded() {
        let r = handle(
            None,
            &RecordOnly,
            &req("session-start", START, &HookEnv::default()),
        );
        assert_eq!(
            (r.outcome, r.recorded, r.needs_log()),
            (HookOutcome::Ok, false, true)
        );
    }

    struct Failing;
    impl HookDispatcher for Failing {
        type Facts = ();
        fn gather(&self, _e: &HookEvent) {}
        fn apply(
            &self,
            tx: &mut dyn StoreTx,
            _e: &HookEvent,
            (): &(),
            now: &str,
        ) -> StoreResult<Applied> {
            tx.insert_session(&Harness::ClaudeCode.slug(), "x", StartSource::Startup, now)?;
            Err(crate::BrotError::new(crate::ErrorCode::Io, "boom"))
        }
    }

    #[test]
    fn a_failing_dispatcher_rolls_back_and_records_an_error() {
        let store = InMemoryStore::new();
        let r = handle(
            Some(&store),
            &Failing,
            &req("session-start", START, &HookEnv::default()),
        );
        assert_eq!((r.outcome, r.recorded), (HookOutcome::Error, true));
        assert!(
            read(&store, |r| r.sessions()).unwrap().is_empty(),
            "rolled back"
        );
        let rows = read(&store, |r| r.hook_events()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, HookOutcome::Error);
    }

    struct Ignoring;
    impl HookDispatcher for Ignoring {
        type Facts = ();
        fn gather(&self, _e: &HookEvent) {}
        fn apply(
            &self,
            _tx: &mut dyn StoreTx,
            _e: &HookEvent,
            (): &(),
            _now: &str,
        ) -> StoreResult<Applied> {
            Ok(Applied {
                ignored: Some(IgnoreReason::UnstartedSession),
                ..Applied::default()
            })
        }
    }

    #[test]
    fn a_dispatcher_ignoring_an_event_records_ignored_without_logging() {
        let store = InMemoryStore::new();
        let r = handle(
            Some(&store),
            &Ignoring,
            &req(
                "session-end",
                br#"{"session_id":"never","reason":"other"}"#,
                &HookEnv::default(),
            ),
        );
        assert_eq!(
            (r.outcome, r.ignored.clone(), r.recorded, r.needs_log()),
            (
                HookOutcome::Ignored,
                Some(IgnoreReason::UnstartedSession),
                true,
                false
            )
        );
        assert!(read(&store, |r| r.sessions()).unwrap().is_empty());
        let rows = read(&store, |r| r.hook_events()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, HookOutcome::Ignored);
        assert_eq!(rows[0].session_id, None);
    }

    #[test]
    fn antigravity_tool_call_arguments_and_name_distinguish_delivery_keys() {
        let env = HookEnv::default();
        let p_write_to_v1 = br#"{"conversationId":"c-agy","cwd":"/w","toolCall":{"id":"call_1","name":"write_to_file","args":{"TargetFile":"/w/out.txt","CodeContent":"v1"}}}"#;
        let p_write_to_v2 = br#"{"conversationId":"c-agy","cwd":"/w","toolCall":{"id":"call_1","name":"write_to_file","args":{"TargetFile":"/w/out.txt","CodeContent":"v2"}}}"#;
        let p_write_file_v1 = br#"{"conversationId":"c-agy","cwd":"/w","toolCall":{"id":"call_1","name":"write_file","args":{"Path":"/w/out.txt","Content":"v1"}}}"#;
        let p_write_to_v1_reordered = br#"{"cwd":"/w","toolCall":{"args":{"CodeContent":"v1","TargetFile":"/w/out.txt"},"name":"write_to_file","id":"call_1"},"conversationId":"c-agy"}"#;

        let key_of = |raw: &[u8]| {
            let Parsed::Event(ev) =
                super::super::parse(Harness::Antigravity, "post-tool-use", raw, &env).unwrap()
            else {
                panic!("expected antigravity event");
            };
            delivery_key(&ev, "post-tool-use", raw).expect("expected delivery key")
        };

        let k1 = key_of(p_write_to_v1);
        let k2 = key_of(p_write_to_v2);
        let k3 = key_of(p_write_file_v1);
        let k1_retry = key_of(p_write_to_v1_reordered);

        assert_eq!(k1, k1_retry, "identical retry must deduplicate");
        assert_ne!(k1, k2, "different file contents must not collide");
        assert_ne!(k1, k3, "different Antigravity tools must not collide");
    }

    #[test]
    fn muse_opencode_pi_and_borg1_accept_call_id_fallback_with_native_precedence() {
        let env = HookEnv::default();
        let cases: &[(Harness, &str, &[u8], &[u8])] = &[
            (
                Harness::Muse,
                "post-tool-use",
                br#"{"session_id":"s1","call_id":"fb_1","tool_name":"bash","tool_input":{"command":"echo ok"},"tool_response":{"stdout":"ok"}}"#,
                br#"{"session_id":"s1","tool_use_id":"nat_1","call_id":"fb_1","tool_name":"bash","tool_input":{"command":"echo ok"},"tool_response":{"stdout":"ok"}}"#,
            ),
            (
                Harness::OpenCode,
                "tool-after",
                br#"{"sessionID":"s1","call_id":"fb_1","tool":"shell","input":{"command":"echo ok"},"result":{"output":{"stdout":"ok","exitCode":0}}}"#,
                br#"{"sessionID":"s1","callID":"nat_1","call_id":"fb_1","tool":"shell","input":{"command":"echo ok"},"result":{"output":{"stdout":"ok","exitCode":0}}}"#,
            ),
            (
                Harness::Pi,
                "post-tool-use",
                br#"{"sessionId":"s1","call_id":"fb_1","toolName":"bash","input":{"command":"echo ok"},"content":"ok","isError":false}"#,
                br#"{"sessionId":"s1","toolCallId":"nat_1","call_id":"fb_1","toolName":"bash","input":{"command":"echo ok"},"content":"ok","isError":false}"#,
            ),
            (
                Harness::Borg1,
                "post-tool-use",
                br#"{"session_id":"s1","call_id":"fb_1","tool_name":"Bash","tool_input":{"command":"echo ok"},"tool_response":{"stdout":"ok"}}"#,
                br#"{"session_id":"s1","tool_use_id":"nat_1","call_id":"fb_1","tool_name":"Bash","tool_input":{"command":"echo ok"},"tool_response":{"stdout":"ok"}}"#,
            ),
        ];

        for &(harness, event_name, fallback_raw, native_raw) in cases {
            let Parsed::Event(fb_ev) =
                super::super::parse(harness, event_name, fallback_raw, &env).unwrap()
            else {
                panic!("expected fallback event for {harness:?}");
            };
            assert_eq!(
                fb_ev.call_id.as_deref(),
                Some("fb_1"),
                "{harness:?} must accept call_id fallback"
            );
            assert!(delivery_key(&fb_ev, event_name, fallback_raw).is_some());

            let Parsed::Event(nat_ev) =
                super::super::parse(harness, event_name, native_raw, &env).unwrap()
            else {
                panic!("expected native event for {harness:?}");
            };
            assert_eq!(
                nat_ev.call_id.as_deref(),
                Some("nat_1"),
                "{harness:?} native field must take precedence over call_id"
            );
        }
    }

    #[test]
    fn v2_delivery_key_hashes_v_event_call_id_evidence_and_harness_fields_without_raw_payload() {
        let env = HookEnv::default();
        let p1 = br#"{"v":2,"session":"s1","instance_id":"inst-1","pid":101,"call_id":"c1","cwd":"/secret/work","event":"tool-after","evidence":{"kind":"file-write","path":"/secret/work/a.txt","change":"created","note":"v1"},"harness_fields":{"b":2,"a":1}}"#;
        // Identical retry: reordered keys, whitespace, different pid/instance_id.
        let p1_retry = br#"{ "harness_fields": {"a": 1, "b": 2}, "evidence": {"note": "v1", "change": "created", "path": "/secret/work/a.txt", "kind": "file-write"}, "event": "tool-after", "cwd": "/secret/work", "call_id": "c1", "pid": 999, "instance_id": "inst-2", "session": "s1", "v": 2 }"#;
        // Different evidence with identical normalized ToolUse & reused call_id.
        let p2 = br#"{"v":2,"session":"s1","instance_id":"inst-1","pid":101,"call_id":"c1","cwd":"/secret/work","event":"tool-after","evidence":{"kind":"file-write","path":"/secret/work/a.txt","change":"created","note":"v2"},"harness_fields":{"b":2,"a":1}}"#;
        // Different harness_fields with identical evidence & reused call_id.
        let p3 = br#"{"v":2,"session":"s1","instance_id":"inst-1","pid":101,"call_id":"c1","cwd":"/secret/work","event":"tool-after","evidence":{"kind":"file-write","path":"/secret/work/a.txt","change":"created","note":"v1"},"harness_fields":{"b":3,"a":1}}"#;

        let key_of = |raw: &[u8]| {
            let Parsed::Event(ev) =
                super::super::parse(Harness::OpenCode, "tool-after", raw, &env).unwrap()
            else {
                panic!("expected v2 event");
            };
            delivery_key(&ev, "tool-after", raw).expect("expected v2 delivery key")
        };

        let k1 = key_of(p1);
        let k1_retry = key_of(p1_retry);
        let k2 = key_of(p2);
        let k3 = key_of(p3);

        assert_eq!(k1, k1_retry, "canonical v2 retry must hash identically");
        assert_ne!(k1, k2, "different v2 evidence must produce distinct keys");
        assert_ne!(
            k1, k3,
            "different v2 harness_fields must produce distinct keys"
        );
        // H1: zero raw paths or payload secrets persisted in delivery_key.
        assert!(!k1.contains("/secret/work"), "H1 violation: {k1}");
        assert!(!k1.contains("a.txt"), "H1 violation: {k1}");
        assert!(!k1.contains("note"), "H1 violation: {k1}");
    }
}
