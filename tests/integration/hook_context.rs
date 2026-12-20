//! P04-TS07: the session-start context (FR-STAT-7, FR-OBJ-5c; design
//! §10.1 "Output") and the background refresh decision (FR-STAT-6, design
//! §5), through the real dispatcher with fake ports and the in-memory
//! store.
//!
//! The context lists only the starting session's related objects (§7):
//! blockers that cleared since the session last saw them, and its
//! still-open `agent` blockers. An empty context prints nothing.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::cell::Cell;
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::config::RecognizeConfig;
use bitrot_sanitation_core::context::{Caller, SessionRef};
use bitrot_sanitation_core::fakes::{
    FakeForge, FakeFs, FakeGit, FakeHarnessRecords, FakeLiveness, FakeProcesses, FakeRefresh,
    FixedClock,
};
use bitrot_sanitation_core::hook::HookEnv;
use bitrot_sanitation_core::hook::dispatch::{HookReport, HookRequest, handle};
use bitrot_sanitation_core::hook::output::{HookOutput, render};
use bitrot_sanitation_core::model::{
    BlockerId, ConditionKind, Harness, HookOutcome, ObjectId, SessionId, Source, format_ts,
};
use bitrot_sanitation_core::ports::{Clock, Ports};
use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts};
use bitrot_sanitation_core::service::{BlockerSpec, HostFacts, RegisterRequest, Scope, Services};
use bitrot_sanitation_core::store::{InMemoryStore, Store, read};
use bitrot_sanitation_core::types::{RawLocator, TypeRegistry, builtin_registry};

struct World {
    store: InMemoryStore,
    fs: FakeFs,
    git: FakeGit,
    clock: FixedClock,
    host: HostFacts,
    types: TypeRegistry,
    procs: FakeProcesses,
    live: FakeLiveness,
    records: FakeHarnessRecords,
    refresh: FakeRefresh,
    session_start_trigger: bool,
    trigger_calls: Cell<usize>,
}

impl World {
    fn new() -> Self {
        let fs = FakeFs::new();
        fs.dir("/w");
        Self {
            store: InMemoryStore::new(),
            fs,
            git: FakeGit::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "h".to_owned(),
                os_user: "u".to_owned(),
                brot_version: "0.4.0".to_owned(),
            },
            types: builtin_registry(),
            procs: FakeProcesses::new(),
            live: FakeLiveness::new(),
            records: FakeHarnessRecords::new(),
            refresh: FakeRefresh::new(),
            session_start_trigger: true,
            trigger_calls: Cell::new(0),
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            store: &self.store,
            types: &self.types,
            ports: Ports {
                fs: &self.fs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        }
    }

    fn caller(id: &str) -> Caller {
        Caller {
            session: Some(SessionRef::Harness(Harness::ClaudeCode, id.to_owned())),
            source: Source::Agent,
        }
    }

    /// `session` registers the file `path` (created here); returns its ID.
    fn register(&self, session: &str, path: &str, source: Source) -> ObjectId {
        self.fs.file(path);
        let caller = Caller {
            source,
            ..Self::caller(session)
        };
        self.svc()
            .register(
                &caller,
                &RegisterRequest {
                    type_key: "file".to_owned(),
                    raw: RawLocator::new(path, PathBuf::from("/w")),
                    origin: format!("argv:brot object register {path} --type file"),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id
    }

    /// A `path-absent` blocker on `object`; `path` exists until removed.
    fn path_blocker(&self, session: &str, object: ObjectId, path: &str) -> BlockerId {
        self.fs.file(path);
        self.svc()
            .blocker_add(
                &Self::caller(session),
                object,
                &BlockerSpec::Checked {
                    condition: ConditionKind::PathAbsent,
                    reference: path.to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap()
            .id
    }

    fn agent_blocker(&self, session: &str, object: ObjectId, text: &str) -> BlockerId {
        self.svc()
            .blocker_add(
                &Self::caller(session),
                object,
                &BlockerSpec::Agent {
                    text: text.to_owned(),
                    reference: None,
                },
                Path::new("/w"),
            )
            .unwrap()
            .id
    }

    fn evaluate(&self, session: &str) {
        self.svc()
            .blocker_evaluate(
                &Self::caller(session),
                Scope::Caller,
                &FakeForge::new(),
                bitrot_sanitation_core::service::NO_CHECKS,
            )
            .unwrap();
    }

    fn resolve(&self, session: &str, id: BlockerId) {
        self.svc()
            .blocker_resolve(&Self::caller(session), id, None)
            .unwrap();
    }

    /// Run `brot hook <harness> <event>` with `payload`; the time is the
    /// clock's, so it orders with the service writes above.
    fn hook_report(&self, harness: Harness, event: &str, payload: &str) -> HookReport {
        let recognize = |_: Option<&Path>| Ok(RecognizeConfig::default());
        let guard_config = |_: Option<&Path>| Ok(bitrot_sanitation_core::config::Config::default());
        let clean_env = || None;
        let on = self.session_start_trigger;
        let trigger = |_: Option<&Path>| {
            self.trigger_calls.set(self.trigger_calls.get() + 1);
            on
        };
        let handler = HookHandler {
            svc: self.svc(),
            ports: HookPorts {
                processes: &self.procs,
                liveness: &self.live,
                records: &self.records,
            },
            event_name: event,
            home: Some(Path::new("/Users/USER")),
            git_env: false,
            recognize: &recognize,
            guard_config: &guard_config,
            clean_env: &clean_env,
            session_start_trigger: &trigger,
            refresh: &self.refresh,
        };
        let report = handle(
            Some(&self.store as &dyn Store),
            &handler,
            &HookRequest {
                harness,
                event,
                payload: payload.as_bytes(),
                env: &HookEnv::default(),
                plugin_version: None,
                received_at: format_ts(self.clock.now()),
            },
        );
        assert_eq!(report.problem, None);
        report
    }

    fn hook(&self, harness: Harness, event: &str, payload: &str) -> HookOutput {
        self.hook_report(harness, event, payload).output
    }

    fn start(&self, id: &str) -> Option<String> {
        let payload = format!(r#"{{"session_id":"{id}","source":"startup","cwd":"/w"}}"#);
        match self.hook(Harness::ClaudeCode, "session-start", &payload) {
            HookOutput::SessionContext(text) => Some(text),
            _ => None,
        }
    }

    /// Run Claude Code's real two-hook compaction sequence: `PostCompact`
    /// (empty output, `last_fyi_at` untouched) followed by
    /// `SessionStart(source="compact")` (delivers `PostCompactContext`).
    fn compact(&self, id: &str) -> Option<String> {
        let before_fyi = read(&self.store, |r| {
            r.session_by_harness(&Harness::ClaudeCode.slug(), id)
        })
        .unwrap()
        .and_then(|s| s.last_fyi_at);
        let post_compact_payload =
            format!(r#"{{"session_id":"{id}","hook_event_name":"PostCompact","cwd":"/w"}}"#);
        let pc = self.hook_report(Harness::ClaudeCode, "post-compact", &post_compact_payload);
        assert_eq!(pc.outcome, HookOutcome::Ok);
        assert_eq!(
            pc.output,
            HookOutput::Nothing,
            "Claude Code PostCompact must emit nothing"
        );
        assert_eq!(
            self.last_fyi(id),
            before_fyi,
            "Claude Code PostCompact must not advance last_fyi_at"
        );

        let start_payload = format!(
            r#"{{"session_id":"{id}","hook_event_name":"SessionStart","source":"compact","cwd":"/w"}}"#
        );
        let ss = self.hook_report(Harness::ClaudeCode, "session-start", &start_payload);
        assert_eq!(ss.outcome, HookOutcome::Ok);
        match ss.output {
            HookOutput::PostCompactContext(text) => Some(text),
            HookOutput::Nothing => None,
            other => panic!("unexpected output for SessionStart(compact): {other:?}"),
        }
    }

    fn last_event(&self, harness: Harness, id: &str) -> Option<String> {
        read(&self.store, |r| r.session_by_harness(&harness.slug(), id))
            .unwrap()
            .unwrap()
            .last_event_at
    }

    fn last_fyi(&self, id: &str) -> Option<String> {
        self.last_fyi_for(Harness::ClaudeCode, id)
    }

    fn last_fyi_for(&self, harness: Harness, id: &str) -> Option<String> {
        read(&self.store, |r| r.session_by_harness(&harness.slug(), id))
            .unwrap()
            .unwrap()
            .last_fyi_at
    }

    fn trigger_calls(&self) -> usize {
        self.trigger_calls.get()
    }

    fn refreshes(&self) -> Vec<SessionId> {
        self.refresh.started()
    }
}

#[test]
fn an_empty_scope_prints_nothing_and_still_records_the_fyi_time() {
    let w = World::new();
    assert_eq!(w.start("A"), None);
    assert!(w.last_fyi("A").is_some(), "the empty context was produced");
    // An object with no blockers adds nothing either.
    w.register("A", "/w/a.txt", Source::Agent);
    assert_eq!(w.start("A"), None);
    assert!(w.refreshes().is_empty(), "no checked blocker, no refresh");
}

#[test]
fn only_the_sessions_own_scope_appears() {
    let w = World::new();
    let a = w.register("A", "/w/a.txt", Source::Agent);
    let b = w.register("B", "/w/b.txt", Source::Agent);
    let ka = w.path_blocker("A", a, "/w/gate-a");
    let kb = w.path_blocker("B", b, "/w/gate-b");
    let ga = w.agent_blocker("A", a, "wait for review of a");
    let gb = w.agent_blocker("B", b, "wait for review of b");
    w.fs.remove("/w/gate-a").remove("/w/gate-b");
    w.evaluate("A");
    w.evaluate("B");

    let ta = w.start("A").unwrap();
    let tb = w.start("B").unwrap();
    for (text, own, other) in [(&ta, [ka, ga], [kb, gb]), (&tb, [kb, gb], [ka, ga])] {
        for id in own {
            assert!(text.contains(&format!("{id} ")), "{id} in:\n{text}");
        }
        for id in other {
            assert!(
                !text.contains(&format!("{id} ")),
                "{id} leaked into:\n{text}"
            );
        }
    }
    assert!(
        !ta.contains("/w/b.txt") && !ta.contains("review of b"),
        "{ta}"
    );
    assert!(
        !tb.contains("/w/a.txt") && !tb.contains("review of a"),
        "{tb}"
    );
}

#[test]
fn a_cleared_blocker_appears_once_after_it_clears() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let early = w.path_blocker("A", o, "/w/early");
    let late = w.path_blocker("A", o, "/w/late");
    let manual = w.agent_blocker("A", o, "ask the owner");
    w.fs.remove("/w/early");
    w.evaluate("A");

    // First context: `early` cleared before it.
    let first = w.start("A").unwrap();
    assert!(first.contains(&format!("{early} ")), "{first}");
    assert!(!first.contains(&format!("{late} ")), "still open: {first}");
    assert!(
        first.contains(&format!("{manual} ")),
        "open agent blocker: {first}"
    );

    // `late` clears, and the agent blocker is resolved from outside the
    // scope (a human, no session) after it.
    w.fs.remove("/w/late");
    w.evaluate("A");
    w.svc()
        .blocker_resolve(
            &Caller {
                session: None,
                source: Source::Human,
            },
            manual,
            None,
        )
        .unwrap();
    let second = w.start("A").unwrap();
    assert!(
        !second.contains(&format!("{early} ")),
        "seen already: {second}"
    );
    assert!(second.contains(&format!("{late} ")), "{second}");
    assert!(
        second.contains(&format!("{manual} ")) && second.contains("resolved"),
        "a blocker resolved elsewhere is a cleared blocker: {second}"
    );

    // Nothing new: nothing printed.
    assert_eq!(w.start("A"), None);
}

#[test]
fn a_blocker_the_scope_resolved_itself_is_not_listed() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let g = w.agent_blocker("A", o, "ask the owner");
    assert!(w.start("A").unwrap().contains(&format!("{g} ")));
    w.resolve("A", g);
    assert_eq!(w.start("A"), None, "A resolved {g} itself");
}

#[test]
fn a_reopened_blocker_is_not_listed_as_cleared() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let k = w.path_blocker("A", o, "/w/gate");
    w.fs.remove("/w/gate");
    w.evaluate("A");
    w.fs.file("/w/gate");
    w.evaluate("A");
    assert_eq!(w.start("A"), None, "{k} cleared and reopened");
}

#[test]
fn an_open_agent_blocker_is_listed_every_time() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let g = w.agent_blocker("A", o, "wait for design review");
    for _ in 0..2 {
        let text = w.start("A").unwrap();
        assert!(text.contains(&format!("{g} ")), "{text}");
        assert!(text.contains("\"wait for design review\""), "{text}");
    }
}

#[test]
fn a_hook_detected_object_carries_the_validation_label() {
    let w = World::new();
    let o = w.register("A", "/w/auto.txt", Source::Hook);
    w.agent_blocker("A", o, "check it");
    let text = w.start("A").unwrap();
    assert!(
        text.contains("auto-detected; verify before cleanup"),
        "{text}"
    );
    let o2 = w.register("C", "/w/mine.txt", Source::Agent);
    w.agent_blocker("C", o2, "check it");
    let text = w.start("C").unwrap();
    assert!(!text.contains("auto-detected"), "{text}");
}

#[test]
fn a_continued_session_inherits_the_lineage_fyi_time() {
    // `B continues A` (a `/clear`): B has never seen a context, but its
    // scope is A's, so "since it last saw them" starts at A's last one.
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let early = w.path_blocker("A", o, "/w/early");
    let late = w.path_blocker("A", o, "/w/late");
    w.fs.remove("/w/early");
    w.evaluate("A");
    assert!(w.start("A").unwrap().contains(&format!("{early} ")));
    w.fs.remove("/w/late");
    w.evaluate("A");
    let a = read(&w.store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "A")
    })
    .unwrap()
    .unwrap()
    .id;
    // B exists and continues A before its first start, as after `/clear`.
    bitrot_sanitation_core::store::write(&w.store, |tx| {
        let b = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "B",
            bitrot_sanitation_core::model::StartSource::Clear,
            "2026-11-12T09:00:00.000Z",
        )?;
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: b,
                dst: a,
                kind: "continues".to_owned(),
                link_source: "inferred".to_owned(),
                rule: "same-process-clear".to_owned(),
            },
            "2026-11-12T09:00:00.000Z",
        )
    })
    .unwrap();
    let text = w.start("B").unwrap();
    assert!(!text.contains(&format!("{early} ")), "A saw it: {text}");
    assert!(text.contains(&format!("{late} ")), "{text}");
}

#[test]
fn the_text_is_bounded() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let long = "x".repeat(5_000);
    for i in 0..50 {
        w.agent_blocker("A", o, &format!("{i} {long}\nsecond line"));
    }
    let text = w.start("A").unwrap();
    assert!(
        text.chars().count() <= bitrot_sanitation_core::service::fyi::MAX_CHARS,
        "{} chars",
        text.chars().count()
    );
    assert!(text.contains("40 more"), "{text}");
    assert!(
        text.lines().all(|l| l.chars().count() <= 200),
        "every line is cut"
    );
}

/// The item lines of a context: every line after the header that starts
/// an item.
fn items(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.starts_with("- blk_")).collect()
}

#[test]
fn the_text_is_bounded_in_bytes() {
    use bitrot_sanitation_core::service::fyi::MAX_BYTES;
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    for i in 0..30 {
        w.agent_blocker("A", o, &format!("{i} {}", "🦀".repeat(300)));
    }
    let k = w.register("A", "/w/b.txt", Source::Agent);
    for i in 0..30 {
        let p = format!("/w/gate-{i}");
        w.path_blocker("A", k, &p);
        w.fs.remove(&p);
    }
    w.evaluate("A");
    let text = w.start("A").unwrap();
    assert!(text.len() <= MAX_BYTES, "{} bytes", text.len());
    assert!(
        text.contains(" more; run 'brot blocker list --mine'"),
        "{text}"
    );
    let shown = items(&text).len();
    let more: usize = text
        .lines()
        .filter_map(|l| l.strip_prefix("- … and "))
        .map(|l| l.split(' ').next().unwrap().parse::<usize>().unwrap())
        .sum();
    assert_eq!(shown + more, 60, "every item is shown or counted: {text}");
}

#[test]
fn a_long_locator_is_shortened_and_the_blocker_and_label_survive() {
    let w = World::new();
    // 151 characters, as a worktree locator with a 45-character path is.
    let dir = format!("/w/{}", "deep/".repeat(28));
    let path = format!("{dir}end-of-the-path.txt");
    assert!(path.len() > 150, "{}", path.len());
    w.fs.dir(&dir);
    let o = w.register("A", &path, Source::Hook);
    let g = w.agent_blocker("A", o, "wait for design review");
    let text = w.start("A").unwrap();
    let [item] = items(&text)[..] else {
        panic!("one item: {text}")
    };
    assert!(item.chars().count() <= 200, "{item}");
    assert!(
        item.starts_with(&format!("- {g} \"wait for design review\" · open")),
        "the blocker and its state first: {item}"
    );
    assert!(
        item.ends_with("(auto-detected; verify before cleanup)"),
        "{item}"
    );
    assert!(item.contains("/w/deep/"), "the path's start: {item}");
    assert!(
        item.contains("/end-of-the-path.txt"),
        "the path's end: {item}"
    );
    assert!(item.contains('…'), "shortened in the middle: {item}");
}

#[test]
fn a_long_blocker_text_and_a_long_locator_still_keep_the_label() {
    let w = World::new();
    let dir = format!("/w/{}", "deep/".repeat(28));
    let path = format!("{dir}end.txt");
    w.fs.dir(&dir);
    let o = w.register("A", &path, Source::Hook);
    let long = format!("start of the text {} end", "y".repeat(400));
    w.agent_blocker("A", o, &long);
    let text = w.start("A").unwrap();
    let [item] = items(&text)[..] else {
        panic!("one item: {text}")
    };
    assert!(item.chars().count() <= 200, "{item}");
    assert!(item.contains("\"start of the text"), "{item}");
    assert!(item.contains("· open"), "the state survives: {item}");
    assert!(
        item.contains("/w/deep/")
            && item.ends_with("end.txt (auto-detected; verify before cleanup)"),
        "{item}"
    );
}

#[test]
fn control_characters_never_split_or_escape_an_item() {
    let w = World::new();
    let o = w.register("A", "/w/odd\nna\tme\u{1b}[2J\rx.txt", Source::Agent);
    w.agent_blocker(
        "A",
        o,
        "first\nsecond\tthird\u{1b}[31mfourth\rfifth\u{2028}sixth\u{2029}seventh\u{202e}eighth\u{2066}ninth",
    );
    let text = w.start("A").unwrap();
    assert!(
        !text.chars().any(|c| (c.is_control() && c != '\n')
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{200e}' | '\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "no control, separator or bidi character but the line breaks: {text:?}"
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "header, section, one item: {text:?}");
    let item = lines[2];
    assert!(item.starts_with("- blk_1 "), "{item:?}");
    assert!(
        item.contains("\"first second third [31mfourth fifth sixth seventh eighth ninth\""),
        "the visible text is kept: {item:?}"
    );
    assert!(item.contains("/w/odd na me [2J x.txt"), "{item:?}");
}

#[test]
fn the_refresh_follows_evaluate_triggers_and_needs_a_checked_blocker() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    w.agent_blocker("A", o, "only an agent blocker");
    w.start("A");
    assert!(
        w.refreshes().is_empty(),
        "agent blockers are never evaluated"
    );
    w.path_blocker("A", o, "/w/gate");
    w.start("A");
    let a = read(&w.store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "A")
    })
    .unwrap()
    .unwrap()
    .id;
    assert_eq!(w.refreshes(), [a]);

    let mut off = World::new();
    off.session_start_trigger = false;
    let o = off.register("A", "/w/a.txt", Source::Agent);
    off.path_blocker("A", o, "/w/gate");
    off.start("A");
    assert!(
        off.refreshes().is_empty(),
        "session-start not in evaluate.triggers"
    );
}

#[test]
fn other_events_never_print_or_refresh() {
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    w.agent_blocker("A", o, "x");
    w.path_blocker("A", o, "/w/gate");
    let end = w.hook(
        Harness::ClaudeCode,
        "session-end",
        r#"{"session_id":"A","reason":"other"}"#,
    );
    assert_eq!(end, HookOutput::Nothing);
    assert!(w.refreshes().is_empty());
    assert_eq!(w.last_fyi("A"), None);
}

/// Item lines for a short locator, a long worktree locator a hook
/// registered (shortened in the middle, label kept), and a file that needs
/// validation, reviewed by eye in the snapshot.
#[test]
fn item_line_samples() {
    let w = World::new();
    let repo = "/Users/sam/src/bitrot-sanitation";
    let wt = format!("{repo}-worktrees/p04-review-context-fixes-for-the-session-start-lines");
    w.fs.dir(repo)
        .dir(format!("{repo}/.git"))
        .dir(&wt)
        .file(format!("{wt}/.git"));
    w.git.repo(bitrot_sanitation_core::fakes::FakeRepo {
        common_dir: format!("{repo}/.git").into(),
        worktrees: vec![repo.into(), wt.clone().into()],
        remotes: Default::default(),
        refs: ["refs/heads/main".to_owned()].into(),
    });
    let short = w.register("A", "/w/a.txt", Source::Agent);
    w.agent_blocker("A", short, "wait for design review");
    let tree = w
        .svc()
        .register(
            &Caller {
                source: Source::Hook,
                ..World::caller("A")
            },
            &RegisterRequest {
                type_key: "worktree".to_owned(),
                raw: RawLocator::new(&wt, PathBuf::from("/w")),
                origin: "argv:brot object register --type worktree".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap()
        .object
        .id;
    w.agent_blocker("A", tree, "merge PR 12 first");
    let auto = w.register("A", "/w/auto-detected.txt", Source::Hook);
    w.agent_blocker("A", auto, "ask the owner before removing");
    let text = w.start("A").unwrap();
    assert!(text.lines().all(|l| l.chars().count() <= 200), "{text}");
    insta::assert_snapshot!("session_context_item_lines", text);
}

/// The sample context, rendered per harness (design §10.3 "Context out").
#[test]
fn per_harness_output_snapshots() {
    let w = World::new();
    let o = w.register("A", "/w/report.txt", Source::Hook);
    let k = w.path_blocker("A", o, "/w/lockfile");
    w.agent_blocker("A", o, "wait for design review");
    w.fs.remove("/w/lockfile");
    w.evaluate("A");
    let _ = k;
    let text = w.start("A").unwrap();
    insta::assert_snapshot!("session_context_text", text);
    let mut rendered = serde_json::Map::new();
    for (h, event) in [
        (Harness::ClaudeCode, "session-start"),
        (Harness::Codex, "session-start"),
        (Harness::Muse, "session-start"),
        (Harness::OpenCode, "session-created"),
        (Harness::Antigravity, "session-start"),
        (Harness::Borg1, "session-start"),
        (Harness::Pi, "session-start"),
    ] {
        let out = render(h, event, &HookOutput::SessionContext(text.clone())).unwrap();
        rendered.insert(h.as_str().to_owned(), serde_json::from_str(&out).unwrap());
    }
    insta::assert_json_snapshot!("session_context_envelopes", rendered);
}

#[test]
fn every_harness_prints_nothing_for_an_empty_scope() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    for (h, event, rel) in [
        (
            Harness::ClaudeCode,
            "session-start",
            "claude-code/SessionStart.json",
        ),
        (Harness::Codex, "session-start", "codex/SessionStart.json"),
        (Harness::Muse, "session-start", "muse/SessionStart.json"),
        (
            Harness::OpenCode,
            "session-forked",
            "opencode/fork/session.hook.fork.json",
        ),
        (
            Harness::Antigravity,
            "session-start",
            "antigravity/SessionStart.json",
        ),
        (Harness::Borg1, "session-start", "borg1/SessionStart.json"),
        (Harness::Pi, "session-start", "pi/SessionStart.json"),
    ] {
        let w = World::new();
        let payload = std::fs::read_to_string(root.join(rel)).unwrap();
        assert_eq!(w.hook(h, event, &payload), HookOutput::Nothing, "{rel}");
    }
}

/// The OpenCode plugin sends a minimal `session-created` for a root
/// session itself (OpenCode delivers none, D8; docs/hook-contract.md).
/// A repeat must be harmless: one session row, and blockers already
/// reported are not sent again.
#[test]
fn a_repeated_opencode_root_session_created_is_idempotent() {
    let w = World::new();
    let caller = Caller {
        session: Some(SessionRef::Harness(Harness::OpenCode, "ses_R".to_owned())),
        source: Source::Agent,
    };
    w.fs.file("/w/o.txt").file("/w/gate");
    let o = w
        .svc()
        .register(
            &caller,
            &RegisterRequest {
                type_key: "file".to_owned(),
                raw: RawLocator::new("/w/o.txt", PathBuf::from("/w")),
                origin: "argv:brot object register /w/o.txt --type file".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap()
        .object
        .id;
    let k = w
        .svc()
        .blocker_add(
            &caller,
            o,
            &BlockerSpec::Checked {
                condition: ConditionKind::PathAbsent,
                reference: "/w/gate".to_owned(),
                base: None,
            },
            Path::new("/w"),
        )
        .unwrap()
        .id;
    w.fs.remove("/w/gate");
    w.svc()
        .blocker_evaluate(
            &caller,
            Scope::Caller,
            &FakeForge::new(),
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap();

    let created = r#"{"data":{"sessionID":"ses_R"}}"#;
    let HookOutput::SessionContext(first) = w.hook(Harness::OpenCode, "session-created", created)
    else {
        panic!("the first start reports the cleared blocker");
    };
    assert!(first.contains(&format!("{k} ")), "{first}");
    assert_eq!(
        w.hook(Harness::OpenCode, "session-created", created),
        HookOutput::Nothing,
        "already reported"
    );
    let rows: Vec<_> = read(&w.store, |r| r.sessions())
        .unwrap()
        .into_iter()
        .filter(|s| s.harness == Harness::OpenCode)
        .collect();
    assert_eq!(rows.len(), 1, "one session row");
    assert_eq!(
        render(
            Harness::OpenCode,
            "session-created",
            &HookOutput::SessionContext("x".to_owned())
        )
        .as_deref(),
        Some(r#"{"context":"x"}"#)
    );
}

/// Review X2: the refresh's own deadline is not an interrupt. Results
/// gathered before it are recorded; the check cut by it and the ones not
/// started are left, and the next refresh starts with them.
#[test]
fn a_refresh_past_its_deadline_records_what_it_checked() {
    use bitrot_sanitation_core::model::BlockerState;
    use bitrot_sanitation_core::ports::PrState;
    let w = World::new();
    let o = w.register("A", "/w/a.txt", Source::Agent);
    let pr = |n: u32| format!("https://github.com/o/x/pull/{n}");
    let add = |url: &str| {
        w.svc()
            .blocker_add(
                &World::caller("A"),
                o,
                &BlockerSpec::Checked {
                    condition: ConditionKind::PrMergedOrClosed,
                    reference: url.to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap()
            .id
    };
    let (k12, k13) = (add(&pr(12)), add(&pr(13)));
    let row = |id| read(&w.store, |r| r.blocker(id)).unwrap().unwrap();

    let forge = FakeForge::new();
    forge
        .pr(&pr(12), PrState::Merged)
        .pr(&pr(13), PrState::Merged)
        .expire_after(1);
    let (done, left) = w
        .svc()
        .blocker_refresh(
            &World::caller("A"),
            Scope::Caller,
            &forge,
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap();
    // The deadline passes during the second call: that check is cut.
    assert_eq!(forge.calls(), [pr(12), pr(13)]);
    assert_eq!((done.len(), left), (1, 1));
    assert_eq!(row(k12).state, BlockerState::Satisfied, "recorded");
    assert!(row(k12).last_evaluated_at.is_some());
    assert_eq!(row(k13).state, BlockerState::Open);
    assert_eq!(row(k13).last_evaluated_at, None, "not checked, not stamped");

    // The next refresh checks the never-checked blocker first.
    let next = FakeForge::new();
    next.pr(&pr(12), PrState::Merged)
        .pr(&pr(13), PrState::Merged)
        .expire_after(1);
    w.svc()
        .blocker_refresh(
            &World::caller("A"),
            Scope::Caller,
            &next,
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap();
    assert_eq!(next.calls()[0], pr(13));
    assert_eq!(row(k13).state, BlockerState::Satisfied);

    // A signal still writes nothing.
    let k15 = add(&pr(15));
    let signal = FakeForge::new();
    signal.pr(&pr(15), PrState::Merged).cancel_after(1);
    let e = w
        .svc()
        .blocker_refresh(
            &World::caller("A"),
            Scope::Caller,
            &signal,
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap_err();
    assert_eq!(e.code, bitrot_sanitation_core::ErrorCode::Interrupted);
    assert_eq!(row(k15).last_evaluated_at, None);
}

// ---- P21: post-compaction context (T4 SL-04) -------------------------------

#[test]
fn p21_ts01_post_compact_emits_objects_cleared_and_open_blockers_without_refresh() {
    let w = World::new();
    // Active object with no blockers still appears on post-compact (unlike
    // session-start, which lists only blockers).
    let active = w.register("A", "/w/active.txt", Source::Agent);
    assert_eq!(w.start("A"), None);
    let after_active = w.compact("A").unwrap();
    assert!(
        after_active.contains(&format!("- {active} file · active · /w/active.txt")),
        "{after_active}"
    );
    assert!(w.refreshes().is_empty(), "post-compact never refreshes");

    // Add a hook-detected blocked object with one cleared checked blocker,
    // one still-open checked blocker, and one still-open agent blocker.
    let blocked = w.register("A", "/w/report.txt", Source::Hook);
    let cleared = w.path_blocker("A", blocked, "/w/done-gate");
    let open_checked = w.path_blocker("A", blocked, "/w/still-here");
    let open_agent = w.agent_blocker("A", blocked, "wait for design review");
    w.fs.remove("/w/done-gate");
    w.evaluate("A");

    let first = w.compact("A").unwrap();
    assert!(
        first.contains(&format!("- {active} file · active · /w/active.txt")),
        "{first}"
    );
    assert!(
        first.contains(&format!(
            "- {blocked} file · blocked · /w/report.txt (auto-detected; verify before cleanup)"
        )),
        "{first}"
    );
    assert!(first.contains(&format!("- {cleared} ")), "{first}");
    assert!(first.contains(&format!("- {open_agent} ")), "{first}");
    assert!(first.contains(&format!("- {open_checked} ")), "{first}");
    // Agent blockers appear before checked blockers in the open section.
    let agent_pos = first.find(&format!("- {open_agent} ")).unwrap();
    let checked_pos = first.find(&format!("- {open_checked} ")).unwrap();
    assert!(agent_pos < checked_pos, "agent blocker first:\n{first}");
    // Even with session_start_trigger = true and open checked blockers,
    // post-compact MUST NEVER start a background refresh (NFR-2).
    assert!(
        w.refreshes().is_empty(),
        "post-compact must never start background refresh"
    );

    // Second post-compact: already-reported cleared blocker is NOT repeated,
    // while tracked objects and still-open blockers ARE re-injected.
    let second = w.compact("A").unwrap();
    assert!(!second.contains(&format!("- {cleared} ")), "{second}");
    assert!(second.contains(&format!("- {active} ")), "{second}");
    assert!(second.contains(&format!("- {blocked} ")), "{second}");
    assert!(second.contains(&format!("- {open_agent} ")), "{second}");
    assert!(second.contains(&format!("- {open_checked} ")), "{second}");
    assert!(w.refreshes().is_empty());

    // A blocker resolved inside the session's own scope is not reported as cleared.
    w.resolve("A", open_agent);
    let third = w.compact("A").unwrap();
    assert!(!third.contains(&format!("- {open_agent} ")), "{third}");
    assert!(third.contains(&format!("- {open_checked} ")), "{third}");
}

#[test]
fn p21_ts01_post_compact_respects_scope_and_lineage() {
    let w = World::new();
    let a = w.register("A", "/w/a.txt", Source::Agent);
    let b = w.register("B", "/w/b.txt", Source::Agent);
    let ta = w.compact("A").unwrap();
    assert!(
        ta.contains(&format!("- {a} ")) && !ta.contains("/w/b.txt"),
        "{ta}"
    );
    let tb = w.compact("B").unwrap();
    assert!(
        tb.contains(&format!("- {b} ")) && !tb.contains("/w/a.txt"),
        "{tb}"
    );

    // Continued session C (`C continues A`) inherits A's tracked objects.
    let a_id = read(&w.store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "A")
    })
    .unwrap()
    .unwrap()
    .id;
    bitrot_sanitation_core::store::write(&w.store, |tx| {
        let c = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "C",
            bitrot_sanitation_core::model::StartSource::Clear,
            "2026-11-12T09:00:00.000Z",
        )?;
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: c,
                dst: a_id,
                kind: "continues".to_owned(),
                link_source: "inferred".to_owned(),
                rule: "same-process-clear".to_owned(),
            },
            "2026-11-12T09:00:00.000Z",
        )
    })
    .unwrap();
    let tc = w.compact("C").unwrap();
    assert!(tc.contains(&format!("- {a} ")), "lineage inherited: {tc}");
    assert!(!tc.contains(&format!("- {b} ")), "{tc}");
}

#[test]
fn p21_ts01_post_compact_respects_line_byte_char_and_sanitization_bounds() {
    use bitrot_sanitation_core::service::fyi::{MAX_BYTES, MAX_CHARS, MAX_LINE, MAX_LINES};

    // 1. Line, byte, and count caps across all three populated sections.
    let w = World::new();
    let mut first_obj = None;
    for i in 0..40 {
        let path = format!("/w/obj-{i:02}-{}.txt", "🦀".repeat(20));
        let id = w.register("A", &path, Source::Hook);
        if first_obj.is_none() {
            first_obj = Some(id);
        }
    }
    let o = first_obj.unwrap();
    for i in 0..30 {
        w.agent_blocker("A", o, &format!("{i} {}", "🦀".repeat(250)));
    }
    for i in 0..30 {
        let p = format!("/w/gate-{i}");
        w.path_blocker("A", o, &p);
        w.fs.remove(&p);
    }
    w.evaluate("A");

    let text = w.compact("A").unwrap();
    assert!(
        text.lines().count() <= MAX_LINES,
        "{} lines > {MAX_LINES}:\n{text}",
        text.lines().count()
    );
    assert!(
        text.len() <= MAX_BYTES,
        "{} bytes > {MAX_BYTES}:\n{text}",
        text.len()
    );
    assert!(
        text.chars().count() <= MAX_CHARS,
        "{} chars > {MAX_CHARS}",
        text.chars().count()
    );
    assert!(
        text.lines().all(|l| l.chars().count() <= MAX_LINE),
        "a line exceeded {MAX_LINE} chars:\n{text}"
    );
    let shown_objs = text.lines().filter(|l| l.starts_with("- obj_")).count();
    let more_objs: usize = text
        .lines()
        .filter(|l| l.ends_with("run 'brot object list'"))
        .filter_map(|l| l.strip_prefix("- … and "))
        .map(|l| l.split(' ').next().unwrap().parse::<usize>().unwrap())
        .sum();
    assert_eq!(
        shown_objs + more_objs,
        40,
        "every object shown or counted:\n{text}"
    );
    let shown_blks = items(&text).len();
    let more_blks: usize = text
        .lines()
        .filter(|l| l.ends_with("run 'brot blocker list --mine'"))
        .filter_map(|l| l.strip_prefix("- … and "))
        .map(|l| l.split(' ').next().unwrap().parse::<usize>().unwrap())
        .sum();
    assert_eq!(
        shown_blks + more_blks,
        60,
        "every blocker shown or counted:\n{text}"
    );

    // 2. Sanitization + long locator middle-truncation keeping status and label.
    let w2 = World::new();
    let dir = format!("/w/{}", "deep/".repeat(28));
    let long_path = format!("{dir}end-of-path\n\t\u{1b}[2J\r\u{2028}\u{202e}.txt");
    w2.fs.dir(&dir);
    w2.register("A", &long_path, Source::Hook);
    let clean_text = w2.compact("A").unwrap();
    assert!(
        !clean_text.chars().any(|c| (c.is_control() && c != '\n')
            || matches!(
                c,
                '\u{2028}'
                    | '\u{2029}'
                    | '\u{061c}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )),
        "unsafe character leaked: {clean_text:?}"
    );
    let lines: Vec<&str> = clean_text.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "header, objects title, 1 object: {clean_text:?}"
    );
    let obj_line = lines[2];
    assert!(obj_line.chars().count() <= MAX_LINE, "{obj_line}");
    assert!(
        obj_line.starts_with("- obj_1 file · active · /w/deep/"),
        "{obj_line}"
    );
    assert!(
        obj_line.ends_with("(auto-detected; verify before cleanup)"),
        "{obj_line}"
    );
    assert!(obj_line.contains('…'), "long locator shortened: {obj_line}");
}

#[test]
fn p21_ts01_post_compact_per_harness_output_snapshots() {
    let w = World::new();
    let o = w.register("A", "/w/report.txt", Source::Hook);
    w.path_blocker("A", o, "/w/lockfile");
    w.path_blocker("A", o, "/w/still-open");
    w.agent_blocker("A", o, "wait for design review");
    w.fs.remove("/w/lockfile");
    w.evaluate("A");
    let text = w.compact("A").unwrap();
    insta::assert_snapshot!("post_compact_context_text", text);
    let mut rendered = serde_json::Map::new();
    for (h, event) in [
        (Harness::ClaudeCode, "session-start"),
        (Harness::Codex, "post-compact"),
        (Harness::Muse, "post-compact"),
        (Harness::OpenCode, "post-compact"),
        (Harness::DeepSeekHarness, "post-compact"),
    ] {
        let out = render(h, event, &HookOutput::PostCompactContext(text.clone())).unwrap();
        rendered.insert(h.as_str().to_owned(), serde_json::from_str(&out).unwrap());
    }
    insta::assert_json_snapshot!("post_compact_context_envelopes", rendered);
}

#[test]
fn p21_ts02_post_compact_empty_or_cleaned_scope_emits_nothing_and_stamps_last_event() {
    // Claude Code: PostCompact stamps last_event_at without advancing last_fyi_at,
    // and SessionStart(source="compact") stamps both while emitting nothing.
    {
        let w = World::new();
        let pc_payload =
            r#"{"session_id":"cc-empty","hook_event_name":"PostCompact","trigger":"manual"}"#;
        let pc = w.hook_report(Harness::ClaudeCode, "post-compact", pc_payload);
        assert_eq!(pc.outcome, HookOutcome::Ok);
        assert_eq!(pc.output, HookOutput::Nothing);
        assert!(w.last_event(Harness::ClaudeCode, "cc-empty").is_some());
        assert_eq!(
            w.last_fyi("cc-empty"),
            None,
            "Claude Code PostCompact must not stamp last_fyi_at"
        );
        assert_eq!(
            render(Harness::ClaudeCode, "post-compact", &HookOutput::Nothing),
            None
        );

        let ss_payload =
            r#"{"session_id":"cc-empty","hook_event_name":"SessionStart","source":"compact"}"#;
        let ss = w.hook_report(Harness::ClaudeCode, "session-start", ss_payload);
        assert_eq!(ss.outcome, HookOutcome::Ok);
        assert_eq!(ss.output, HookOutput::Nothing);
        assert!(w.last_event(Harness::ClaudeCode, "cc-empty").is_some());
        assert!(w.last_fyi("cc-empty").is_some());
        assert_eq!(
            render(Harness::ClaudeCode, "session-start", &HookOutput::Nothing),
            None
        );
    }

    let cases = [
        (
            Harness::Codex,
            "cx-empty",
            r#"{"session_id":"cx-empty","hook_event_name":"PostCompact","trigger":"auto"}"#,
        ),
        (
            Harness::Muse,
            "mu-empty",
            r#"{"session_id":"mu-empty","hook_event_name":"PostCompact","trigger":"manual"}"#,
        ),
        (
            Harness::OpenCode,
            "oc-empty",
            r#"{"data":{"sessionID":"oc-empty"}}"#,
        ),
        (
            Harness::DeepSeekHarness,
            "dsh-empty",
            r#"{"sessionId":"dsh-empty"}"#,
        ),
    ];
    for (h, sid, payload) in cases {
        let w = World::new();
        assert_eq!(
            w.hook(h, "post-compact", payload),
            HookOutput::Nothing,
            "{h}: empty scope prints nothing"
        );
        assert!(
            w.last_event(h, sid).is_some(),
            "{h}: last_event_at must be stamped"
        );
        assert!(
            w.last_fyi_for(h, sid).is_some(),
            "{h}: last_fyi_at must be stamped"
        );
        assert_eq!(
            render(h, "post-compact", &HookOutput::Nothing),
            None,
            "{h}: empty stdout"
        );
    }

    // A session whose only object is cleaned emits nothing on post-compact and
    // still advances last_event_at.
    let w = World::new();
    let o = w.register("A", "/w/done.txt", Source::Agent);
    w.fs.remove("/w/done.txt");
    w.svc()
        .object_mark_cleaned(
            &World::caller("A"),
            o,
            None,
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap();
    let before = w.last_event(Harness::ClaudeCode, "A");
    assert_eq!(w.compact("A"), None, "cleaned objects are not re-injected");
    let after = w.last_event(Harness::ClaudeCode, "A");
    assert!(after.is_some());
    assert_ne!(after, before, "last_event_at must advance");
}

#[test]
fn p21_claude_code_compaction_sequence_and_other_harnesses() {
    // Claude Code: PostCompact stamps last_event_at only (empty stdout,
    // last_fyi_at unchanged, no refresh), then SessionStart(source="compact")
    // delivers post_compact_fyi via SessionStart envelope, advances last_fyi_at,
    // and never reads evaluate.triggers or starts a background refresh.
    let w = World::new();
    assert_eq!(w.start("A"), None);
    let fyi_after_start = w.last_fyi("A").unwrap();
    let triggers_after_start = w.trigger_calls();
    assert_eq!(triggers_after_start, 1);

    let active = w.register("A", "/w/active.txt", Source::Agent);
    let blocked = w.register("A", "/w/report.txt", Source::Hook);
    let cleared = w.path_blocker("A", blocked, "/w/done-gate");
    let open_checked = w.path_blocker("A", blocked, "/w/still-here");
    let open_agent = w.agent_blocker("A", blocked, "wait for design review");
    w.fs.remove("/w/done-gate");
    w.evaluate("A");

    let event_before_pc = w.last_event(Harness::ClaudeCode, "A");
    let pc = w.hook_report(
        Harness::ClaudeCode,
        "post-compact",
        r#"{"session_id":"A","hook_event_name":"PostCompact","trigger":"manual","cwd":"/w"}"#,
    );
    assert_eq!(pc.outcome, HookOutcome::Ok);
    assert_eq!(pc.output, HookOutput::Nothing);
    assert_eq!(
        render(Harness::ClaudeCode, "post-compact", &pc.output),
        None
    );
    assert_ne!(
        w.last_event(Harness::ClaudeCode, "A"),
        event_before_pc,
        "PostCompact stamps last_event_at"
    );
    assert_eq!(
        w.last_fyi("A").as_deref(),
        Some(fyi_after_start.as_str()),
        "PostCompact must NOT advance last_fyi_at"
    );
    assert!(w.refreshes().is_empty());
    assert_eq!(w.trigger_calls(), triggers_after_start);

    let ss = w.hook_report(
        Harness::ClaudeCode,
        "session-start",
        r#"{"session_id":"A","hook_event_name":"SessionStart","source":"compact","cwd":"/w"}"#,
    );
    assert_eq!(ss.outcome, HookOutcome::Ok);
    let HookOutput::PostCompactContext(ref text) = ss.output else {
        panic!("expected PostCompactContext, got {:?}", ss.output);
    };
    assert!(
        text.contains(&format!("- {active} file · active · /w/active.txt")),
        "{text}"
    );
    assert!(
        text.contains(&format!("- {blocked} file · blocked · /w/report.txt")),
        "{text}"
    );
    assert!(
        text.contains(&format!("- {cleared} ")),
        "cleared blocker preserved across PostCompact -> SessionStart(compact):\n{text}"
    );
    assert!(text.contains(&format!("- {open_agent} ")), "{text}");
    assert!(text.contains(&format!("- {open_checked} ")), "{text}");
    let envelope = render(Harness::ClaudeCode, "session-start", &ss.output).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert_eq!(
        doc["hookSpecificOutput"]["additionalContext"],
        text.as_str()
    );
    let fyi_after_compact = w.last_fyi("A").unwrap();
    assert!(
        fyi_after_compact > fyi_after_start,
        "SessionStart(compact) advances last_fyi_at"
    );
    assert!(
        w.refreshes().is_empty(),
        "SessionStart(compact) must never start a background refresh (NFR-2)"
    );
    assert_eq!(
        w.trigger_calls(),
        triggers_after_start,
        "SessionStart(compact) must not read evaluate.triggers"
    );

    // Normal SessionStart(source="resume") still uses session_fyi (omitting active
    // objects and open checked blockers) and starts a background refresh.
    let resume = w.hook_report(
        Harness::ClaudeCode,
        "session-start",
        r#"{"session_id":"A","hook_event_name":"SessionStart","source":"resume","cwd":"/w"}"#,
    );
    let HookOutput::SessionContext(ref resume_text) = resume.output else {
        panic!("expected SessionContext on resume, got {:?}", resume.output);
    };
    assert!(
        !resume_text.contains(&format!("- {active} ")),
        "{resume_text}"
    );
    assert!(
        !resume_text.contains(&format!("- {open_checked} ")),
        "{resume_text}"
    );
    assert!(
        resume_text.contains(&format!("- {open_agent} ")),
        "{resume_text}"
    );
    assert_eq!(w.trigger_calls(), triggers_after_start + 1);
    assert_eq!(w.refreshes().len(), 1);

    // Muse (PostCompact-only), OpenCode (post-compact), and Codex (post-compact)
    // remain unaffected; Codex SessionStart(compact) does not start a refresh.
    for (h, sid, payload, expect_event) in [
        (
            Harness::Muse,
            "mu-1",
            r#"{"session_id":"mu-1","hook_event_name":"PostCompact","trigger":"manual","cwd":"/w"}"#,
            Some("PostCompact"),
        ),
        (
            Harness::Codex,
            "cx-1",
            r#"{"session_id":"cx-1","hook_event_name":"PostCompact","trigger":"auto","cwd":"/w"}"#,
            Some("PostCompact"),
        ),
        (
            Harness::OpenCode,
            "oc-1",
            r#"{"data":{"sessionID":"oc-1"}}"#,
            None,
        ),
    ] {
        let w2 = World::new();
        let caller = Caller {
            session: Some(SessionRef::Harness(h, sid.to_owned())),
            source: Source::Agent,
        };
        w2.fs.file("/w/item.txt").file("/w/gate");
        let obj = w2
            .svc()
            .register(
                &caller,
                &RegisterRequest {
                    type_key: "file".to_owned(),
                    raw: RawLocator::new("/w/item.txt", PathBuf::from("/w")),
                    origin: "argv:brot object register /w/item.txt --type file".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id;
        w2.svc()
            .blocker_add(
                &caller,
                obj,
                &BlockerSpec::Checked {
                    condition: ConditionKind::PathAbsent,
                    reference: "/w/gate".to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap();
        let rep = w2.hook_report(h, "post-compact", payload);
        assert_eq!(rep.outcome, HookOutcome::Ok);
        let HookOutput::PostCompactContext(ref txt) = rep.output else {
            panic!("{h}: expected PostCompactContext, got {:?}", rep.output);
        };
        assert!(txt.contains(&format!("- {obj} ")), "{h}: {txt}");
        assert!(
            w2.last_fyi_for(h, sid).is_some(),
            "{h}: last_fyi_at stamped"
        );
        assert!(w2.refreshes().is_empty(), "{h}: no refresh on post-compact");
        let out = render(h, "post-compact", &rep.output).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        match expect_event {
            Some(ev) => {
                assert_eq!(v["hookSpecificOutput"]["hookEventName"], ev);
                assert_eq!(v["hookSpecificOutput"]["additionalContext"], txt.as_str());
            }
            None => assert_eq!(v["context"], txt.as_str()),
        }

        if h == Harness::Codex {
            let triggers = w2.trigger_calls();
            let ss = w2.hook_report(
                Harness::Codex,
                "session-start",
                r#"{"session_id":"cx-1","hook_event_name":"SessionStart","source":"compact","cwd":"/w"}"#,
            );
            assert_eq!(ss.outcome, HookOutcome::Ok);
            assert!(
                w2.refreshes().is_empty(),
                "Codex SessionStart(compact) must not start a background refresh"
            );
            assert_eq!(w2.trigger_calls(), triggers);
        }
    }
}

#[test]
fn borg1_compact_session_start_emits_post_compact_fyi_without_refresh() {
    let w = World::new();
    let caller = Caller {
        session: Some(SessionRef::Harness(Harness::Borg1, "b1-compact".to_owned())),
        source: Source::Agent,
    };
    w.fs.file("/w/tracked.txt")
        .file("/w/cleared-gate")
        .file("/w/still-open-gate");
    let obj = w
        .svc()
        .register(
            &caller,
            &RegisterRequest {
                type_key: "file".to_owned(),
                raw: RawLocator::new("/w/tracked.txt", PathBuf::from("/w")),
                origin: "argv:brot object register /w/tracked.txt --type file".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap()
        .object
        .id;
    w.svc()
        .blocker_add(
            &caller,
            obj,
            &BlockerSpec::Checked {
                condition: ConditionKind::PathAbsent,
                reference: "/w/cleared-gate".to_owned(),
                base: None,
            },
            Path::new("/w"),
        )
        .unwrap();
    w.svc()
        .blocker_add(
            &caller,
            obj,
            &BlockerSpec::Checked {
                condition: ConditionKind::PathAbsent,
                reference: "/w/still-open-gate".to_owned(),
                base: None,
            },
            Path::new("/w"),
        )
        .unwrap();
    w.svc()
        .blocker_add(
            &caller,
            obj,
            &BlockerSpec::Agent {
                text: "wait for manual review".to_owned(),
                reference: None,
            },
            Path::new("/w"),
        )
        .unwrap();
    w.fs.remove("/w/cleared-gate");
    w.svc()
        .blocker_evaluate(
            &caller,
            Scope::Caller,
            &FakeForge::new(),
            bitrot_sanitation_core::service::NO_CHECKS,
        )
        .unwrap();

    // `source: "compact"` renders `post_compact_fyi` (including tracked objects
    // AND checked blockers, not just `session_fyi`), wraps in `SessionStart`
    // `additionalContext`, stamps `last_fyi_at`, and starts NO background refresh!
    let out = w.hook(
        Harness::Borg1,
        "session-start",
        r#"{"session_id":"b1-compact","cwd":"/w","hook_event_name":"SessionStart","source":"compact"}"#,
    );
    let HookOutput::PostCompactContext(text) = out else {
        panic!("expected PostCompactContext, got {out:?}");
    };
    assert!(
        text.contains("Tracked objects (1):"),
        "must include tracked objects from post_compact_fyi: {text}"
    );
    assert!(text.contains("/w/tracked.txt"), "{text}");
    assert!(text.contains("/w/cleared-gate"), "{text}");
    assert!(text.contains("wait for manual review"), "{text}");
    assert!(
        text.contains("/w/still-open-gate"),
        "must include still-open checked blockers: {text}"
    );
    assert!(
        w.refresh.started().is_empty(),
        "compact must never trigger background refresh"
    );

    let envelope = render(
        Harness::Borg1,
        "session-start",
        &HookOutput::PostCompactContext(text),
    )
    .expect("SessionStart envelope");
    let v: serde_json::Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Tracked objects (1):")
    );

    // By contrast, a normal `resume` SessionStart with checked blockers DOES
    // start a background refresh.
    let out = w.hook(
        Harness::Borg1,
        "session-start",
        r#"{"session_id":"b1-compact","cwd":"/w","hook_event_name":"SessionStart","source":"resume"}"#,
    );
    assert!(matches!(out, HookOutput::SessionContext(_)));
    assert_eq!(w.refresh.started().len(), 1);
}
