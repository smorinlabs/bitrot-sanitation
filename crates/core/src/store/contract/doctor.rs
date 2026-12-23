//! Contract cases for `brot doctor` (P03-TS02, FR-STAT-9): a report-only
//! run appends exactly one `doctor` action and changes nothing else, on
//! every store; `--fix` writes the corrections the report computed.

use super::{World, caller, file};
use crate::dbio::Tables;
use crate::fakes::{FakeForge, FakeHarnessConfig, FakeLiveness};
use crate::harness_config::{Declaration, HookConfig, HookSource, Trust};
use crate::model::{
    Action, BlockerState, ConditionKind, Harness, HookEventRow, HookOutcome, Liveness, ObjectId,
    SessionProcess, Source, Status,
};
use crate::service::{
    BlockerSpec, DEFAULT_STALE_AFTER, DatabaseCheck, DoctorReport, DoctorRequest, SchemaCheck,
    SchemaState, Scope,
};
use crate::store::{Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    report_only_appends_one_action_and_nothing_else(&make());
    report_only_never_creates_or_revives_the_caller(&make());
    fix_writes_the_computed_corrections(&make());
}

fn database() -> DatabaseCheck {
    DatabaseCheck::new(
        "/d/brot.db",
        Some("apfs".to_owned()),
        SchemaCheck {
            found: 2,
            latest: 2,
            state: SchemaState::Current,
        },
    )
}

struct Seeded {
    /// Blocked by an absent path: computed `active`.
    blocked: ObjectId,
    /// Its file is gone: computed `gone`.
    missing: ObjectId,
    /// Pinned, file gone: stays `keep`.
    kept: ObjectId,
    /// In the dead session's scope: computed `orphaned`.
    orphan: ObjectId,
}

/// Objects whose computed facts differ from the stored ones, plus a dead
/// session (PID gone, transcript stale).
fn seed(w: &World, store: &dyn Store, live: &FakeLiveness) -> Seeded {
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    w.fs.file("/w/blocked").file("/w/missing").file("/w/kept");
    let blocked = svc.register(&human, &file("blocked")).expect("blocked");
    svc.blocker_add(
        &human,
        blocked.object.id,
        &BlockerSpec::Checked {
            condition: ConditionKind::PathAbsent,
            reference: "/w/lock".to_owned(),
            base: None,
        },
        std::path::Path::new("/w"),
    )
    .expect("blocker");
    let missing = svc.register(&human, &file("missing")).expect("missing");
    let kept = svc.register(&human, &file("kept")).expect("kept");
    svc.object_update(&human, kept.object.id, Status::Keep)
        .expect("pin");
    w.fs.remove("/w/missing").remove("/w/kept");

    let agent = caller(Source::Agent, Some("dead"));
    w.fs.file("/w/orphan");
    let orphan = svc.register(&agent, &file("orphan")).expect("orphan");
    let dead = read(store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "dead")
    })
    .expect("read")
    .expect("session")
    .id;
    write(store, |tx| {
        tx.set_session_process(
            dead,
            &SessionProcess {
                transcript_path: Some("/w/dead.jsonl".to_owned()),
                harness_pid: Some(7),
                harness_pid_started: Some("then".to_owned()),
            },
        )
    })
    .expect("process facts");
    let stale = jiff::Timestamp::from_second(1_794_474_000 - 7 * 3600).expect("ts");
    live.modified_at("/w/dead.jsonl", stale);
    Seeded {
        blocked: blocked.object.id,
        missing: missing.object.id,
        kept: kept.object.id,
        orphan: orphan.object.id,
    }
}

fn request<'a>(
    fix: bool,
    forge: &'a FakeForge,
    live: &'a FakeLiveness,
    warn: &'a dyn Fn(&str),
) -> DoctorRequest<'a> {
    DoctorRequest {
        checks: crate::service::NO_CHECKS,
        scope: Scope::All,
        object: None,
        types: Vec::new(),
        fix,
        discover: false,
        evaluate: true,
        stale_after: DEFAULT_STALE_AFTER,
        forge,
        liveness: live,
        warn,
        database: database(),
        harness_config: config(),
        scoped: false,
        clean: None,
        assume_lost: None,
        reconcile: None,
    }
}

/// A declared, trusted Claude Code hook, and nothing elsewhere (P04-T05).
fn config() -> &'static FakeHarnessConfig {
    static CONFIG: std::sync::OnceLock<FakeHarnessConfig> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| {
        let port = FakeHarnessConfig::new();
        port.set(
            Harness::ClaudeCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/c/plugins/brot/hooks/hooks.json".to_owned(),
                    raw_path: std::path::PathBuf::from("/c/plugins/brot/hooks/hooks.json"),
                    scope: crate::harness_config::SourceScope::User,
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
        port
    })
}

fn tables(store: &dyn Store) -> Tables {
    read(store, |r| r.snapshot()).expect("snapshot").tables
}

fn check(report: &DoctorReport, id: ObjectId) -> &crate::service::ObjectCheck {
    report
        .objects
        .iter()
        .find(|o| o.id == id)
        .expect("object in the report")
}

fn report_only_appends_one_action_and_nothing_else(store: &dyn Store) {
    let w = World::new();
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let s = seed(&w, store, &live);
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
    .expect("hook event");
    let before = tables(store);
    let report = w
        .services(store)
        .doctor(
            &caller(Source::Human, None),
            &request(false, &forge, &live, &|_| {}),
        )
        .expect("doctor");

    // The report computed every correction ...
    assert!(report.checked && !report.fix);
    let blocked = check(&report, s.blocked);
    assert_eq!(
        (blocked.stored, blocked.computed),
        (Status::Blocked, Status::Active)
    );
    assert_eq!(blocked.blockers[0].computed, BlockerState::Satisfied);
    assert!(blocked.fix_recommended && !blocked.fixed);
    let missing = check(&report, s.missing);
    assert_eq!(
        (missing.stored, missing.computed),
        (Status::Active, Status::Gone)
    );
    let kept = check(&report, s.kept);
    assert_eq!((kept.computed, kept.existence), (Status::Keep, "gone"));
    assert!(
        !kept.fix_recommended,
        "a missing pinned object is only reported"
    );
    assert!(!kept.notes.is_empty());
    let orphan = check(&report, s.orphan);
    assert!(!orphan.stored_orphaned && orphan.computed_orphaned);
    assert!(
        report
            .sessions
            .iter()
            .any(|x| x.computed == Liveness::PresumedDead)
    );
    assert_eq!(report.changes, 4, "three objects and one session");
    // The hook and attribution sections are reported and change nothing.
    let hooks = report.hooks.as_ref().expect("hooks section");
    let claude = &hooks.harnesses[0];
    assert_eq!(claude.harness, Harness::ClaudeCode);
    assert_eq!(claude.declaration, Declaration::Declared);
    assert_eq!((claude.events, claude.errors), (1, 1));
    assert!(report.attribution.is_some(), "attribution section");

    // ... and wrote exactly one action row.
    let after = tables(store);
    for (table, rows) in &before {
        if table != "action_log" {
            assert_eq!(rows, &after[table], "table {table} changed");
        }
    }
    let (old, new) = (&before["action_log"], &after["action_log"]);
    assert_eq!(new.len(), old.len() + 1, "exactly one new action row");
    assert_eq!(&new[..old.len()], &old[..]);
    let row = &new[old.len()];
    assert_eq!(row["action"], "doctor");
    assert!(row["object_id"].is_null());
}

fn report_only_never_creates_or_revives_the_caller(store: &dyn Store) {
    let w = World::new();
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let s = seed(&w, store, &live);
    // Kill the session for real, so the caller below is presumed dead.
    w.services(store)
        .liveness_apply(&live, DEFAULT_STALE_AFTER)
        .expect("liveness");
    assert!(
        read(store, |r| r.object(s.orphan))
            .expect("read")
            .expect("o")
            .orphaned
    );

    for who in [
        caller(Source::Agent, Some("never-seen")),
        caller(Source::Agent, Some("dead")),
    ] {
        let before = tables(store);
        let report = w
            .services(store)
            .doctor(&who, &request(false, &forge, &live, &|_| {}))
            .expect("doctor");
        assert!(report.checked);
        let after = tables(store);
        for (table, rows) in &before {
            if table != "action_log" {
                assert_eq!(rows, &after[table], "table {table} changed");
            }
        }
        assert_eq!(after["action_log"].len(), before["action_log"].len() + 1);
    }
    let dead = read(store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "dead")
    })
    .expect("read")
    .expect("session");
    assert_eq!(dead.liveness, Liveness::PresumedDead, "never revived");
}

fn fix_writes_the_computed_corrections(store: &dyn Store) {
    let w = World::new();
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let s = seed(&w, store, &live);
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let report = svc
        .doctor(&human, &request(true, &forge, &live, &|_| {}))
        .expect("doctor --fix");
    assert!(report.fix);
    assert!(check(&report, s.blocked).fixed);

    let object = |id| {
        read(store, |r| r.object(id))
            .expect("read")
            .expect("object")
    };
    assert_eq!(object(s.blocked).status, Status::Active);
    assert_eq!(object(s.missing).status, Status::Gone);
    assert_eq!(
        object(s.kept).status,
        Status::Keep,
        "never gone while pinned"
    );
    assert!(object(s.orphan).orphaned);
    let blocker = read(store, |r| r.blockers(Some(s.blocked)))
        .expect("read")
        .remove(0);
    assert_eq!(blocker.state, BlockerState::Satisfied);
    assert_eq!(blocker.last_result.as_deref(), Some("true"));
    assert!(blocker.last_evaluated_at.is_some());
    let dead = read(store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "dead")
    })
    .expect("read")
    .expect("session");
    assert_eq!(dead.liveness, Liveness::PresumedDead);

    let actions = read(store, |r| r.actions(None)).expect("actions");
    let count = |a: Action, o: Option<ObjectId>| {
        actions
            .iter()
            .filter(|x| x.action == a && x.object_id == o)
            .count()
    };
    assert_eq!(count(Action::Doctor, None), 1, "one run record");
    for id in [s.blocked, s.missing, s.orphan] {
        assert_eq!(count(Action::DoctorFix, Some(id)), 1, "doctor-fix for {id}");
    }
    assert_eq!(count(Action::DoctorFix, Some(s.kept)), 0);
    assert_eq!(count(Action::BlockerEvaluate, Some(s.blocked)), 1);

    // Once fixed, nothing is left to recommend.
    let again = svc
        .doctor(&human, &request(false, &forge, &live, &|_| {}))
        .expect("doctor");
    assert_eq!(again.changes, 0, "{:?}", again.objects);
}
