//! The hook dispatcher (P04-T02, P04-T03, P04-TS06) on the captured
//! fixtures, with fake ports and the in-memory store: what each event
//! writes. Fixture paths are sanitised (`/Users/USER/…`), so the
//! filesystem and git are fakes built around those paths.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::path::{Path, PathBuf};

use bitrot_sanitation_core::clean::CleanEnv;
use bitrot_sanitation_core::config::{Config, GuardMode, RecognizeConfig};
use bitrot_sanitation_core::fakes::{
    FakeFs, FakeGit, FakeHarnessRecords, FakeLiveness, FakeProcesses, FakeRefresh, FakeRepo,
    FixedClock,
};
use bitrot_sanitation_core::hook::dispatch::{HookReport, HookRequest, handle};
use bitrot_sanitation_core::hook::output::HookOutput;
use bitrot_sanitation_core::hook::{HookEnv, IgnoreReason};
use bitrot_sanitation_core::model::{
    Harness, HookOutcome, Liveness, ObjectRow, RegistrationRow, SessionLinkRow, SessionRow, Source,
    StartSource, Status, StatusUpdate,
};
use bitrot_sanitation_core::ports::{FsPort, Ports};
use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts, harness_process};
use bitrot_sanitation_core::service::{HostFacts, Services};
use bitrot_sanitation_core::store::{InMemoryStore, Store, read, write};
use bitrot_sanitation_core::types::{TypeRegistry, builtin_registry};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde_json::Value;

const HOME: &str = "/Users/USER";
const DEMO: &str = "/Users/USER/src/demo";
const CC_ID: &str = "00000000-0000-4000-8000-000000000001";
const CC_AGENT: &str = "a0000000000000001";
const STARTED: &str = "Sat Nov 14 08:00:00 2026";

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
    config_fails: bool,
    config: Config,
    clean_env: Option<CleanEnv>,
    tick: std::cell::Cell<u32>,
}

impl World {
    fn new() -> Self {
        Self {
            store: InMemoryStore::new(),
            fs: FakeFs::new(),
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
            config_fails: false,
            config: Config::default(),
            clean_env: Some(CleanEnv {
                db_dir: PathBuf::from(format!("{HOME}/.local/share/brot")),
                db_file: PathBuf::from(format!("{HOME}/.local/share/brot/brot.db")),
                uid: 501,
                home: PathBuf::from(HOME),
                data_dir: PathBuf::from(format!("{HOME}/.local/share/brot")),
                config_paths: vec![PathBuf::from(format!("{HOME}/.config/brot"))],
            }),
            tick: std::cell::Cell::new(0),
        }
    }

    /// `/Users/USER/src/demo` is a repository with a linked worktree at
    /// `wt/x-fix` on the new branch `x-fix`.
    fn with_repo(self) -> Self {
        self.fs
            .dir(DEMO)
            .dir(format!("{DEMO}/.git"))
            .dir(format!("{DEMO}/wt/x-fix"))
            .file(format!("{DEMO}/wt/x-fix/.git"));
        self.git.repo(FakeRepo {
            common_dir: format!("{DEMO}/.git").into(),
            worktrees: vec![DEMO.into(), format!("{DEMO}/wt/x-fix").into()],
            remotes: Default::default(),
            refs: ["refs/heads/main".to_owned(), "refs/heads/x-fix".to_owned()].into(),
        });
        self
    }

    /// The hook's parent is the Claude Code process 21008.
    fn under_claude(self) -> Self {
        self.procs.parent(21008).process(21008, 21006, "claude");
        self.live.process(21008, STARTED);
        self
    }

    fn hook(&self, harness: Harness, event: &str, payload: &[u8], env: &HookEnv) -> HookReport {
        let n = self.tick.get();
        self.tick.set(n + 1);
        let svc = Services {
            store: &self.store,
            types: &self.types,
            ports: Ports {
                fs: &self.fs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        };
        let fails = self.config_fails;
        let rec = self.config.recognize.clone();
        let cfg = self.config.clone();
        let recognize = move |_: Option<&Path>| {
            if fails {
                Err(BrotError::new(
                    ErrorCode::ConfigParse,
                    "config does not parse",
                ))
            } else {
                Ok(rec.clone())
            }
        };
        let guard_config = move |_: Option<&Path>| {
            if fails {
                Err(BrotError::new(
                    ErrorCode::ConfigInvalid,
                    "guard config invalid",
                ))
            } else {
                Ok(cfg.clone())
            }
        };
        let env_opt = self.clean_env.clone();
        let clean_env = move || env_opt.clone();
        let handler = HookHandler {
            svc,
            ports: HookPorts {
                processes: &self.procs,
                liveness: &self.live,
                records: &self.records,
            },
            event_name: event,
            home: Some(Path::new(HOME)),
            git_env: false,
            recognize: &recognize,
            guard_config: &guard_config,
            clean_env: &clean_env,
            session_start_trigger: &|_| false,
            refresh: &FakeRefresh::new(),
        };
        handle(
            Some(&self.store as &dyn Store),
            &handler,
            &HookRequest {
                harness,
                event,
                payload,
                env,
                plugin_version: None,
                received_at: format!("2026-11-14T09:00:{:02}.000Z", n),
            },
        )
    }

    fn fixture(&self, harness: Harness, event: &str, rel: &str) -> HookReport {
        let report = self.hook(harness, event, &fixture(rel), &env_of(rel));
        assert_eq!(report.problem, None, "{rel}");
        report
    }

    fn sessions(&self) -> Vec<SessionRow> {
        read(&self.store, |r| r.sessions()).unwrap()
    }

    fn session(&self, harness: Harness, id: &str) -> SessionRow {
        read(&self.store, |r| r.session_by_harness(&harness.slug(), id))
            .unwrap()
            .unwrap_or_else(|| panic!("no session {id}"))
    }

    fn links(&self) -> Vec<SessionLinkRow> {
        let mut all = Vec::new();
        for s in self.sessions() {
            for l in read(&self.store, |r| r.session_links(s.id)).unwrap() {
                if !all.contains(&l) {
                    all.push(l);
                }
            }
        }
        all
    }

    fn objects(&self) -> Vec<ObjectRow> {
        read(&self.store, |r| r.objects(None)).unwrap()
    }

    fn registrations(&self, o: &ObjectRow) -> Vec<RegistrationRow> {
        read(&self.store, |r| r.registrations(o.id)).unwrap()
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks")
}

fn fixture(rel: &str) -> Vec<u8> {
    std::fs::read(root().join(rel)).unwrap()
}

/// The environment view from the fixture's sibling `.env.json`.
fn env_of(rel: &str) -> HookEnv {
    let env = root().join(rel.replace(".json", ".env.json"));
    let muse = std::fs::read(env)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| {
            v["env_values"]["MUSE_SESSION_ID"]
                .as_str()
                .map(str::to_owned)
        });
    HookEnv {
        muse_session_id: muse,
    }
}

fn link_tuple(w: &World, l: &SessionLinkRow) -> (String, String, String, String, String) {
    let id = |s| {
        w.sessions()
            .into_iter()
            .find(|r| r.id == s)
            .unwrap()
            .harness_session_id
    };
    (
        id(l.src),
        l.kind.clone(),
        id(l.dst),
        l.link_source.clone(),
        l.rule.clone(),
    )
}

fn tuple(
    src: &str,
    kind: &str,
    dst: &str,
    source: &str,
    rule: &str,
) -> (String, String, String, String, String) {
    (
        src.to_owned(),
        kind.to_owned(),
        dst.to_owned(),
        source.to_owned(),
        rule.to_owned(),
    )
}

// ---- session start, per harness ------------------------------------------

#[test]
fn claude_code_session_start_creates_the_session_with_its_process() {
    let w = World::new().under_claude();
    let r = w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    let s = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s.start_source, Some(StartSource::Startup));
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        s.transcript_path.as_deref(),
        Some(
            "/Users/USER/.claude/projects/-Users-USER-src-demo/00000000-0000-4000-8000-000000000001.jsonl"
        )
    );
    assert_eq!(s.harness_pid, Some(21008));
    assert_eq!(s.harness_pid_started.as_deref(), Some(STARTED));
    assert_eq!(s.liveness, Liveness::Active);
    assert_eq!(s.last_event_at.as_deref(), Some("2026-11-14T09:00:00.000Z"));
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events[0].session_id, Some(s.id));
}

#[test]
fn muse_session_start_records_the_versioned_muse_binary() {
    let w = World::new();
    w.procs
        .parent(59430)
        .process(59430, 59429, "muse-bin-1.4.20-R8619.1");
    w.live.process(59430, STARTED);
    w.fixture(Harness::Muse, "session-start", "muse/SessionStart.json");
    let s = &w.sessions()[0];
    assert_eq!(
        (&s.harness, s.start_source, s.harness_pid),
        (
            &Harness::Muse.slug(),
            Some(StartSource::Startup),
            Some(59430)
        )
    );
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(s.transcript_path, None, "Muse sends null (D6)");
}

/// P18 (V8 captured for Codex): the hook's direct parent is the native
/// `codex` binary, so its PID and start time are recorded.
#[test]
fn codex_session_start_records_its_harness_process() {
    let w = World::new();
    w.procs
        .parent(700)
        .process(700, 1, "/opt/x/vendor/aarch64-apple-darwin/bin/codex");
    w.live.process(700, STARTED);
    w.fixture(Harness::Codex, "session-start", "codex/SessionStart.json");
    let s = &w.sessions()[0];
    assert_eq!(s.start_source, Some(StartSource::Startup));
    assert_eq!(
        (s.harness_pid, s.harness_pid_started.as_deref()),
        (Some(700), Some(STARTED))
    );
}

#[test]
fn opencode_child_creation_links_the_parent_it_names() {
    let w = World::new();
    w.fixture(
        Harness::OpenCode,
        "session-created",
        "opencode/session.created.json",
    );
    let child = w.session(Harness::OpenCode, "ses_FAKE2000000000000000000000");
    let parent = w.session(Harness::OpenCode, "ses_FAKE1000000000000000000000");
    assert_eq!(child.start_source, Some(StartSource::Subagent));
    assert_eq!(parent.start_source, Some(StartSource::Unknown));
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            "ses_FAKE1000000000000000000000",
            "spawned",
            "ses_FAKE2000000000000000000000",
            "hook",
            "payload.data.parentID"
        )]
    );
}

#[test]
fn an_opencode_fork_links_its_parent_from_the_records_only() {
    let w = World::new();
    w.records.fork(
        Harness::OpenCode,
        "ses_FORK2000000000000000000000",
        "ses_ORIG1000000000000000000000",
    );
    w.fixture(
        Harness::OpenCode,
        "session-forked",
        "opencode/fork/session.hook.fork.json",
    );
    let fork = w.session(Harness::OpenCode, "ses_FORK2000000000000000000000");
    assert_eq!(fork.start_source, Some(StartSource::Fork));
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            "ses_FORK2000000000000000000000",
            "forked_from",
            "ses_ORIG1000000000000000000000",
            "inferred",
            "opencode.session_v2.fork_session_id"
        )]
    );

    // No record, or unreadable records: no link, and the event still lands.
    for broken in [false, true] {
        let w = World::new();
        if broken {
            w.records.fail();
        }
        let r = w.fixture(
            Harness::OpenCode,
            "session-forked",
            "opencode/fork/session.hook.fork.json",
        );
        assert_eq!(r.outcome, HookOutcome::Ok);
        assert_eq!(w.sessions().len(), 1);
        assert!(w.links().is_empty());
    }
}

#[test]
fn an_opencode_fork_with_forked_from_links_without_reading_the_records() {
    let w = World::new();
    // The records would name another parent; they must not be read.
    w.records.fork(
        Harness::OpenCode,
        "ses_FORK2000000000000000000000",
        "ses_OTHER",
    );
    let r = w.hook(
        Harness::OpenCode,
        "session-forked",
        br#"{"sessionID":"ses_FORK2000000000000000000000","forkedFrom":"ses_ORIG1000000000000000000000"}"#,
        &HookEnv::default(),
    );
    assert_eq!(r.problem, None);
    assert_eq!(w.records.reads(), 0, "no database access at all");
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            "ses_FORK2000000000000000000000",
            "forked_from",
            "ses_ORIG1000000000000000000000",
            "hook",
            "payload.forkedFrom"
        )]
    );
}

// ---- subagents ------------------------------------------------------------

#[test]
fn claude_code_subagent_events_link_parent_to_child_once() {
    let w = World::new();
    for _ in 0..2 {
        w.fixture(
            Harness::ClaudeCode,
            "subagent-start",
            "claude-code/SubagentStart.delegated.json",
        );
    }
    assert_eq!(w.sessions().len(), 2);
    let child = w.session(Harness::ClaudeCode, CC_AGENT);
    assert_eq!(child.start_source, Some(StartSource::Subagent));
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            CC_ID,
            "spawned",
            CC_AGENT,
            "hook",
            "payload.agent_id"
        )]
    );

    for _ in 0..2 {
        w.fixture(
            Harness::ClaudeCode,
            "subagent-stop",
            "claude-code/SubagentStop.delegated.json",
        );
    }
    let child = w.session(Harness::ClaudeCode, CC_AGENT);
    assert_eq!(child.liveness, Liveness::Ended);
    assert_eq!(child.end_reason.as_deref(), Some("subagent-stop"));
    assert_eq!(w.links().len(), 1);
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).liveness,
        Liveness::Active,
        "the parent keeps running"
    );
}

#[test]
fn muse_subagent_events_take_the_parent_from_the_environment() {
    let w = World::new();
    w.fixture(
        Harness::Muse,
        "subagent-start",
        "muse/SubagentStart.delegated.json",
    );
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            "00000000-0000-7000-8000-000000000003",
            "spawned",
            "00000000-0000-7000-8000-000000000010",
            "hook",
            "env.MUSE_SESSION_ID"
        )]
    );

    // Without MUSE_SESSION_ID the parent is unknown: nothing is written.
    let w = World::new();
    let r = w.hook(
        Harness::Muse,
        "subagent-start",
        &fixture("muse/SubagentStart.delegated.json"),
        &HookEnv::default(),
    );
    assert_eq!(r.outcome, HookOutcome::Ignored);
    assert!(w.sessions().is_empty());
}

#[test]
fn a_tool_use_inside_a_subagent_is_the_childs() {
    let w = World::new().with_repo();
    let payload = String::from_utf8(fixture("claude-code/PostToolUse.bash-worktree.json"))
        .unwrap()
        .replacen(
            "\"tool_name\"",
            &format!("\"agent_id\": \"{CC_AGENT}\", \"tool_name\""),
            1,
        );
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        payload.as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    let child = w.session(Harness::ClaudeCode, CC_AGENT);
    for o in w.objects() {
        let regs = w.registrations(&o);
        assert_eq!(regs[0].session_id, Some(child.id), "{}", o.locator_key);
    }
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            CC_ID,
            "spawned",
            CC_AGENT,
            "hook",
            "payload.agent_id"
        )]
    );
}

// ---- registrations ----------------------------------------------------------

#[test]
fn a_worktree_add_registers_the_worktree_and_branch_needing_validation() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    let session = w.session(Harness::ClaudeCode, CC_ID);
    let objects = w.objects();
    let got: Vec<(&str, &str, bool)> = objects
        .iter()
        .map(|o| {
            (
                o.type_key.as_str(),
                o.locator_key.as_str(),
                o.needs_validation,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "worktree",
                "worktree:/Users/USER/src/demo/wt/x-fix?repo=/Users/USER/src/demo/.git",
                true
            ),
            (
                "branch",
                "branch:/Users/USER/src/demo/.git#refs/heads/x-fix",
                true
            ),
        ]
    );
    let origins: Vec<(String, Source, Option<_>)> = objects
        .iter()
        .flat_map(|o| w.registrations(o))
        .map(|g| (g.origin, g.source, g.session_id))
        .collect();
    assert_eq!(
        origins,
        [
            (
                "post-tool-use:git-worktree-add".to_owned(),
                Source::Hook,
                Some(session.id)
            ),
            (
                "post-tool-use:git-worktree-add-branch".to_owned(),
                Source::Hook,
                Some(session.id)
            ),
        ]
    );
    assert_eq!(
        session.last_event_at.as_deref(),
        Some("2026-11-14T09:00:00.000Z")
    );
}

#[test]
fn repeated_tool_events_are_idempotent() {
    let w = World::new().with_repo();
    for _ in 0..3 {
        w.fixture(
            Harness::ClaudeCode,
            "post-tool-use",
            "claude-code/PostToolUse.bash-worktree.json",
        );
    }
    assert_eq!(w.sessions().len(), 1);
    let objects = w.objects();
    assert_eq!(objects.len(), 2, "one object per locator");
    assert!(objects.iter().all(|o| o.needs_validation));
    assert!(objects.iter().all(|o| o.status == Status::Active));
}

#[test]
fn a_hook_revival_of_a_cleaned_object_needs_validation_again() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    let o = w.objects()[0].clone();
    write(&w.store, |tx| {
        tx.set_status(
            o.id,
            &StatusUpdate {
                status: Status::Cleaned,
                reason: "cleaned".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T09:30:00.000Z".to_owned(),
                now: "2026-11-14T09:30:00.000Z".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaned,
                    "2026-11-14T09:30:00.000Z",
                ),
            },
        )
    })
    .unwrap();
    // A second distinct tool call (new `tool_use_id`) recreates the worktree
    // after it was cleaned and revives the object with `needs_validation = true`.
    let mut second: serde_json::Value =
        serde_json::from_slice(&fixture("claude-code/PostToolUse.bash-worktree.json")).unwrap();
    second["tool_use_id"] = serde_json::json!("toolu_revival_second_call");
    w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        second.to_string().as_bytes(),
        &env_of("claude-code/PostToolUse.bash-worktree.json"),
    );
    let o = read(&w.store, |r| r.object(o.id)).unwrap().unwrap();
    assert_eq!((o.status, o.needs_validation), (Status::Active, true));
}

/// Final review W8 (P26 F4): a hook registers a created file that is not
/// on disk (outside any work tree) like any other, with no problem and no
/// output beyond what a present file gets; the missing-path note belongs
/// to `object register` alone, so the hook path adds nothing.
#[test]
fn a_hook_registers_a_created_file_missing_from_disk_and_adds_nothing() {
    let rel = "claude-code/PostToolUse.write-create.json";
    let present = World::new();
    present.fs.file(format!("{DEMO}/notes.txt"));
    let with_file = present.fixture(Harness::ClaudeCode, "post-tool-use", rel);

    let w = World::new();
    w.fs.dir(DEMO);
    let missing = w.fixture(Harness::ClaudeCode, "post-tool-use", rel);
    assert!(
        w.fs.lstat(Path::new(&format!("{DEMO}/notes.txt")))
            .unwrap()
            .is_none(),
        "the file is not on disk"
    );
    let objects = w.objects();
    assert_eq!(objects.len(), 1, "one object is registered");
    assert_eq!(objects[0].type_key, "file");
    assert_eq!(objects[0].status, Status::Active);
    assert_eq!((missing.outcome, missing.recorded), (HookOutcome::Ok, true));
    assert_eq!(missing.problem, None, "nothing for hook.log");
    assert_eq!(missing.output, with_file.output, "no added output");
    assert_eq!(missing.output, HookOutput::Nothing);
}

#[test]
fn a_created_file_outside_a_work_tree_registers_and_an_edit_does_not() {
    let w = World::new();
    w.fs.file(format!("{DEMO}/notes.txt"));
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.write-update.json",
    );
    assert!(w.objects().is_empty(), "update registers nothing");
    w.fixture(
        Harness::Muse,
        "post-tool-use",
        "muse/PostToolUse.write-create.json",
    );
    assert!(
        w.objects().is_empty(),
        "an unknown change registers nothing"
    );
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.write-create.json",
    );
    let objects = w.objects();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].type_key, "file");
    assert!(objects[0].needs_validation);
    assert_eq!(
        w.registrations(&objects[0])[0].origin,
        "post-tool-use:file-write"
    );
}

#[test]
fn a_failed_command_registers_nothing() {
    let w = World::new().with_repo();
    let payload = format!(
        r#"{{"session_id":"{CC_ID}","cwd":"{DEMO}","tool_name":"Bash",
            "tool_input":{{"command":"git worktree add wt/x-fix -b x-fix"}},"error":"Exit code 128"}}"#
    );
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use-failure",
        payload.as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    assert!(w.objects().is_empty());
    assert_eq!(w.sessions().len(), 1, "the session is still tracked");
}

#[test]
fn a_candidate_that_does_not_canonicalize_loses_nothing_else() {
    let w = World::new().with_repo();
    let payload = format!(
        r#"{{"session_id":"{CC_ID}","cwd":"{DEMO}","tool_name":"Bash",
            "tool_input":{{"command":"git branch x-fix && git worktree add wt/nowhere"}},
            "tool_response":{{"stdout":""}}}}"#
    );
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        payload.as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!((r.outcome, r.problem), (HookOutcome::Ok, None));
    let keys: Vec<String> = w.objects().into_iter().map(|o| o.locator_key).collect();
    assert_eq!(keys, ["branch:/Users/USER/src/demo/.git#refs/heads/x-fix"]);
}

/// P14-T06 (design §9.4): a type contradiction drops only its own
/// candidate; the event's session is still recorded and the event is `ok`.
#[test]
fn a_directory_written_as_a_file_drops_only_that_candidate() {
    let w = World::new();
    w.fs.dir(format!("{DEMO}/notes.txt"));
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        &fixture("claude-code/PostToolUse.write-create.json"),
        &HookEnv::default(),
    );
    assert_eq!((r.outcome, r.recorded), (HookOutcome::Ok, true));
    assert_eq!(
        r.problem.as_deref(),
        Some("BROT201: 1 candidate(s) of the event were not registered")
    );
    assert!(w.objects().is_empty());
    assert_eq!(w.sessions().len(), 1, "the session is recorded");
}

/// P14-T06 (design §9.4): a `BROT508` on one candidate (its object is
/// being cleaned) drops only that one; the other is registered again.
#[test]
fn a_candidate_being_cleaned_drops_only_that_candidate() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    let objects = w.objects();
    let (wt, branch) = (objects[0].clone(), objects[1].clone());
    assert_eq!(wt.type_key, "worktree");
    write(&w.store, |tx| {
        tx.set_status(
            wt.id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "cleaning".to_owned(),
                needs_validation: true,
                checked_at: "2026-11-14T09:30:00.000Z".to_owned(),
                now: "2026-11-14T09:30:00.000Z".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "2026-11-14T09:30:00.000Z",
                ),
            },
        )
    })
    .unwrap();
    // A second distinct tool call (new `tool_use_id`) drops only the `cleaning`
    // candidate (`BROT508`); the active branch candidate still runs and
    // coalesces into its existing local hook registration (`seen_count == 2`).
    let mut second: serde_json::Value =
        serde_json::from_slice(&fixture("claude-code/PostToolUse.bash-worktree.json")).unwrap();
    second["tool_use_id"] = serde_json::json!("toolu_cleaning_second_call");
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        second.to_string().as_bytes(),
        &env_of("claude-code/PostToolUse.bash-worktree.json"),
    );
    assert_eq!((r.outcome, r.recorded), (HookOutcome::Ok, true));
    assert_eq!(
        r.problem.as_deref(),
        Some("BROT508: 1 candidate(s) of the event were not registered")
    );
    assert_eq!(w.registrations(&wt).len(), 1, "the cleaning one is not");
    assert_eq!(
        w.registrations(&wt)[0].seen_count,
        1,
        "the cleaning one is not bumped either"
    );
    let branch_regs = w.registrations(&branch);
    assert_eq!(
        branch_regs.len(),
        1,
        "the active one coalesces into its existing hook registration"
    );
    assert_eq!(
        branch_regs[0].seen_count, 2,
        "the active one's repeat is counted"
    );
    assert!(branch_regs[0].last_seen_at.is_some());
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events.last().unwrap().outcome, HookOutcome::Ok);
}

#[test]
fn an_unreadable_config_fails_the_file_write_event_and_writes_nothing() {
    let mut w = World::new();
    w.config_fails = true;
    let r = w.fixture_err();
    assert_eq!((r.outcome, r.recorded), (HookOutcome::Error, true));
    assert!(w.objects().is_empty());
    assert!(w.sessions().is_empty(), "the transaction rolled back");
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events[0].outcome, HookOutcome::Error);

    // A shell event also reads `[recognize]` (for `recognize.enabled`,
    // `[recognize.rules]`, and `[recognize.parse]`) and fails cleanly without
    // writing anything when config is unreadable.
    let w2 = World {
        config_fails: true,
        ..World::new().with_repo()
    };
    let r2 = w2.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        &fixture("claude-code/PostToolUse.bash-worktree.json"),
        &env_of("claude-code/PostToolUse.bash-worktree.json"),
    );
    assert_eq!((r2.outcome, r2.recorded), (HookOutcome::Error, true));
    assert!(w2.objects().is_empty());
    assert!(w2.sessions().is_empty(), "the transaction rolled back");
}

impl World {
    fn fixture_err(&self) -> HookReport {
        self.fs.file(format!("{DEMO}/notes.txt"));
        self.hook(
            Harness::ClaudeCode,
            "post-tool-use",
            &fixture("claude-code/PostToolUse.write-create.json"),
            &HookEnv::default(),
        )
    }
}

// ---- session end, resume, other events -------------------------------------

#[test]
fn session_end_marks_the_session_ended_and_keeps_everything() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    let s = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s.liveness, Liveness::Ended);
    assert_eq!(s.end_reason.as_deref(), Some("other"));
    assert_eq!(s.ended_at.as_deref(), Some("2026-11-14T09:00:01.000Z"));
    assert_eq!(w.objects().len(), 2, "nothing is deleted");
    // A second end keeps the first.
    w.hook(
        Harness::ClaudeCode,
        "session-end",
        format!(r#"{{"session_id":"{CC_ID}","reason":"logout"}}"#).as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).end_reason.as_deref(),
        Some("other")
    );
}

#[test]
fn a_resumed_session_with_the_same_id_is_active_again() {
    let w = World::new();
    for (event, rel) in [
        (
            "session-start",
            "muse/echo-provider/SessionStart.resume.json",
        ),
        ("session-end", "muse/echo-provider/SessionEnd.resume.json"),
        (
            "session-start",
            "muse/echo-provider/SessionStart.resume.json",
        ),
    ] {
        w.fixture(Harness::Muse, event, rel);
    }
    let all = w.sessions();
    assert_eq!(all.len(), 1);
    let resumed = &all[0];
    assert_eq!(resumed.liveness, Liveness::Active);
    assert_eq!(
        (resumed.end_reason.as_deref(), resumed.ended_at.as_deref()),
        (None, None)
    );
}

#[test]
fn compaction_and_ignored_events() {
    let w = World::new();
    w.fixture(Harness::Codex, "post-compact", "codex/PostCompact.json");
    let s = &w.sessions()[0];
    assert_eq!(s.start_source, Some(StartSource::Unknown));
    assert!(s.last_event_at.is_some());
    assert!(
        w.links().is_empty(),
        "compaction keeps the session ID: no link"
    );

    let w = World::new();
    let r = w.hook(
        Harness::ClaudeCode,
        "user-prompt-submit",
        b"{}",
        &HookEnv::default(),
    );
    assert_eq!(r.outcome, HookOutcome::Ignored);
    assert!(w.sessions().is_empty());
    assert_eq!(read(&w.store, |r| r.hook_events()).unwrap().len(), 1);
}

#[test]
fn claude_code_compaction_keeps_session_and_defers_fyi_to_session_start_compact() {
    // Existing session: PostCompact stamps last_event_at without advancing
    // last_fyi_at; SessionStart(source="compact") keeps the original start_source,
    // advances last_fyi_at, and creates no links.
    let w = World::new();
    w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    let after_start = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(after_start.start_source, Some(StartSource::Startup));
    assert!(after_start.last_fyi_at.is_some());

    let pc = w.fixture(
        Harness::ClaudeCode,
        "post-compact",
        "claude-code/PostCompact.manual.json",
    );
    assert_eq!(pc.outcome, HookOutcome::Ok);
    assert_eq!(pc.output, HookOutput::Nothing);
    let after_pc = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(after_pc.last_fyi_at, after_start.last_fyi_at);
    assert!(after_pc.last_event_at.is_some());
    assert!(w.links().is_empty());

    let ss = w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.compact.json",
    );
    assert_eq!(ss.outcome, HookOutcome::Ok);
    let after_ss = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(after_ss.start_source, Some(StartSource::Startup));
    assert!(after_ss.last_fyi_at.is_some());
    assert_eq!(w.sessions().len(), 1);
    assert!(w.links().is_empty());

    // Unseen session: PostCompact creates with StartSource::Unknown and leaves
    // last_fyi_at NULL; SessionStart(source="compact") upgrades start_source to
    // Compact and stamps last_fyi_at.
    let w2 = World::new();
    let pc2 = w2.fixture(
        Harness::ClaudeCode,
        "post-compact",
        "claude-code/PostCompact.manual.json",
    );
    assert_eq!(pc2.outcome, HookOutcome::Ok);
    assert_eq!(pc2.output, HookOutput::Nothing);
    let s2 = w2.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s2.start_source, Some(StartSource::Unknown));
    assert_eq!(s2.last_fyi_at, None);

    let ss2 = w2.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.compact.json",
    );
    assert_eq!(ss2.outcome, HookOutcome::Ok);
    let s2_after = w2.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s2_after.start_source, Some(StartSource::Compact));
    assert!(s2_after.last_fyi_at.is_some());
    assert_eq!(w2.sessions().len(), 1);
    assert!(w2.links().is_empty());
}

#[test]
fn a_presumed_dead_session_that_acts_again_is_active() {
    let w = World::new();
    w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    let s = w.session(Harness::ClaudeCode, CC_ID);
    write(&w.store, |tx| {
        tx.set_session_liveness(s.id, Liveness::PresumedDead, "2026-11-14T10:00:00.000Z")
    })
    .unwrap();
    // A `PostCompact` payload: the session start's own fields, renamed (a
    // mismatched `hook_event_name` is an error since E5).
    let compact = serde_json::json!({
        "session_id": CC_ID,
        "hook_event_name": "PostCompact",
        "trigger": "manual",
    });
    let r = w.hook(
        Harness::ClaudeCode,
        "post-compact",
        compact.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r.problem, None);
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).liveness,
        Liveness::Active
    );
}

// ---- P04-TS06: the same-process `continues` rule ----------------------------

fn start(w: &World, harness: Harness, id: &str, source: &str) {
    let r = w.hook(
        harness,
        "session-start",
        format!(r#"{{"session_id":"{id}","source":"{source}"}}"#).as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
}

fn end(w: &World, harness: Harness, id: &str, reason: &str) {
    w.hook(
        harness,
        "session-end",
        format!(r#"{{"session_id":"{id}","reason":"{reason}"}}"#).as_bytes(),
        &HookEnv::default(),
    );
}

fn clear_twice(w: &World, harness: Harness) {
    start(w, harness, "A", "startup");
    end(w, harness, "A", "clear");
    start(w, harness, "B", "clear");
}

fn continues(w: &World) -> Vec<(String, String, String, String, String)> {
    w.links()
        .iter()
        .filter(|l| l.kind == "continues")
        .map(|l| link_tuple(w, l))
        .collect()
}

#[test]
fn ts06_clear_in_the_same_process_links_continues() {
    let w = World::new().under_claude();
    clear_twice(&w, Harness::ClaudeCode);
    assert_eq!(
        continues(&w),
        [tuple(
            "B",
            "continues",
            "A",
            "inferred",
            "same-process-clear"
        )]
    );
}

#[test]
fn ts06_no_link_without_a_pid_or_a_start_time() {
    // No parent at all.
    let w = World::new();
    clear_twice(&w, Harness::ClaudeCode);
    assert!(continues(&w).is_empty());
    assert_eq!(w.session(Harness::ClaudeCode, "B").harness_pid, None);

    // A parent whose start time cannot be read: the PID is not recorded.
    let w = World::new();
    w.procs.parent(21008).process(21008, 1, "claude");
    clear_twice(&w, Harness::ClaudeCode);
    assert!(continues(&w).is_empty());
    let b = w.session(Harness::ClaudeCode, "B");
    assert_eq!((b.harness_pid, b.harness_pid_started), (None, None));
}

#[test]
fn ts06_no_link_when_the_process_differs_or_the_end_was_not_a_clear() {
    // Same PID, different start time (PID reuse).
    let w = World::new().under_claude();
    start(&w, Harness::ClaudeCode, "A", "startup");
    end(&w, Harness::ClaudeCode, "A", "clear");
    w.live.process(21008, "Sat Nov 14 08:30:00 2026");
    start(&w, Harness::ClaudeCode, "B", "clear");
    assert!(continues(&w).is_empty());

    // The same process, but A ended for another reason.
    let w = World::new().under_claude();
    start(&w, Harness::ClaudeCode, "A", "startup");
    end(&w, Harness::ClaudeCode, "A", "logout");
    start(&w, Harness::ClaudeCode, "B", "clear");
    assert!(continues(&w).is_empty());

    // The same process and a clear end, but B did not start from a clear.
    let w = World::new().under_claude();
    start(&w, Harness::ClaudeCode, "A", "startup");
    end(&w, Harness::ClaudeCode, "A", "clear");
    start(&w, Harness::ClaudeCode, "B", "startup");
    assert!(continues(&w).is_empty());
}

#[test]
fn ts06_three_sessions_in_one_process_chain_without_guessing() {
    let w = World::new().under_claude();
    clear_twice(&w, Harness::ClaudeCode);
    end(&w, Harness::ClaudeCode, "B", "clear");
    start(&w, Harness::ClaudeCode, "C", "clear");
    // Repeating C's start adds nothing.
    start(&w, Harness::ClaudeCode, "C", "clear");
    assert_eq!(
        continues(&w),
        [
            tuple("B", "continues", "A", "inferred", "same-process-clear"),
            tuple("C", "continues", "B", "inferred", "same-process-clear"),
        ]
    );
}

#[test]
/// Given Claude Code's /clear shape (an explicit end with reason clear),
/// each harness follows its own captured rule (P18): Muse links from any
/// ended same-process session; Codex links only a still-open one, because
/// Codex never ends the old session itself.
fn ts06_each_harness_follows_its_captured_clear_shape() {
    for (harness, command, links) in [
        (Harness::Muse, "muse-bin-1.4.20", true),
        (Harness::Codex, "codex", false),
    ] {
        let w = World::new();
        w.procs.parent(21008).process(21008, 1, command);
        w.live.process(21008, STARTED);
        clear_twice(&w, harness);
        assert_eq!(!continues(&w).is_empty(), links, "{harness}");
    }
}

#[test]
fn ts06_the_harness_pid_resolves_through_one_shell_or_stays_null() {
    let w = World::new();
    w.procs
        .parent(500)
        .process(500, 400, "/bin/zsh")
        .process(400, 1, "claude");
    w.live.process(400, STARTED).process(500, STARTED);
    let ports = HookPorts {
        processes: &w.procs,
        liveness: &w.live,
        records: &w.records,
    };
    let p = harness_process(Harness::ClaudeCode, &ports).unwrap();
    assert_eq!((p.pid, p.started.as_str()), (400, STARTED));
    assert_eq!(
        harness_process(Harness::Muse, &ports),
        None,
        "not Muse's binary"
    );

    // A login shell spelled `-zsh` is a shell too.
    let w = World::new();
    w.procs
        .parent(500)
        .process(500, 400, "-zsh")
        .process(400, 1, "claude");
    w.live.process(400, STARTED);
    let ports = HookPorts {
        processes: &w.procs,
        liveness: &w.live,
        records: &w.records,
    };
    assert_eq!(
        harness_process(Harness::ClaudeCode, &ports).map(|p| p.pid),
        Some(400)
    );

    // Two shells: only one level is stepped over.
    let w = World::new();
    w.procs
        .parent(600)
        .process(600, 500, "bash")
        .process(500, 400, "zsh")
        .process(400, 1, "claude");
    w.live.process(400, STARTED);
    let ports = HookPorts {
        processes: &w.procs,
        liveness: &w.live,
        records: &w.records,
    };
    assert_eq!(harness_process(Harness::ClaudeCode, &ports), None);

    // `ps` failing.
    let w = World::new();
    w.procs.parent(21008).fail();
    let ports = HookPorts {
        processes: &w.procs,
        liveness: &w.live,
        records: &w.records,
    };
    assert_eq!(harness_process(Harness::ClaudeCode, &ports), None);
}

#[test]
fn the_captured_parent_chains_resolve_to_the_harness() {
    for (harness, dir) in [
        (Harness::ClaudeCode, "claude-code"),
        (Harness::Muse, "muse"),
    ] {
        let mut checked = 0;
        for entry in std::fs::read_dir(root().join(dir)).unwrap() {
            let path = entry.unwrap().path();
            if !path.to_string_lossy().ends_with(".env.json") {
                continue;
            }
            let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let Some(chain) = v["parent_chain"].as_array() else {
                continue;
            };
            let w = World::new();
            w.procs.parent(v["ppid"].as_i64().unwrap());
            for p in chain {
                w.procs.process(
                    p["pid"].as_i64().unwrap(),
                    p["ppid"].as_i64().unwrap(),
                    p["comm"].as_str().unwrap(),
                );
                w.live.process(p["pid"].as_i64().unwrap(), STARTED);
            }
            let ports = HookPorts {
                processes: &w.procs,
                liveness: &w.live,
                records: &w.records,
            };
            assert_eq!(
                harness_process(harness, &ports).map(|p| p.pid),
                chain[0]["pid"].as_i64(),
                "{}",
                path.display()
            );
            checked += 1;
        }
        assert!(checked > 0, "{dir}");
    }
}

#[test]
fn a_subagent_event_naming_one_session_twice_links_nothing() {
    let w = World::new();
    for event in ["subagent-start", "subagent-stop"] {
        let r = w.hook(
            Harness::ClaudeCode,
            event,
            br#"{"session_id":"s","agent_id":"s"}"#,
            &HookEnv::default(),
        );
        assert_eq!((r.outcome, r.problem), (HookOutcome::Ok, None));
    }
    assert_eq!(w.sessions().len(), 1);
    assert_eq!(w.sessions()[0].liveness, Liveness::Active);
    assert!(w.links().is_empty());
}

// ---- review fixes: reopened sessions (D2, D3) --------------------------------

#[test]
fn d2_a_session_reopened_and_cleared_again_is_continued_again() {
    let w = World::new().under_claude();
    clear_twice(&w, Harness::ClaudeCode);
    start(&w, Harness::ClaudeCode, "A", "resume");
    end(&w, Harness::ClaudeCode, "A", "clear");
    start(&w, Harness::ClaudeCode, "D", "clear");
    assert_eq!(
        continues(&w),
        [
            tuple("B", "continues", "A", "inferred", "same-process-clear"),
            tuple("D", "continues", "A", "inferred", "same-process-clear"),
        ]
    );
}

#[test]
fn d2_a_session_resumed_in_a_new_process_is_continued_in_that_process() {
    let w = World::new().under_claude();
    clear_twice(&w, Harness::ClaudeCode);
    w.procs.parent(31000).process(31000, 1, "claude");
    w.live.process(31000, "Sat Nov 14 08:45:00 2026");
    start(&w, Harness::ClaudeCode, "A", "resume");
    end(&w, Harness::ClaudeCode, "A", "clear");
    start(&w, Harness::ClaudeCode, "D", "clear");
    assert_eq!(
        continues(&w),
        [
            tuple("B", "continues", "A", "inferred", "same-process-clear"),
            tuple("D", "continues", "A", "inferred", "same-process-clear"),
        ]
    );
    assert_eq!(w.session(Harness::ClaudeCode, "D").harness_pid, Some(31000));
}

#[test]
fn d3_an_ended_session_that_acts_is_active_again() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    let s = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s.liveness, Liveness::Active);
    assert_eq!((s.end_reason, s.ended_at), (None, None));
    assert_eq!(w.objects().len(), 2);

    // Start a real subagent before ending the parent so SubagentStop acts on
    // a known child rather than being ignored as an unstarted micro-agent.
    w.fixture(
        Harness::ClaudeCode,
        "subagent-start",
        "claude-code/SubagentStart.delegated.json",
    );
    // An end for the session itself keeps it ended (and keeps the first end).
    w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    let s = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s.liveness, Liveness::Ended);

    // A subagent stop ends the child and reopens nothing: neither the
    // child nor the ended parent it names (N3).
    w.fixture(
        Harness::ClaudeCode,
        "subagent-stop",
        "claude-code/SubagentStop.delegated.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "subagent-stop",
        "claude-code/SubagentStop.delegated.json",
    );
    let child = w.session(Harness::ClaudeCode, CC_AGENT);
    assert_eq!(child.liveness, Liveness::Ended);
    assert_eq!(child.end_reason.as_deref(), Some("subagent-stop"));
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).liveness,
        Liveness::Ended
    );

    // An unstarted SubagentStop (Claude Code internal micro-agents) is ignored
    // as UnstartedSession and never inserts a phantom child session.
    let phantom = w.hook(
        Harness::ClaudeCode,
        "subagent-stop",
        br#"{"session_id":"00000000-0000-4000-8000-000000000001","agent_id":"a9999999999999999","hook_event_name":"SubagentStop"}"#,
        &HookEnv::default(),
    );
    assert_eq!(phantom.outcome, HookOutcome::Ignored);
    assert!(
        w.sessions()
            .iter()
            .all(|s| s.harness_session_id != "a9999999999999999")
    );

    // Compaction from an ended session reopens it too.
    w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    // A real `PostCompact` shape: a mismatched `hook_event_name` is an
    // error since E5.
    let compact = serde_json::json!({
        "session_id": CC_ID,
        "hook_event_name": "PostCompact",
        "trigger": "manual",
    });
    let r = w.hook(
        Harness::ClaudeCode,
        "post-compact",
        compact.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r.problem, None);
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).liveness,
        Liveness::Active
    );
}

#[test]
fn n1_a_relative_workdir_registers_nothing_from_the_outer_repository() {
    let w = World::new().with_repo();
    let bash = |input: Value| {
        serde_json::json!({
            "session_id": "m", "cwd": DEMO, "tool_name": "bash", "tool_input": input,
            "tool_response": "{\"exit_code\":0,\"output\":\"\"}",
        })
        .to_string()
    };
    let r = w.hook(
        Harness::Muse,
        "post-tool-use",
        bash(serde_json::json!({"command": "git branch x-fix", "workdir": "proj"})).as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!((r.outcome, r.problem), (HookOutcome::Ok, None));
    assert!(
        w.objects().is_empty(),
        "the outer repository's branch is not registered"
    );

    // Without a workdir the session directory is the starting directory.
    w.hook(
        Harness::Muse,
        "post-tool-use",
        bash(serde_json::json!({"command": "git branch x-fix"})).as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(w.objects().len(), 1);
}

#[test]
fn n3_a_subagent_stop_never_reopens_its_ended_parent() {
    let w = World::new().under_claude();
    start(&w, Harness::ClaudeCode, "A", "startup");
    end(&w, Harness::ClaudeCode, "A", "clear");
    w.hook(
        Harness::ClaudeCode,
        "subagent-stop",
        br#"{"session_id":"A","agent_id":"ag1"}"#,
        &HookEnv::default(),
    );
    let a = w.session(Harness::ClaudeCode, "A");
    assert_eq!(a.liveness, Liveness::Ended);
    assert_eq!(a.end_reason.as_deref(), Some("clear"));
    assert!(a.ended_at.is_some());
    start(&w, Harness::ClaudeCode, "N", "clear");
    assert_eq!(
        continues(&w),
        [tuple(
            "N",
            "continues",
            "A",
            "inferred",
            "same-process-clear"
        )]
    );
    // A subagent start from the parent still reopens it.
    w.hook(
        Harness::ClaudeCode,
        "subagent-start",
        br#"{"session_id":"A","agent_id":"ag2"}"#,
        &HookEnv::default(),
    );
    assert_eq!(
        w.session(Harness::ClaudeCode, "A").liveness,
        Liveness::Active
    );
}

/// Review m7 (P14): a path that cannot be read at the registration type
/// check fails the whole event with `BROT101`: outcome `error`, nothing
/// registered, and the transaction (with its session) rolled back. The
/// fault is the last `lstat` of the written file in the event, the type
/// check's own.
#[test]
fn an_unreadable_path_at_the_type_check_fails_the_event() {
    use bitrot_sanitation_core::fakes::FsOp;
    let rel = "claude-code/PostToolUse.write-create.json";
    let path = PathBuf::from(format!("{DEMO}/notes.txt"));
    let lstats = |w: &World| {
        w.fs.calls()
            .iter()
            .filter(|c| c.op == FsOp::Lstat && c.path == path)
            .count()
    };
    let probe = World::new();
    probe.fs.file(&path);
    probe.fixture(Harness::ClaudeCode, "post-tool-use", rel);
    let n = lstats(&probe);
    assert!(n > 0);
    let w = World::new();
    w.fs.file(&path);
    w.fs.fail(FsOp::Lstat, &path, std::io::ErrorKind::PermissionDenied, n);
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        &fixture(rel),
        &env_of(rel),
    );
    assert_eq!((r.outcome, r.recorded), (HookOutcome::Error, true), "{r:?}");
    assert!(
        r.problem
            .as_deref()
            .unwrap_or_default()
            .starts_with("BROT101"),
        "{r:?}"
    );
    assert!(w.objects().is_empty());
    assert!(w.sessions().is_empty(), "the transaction rolled back");
}

// ---- Antigravity -----------------------------------------------------------

#[test]
fn antigravity_session_start_creates_session_without_guessing_a_pid() {
    let w = World::new();
    w.procs.parent(700).process(700, 1, "agy");
    w.live.process(700, STARTED);
    w.fixture(
        Harness::Antigravity,
        "session-start",
        "antigravity/SessionStart.json",
    );
    let s = w.session(Harness::Antigravity, CC_ID);
    assert_eq!(s.start_source, Some(StartSource::Startup));
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        s.transcript_path.as_deref(),
        Some(
            "/Users/USER/.gemini/antigravity-cli/brain/00000000-0000-4000-8000-000000000001/.system_generated/logs/transcript.jsonl"
        )
    );
    assert_eq!(
        (s.harness_pid, s.harness_pid_started.as_deref()),
        (None, None)
    );
    assert_eq!(s.liveness, Liveness::Active);

    // Payload with `workspacePaths` and no `cwd` or `hookEventName`.
    w.fixture(
        Harness::Antigravity,
        "session-start",
        "antigravity/SessionStart.workspace-paths.json",
    );
    let s2 = w.session(Harness::Antigravity, "00000000-0000-4000-8000-000000000002");
    assert_eq!(s2.start_cwd.as_deref(), Some(DEMO));
}

#[test]
fn antigravity_post_tool_use_registers_worktree_branch_and_created_files_only() {
    let w = World::new().with_repo();
    // Failed run_command registers nothing.
    let r = w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.run-command-failed.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    assert!(w.objects().is_empty());

    // Successful run_command registers worktree and branch.
    w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.run-command-worktree.json",
    );
    let keys: Vec<String> = w.objects().into_iter().map(|o| o.locator_key).collect();
    assert_eq!(
        keys,
        [
            "worktree:/Users/USER/src/demo/wt/x-fix?repo=/Users/USER/src/demo/.git",
            "branch:/Users/USER/src/demo/.git#refs/heads/x-fix",
        ]
    );

    // File writes outside a git repo: overwrite and append register nothing;
    // fresh write_file and write_to_file creations register the file.
    let w2 = World::new();
    w2.fs.file(format!("{DEMO}/notes.txt"));
    w2.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.write-file-overwrite.json",
    );
    w2.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.write-file-append.json",
    );
    w2.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.write-to-file-overwrite.json",
    );
    assert!(w2.objects().is_empty(), "overwrite/append register nothing");

    w2.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.write-file-create.json",
    );
    assert_eq!(w2.objects().len(), 1);
    assert_eq!(w2.objects()[0].type_key, "file");
    assert!(w2.objects()[0].needs_validation);

    let w3 = World::new();
    w3.fs.file(format!("{DEMO}/notes.txt"));
    w3.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.write-to-file-create.json",
    );
    assert_eq!(w3.objects().len(), 1);

    // Internal files under ~/.gemini are excluded from automatic registration.
    let w4 = World::new();
    let artifact = format!("{HOME}/.gemini/antigravity-cli/brain/s1/plan.md");
    w4.fs.file(&artifact);
    let payload = serde_json::json!({
        "conversationId": CC_ID,
        "cwd": DEMO,
        "hookEventName": "PostToolUse",
        "error": "",
        "toolCall": {
            "name": "write_file",
            "args": {"Path": artifact}
        }
    });
    w4.hook(
        Harness::Antigravity,
        "post-tool-use",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert!(w4.objects().is_empty(), "~/.gemini artifacts are excluded");
}

#[test]
fn antigravity_stop_stamps_last_event_without_ending_the_session() {
    let w = World::new();
    w.fixture(
        Harness::Antigravity,
        "session-start",
        "antigravity/SessionStart.json",
    );
    let before = w.session(Harness::Antigravity, CC_ID);
    let r = w.fixture(Harness::Antigravity, "stop", "antigravity/Stop.json");
    assert_eq!(r.outcome, HookOutcome::Ok);
    let after = w.session(Harness::Antigravity, CC_ID);
    assert_eq!(
        after.liveness,
        Liveness::Active,
        "Stop is turn-end, not session-end"
    );
    assert_eq!(after.ended_at, None);
    assert_eq!(after.end_reason, None);
    assert_ne!(after.last_event_at, before.last_event_at);
}

#[test]
fn antigravity_post_tool_use_result_registers_pr_and_rejects_nonzero_exit() {
    let w = World::new().with_repo();
    // Non-zero exit code in `result` with empty `error` marks failed and registers nothing.
    let r = w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.run-command-exit-nonzero.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    assert!(
        w.objects().is_empty(),
        "non-zero exit in result registers nothing"
    );
    assert!(
        w.links().is_empty(),
        "rootConversationId == conversationId creates no self-link"
    );

    // Exit 0 `gh pr create` with wrapped `result` registers the PR object.
    let r = w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.run-command-pr.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    let objects = w.objects();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].type_key, "pr");
    assert_eq!(
        objects[0].locator_key,
        "pr:https://github.com/acme/demo/pull/42"
    );
    assert!(objects[0].needs_validation);
    let regs = w.registrations(&objects[0]);
    assert_eq!(regs[0].source, Source::Hook);
    assert_eq!(regs[0].origin, "post-tool-use:gh-pr-create");
    assert!(w.links().is_empty(), "still no self-link");
}

#[test]
fn antigravity_root_conversation_id_links_subagent_across_events() {
    const AGY_CHILD: &str = "00000000-0000-4000-8000-000000000010";
    const PARENT_TRANSCRIPT: &str = "/Users/USER/.gemini/antigravity-cli/brain/00000000-0000-4000-8000-000000000001/.system_generated/logs/transcript.jsonl";
    const CHILD_TRANSCRIPT: &str = "/Users/USER/.gemini/antigravity-cli/brain/00000000-0000-4000-8000-000000000010/.system_generated/logs/transcript.jsonl";

    let mut w = World::new().with_repo();
    w.config.guard.mode = GuardMode::Warn;

    // 1. Parent starts, then subagent starts -> `parent spawned child` link created right on SessionStart.
    w.fixture(
        Harness::Antigravity,
        "session-start",
        "antigravity/SessionStart.json",
    );
    let sub_start = w.fixture(
        Harness::Antigravity,
        "session-start",
        "antigravity/SessionStart.subagent.json",
    );
    assert_eq!(sub_start.outcome, HookOutcome::Ok);
    assert_eq!(sub_start.output, HookOutput::Nothing);

    let parent = w.session(Harness::Antigravity, CC_ID);
    let child = w.session(Harness::Antigravity, AGY_CHILD);
    assert_eq!(parent.start_source, Some(StartSource::Startup));
    assert_eq!(parent.transcript_path.as_deref(), Some(PARENT_TRANSCRIPT));
    assert_eq!(child.start_source, Some(StartSource::Subagent));
    assert_eq!(child.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(child.transcript_path.as_deref(), Some(CHILD_TRANSCRIPT));

    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert_eq!(
        links,
        [tuple(
            CC_ID,
            "spawned",
            AGY_CHILD,
            "hook",
            "payload.rootConversationId"
        )]
    );
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events[1].session_id, Some(child.id));

    // 2. Subagent PreToolUse and PostToolUse attribute work to child, visible in parent's scope.
    w.fixture(
        Harness::Antigravity,
        "pre-tool",
        "antigravity/PreToolUse.subagent-run-command.json",
    );
    w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.subagent-worktree.json",
    );
    assert_eq!(w.objects().len(), 2);
    for o in w.objects() {
        assert_eq!(
            w.registrations(&o)[0].session_id,
            Some(child.id),
            "{}",
            o.locator_key
        );
    }
    let parent_scope = read(&w.store, |r| r.related_objects(parent.id)).unwrap();
    assert_eq!(
        parent_scope.len(),
        2,
        "child's objects are visible in parent's D-21 scope"
    );

    // 3. Subagent Stop stamps child and keeps it active without duplicating the link.
    let before_stop = w.session(Harness::Antigravity, AGY_CHILD).last_event_at;
    w.fixture(
        Harness::Antigravity,
        "stop",
        "antigravity/Stop.subagent.json",
    );
    let after_stop = w.session(Harness::Antigravity, AGY_CHILD);
    assert_eq!(after_stop.liveness, Liveness::Active);
    assert_ne!(after_stop.last_event_at, before_stop);
    assert_eq!(w.links().len(), 1, "spawned link stays idempotent");

    // 4. Cold subagent Stop (missed SessionStart for both parent and child):
    //    creates link, backfills child's transcript/cwd, and does NOT put child's transcript on parent.
    let cold = World::new();
    cold.fixture(
        Harness::Antigravity,
        "stop",
        "antigravity/Stop.subagent.json",
    );
    let cold_parent = cold.session(Harness::Antigravity, CC_ID);
    let cold_child = cold.session(Harness::Antigravity, AGY_CHILD);
    assert_eq!(cold_parent.start_source, Some(StartSource::Unknown));
    assert_eq!(
        cold_parent.transcript_path, None,
        "child transcript must not leak onto parent"
    );
    assert_eq!(cold_child.start_source, Some(StartSource::Subagent));
    assert_eq!(cold_child.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        cold_child.transcript_path.as_deref(),
        Some(CHILD_TRANSCRIPT)
    );
    let cold_links: Vec<_> = cold.links().iter().map(|l| link_tuple(&cold, l)).collect();
    assert_eq!(
        cold_links,
        [tuple(
            CC_ID,
            "spawned",
            AGY_CHILD,
            "hook",
            "payload.rootConversationId"
        )]
    );
}

#[test]
fn missed_session_start_backfills_transcript_and_start_cwd_without_overwriting() {
    const AGY_TRANSCRIPT: &str = "/Users/USER/.gemini/antigravity-cli/brain/00000000-0000-4000-8000-000000000001/.system_generated/logs/transcript.jsonl";

    // 1. Cold PostToolUse (no prior SessionStart) backfills start_cwd and transcript_path,
    //    allowing transcript-mtime liveness to mark the session presumed-dead once stale.
    let w = World::new().with_repo();
    w.fixture(
        Harness::Antigravity,
        "post-tool-use",
        "antigravity/PostToolUse.run-command-worktree.json",
    );
    let s = w.session(Harness::Antigravity, CC_ID);
    assert_eq!(s.start_source, Some(StartSource::Unknown));
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(s.transcript_path.as_deref(), Some(AGY_TRANSCRIPT));
    assert_eq!(
        (s.harness_pid, s.harness_pid_started.as_deref()),
        (None, None)
    );

    // Verify liveness can now detect staleness on this missed-SessionStart session.
    let stale_time = jiff::Timestamp::from_second(1_794_474_000)
        .unwrap()
        .checked_sub(jiff::SignedDuration::from_hours(7))
        .unwrap();
    w.live.modified_at(AGY_TRANSCRIPT, stale_time);
    let svc = Services {
        store: &w.store,
        types: &w.types,
        ports: Ports {
            fs: &w.fs,
            git: &w.git,
        },
        clock: &w.clock,
        host: &w.host,
    };
    svc.liveness_apply(
        &w.live,
        bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
    )
    .unwrap();
    assert_eq!(
        w.session(Harness::Antigravity, CC_ID).liveness,
        Liveness::PresumedDead
    );

    // 2. Cold Stop (no prior SessionStart) backfills start_cwd and transcript_path.
    let w_stop = World::new();
    w_stop.fixture(Harness::Antigravity, "stop", "antigravity/Stop.json");
    let s_stop = w_stop.session(Harness::Antigravity, CC_ID);
    assert_eq!(s_stop.start_source, Some(StartSource::Unknown));
    assert_eq!(s_stop.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(s_stop.transcript_path.as_deref(), Some(AGY_TRANSCRIPT));

    // 3. Pre-existing DB session row with NULL start_cwd and NULL transcript_path gets backfilled.
    let w_pre = World::new();
    write(&w_pre.store, |tx| {
        tx.insert_session(
            &Harness::Antigravity.slug(),
            CC_ID,
            StartSource::Unknown,
            "2026-11-14T08:00:00.000Z",
        )
    })
    .unwrap();
    let before = w_pre.session(Harness::Antigravity, CC_ID);
    assert_eq!((before.start_cwd, before.transcript_path), (None, None));
    w_pre.fixture(Harness::Antigravity, "stop", "antigravity/Stop.json");
    let after = w_pre.session(Harness::Antigravity, CC_ID);
    assert_eq!(after.start_source, Some(StartSource::Unknown));
    assert_eq!(after.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(after.transcript_path.as_deref(), Some(AGY_TRANSCRIPT));

    // 4. Existing non-null start_cwd, transcript_path, start_source, and harness_pid are NEVER overwritten.
    let w_keep = World::new().under_claude();
    let start_payload = serde_json::json!({
        "session_id": CC_ID,
        "source": "startup",
        "cwd": "/w/original",
        "transcript_path": "/t/original.jsonl",
        "hook_event_name": "SessionStart",
    });
    w_keep.hook(
        Harness::ClaudeCode,
        "session-start",
        start_payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    let tool_payload = serde_json::json!({
        "session_id": CC_ID,
        "cwd": "/w/later",
        "transcript_path": "/t/later.jsonl",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "true"},
        "tool_response": {"stdout": ""},
    });
    w_keep.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        tool_payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    let kept = w_keep.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(kept.start_source, Some(StartSource::Startup));
    assert_eq!(kept.start_cwd.as_deref(), Some("/w/original"));
    assert_eq!(kept.transcript_path.as_deref(), Some("/t/original.jsonl"));
    assert_eq!(kept.harness_pid, Some(21008));
    assert_eq!(kept.harness_pid_started.as_deref(), Some(STARTED));

    // 5. Backfilling transcript_path on a session with an existing harness_pid preserves harness_pid.
    let w_pid = World::new().under_claude();
    let start_no_transcript = serde_json::json!({
        "session_id": CC_ID,
        "source": "startup",
        "cwd": "/w/original",
        "hook_event_name": "SessionStart",
    });
    w_pid.hook(
        Harness::ClaudeCode,
        "session-start",
        start_no_transcript.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(
        w_pid.session(Harness::ClaudeCode, CC_ID).transcript_path,
        None
    );
    w_pid.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        tool_payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    let with_pid = w_pid.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(with_pid.start_cwd.as_deref(), Some("/w/original"));
    assert_eq!(with_pid.transcript_path.as_deref(), Some("/t/later.jsonl"));
    assert_eq!(with_pid.harness_pid, Some(21008));
    assert_eq!(with_pid.harness_pid_started.as_deref(), Some(STARTED));

    // 6. Claude Code subagent PostToolUse carries the parent's transcript_path, never the child's.
    let w_cc_sub = World::new();
    w_cc_sub.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-ls.json",
    );
    let cc_parent = w_cc_sub.session(Harness::ClaudeCode, CC_ID);
    let cc_child = w_cc_sub.session(Harness::ClaudeCode, CC_AGENT);
    assert_eq!(
        cc_parent.transcript_path.as_deref(),
        Some(
            "/Users/USER/.claude/projects/-Users-USER-src-demo/00000000-0000-4000-8000-000000000001.jsonl"
        )
    );
    assert_eq!(
        cc_child.transcript_path, None,
        "Claude Code parent transcript must not be backfilled onto child"
    );
}

#[test]
fn antigravity_promoted_subagent_keeps_subagent_source_when_backfilling_cwd() {
    let w = World::new();
    // 1. Child first seen via Stop without rootConversationId and without cwd:
    //    stored with StartSource::Unknown and start_cwd = None.
    let cold_child = serde_json::json!({
        "conversationId": "00000000-0000-4000-8000-000000000099",
        "hookEventName": "Stop",
    });
    let r1 = w.hook(
        Harness::Antigravity,
        "stop",
        cold_child.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r1.outcome, HookOutcome::Ok);
    let before = w.session(Harness::Antigravity, "00000000-0000-4000-8000-000000000099");
    assert_eq!(before.start_source, Some(StartSource::Unknown));
    assert_eq!(before.start_cwd, None);

    // 2. Later Stop supplies rootConversationId and cwd: spawned() promotes
    //    Unknown -> Subagent and backfill_session_meta must keep Subagent.
    let promoted = serde_json::json!({
        "conversationId": "00000000-0000-4000-8000-000000000099",
        "rootConversationId": "00000000-0000-4000-8000-000000000001",
        "hookEventName": "Stop",
        "cwd": DEMO,
    });
    let r2 = w.hook(
        Harness::Antigravity,
        "stop",
        promoted.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r2.outcome, HookOutcome::Ok);
    let after = w.session(Harness::Antigravity, "00000000-0000-4000-8000-000000000099");
    assert_eq!(
        after.start_source,
        Some(StartSource::Subagent),
        "backfilling start_cwd must not revert promoted Subagent back to Unknown"
    );
    assert_eq!(after.start_cwd.as_deref(), Some(DEMO));
}

// ---- Pi --------------------------------------------------------------------

#[test]
fn pi_session_start_records_transcript_lineage_and_binary_pid_policy() {
    // 1. Node-hosted Pi (`ps -o comm=` = `node`) does not guess a PID.
    let w = World::new();
    w.procs.parent(710).process(710, 1, "node");
    w.live.process(710, STARTED);
    w.fixture(Harness::Pi, "session-start", "pi/SessionStart.json");
    let s1 = w.session(Harness::Pi, CC_ID);
    assert_eq!(s1.start_source, Some(StartSource::Startup));
    assert_eq!(s1.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        s1.transcript_path.as_deref(),
        Some(
            "/Users/USER/.pi/agent/sessions/--Users-USER-src-demo--/2026-12-17T00-00-00-000Z_00000000-0000-4000-8000-000000000001.jsonl"
        )
    );
    assert_eq!(
        (s1.harness_pid, s1.harness_pid_started.as_deref()),
        (None, None)
    );
    assert_eq!(s1.liveness, Liveness::Active);

    // 2. `/new` (`clearedFrom`) creates a `continues` link, `/fork` and CLI
    //    `--fork` (`forkedFrom`) create `forked_from` links.
    w.fixture(Harness::Pi, "session-start", "pi/SessionStart.new.json");
    let s2 = w.session(Harness::Pi, "00000000-0000-4000-8000-000000000002");
    assert_eq!(s2.start_source, Some(StartSource::Clear));
    let s2_links = read(&w.store, |r| r.session_links(s2.id)).unwrap();
    assert!(
        s2_links
            .iter()
            .any(|l| l.src == s2.id && l.dst == s1.id && l.kind == "continues"),
        "{s2_links:?}"
    );

    w.fixture(Harness::Pi, "session-start", "pi/SessionStart.fork.json");
    let s3 = w.session(Harness::Pi, "00000000-0000-4000-8000-000000000003");
    assert_eq!(s3.start_source, Some(StartSource::Fork));
    let s3_links = read(&w.store, |r| r.session_links(s3.id)).unwrap();
    assert!(
        s3_links
            .iter()
            .any(|l| l.src == s3.id && l.dst == s1.id && l.kind == "forked_from"),
        "{s3_links:?}"
    );

    w.fixture(
        Harness::Pi,
        "session-start",
        "pi/SessionStart.cli-fork.json",
    );
    let s4 = w.session(Harness::Pi, "00000000-0000-4000-8000-000000000004");
    assert_eq!(s4.start_source, Some(StartSource::Fork));
    let s4_links = read(&w.store, |r| r.session_links(s4.id)).unwrap();
    assert!(
        s4_links
            .iter()
            .any(|l| l.src == s4.id && l.dst == s1.id && l.kind == "forked_from"),
        "{s4_links:?}"
    );

    // 3. Standalone Bun-compiled `pi` binary records `harness_pid`.
    let w_bin = World::new();
    w_bin
        .procs
        .parent(720)
        .process(720, 1, "/opt/homebrew/bin/pi");
    w_bin.live.process(720, STARTED);
    w_bin.fixture(Harness::Pi, "session-start", "pi/SessionStart.json");
    let sb = w_bin.session(Harness::Pi, CC_ID);
    assert_eq!(
        (sb.harness_pid, sb.harness_pid_started.as_deref()),
        (Some(720), Some(STARTED))
    );
}

#[test]
fn pi_post_tool_use_registers_worktree_branch_pr_and_excludes_dot_pi() {
    let w = World::new().with_repo();
    // Failed bash registers nothing.
    let r = w.fixture(
        Harness::Pi,
        "post-tool-use",
        "pi/PostToolUse.bash-failed.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    assert!(w.objects().is_empty());

    // Successful bash registers worktree and branch.
    w.fixture(
        Harness::Pi,
        "post-tool-use",
        "pi/PostToolUse.bash-worktree.json",
    );
    // Successful `gh pr create` registers the PR URL from output.
    w.fixture(Harness::Pi, "post-tool-use", "pi/PostToolUse.bash-pr.json");
    let keys: Vec<String> = w.objects().into_iter().map(|o| o.locator_key).collect();
    assert_eq!(
        keys,
        [
            "worktree:/Users/USER/src/demo/wt/x-fix?repo=/Users/USER/src/demo/.git",
            "branch:/Users/USER/src/demo/.git#refs/heads/x-fix",
            "pr:https://github.com/acme/demo/pull/42",
        ]
    );

    // `write` maps to `FileChange::Unknown` (D5: never guesses create vs overwrite),
    // and `powershell` is untracked.
    let w2 = World::new();
    w2.fs.file(format!("{DEMO}/notes.txt"));
    w2.fixture(Harness::Pi, "post-tool-use", "pi/PostToolUse.write.json");
    let ps = w2.fixture(
        Harness::Pi,
        "post-tool-use",
        "pi/PostToolUse.powershell.json",
    );
    assert_eq!(ps.outcome, HookOutcome::Ignored);
    assert!(w2.objects().is_empty());

    // Internal files under `~/.pi` are excluded by HOME_EXCLUSIONS (even for
    // harnesses that report FileChange::Created).
    let w3 = World::new();
    let pi_file = format!("{HOME}/.pi/agent/sessions/demo.jsonl");
    w3.fs.file(&pi_file);
    let payload = serde_json::json!({
        "conversationId": CC_ID,
        "cwd": DEMO,
        "hookEventName": "PostToolUse",
        "error": "",
        "toolCall": {
            "name": "write_file",
            "args": {"Path": pi_file}
        }
    });
    w3.hook(
        Harness::Antigravity,
        "post-tool-use",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert!(w3.objects().is_empty(), "~/.pi files are excluded");
}

#[test]
fn pi_session_end_reload_stays_active_and_quit_ends_session() {
    let w = World::new();
    w.fixture(Harness::Pi, "session-start", "pi/SessionStart.json");
    let before = w.session(Harness::Pi, CC_ID);

    // `/reload` maps to ExecutionEnded so the session stays active.
    let r = w.fixture(Harness::Pi, "session-end", "pi/SessionEnd.reload.json");
    assert_eq!(r.outcome, HookOutcome::Ok);
    let after_reload = w.session(Harness::Pi, CC_ID);
    assert_eq!(after_reload.liveness, Liveness::Active);
    assert_eq!(after_reload.ended_at, None);
    assert_ne!(after_reload.last_event_at, before.last_event_at);

    // `quit` marks the session ended.
    let r = w.fixture(Harness::Pi, "session-end", "pi/SessionEnd.quit.json");
    assert_eq!(r.outcome, HookOutcome::Ok);
    let after_quit = w.session(Harness::Pi, CC_ID);
    assert_eq!(after_quit.liveness, Liveness::Ended);
    assert_eq!(after_quit.end_reason.as_deref(), Some("quit"));
}

// ---- DeepSeek Harness ----------------------------------------------------

#[test]
fn deepseek_harness_session_start_records_transcript_and_skips_pid() {
    let w = World::new().under_claude();
    let r = w.fixture(
        Harness::DeepSeekHarness,
        "session-start",
        "deepseek-harness/SessionStart.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    let s = w.session(Harness::DeepSeekHarness, CC_ID);
    assert_eq!(s.start_source, Some(StartSource::Startup));
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        s.transcript_path.as_deref(),
        Some(
            "/Users/USER/.dsh/sessions/--Users-USER-src-demo--/00000000-0000-4000-8000-000000000001/session.v4.jsonl.zstd"
        )
    );
    assert_eq!(
        s.harness_pid, None,
        "dsh runs in-process without a harness PID"
    );
    assert_eq!(s.harness_pid_started, None);
    assert_eq!(s.liveness, Liveness::Active);

    // Rewind/fork creates a forked_from link from parentSession.
    let fork = w.fixture(
        Harness::DeepSeekHarness,
        "session-start",
        "deepseek-harness/SessionStart.fork-rewind.json",
    );
    assert_eq!(fork.outcome, HookOutcome::Ok);
    assert_eq!(
        w.links()
            .iter()
            .map(|l| link_tuple(&w, l))
            .collect::<Vec<_>>(),
        [tuple(
            "00000000-0000-4000-8000-000000000002",
            "forked_from",
            CC_ID,
            "hook",
            "payload.forkedFrom",
        )]
    );

    // SessionEnd marks the started session ended with reason "disposed".
    let ended = w.fixture(
        Harness::DeepSeekHarness,
        "session-end",
        "deepseek-harness/SessionEnd.json",
    );
    assert_eq!(ended.outcome, HookOutcome::Ok);
    let after = w.session(Harness::DeepSeekHarness, CC_ID);
    assert_eq!(after.liveness, Liveness::Ended);
    assert_eq!(after.end_reason.as_deref(), Some("disposed"));
}

#[test]
fn deepseek_harness_tools_register_worktree_pr_and_files_and_exclude_dsh_home() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::DeepSeekHarness,
        "tool-after",
        "deepseek-harness/ToolAfter.bash-worktree.json",
    );
    let objs = w.objects();
    let types: Vec<&str> = objs.iter().map(|o| o.type_key.as_str()).collect();
    assert_eq!(types, ["worktree", "branch"]);
    assert!(objs.iter().all(|o| o.needs_validation));

    // Failed bash, background bash, persistent PTY failure, and remote host register nothing.
    for rel in [
        "deepseek-harness/ToolAfter.bash-failed.json",
        "deepseek-harness/ToolAfter.bash-background.json",
        "deepseek-harness/ToolAfter.bash-pty-failed.json",
        "deepseek-harness/ToolAfter.bash-remote.json",
    ] {
        let before = w.objects().len();
        w.fixture(Harness::DeepSeekHarness, "tool-after", rel);
        assert_eq!(w.objects().len(), before, "{rel} must register nothing");
    }

    // `gh pr create` stdout registers the PR object.
    w.fixture(
        Harness::DeepSeekHarness,
        "tool-after",
        "deepseek-harness/ToolAfter.bash-pr-create.json",
    );
    assert!(
        w.objects()
            .iter()
            .any(|o| o.type_key == "pr" && o.locator_key.contains("acme/demo/pull/42"))
    );

    // File writes outside a git work tree: `write` create registers, `update` does not.
    let w2 = World::new();
    w2.fs.file(format!("{DEMO}/notes.txt"));
    w2.fs.file(format!("{DEMO}/existing.txt"));
    w2.fs.file(format!("{DEMO}/created.txt"));
    w2.fixture(
        Harness::DeepSeekHarness,
        "tool-after",
        "deepseek-harness/ToolAfter.write-create.json",
    );
    assert_eq!(w2.objects().len(), 1);
    w2.fixture(
        Harness::DeepSeekHarness,
        "tool-after",
        "deepseek-harness/ToolAfter.write-update.json",
    );
    assert_eq!(w2.objects().len(), 1, "write update must not register");
    w2.fixture(
        Harness::DeepSeekHarness,
        "tool-after",
        "deepseek-harness/ToolAfter.str-replace-create.json",
    );
    assert_eq!(w2.objects().len(), 2, "str_replace_editor create registers");

    // Internal files under ~/.dsh are excluded from automatic registration.
    let w3 = World::new();
    let internal = format!("{HOME}/.dsh/sessions/--Users-USER--/s1/session.v4.jsonl");
    w3.fs.file(&internal);
    let payload = serde_json::json!({
        "sessionId": CC_ID,
        "cwd": DEMO,
        "tool": "write",
        "input": { "file_path": internal },
        "result": {
            "isError": false,
            "value": { "path": internal, "operation": "create" }
        }
    });
    w3.hook(
        Harness::DeepSeekHarness,
        "tool-after",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert!(w3.objects().is_empty(), "~/.dsh internals are excluded");
}

#[test]
fn deepseek_harness_subagent_lifecycle_links_parent_and_ends_child() {
    let w = World::new();
    let child_id = "00000000-0000-4000-8000-000000000003";
    w.fixture(
        Harness::DeepSeekHarness,
        "session-start",
        "deepseek-harness/SessionStart.json",
    );
    w.fixture(
        Harness::DeepSeekHarness,
        "subagent-start",
        "deepseek-harness/SubagentStart.json",
    );
    assert_eq!(
        w.links()
            .iter()
            .map(|l| link_tuple(&w, l))
            .collect::<Vec<_>>(),
        [tuple(
            CC_ID,
            "spawned",
            child_id,
            "hook",
            "payload.parentSessionId",
        )]
    );
    assert_eq!(
        w.session(Harness::DeepSeekHarness, child_id).liveness,
        Liveness::Active
    );
    w.fixture(
        Harness::DeepSeekHarness,
        "subagent-stop",
        "deepseek-harness/SubagentStop.json",
    );
    assert_eq!(
        w.session(Harness::DeepSeekHarness, child_id).liveness,
        Liveness::Ended
    );

    // Subagent-origin `agent/created` (`session-start` with `origin: "subagent"`,
    // `parentSession`, and `transcriptPath`) links parent -> child and stores
    // the child's own transcript/cwd on the child (never on the parent) while
    // emitting no stdout context.
    let w2 = World::new();
    let child_transcript = "/home/u/.dsh/sessions/--Users-u-demo--/child-1/session.v4.jsonl.zstd";
    let payload = serde_json::json!({
        "sessionId": "child-1",
        "source": "startup",
        "origin": "subagent",
        "parentSession": "parent-1",
        "cwd": "/Users/u/demo/sub",
        "transcriptPath": child_transcript
    });
    let report = w2.hook(
        Harness::DeepSeekHarness,
        "session-start",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(
        report.output,
        HookOutput::Nothing,
        "subagent-origin start must emit empty stdout"
    );
    let parent = w2.session(Harness::DeepSeekHarness, "parent-1");
    let child = w2.session(Harness::DeepSeekHarness, "child-1");
    assert_eq!(parent.transcript_path, None);
    assert_eq!(parent.start_cwd, None);
    assert_eq!(child.transcript_path.as_deref(), Some(child_transcript));
    assert_eq!(child.start_cwd.as_deref(), Some("/Users/u/demo/sub"));
    assert_eq!(child.start_source, Some(StartSource::Subagent));
    assert_eq!(
        w2.links()
            .iter()
            .map(|l| link_tuple(&w2, l))
            .collect::<Vec<_>>(),
        [tuple(
            "parent-1",
            "spawned",
            "child-1",
            "hook",
            "payload.parentSessionId",
        )]
    );
}

// ---- P18: /clear continuation links beyond Claude Code ---------------------

impl World {
    fn under(self, pid: i64, command: &str) -> Self {
        self.procs.parent(pid).process(pid, 1, command);
        self.live.process(pid, STARTED);
        self
    }
}

#[test]
fn p18_muse_clear_in_the_same_process_links_continues() {
    // Muse ends the old session with reason "other", then starts the new one.
    let w = World::new().under(900, "muse-bin-1.4.25");
    start(&w, Harness::Muse, "A", "startup");
    end(&w, Harness::Muse, "A", "other");
    start(&w, Harness::Muse, "B", "clear");
    assert_eq!(
        continues(&w),
        [tuple(
            "B",
            "continues",
            "A",
            "inferred",
            "same-process-clear"
        )]
    );
    // Another process: no link.
    let w = World::new().under(900, "muse-bin-1.4.25");
    start(&w, Harness::Muse, "A", "startup");
    end(&w, Harness::Muse, "A", "other");
    w.live.process(900, "Sat Nov 14 09:00:00 2026");
    start(&w, Harness::Muse, "B", "clear");
    assert!(continues(&w).is_empty());
}

#[test]
fn p18_codex_clear_links_the_open_session_and_ends_it() {
    // Codex sends no end for the old session.
    let w = World::new().under(700, "codex");
    start(&w, Harness::Codex, "A", "startup");
    start(&w, Harness::Codex, "B", "clear");
    assert_eq!(
        continues(&w),
        [tuple(
            "B",
            "continues",
            "A",
            "inferred",
            "same-process-clear"
        )]
    );
    let a = w.session(Harness::Codex, "A");
    assert_eq!(a.end_reason.as_deref(), Some("clear"));
    // Without a harness process, nothing is linked or ended.
    let w = World::new();
    start(&w, Harness::Codex, "A", "startup");
    start(&w, Harness::Codex, "B", "clear");
    assert!(continues(&w).is_empty());
    assert_eq!(w.session(Harness::Codex, "A").end_reason, None);
}

#[test]
fn p18_codex_clear_never_takes_a_subagent_for_the_old_session() {
    let w = World::new().under(700, "codex");
    start(&w, Harness::Codex, "A", "startup");
    w.hook(
        Harness::Codex,
        "subagent-start",
        br#"{"session_id":"A","agent_id":"K","agent_type":"default"}"#,
        &HookEnv::default(),
    );
    start(&w, Harness::Codex, "B", "clear");
    assert_eq!(
        continues(&w),
        [tuple(
            "B",
            "continues",
            "A",
            "inferred",
            "same-process-clear"
        )]
    );
    assert_eq!(w.session(Harness::Codex, "K").end_reason, None);
}

#[test]
fn p18_opencode_cleared_from_links_continues() {
    let w = World::new();
    w.hook(
        Harness::OpenCode,
        "session-created",
        br#"{"data":{"sessionID":"ses_OLD"}}"#,
        &HookEnv::default(),
    );
    w.hook(
        Harness::OpenCode,
        "session-created",
        br#"{"data":{"sessionID":"ses_NEW"},"clearedFrom":"ses_OLD"}"#,
        &HookEnv::default(),
    );
    assert_eq!(
        continues(&w),
        [tuple(
            "ses_NEW",
            "continues",
            "ses_OLD",
            "inferred",
            "payload.clearedFrom"
        )]
    );
    assert_eq!(
        w.session(Harness::OpenCode, "ses_NEW").start_source,
        Some(StartSource::Clear)
    );
    // Without clearedFrom, nothing changes.
    let w = World::new();
    w.hook(
        Harness::OpenCode,
        "session-created",
        br#"{"data":{"sessionID":"ses_NEW"}}"#,
        &HookEnv::default(),
    );
    assert!(continues(&w).is_empty());
}

// ---- P20: unstarted SessionEnd ignored without creating a session row -------

#[test]
fn p20_ts01_unstarted_session_end_is_ignored_without_creating_a_session() {
    // Claude Code's captured `--resume` / `--fork-session` unstarted SessionEnd
    // must not pollute `sessions` with an ended `unknown` session row.
    let w = World::new();
    let r = w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.unstarted.json",
    );
    assert_eq!(r.outcome, HookOutcome::Ignored);
    assert_eq!(r.ignored, Some(IgnoreReason::UnstartedSession));
    assert!(r.recorded);
    assert!(
        !r.needs_log(),
        "ignored unstarted end must not spam hook.log"
    );
    assert!(
        w.sessions().is_empty(),
        "no bogus ended unknown session created"
    );
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].harness, Harness::ClaudeCode);
    assert_eq!(events[0].event, "session-end");
    assert_eq!(events[0].outcome, HookOutcome::Ignored);
    assert_eq!(events[0].session_id, None);

    // Same rule for other harnesses (Codex, Muse, OpenCode session-deleted)
    // and while leaving pre-existing sessions untouched.
    start(&w, Harness::ClaudeCode, "real-session", "startup");
    let before = w.sessions();
    for (harness, event, payload) in [
        (
            Harness::Codex,
            "session-end",
            br#"{"session_id":"never-started-codex","reason":"other"}"#.as_slice(),
        ),
        (
            Harness::Muse,
            "session-end",
            br#"{"session_id":"never-started-muse","reason":"other"}"#.as_slice(),
        ),
        (
            Harness::OpenCode,
            "session-deleted",
            br#"{"data":{"sessionID":"never-started-oc"}}"#.as_slice(),
        ),
        (
            Harness::DeepSeekHarness,
            "session-end",
            br#"{"sessionId":"never-started-dsh","reason":"disposed"}"#.as_slice(),
        ),
    ] {
        let r = w.hook(harness, event, payload, &HookEnv::default());
        assert_eq!(r.outcome, HookOutcome::Ignored, "{harness} {event}");
        assert_eq!(
            r.ignored,
            Some(IgnoreReason::UnstartedSession),
            "{harness} {event}"
        );
        assert!(r.recorded);
        assert!(!r.needs_log());
    }
    assert_eq!(
        w.sessions(),
        before,
        "existing sessions untouched and no new rows added"
    );
}

#[test]
fn p20_ts02_session_end_still_ends_already_registered_sessions() {
    // Session registered via SessionStart still ends normally.
    let w = World::new();
    w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    // An interleaved unstarted SessionEnd for a different ID is ignored and
    // does not disturb the active session.
    let unstarted = w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.unstarted.json",
    );
    assert_eq!(unstarted.outcome, HookOutcome::Ignored);
    assert_eq!(w.sessions().len(), 1);
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).liveness,
        Liveness::Active
    );

    let ended = w.fixture(
        Harness::ClaudeCode,
        "session-end",
        "claude-code/SessionEnd.json",
    );
    assert_eq!(ended.outcome, HookOutcome::Ok);
    assert_eq!(ended.ignored, None);
    let s = w.session(Harness::ClaudeCode, CC_ID);
    assert_eq!(s.liveness, Liveness::Ended);
    assert_eq!(s.end_reason.as_deref(), Some("other"));
    let events = read(&w.store, |r| r.hook_events()).unwrap();
    assert_eq!(events.last().unwrap().outcome, HookOutcome::Ok);
    assert_eq!(events.last().unwrap().session_id, Some(s.id));

    // A second SessionEnd on the same already-ended session is still `ok`
    // and keeps the original end reason.
    let second = w.hook(
        Harness::ClaudeCode,
        "session-end",
        format!(r#"{{"session_id":"{CC_ID}","reason":"logout"}}"#).as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(second.outcome, HookOutcome::Ok);
    assert_eq!(
        w.session(Harness::ClaudeCode, CC_ID).end_reason.as_deref(),
        Some("other")
    );
}

/// P54: while the guard is off, a `pre-tool` event names its session when
/// `brot` already knows it, and changes nothing else.
#[test]
fn p54_pre_tool_with_the_guard_off_names_a_known_session() {
    let w = World::new();
    let payload = |agent: Option<&str>| {
        let mut p = serde_json::json!({
            "session_id": CC_ID,
            "cwd": DEMO,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" },
        });
        if let Some(a) = agent {
            p["agent_id"] = a.into();
        }
        p.to_string().into_bytes()
    };
    let pre = |agent| {
        let r = w.hook(
            Harness::ClaudeCode,
            "pre-tool",
            &payload(agent),
            &HookEnv::default(),
        );
        assert_eq!(r.outcome, HookOutcome::Ignored);
        assert_eq!(r.ignored, Some(IgnoreReason::GuardDisabled));
        assert_eq!(r.output, HookOutput::Nothing);
        assert!(!r.needs_log());
        read(&w.store, |r| r.hook_events())
            .unwrap()
            .last()
            .unwrap()
            .session_id
    };

    assert_eq!(pre(None), None);
    assert!(w.sessions().is_empty(), "an unknown session is not created");

    w.hook(
        Harness::ClaudeCode,
        "session-start",
        format!(r#"{{"session_id":"{CC_ID}","source":"startup"}}"#).as_bytes(),
        &HookEnv::default(),
    );
    let before = w.sessions();
    assert_eq!(pre(None), Some(before[0].id));
    // A subagent that is not known yet is not counted as its parent.
    assert_eq!(pre(Some("sub-1")), None);
    assert_eq!(w.sessions(), before, "no session row changes");

    w.hook(
        Harness::ClaudeCode,
        "subagent-start",
        format!(r#"{{"session_id":"{CC_ID}","agent_id":"sub-1","agent_type":"Explore"}}"#)
            .as_bytes(),
        &HookEnv::default(),
    );
    let child = w.session(Harness::ClaudeCode, "sub-1").id;
    assert_eq!(pre(Some("sub-1")), Some(child));
}

#[test]
fn p24_ts03_pre_tool_dispatcher_matches_tracked_objects_deny_list_and_ignores_safe() {
    let mut w = World::new();
    w.fs.dir(DEMO)
        .dir(format!("{DEMO}/.git"))
        .dir(format!("{DEMO}/wt/x-fix"))
        .file(format!("{DEMO}/wt/x-fix/.git"))
        .dir(format!("{HOME}/tmp"))
        .file(format!("{HOME}/tmp/report.csv"))
        .file(format!("{HOME}/tmp/untracked.txt"))
        .file(format!("{DEMO}/wt/x-fix/scratch.rs"))
        .dir(format!("{HOME}/protected"));
    // Give the fake repo an `origin` remote so `gh pr close 42` resolves locally
    // without any network calls.
    w.git.repo(FakeRepo {
        common_dir: format!("{DEMO}/.git").into(),
        worktrees: vec![DEMO.into(), format!("{DEMO}/wt/x-fix").into()],
        remotes: [(
            "origin".to_owned(),
            "git@github.com:acme/demo.git".to_owned(),
        )]
        .into(),
        refs: ["refs/heads/main".to_owned(), "refs/heads/x-fix".to_owned()].into(),
    });

    // Register tracked file, worktree, branch, and PR via normal hook / service.
    let svc = Services {
        store: &w.store,
        types: &w.types,
        ports: Ports {
            fs: &w.fs,
            git: &w.git,
        },
        clock: &w.clock,
        host: &w.host,
    };
    let caller = bitrot_sanitation_core::context::Caller {
        session: None,
        source: Source::Human,
    };
    let reg_file = svc
        .register_with(
            &caller,
            &bitrot_sanitation_core::service::RegisterRequest {
                type_key: "file".to_owned(),
                raw: bitrot_sanitation_core::types::RawLocator::new(
                    format!("{HOME}/tmp/report.csv"),
                    HOME,
                ),
                origin: "test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
            &Default::default(),
        )
        .unwrap();
    let reg_wt = svc
        .register_with(
            &caller,
            &bitrot_sanitation_core::service::RegisterRequest {
                type_key: "worktree".to_owned(),
                raw: bitrot_sanitation_core::types::RawLocator::new(
                    format!("{DEMO}/wt/x-fix"),
                    DEMO,
                ),
                origin: "test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
            &Default::default(),
        )
        .unwrap();
    let reg_branch = svc
        .register_with(
            &caller,
            &bitrot_sanitation_core::service::RegisterRequest {
                type_key: "branch".to_owned(),
                raw: bitrot_sanitation_core::types::RawLocator::new("x-fix", DEMO),
                origin: "test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
            &Default::default(),
        )
        .unwrap();
    let reg_pr = svc
        .register_with(
            &caller,
            &bitrot_sanitation_core::service::RegisterRequest {
                type_key: "pr".to_owned(),
                raw: bitrot_sanitation_core::types::RawLocator::new(
                    "https://github.com/acme/demo/pull/42",
                    DEMO,
                ),
                origin: "test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
            &Default::default(),
        )
        .unwrap();

    let pre_payload = |cmd: &str, cwd: &str| {
        serde_json::json!({
            "session_id": CC_ID,
            "cwd": cwd,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
        })
        .to_string()
        .into_bytes()
    };

    // 1. Default `off` mode: ignored, no output, no session created.
    let off = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload(&format!("rm -f {HOME}/tmp/report.csv"), DEMO),
        &HookEnv::default(),
    );
    assert_eq!(off.outcome, HookOutcome::Ignored);
    assert_eq!(off.ignored, Some(IgnoreReason::GuardDisabled));
    assert_eq!(off.output, HookOutput::Nothing);
    assert!(!off.needs_log());
    assert!(w.sessions().is_empty());

    // 2. `warn` mode: warns on tracked file, recursive parent dir, worktree,
    //    branch, PR (both URL and bare #42 via local origin remote), and deny list.
    w.config.guard.mode = GuardMode::Warn;
    w.config.deny.prefixes.push(format!("{HOME}/protected"));

    for (cmd, want) in [
        (
            format!("rm -f {HOME}/tmp/report.csv"),
            format!("brot object clean {}", reg_file.object.id),
        ),
        (
            format!("rm -rf {HOME}/tmp"),
            format!("brot object clean {}", reg_file.object.id),
        ),
        (
            "git worktree remove wt/x-fix".to_owned(),
            format!("brot object clean {}", reg_wt.object.id),
        ),
        (
            "git branch -D x-fix".to_owned(),
            format!("brot object clean {}", reg_branch.object.id),
        ),
        (
            "gh pr close 42".to_owned(),
            format!("brot object clean {}", reg_pr.object.id),
        ),
        (
            format!("rm -rf {HOME}/protected/data"),
            "protected path".to_owned(),
        ),
        (format!("rm -rf {HOME}/.local"), "protected path".to_owned()),
    ] {
        let r = w.hook(
            Harness::ClaudeCode,
            "pre-tool",
            &pre_payload(&cmd, DEMO),
            &HookEnv::default(),
        );
        assert_eq!(r.outcome, HookOutcome::Ok, "{cmd}");
        assert_eq!(r.problem, None, "{cmd}");
        match r.output {
            HookOutput::PreToolWarn(msg) => assert!(msg.contains(&want), "{cmd}: {msg}"),
            other => panic!("{cmd}: expected PreToolWarn, got {other:?}"),
        }
    }

    // 3. `block` mode: blocks tracked & deny-listed targets; allows safe
    //    commands, untracked files inside a tracked worktree, and cleaned objects.
    w.config.guard.mode = GuardMode::Block;
    let blk = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload(&format!("rm -rf {DEMO}/wt/x-fix"), DEMO),
        &HookEnv::default(),
    );
    assert!(matches!(
        &blk.output,
        HookOutput::PreToolBlock(m) if m.contains(&format!("brot object clean {}", reg_wt.object.id))
    ));

    // Removing a non-tracked scratch file INSIDE a tracked worktree is allowed!
    let inside_wt = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload(&format!("rm -f {DEMO}/wt/x-fix/scratch.rs"), DEMO),
        &HookEnv::default(),
    );
    assert_eq!(inside_wt.output, HookOutput::Nothing);

    // Benign command takes fast path with zero output.
    let benign = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload("git status", DEMO),
        &HookEnv::default(),
    );
    assert_eq!(benign.outcome, HookOutcome::Ok);
    assert_eq!(benign.output, HookOutput::Nothing);

    // Already-cleaned objects are not guarded.
    write(&w.store, |tx| {
        tx.set_status(
            reg_file.object.id,
            &StatusUpdate {
                status: Status::Cleaned,
                reason: "cleaned".to_owned(),
                needs_validation: false,
                checked_at: "t".to_owned(),
                now: "t".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaned,
                    "t",
                ),
            },
        )
    })
    .unwrap();
    let after_clean = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload(&format!("rm -f {HOME}/tmp/report.csv"), DEMO),
        &HookEnv::default(),
    );
    assert_eq!(after_clean.output, HookOutput::Nothing);

    // 4. Config error fails open (no block output, outcome error logged).
    w.config_fails = true;
    let err = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        &pre_payload(&format!("rm -rf {DEMO}/wt/x-fix"), DEMO),
        &HookEnv::default(),
    );
    assert_eq!(err.outcome, HookOutcome::Error);
    assert_eq!(err.output, HookOutput::Nothing);
    assert!(
        err.problem
            .as_deref()
            .is_some_and(|p| p.contains("BROT203")),
        "{:?}",
        err.problem
    );
}

#[test]
fn p24_guard_message_sanitizes_control_and_bidi_chars_and_bounds_length() {
    use bitrot_sanitation_core::model::{ObjectCommands, ObjectId};
    use bitrot_sanitation_core::service::guard::{GuardMatch, render_message};

    let mut objects = Vec::new();
    for i in 1..=12 {
        let long = "a".repeat(120);
        objects.push(ObjectRow {
            id: ObjectId(i),
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: format!("file:/tmp/{long}\n\x1b[31m\u{202e}file-{i}.txt"),
            locator_json: "{}".to_owned(),
            status: Status::Active,
            status_checked_at: "t".to_owned(),
            status_reason: "r".to_owned(),
            needs_validation: false,
            orphaned: false,
            created_at: "t".to_owned(),
            updated_at: "t".to_owned(),
            commands: ObjectCommands::default(),
            close: bitrot_sanitation_core::model::CloseMetadata::NONE,
            revision: 0,
            lifetime: 0,
            provenance: bitrot_sanitation_core::model::ObjectProvenance::NONE,
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        });
    }
    let found = GuardMatch {
        objects,
        protected: vec![(
            PathBuf::from("/Users/s/.ssh\nbad"),
            "deny prefix".to_owned(),
        )],
        custom_commands: Vec::new(),
        rules: vec!["guard.rm".to_owned(), "guard.deny-list".to_owned()],
        custom_codes: Default::default(),
        effective_action: bitrot_sanitation_core::rules::GuardRuleAction::Block,
    };
    let msg = render_message(GuardMode::Block, &found).unwrap();
    assert!(msg.len() <= 1024, "len={}", msg.len());
    assert!(!msg.contains('\n'), "{msg:?}");
    assert!(!msg.contains('\x1b'), "{msg:?}");
    assert!(!msg.contains('\u{202e}'), "{msg:?}");
    assert!(msg.contains("and 7 more"), "{msg}");
    assert!(msg.contains("brot object clean obj_1 obj_2"), "{msg}");
}

#[test]
fn pr2_claude_session_start_compact_emits_post_compact_fyi_and_muse_fork_links() {
    let w = World::new().with_repo();
    w.fixture(
        Harness::ClaudeCode,
        "session-start",
        "claude-code/SessionStart.json",
    );
    w.fixture(
        Harness::ClaudeCode,
        "post-tool-use",
        "claude-code/PostToolUse.bash-worktree.json",
    );
    assert_eq!(w.objects().len(), 2);

    // Claude Code SessionStart(source: "compact") re-injects post-compaction FYI.
    let compact_start = serde_json::json!({
        "session_id": CC_ID,
        "hook_event_name": "SessionStart",
        "source": "compact",
        "cwd": DEMO,
    });
    let res = w.hook(
        Harness::ClaudeCode,
        "session-start",
        compact_start.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(res.outcome, HookOutcome::Ok);
    match res.output {
        HookOutput::PostCompactContext(text) => {
            assert!(text.contains("obj_1"), "expected obj_1 in {text:?}");
        }
        other => {
            panic!("expected PostCompactContext on Claude SessionStart(compact), got {other:?}")
        }
    }

    // Muse session-fork creates a `forked_from` link cleanly.
    let w_muse = World::new();
    start(&w_muse, Harness::Muse, "m-root", "startup");
    let fork_res = w_muse.hook(
        Harness::Muse,
        "session-fork",
        br#"{"session_id":"m-child","source_session_id":"m-root"}"#,
        &HookEnv::default(),
    );
    assert_eq!(fork_res.outcome, HookOutcome::Ok);
    let links: Vec<_> = w_muse
        .links()
        .iter()
        .filter(|l| l.kind == "forked_from")
        .map(|l| link_tuple(&w_muse, l))
        .collect();
    assert_eq!(
        links,
        [tuple(
            "m-child",
            "forked_from",
            "m-root",
            "hook",
            "payload.forkedFrom"
        )]
    );
}

// ---- Borg One (`borg1`) ----------------------------------------------------

#[test]
fn borg1_session_start_records_pid_fork_clear_and_subagent() {
    // 1. Startup records `borg1` PID + start time, cwd, transcript.
    let w = World::new().under(880, "/usr/local/bin/borg1");
    w.fixture(Harness::Borg1, "session-start", "borg1/SessionStart.json");
    let s = w.session(Harness::Borg1, CC_ID);
    assert_eq!(s.start_source, Some(StartSource::Startup));
    assert_eq!(s.start_cwd.as_deref(), Some(DEMO));
    assert_eq!(
        s.transcript_path.as_deref(),
        Some("/Users/USER/.borg1/sessions/00000000-0000-4000-8000-000000000001.jsonl")
    );
    assert_eq!(
        (s.harness_pid, s.harness_pid_started.as_deref()),
        (Some(880), Some(STARTED))
    );
    assert_eq!(s.liveness, Liveness::Active);

    // 2. Fork links `forked_from` with `rule = payload.forked_from`.
    w.fixture(
        Harness::Borg1,
        "session-start",
        "borg1/SessionStart.fork.json",
    );
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert!(
        links.contains(&tuple(
            "00000000-0000-4000-8000-000000000002",
            "forked_from",
            CC_ID,
            "hook",
            "payload.forked_from",
        )),
        "{links:?}"
    );

    // 3. Explicit `cleared_from` links `continues` with `rule = payload.cleared_from`
    //    (takes precedence over same-process-clear).
    w.fixture(
        Harness::Borg1,
        "session-start",
        "borg1/SessionStart.clear.json",
    );
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert!(
        links.contains(&tuple(
            "00000000-0000-4000-8000-000000000003",
            "continues",
            CC_ID,
            "hook",
            "payload.cleared_from",
        )),
        "{links:?}"
    );

    // 4. Subagent start links `parent spawned child` with `rule = payload.parent_session_id`
    //    and emits nothing; subagent end ends only the child with `subagent_complete`.
    let sub_start = w.fixture(
        Harness::Borg1,
        "session-start",
        "borg1/SessionStart.subagent.json",
    );
    assert_eq!(sub_start.outcome, HookOutcome::Ok);
    assert_eq!(sub_start.output, HookOutput::Nothing);
    let sub_id = "00000000-0000-4000-8000-000000000010";
    assert_eq!(
        w.session(Harness::Borg1, sub_id).start_source,
        Some(StartSource::Subagent)
    );
    let links: Vec<_> = w.links().iter().map(|l| link_tuple(&w, l)).collect();
    assert!(
        links.contains(&tuple(
            CC_ID,
            "spawned",
            sub_id,
            "hook",
            "payload.parent_session_id",
        )),
        "{links:?}"
    );
    let sub_end = w.fixture(
        Harness::Borg1,
        "session-end",
        "borg1/SessionEnd.subagent.json",
    );
    assert_eq!(sub_end.outcome, HookOutcome::Ok);
    let child = w.session(Harness::Borg1, sub_id);
    assert_eq!(child.liveness, Liveness::Ended);
    assert_eq!(child.end_reason.as_deref(), Some("subagent_complete"));
    assert_eq!(
        w.session(Harness::Borg1, CC_ID).liveness,
        Liveness::Active,
        "ending a subagent must leave its parent active"
    );

    // 5. Unstarted SessionEnd (root or subagent) is ignored (P20).
    let unstarted_root = w.hook(
        Harness::Borg1,
        "session-end",
        br#"{"session_id":"never-started","reason":"exit","hook_event_name":"SessionEnd"}"#,
        &HookEnv::default(),
    );
    assert_eq!(unstarted_root.outcome, HookOutcome::Ignored);
    assert_eq!(unstarted_root.ignored, Some(IgnoreReason::UnstartedSession));
    let unstarted_sub = w.hook(
        Harness::Borg1,
        "session-end",
        br#"{"session_id":"never-started-sub","parent_session_id":"00000000-0000-4000-8000-000000000001","is_subagent":true,"reason":"subagent_complete","hook_event_name":"SessionEnd"}"#,
        &HookEnv::default(),
    );
    assert_eq!(unstarted_sub.outcome, HookOutcome::Ignored);
    assert_eq!(unstarted_sub.ignored, Some(IgnoreReason::UnstartedSession));

    // 6. Same-process `/clear` fallback when `cleared_from` is absent: works for
    //    both `reason = "clear"` and `reason = "new_session"`.
    for reason in ["clear", "new_session"] {
        let w2 = World::new().under(881, "borg1");
        start(&w2, Harness::Borg1, "B1", "startup");
        end(&w2, Harness::Borg1, "B1", reason);
        start(&w2, Harness::Borg1, "B2", "clear");
        assert_eq!(
            continues(&w2),
            [tuple(
                "B2",
                "continues",
                "B1",
                "inferred",
                "same-process-clear"
            )],
            "reason={reason}"
        );
    }
    // `reason = "exit"` does not trigger same-process-clear.
    let w3 = World::new().under(882, "borg1");
    start(&w3, Harness::Borg1, "B1", "startup");
    end(&w3, Harness::Borg1, "B1", "exit");
    start(&w3, Harness::Borg1, "B2", "clear");
    assert!(continues(&w3).is_empty());
}

#[test]
fn borg1_post_tool_use_registers_worktree_branch_pr_and_created_files_only() {
    let w = World::new().with_repo();
    // Failed commands (structured `tool_ok: false` and legacy `[exit code 128]`) register nothing.
    for rel in [
        "borg1/PostToolUse.bash-failed.json",
        "borg1/PostToolUse.bash-legacy-failed.json",
    ] {
        let r = w.fixture(Harness::Borg1, "post-tool-use", rel);
        assert_eq!(r.outcome, HookOutcome::Ok, "{rel}");
        assert!(w.objects().is_empty(), "{rel}");
    }

    // Successful worktree add + gh pr create register worktree, branch, and PR URL.
    w.fixture(
        Harness::Borg1,
        "post-tool-use",
        "borg1/PostToolUse.bash-worktree.json",
    );
    w.fixture(
        Harness::Borg1,
        "post-tool-use",
        "borg1/PostToolUse.bash-pr-create.json",
    );
    let keys: Vec<String> = w.objects().into_iter().map(|o| o.locator_key).collect();
    assert_eq!(
        keys,
        [
            "worktree:/Users/USER/src/demo/wt/x-fix?repo=/Users/USER/src/demo/.git",
            "branch:/Users/USER/src/demo/.git#refs/heads/x-fix",
            "pr:https://github.com/acme/demo/pull/42",
        ]
    );

    // File writes outside a git repo: overwrite and legacy (no `file_created`) register nothing;
    // `file_created: true` registers the file.
    let w2 = World::new();
    w2.fs.file(format!("{DEMO}/notes.txt"));
    w2.fixture(
        Harness::Borg1,
        "post-tool-use",
        "borg1/PostToolUse.write-overwrite.json",
    );
    w2.fixture(
        Harness::Borg1,
        "post-tool-use",
        "borg1/PostToolUse.write-legacy.json",
    );
    assert!(w2.objects().is_empty(), "overwrite/legacy register nothing");

    w2.fixture(
        Harness::Borg1,
        "post-tool-use",
        "borg1/PostToolUse.write-create.json",
    );
    assert_eq!(w2.objects().len(), 1);
    assert_eq!(w2.objects()[0].type_key, "file");
    assert!(w2.objects()[0].needs_validation);

    // Internal files under `~/.borg1` are excluded from automatic registration.
    let w3 = World::new();
    let internal = format!("{HOME}/.borg1/sessions/s1.context.json");
    w3.fs.file(&internal);
    let payload = serde_json::json!({
        "session_id": CC_ID,
        "cwd": DEMO,
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": { "file_path": internal },
        "tool_ok": true,
        "file_created": true
    });
    w3.hook(
        Harness::Borg1,
        "post-tool-use",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert!(w3.objects().is_empty(), "~/.borg1 files are excluded");

    // A tool use inside a Borg One subagent links `parent spawned child`,
    // attributes the registration to the child session, and backfills the
    // subagent's own transcript_path onto the child (never the parent).
    let w4 = World::new();
    w4.fs.file(format!("{DEMO}/sub-out.txt"));
    let sub_tool = serde_json::json!({
        "session_id": "b1-child",
        "parent_session_id": "b1-root",
        "is_subagent": true,
        "transcript_path": "/Users/USER/.borg1/sessions/b1-child.jsonl",
        "cwd": DEMO,
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": { "file_path": format!("{DEMO}/sub-out.txt") },
        "tool_ok": true,
        "file_created": true
    });
    w4.hook(
        Harness::Borg1,
        "post-tool-use",
        sub_tool.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(w4.objects().len(), 1);
    let obj_id = w4.objects()[0].id;
    let parent = w4.session(Harness::Borg1, "b1-root");
    let child = w4.session(Harness::Borg1, "b1-child");
    assert_eq!(parent.transcript_path, None);
    assert_eq!(
        child.transcript_path.as_deref(),
        Some("/Users/USER/.borg1/sessions/b1-child.jsonl")
    );
    let regs = bitrot_sanitation_core::store::read(&w4.store, |r| r.registrations(obj_id)).unwrap();
    assert_eq!(regs[0].session_id, Some(child.id));
    let links: Vec<_> = w4.links().iter().map(|l| link_tuple(&w4, l)).collect();
    assert_eq!(
        links,
        [tuple(
            "b1-root",
            "spawned",
            "b1-child",
            "hook",
            "payload.parent_session_id",
        )]
    );
}

/// Exact-once hook delivery deduplication across all 7 harnesses, plus
/// non-collision for `PreToolUse` vs `PostToolUse` and sibling subagents, plus
/// two-stage in-event PR deduplication.
#[test]
fn v13_exact_once_delivery_dedup_across_all_seven_harnesses_and_in_event_dedup() {
    let cases: &[(Harness, &str, &str)] = &[
        (
            Harness::ClaudeCode,
            "post-tool-use",
            "claude-code/PostToolUse.bash-worktree.json",
        ),
        (
            Harness::Codex,
            "post-tool-use",
            "codex/PostToolUse.bash-worktree.json",
        ),
        (
            Harness::Muse,
            "post-tool-use",
            "muse/PostToolUse.bash-worktree.json",
        ),
        (
            Harness::Borg1,
            "post-tool-use",
            "borg1/PostToolUse.bash-worktree.json",
        ),
        (
            Harness::Antigravity,
            "post-tool-use",
            "antigravity/PostToolUse.run-command-worktree.json",
        ),
        (
            Harness::OpenCode,
            "tool-after",
            "opencode/tool.execute.after.shell-worktree.json",
        ),
        (
            Harness::Pi,
            "post-tool-use",
            "pi/PostToolUse.bash-worktree.json",
        ),
        (
            Harness::DeepSeekHarness,
            "tool-after",
            "deepseek-harness/ToolAfter.bash-worktree.json",
        ),
    ];

    for &(harness, event, rel) in cases {
        let w = World::new().with_repo();
        let first = w.fixture(harness, event, rel);
        assert_eq!(
            (first.outcome, first.recorded),
            (HookOutcome::Ok, true),
            "{harness}"
        );
        let obj_count = w.objects().len();
        assert!(obj_count >= 1, "{harness}: expected registered object(s)");

        // Replaying the exact same payload (same call_id) is ignored as
        // `DuplicateDelivery`, leaves `seen_count == 1`, and writes one
        // `ignored` audit row with `delivery_key = None`.
        let dup = w.fixture(harness, event, rel);
        let dup_needs_log = dup.needs_log();
        assert_eq!(
            (dup.outcome, dup.ignored, dup.recorded, dup_needs_log),
            (
                HookOutcome::Ignored,
                Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery),
                true,
                false
            ),
            "{harness}"
        );
        assert_eq!(w.objects().len(), obj_count, "{harness}");
        for o in w.objects() {
            let regs = w.registrations(&o);
            assert_eq!(regs.len(), 1, "{harness}");
            assert_eq!(regs[0].seen_count, 1, "{harness}");
            assert_eq!(regs[0].last_seen_at, None, "{harness}");
        }
        let events = read(&w.store, |r| r.hook_events()).unwrap();
        assert_eq!(events.len(), 2, "{harness}");
        assert!(events[0].delivery_key.is_some(), "{harness}");
        assert_eq!(events[1].outcome, HookOutcome::Ignored, "{harness}");
        assert_eq!(events[1].delivery_key, None, "{harness}");
    }

    // Two-stage in-event PR dedup: one `gh pr create` command whose stdout
    // prints two equivalent URL spellings registers one PR once (`seen_count == 1`).
    let w = World::new();
    let payload = serde_json::json!({
        "session_id": CC_ID,
        "tool_use_id": "toolu_pr_in_event_1",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": {
            "stdout": "https://WWW.GitHub.com:443/Acme/Demo/pull/0042/files\nhttp://github.com/acme/demo/pull/42\n"
        }
    });
    let r1 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r1.outcome, HookOutcome::Ok);
    let objs = w.objects();
    assert_eq!(objs.len(), 1);
    assert_eq!(
        objs[0].locator_key,
        "pr:https://github.com/acme/demo/pull/42"
    );
    let regs = w.registrations(&objs[0]);
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].seen_count, 1, "in-event dedup prevents self-bump");

    // Second distinct tool call (`toolu_pr_in_event_2`) for another URL variant
    // coalesces cleanly into the same PR registration (`seen_count == 2`).
    let payload2 = serde_json::json!({
        "session_id": CC_ID,
        "tool_use_id": "toolu_pr_in_event_2",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": {
            "stdout": "https://GITHUB.COM/ACME/DEMO/pull/42\n"
        }
    });
    let r2 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        payload2.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r2.outcome, HookOutcome::Ok);
    assert_eq!(w.objects().len(), 1);
    let regs = w.registrations(&w.objects()[0]);
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].seen_count, 2);

    // PreToolUse and PostToolUse with the SAME `tool_use_id` do not collide.
    let pre_payload = serde_json::json!({
        "session_id": CC_ID,
        "tool_use_id": "toolu_shared_pre_post",
        "cwd": DEMO,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" }
    });
    let post_payload = serde_json::json!({
        "session_id": CC_ID,
        "tool_use_id": "toolu_shared_pre_post",
        "cwd": DEMO,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": { "stdout": "https://github.com/acme/demo/pull/99\n" }
    });
    let _ = w.hook(
        Harness::ClaudeCode,
        "pre-tool",
        pre_payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    let post = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        post_payload.to_string().as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(post.outcome, HookOutcome::Ok);
    assert_eq!(w.objects().len(), 2, "PR #99 registered after PreToolUse");

    // Sibling subagents with identical `call_id` do not collide.
    for (sub, pr_num) in [("sub-a", 101), ("sub-b", 102)] {
        let p = serde_json::json!({
            "session_id": CC_ID,
            "agent_id": sub,
            "tool_use_id": "call-1",
            "cwd": DEMO,
            "tool_name": "Bash",
            "tool_input": { "command": "gh pr create --fill" },
            "tool_response": { "stdout": format!("https://github.com/acme/demo/pull/{pr_num}\n") }
        });
        let r = w.hook(
            Harness::ClaudeCode,
            "post-tool-use",
            p.to_string().as_bytes(),
            &HookEnv::default(),
        );
        assert_eq!(r.outcome, HookOutcome::Ok, "{sub}");
    }
    assert_eq!(w.objects().len(), 4);
}

/// Concurrent SQLite hook invocations firing duplicate `call_id`s and distinct
/// `call_id`s for equivalent PR URL spellings serialize cleanly via SQLite
/// `BEGIN IMMEDIATE` without duplicates or errors.
#[test]
fn v13_concurrent_sqlite_hooks_dedup_and_coalesce_atomically() {
    use bitrot_sanitation::sqlite::SqliteStore;
    use std::sync::{Arc, Barrier};

    let db = crate::support::fresh_db("v13-concurrent-hooks");
    drop(SqliteStore::open(&db).unwrap());

    // 4 threads fire the exact same `tool_use_id` (only 1 should apply),
    // and 4 threads fire distinct `tool_use_id`s with different URL spellings
    // of the SAME PR (all 4 should coalesce into `seen_count == 5`).
    let total_threads = 8;
    let barrier = Arc::new(Barrier::new(total_threads));
    let mut handles = Vec::new();
    let urls = [
        "https://github.com/Acme/Race/pull/42",
        "HTTPS://WWW.GitHub.com:443/acme/race/pull/0042/files",
        "http://github.com:80/ACME/RACE/pull/42#top",
        "https://github.com/acme/race/pull/42?w=1",
    ];

    for i in 0..total_threads {
        let db = db.to_path_buf();
        let barrier = Arc::clone(&barrier);
        let (call_id, url) = if i < 4 {
            // Exact duplicate delivery of the same tool call.
            ("toolu_shared_race".to_owned(), urls[0].to_owned())
        } else {
            // Distinct tool calls emitting different URL spellings of the same PR.
            (
                format!("toolu_distinct_{i}"),
                urls[i % urls.len()].to_owned(),
            )
        };
        handles.push(std::thread::spawn(move || {
            let store = SqliteStore::open(&db).unwrap();
            let types = bitrot_sanitation_core::types::builtin_registry();
            let fs = FakeFs::new();
            let git = FakeGit::new();
            let clock = FixedClock::default_start();
            let host = HostFacts {
                hostname: "h".to_owned(),
                os_user: "u".to_owned(),
                brot_version: "0.10.0".to_owned(),
            };
            let procs = FakeProcesses::new();
            let liveness = FakeLiveness::new();
            let records = FakeHarnessRecords::new();
            let refresh = FakeRefresh::default();
            let rec_loader = |_: Option<&Path>| Ok(RecognizeConfig::default());
            let guard_loader =
                |_: Option<&Path>| Ok(bitrot_sanitation_core::config::Config::default());
            let clean_loader = || None;
            let trig_loader = |_: Option<&Path>| false;
            let handler = HookHandler {
                svc: Services {
                    store: &store,
                    types: &types,
                    ports: Ports { fs: &fs, git: &git },
                    clock: &clock,
                    host: &host,
                },
                ports: HookPorts {
                    processes: &procs,
                    liveness: &liveness,
                    records: &records,
                },
                event_name: "post-tool-use",
                home: Some(Path::new(HOME)),
                git_env: false,
                recognize: &rec_loader,
                guard_config: &guard_loader,
                clean_env: &clean_loader,
                session_start_trigger: &trig_loader,
                refresh: &refresh,
            };
            let payload = serde_json::json!({
                "session_id": "race-ses-1",
                "tool_use_id": call_id,
                "cwd": DEMO,
                "tool_name": "Bash",
                "tool_input": { "command": "gh pr create --fill" },
                "tool_response": { "stdout": format!("{url}\n") }
            })
            .to_string();
            let env = HookEnv::default();
            barrier.wait();
            handle(
                Some(&store),
                &handler,
                &HookRequest {
                    harness: Harness::ClaudeCode,
                    event: "post-tool-use",
                    payload: payload.as_bytes(),
                    env: &env,
                    plugin_version: None,
                    received_at: format!("2026-11-14T09:00:0{i}.000Z"),
                },
            )
        }));
    }

    let reports: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok_count = reports
        .iter()
        .filter(|r| r.outcome == HookOutcome::Ok)
        .count();
    let dup_count = reports
        .iter()
        .filter(|r| {
            r.outcome == HookOutcome::Ignored
                && r.ignored == Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery)
        })
        .count();
    assert_eq!(
        ok_count, 5,
        "1 from shared group + 4 distinct: {reports:#?}"
    );
    assert_eq!(dup_count, 3, "3 duplicates from shared group: {reports:#?}");

    let store = SqliteStore::open(&db).unwrap();
    let objs = read(&store, |r| r.objects(None)).unwrap();
    assert_eq!(objs.len(), 1);
    assert_eq!(
        objs[0].locator_key,
        "pr:https://github.com/acme/race/pull/42"
    );
    let regs = read(&store, |r| r.registrations(objs[0].id)).unwrap();
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].seen_count, 5);
    assert_eq!(
        regs[0]
            .last_seen_at
            .as_deref()
            .map(|s| s >= "2026-11-14T09:00:00.000Z"),
        Some(true)
    );
}

/// Regression tests for `-R "$VAR"` (no wrong fallback to `origin`), URL-form
/// `-R`, attached `-R<val>`, and non-default port / IPv6 remote URL parsing.
#[test]
fn v13_guard_and_close_pr_resolution_hardening() {
    use bitrot_sanitation_core::config::Config;
    use bitrot_sanitation_core::recognize::{
        DeleteCall, DeleteTarget, recognize_deletes_with_config,
    };

    let mut cfg = Config::default();
    cfg.guard.mode = bitrot_sanitation_core::config::GuardMode::Block;
    // Unresolvable dynamic `-R "$VAR"` must NOT emit a repo-less PR target
    // that falls back to `origin`.
    let dynamic_repo = recognize_deletes_with_config(
        &DeleteCall {
            command: r#"gh pr close 42 -R "$TARGET_REPO""#,
            cwd: Some(Path::new(DEMO)),
            home: Some(Path::new(HOME)),
            git_env: false,
        },
        &cfg,
    );
    assert!(
        dynamic_repo.is_empty(),
        "unresolvable -R must not fall back to origin: {dynamic_repo:?}"
    );

    // Attached short flag `-ROrg/Repo` and URL-form `-R https://...` both work.
    for cmd in [
        "gh pr close 42 -RAcme/Demo",
        "gh pr close 42 -R https://GitHub.com/Acme/Demo.git",
        "gh pr close 42 --repo https://ghe.corp:8443/Acme/Demo",
    ] {
        let targets = recognize_deletes_with_config(
            &DeleteCall {
                command: cmd,
                cwd: Some(Path::new(DEMO)),
                home: Some(Path::new(HOME)),
                git_env: false,
            },
            &cfg,
        );
        assert!(
            matches!(
                targets.as_slice(),
                [DeleteTarget::Pr {
                    number: Some(42),
                    repo: Some(_),
                    ..
                }]
            ),
            "cmd={cmd} targets={targets:?}"
        );
    }

    // Key agreement: guard resolves `gh pr close 42 -R https://ghe.corp:8443/Acme/Demo`
    // and `gh pr close 42` with an IPv6+port remote to the exact canonical key
    // stored by `register`.
    let w = World::new();
    w.fs.dir(DEMO).dir(format!("{DEMO}/.git"));
    w.git.repo(FakeRepo {
        common_dir: format!("{DEMO}/.git").into(),
        worktrees: vec![DEMO.into()],
        remotes: [(
            "origin".to_owned(),
            "https://[::1]:8443/Acme/Demo.git".to_owned(),
        )]
        .into(),
        refs: ["refs/heads/main".to_owned()].into(),
    });
    let types = bitrot_sanitation_core::types::builtin_registry();
    let ports = Ports {
        fs: &w.fs,
        git: &w.git,
    };
    let targets = recognize_deletes_with_config(
        &DeleteCall {
            command: "gh pr close 42",
            cwd: Some(Path::new(DEMO)),
            home: Some(Path::new(HOME)),
            git_env: false,
        },
        &cfg,
    );
    let prepared =
        bitrot_sanitation_core::service::guard::prepare(&targets, &cfg, None, &types, &ports);
    assert_eq!(prepared.prs.len(), 1);
    assert_eq!(
        prepared.prs[0].key,
        "pr:https://[::1]:8443/acme/demo/pull/42"
    );

    let url_flag_targets = recognize_deletes_with_config(
        &DeleteCall {
            command: "gh pr close 42 -R https://ghe.corp:8443/Acme/Demo.git",
            cwd: Some(Path::new(DEMO)),
            home: Some(Path::new(HOME)),
            git_env: false,
        },
        &cfg,
    );
    let prepared_flag = bitrot_sanitation_core::service::guard::prepare(
        &url_flag_targets,
        &cfg,
        None,
        &types,
        &ports,
    );
    assert_eq!(prepared_flag.prs.len(), 1);
    assert_eq!(
        prepared_flag.prs[0].key,
        "pr:https://ghe.corp:8443/acme/demo/pull/42"
    );
}

/// F08 + M2 + Codex multi-candidate dedup audit:
/// 1. Stage 1 raw dedup preserves distinct Git remotes (`git push origin feat && git push upstream feat`).
/// 2. Stage 1 raw dedup collapses genuine exact duplicate raw candidates (`touch /w/x && touch /w/x`).
/// 3. Stage 2 canonical dedup collapses distinct raw candidates resolving to one canonical path
///    (`touch /w/a && touch /w/sub/../a`), yielding 1 object, 1 registration, `seen_count == 1`.
#[test]
fn v13_stage1_and_stage2_dedup_preserve_remotes_and_collapse_true_duplicates() {
    use bitrot_sanitation_core::rules::CaptureRuleAction;

    let mut w = World::new();
    w.config
        .recognize
        .rules
        .insert("git-push-remote-branch".to_owned(), CaptureRuleAction::On);
    w.config
        .recognize
        .rules
        .insert("shell-file-create".to_owned(), CaptureRuleAction::On);
    let scratch = format!("{HOME}/scratch");
    w.fs.dir(DEMO)
        .dir(format!("{DEMO}/.git"))
        .dir(&scratch)
        .dir(format!("{scratch}/sub"))
        .file(format!("{scratch}/x"))
        .file(format!("{scratch}/a"));
    w.git.repo(FakeRepo {
        common_dir: format!("{DEMO}/.git").into(),
        worktrees: vec![DEMO.into()],
        remotes: [
            (
                "origin".to_owned(),
                "https://github.com/acme/demo.git".to_owned(),
            ),
            (
                "upstream".to_owned(),
                "https://github.com/upstream/demo.git".to_owned(),
            ),
        ]
        .into(),
        refs: [
            "refs/heads/main".to_owned(),
            "refs/heads/feat".to_owned(),
            "refs/remotes/origin/feat".to_owned(),
            "refs/remotes/upstream/feat".to_owned(),
        ]
        .into(),
    });

    // 1. Distinct remotes in one compound shell command MUST produce 2 distinct remote branches!
    let push_payload = serde_json::json!({
        "session_id": "s-stage",
        "tool_use_id": "toolu_remotes",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "git push origin feat && git push upstream feat" },
        "tool_response": { "stdout": "" }
    })
    .to_string();
    let env = HookEnv::default();
    let r = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        push_payload.as_bytes(),
        &env,
    );
    assert_eq!(r.outcome, HookOutcome::Ok);
    let branches: Vec<_> = read(&w.store, |r| r.objects(None))
        .unwrap()
        .into_iter()
        .filter(|o| o.type_key == "branch")
        .collect();
    assert_eq!(
        branches.len(),
        2,
        "Stage 1 must preserve distinct remotes (origin vs upstream): {branches:#?}"
    );

    // 2. Genuine raw duplicate (`touch x && touch x`): 2 candidates -> 1 accepted -> seen_count == 1.
    let raw_dup = serde_json::json!({
        "session_id": "s-stage",
        "tool_use_id": "toolu_raw_dup",
        "cwd": scratch,
        "tool_name": "Bash",
        "tool_input": { "command": format!("touch {scratch}/x && touch {scratch}/x") },
        "tool_response": { "stdout": "" }
    })
    .to_string();
    let r2 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        raw_dup.as_bytes(),
        &env,
    );
    assert_eq!(r2.outcome, HookOutcome::Ok);
    let x_obj = read(&w.store, |r| {
        r.object_by_locator("file", &format!("file:{scratch}/x"))
    })
    .unwrap()
    .expect("x registered");
    let x_regs = read(&w.store, |r| r.registrations(x_obj.id)).unwrap();
    assert_eq!(x_regs.len(), 1);
    assert_eq!(
        x_regs[0].seen_count, 1,
        "in-event duplicate must not inflate seen_count"
    );

    // 3. Genuine canonical duplicate (`touch a && touch sub/../a`): 2 distinct raw paths ->
    // 1 canonical path -> 1 object, 1 registration, seen_count == 1.
    let canon_dup = serde_json::json!({
        "session_id": "s-stage",
        "tool_use_id": "toolu_canon_dup",
        "cwd": scratch,
        "tool_name": "Bash",
        "tool_input": { "command": format!("touch {scratch}/a && touch {scratch}/sub/../a") },
        "tool_response": { "stdout": "" }
    })
    .to_string();
    let r3 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        canon_dup.as_bytes(),
        &env,
    );
    assert_eq!(r3.outcome, HookOutcome::Ok);
    let a_obj = read(&w.store, |r| {
        r.object_by_locator("file", &format!("file:{scratch}/a"))
    })
    .unwrap()
    .expect("a registered");
    let a_regs = read(&w.store, |r| r.registrations(a_obj.id)).unwrap();
    assert_eq!(a_regs.len(), 1);
    assert_eq!(a_regs[0].seen_count, 1);

    // 4. Distinct rule origins for the SAME canonical object within one event
    // (built-in `shell.file-create` + custom capture rule on `touch`) MUST BOTH
    // survive Stage 1 and Stage 2 in-event dedup, yielding 2 distinct
    // registration rows (Codex §7).
    let custom_file = format!("{scratch}/multi-origin.txt");
    w.fs.file(&custom_file);
    let custom_cfg = bitrot_sanitation_core::rules::resolve_config(&[
        bitrot_sanitation_core::config::LayerTable {
            layer: bitrot_sanitation_core::config::Layer::User,
            origin: "/u/brot_config.toml".to_owned(),
            table: serde_json::json!({
                "recognize": {
                    "rules": { "shell-file-create": "on" },
                    "custom-rules": [{
                        "name": "my-create",
                        "code": "UC101",
                        "argv-prefix": ["my-create-tool"],
                        "object-type": "file",
                        "action": "on",
                        "locator-from": "last-arg"
                    }]
                }
            }),
        },
    ])
    .unwrap();
    w.config.recognize = custom_cfg.recognize;
    let multi_origin = serde_json::json!({
        "session_id": "s-stage",
        "tool_use_id": "toolu_multi_origin",
        "cwd": scratch,
        "tool_name": "Bash",
        "tool_input": { "command": format!("touch {custom_file} && my-create-tool {custom_file}") },
        "tool_response": { "stdout": "" }
    })
    .to_string();
    let r4 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        multi_origin.as_bytes(),
        &env,
    );
    assert_eq!(r4.outcome, HookOutcome::Ok);
    let mo_obj = read(&w.store, |r| {
        r.object_by_locator("file", &format!("file:{custom_file}"))
    })
    .unwrap()
    .expect("multi-origin file registered");
    let mo_regs = read(&w.store, |r| r.registrations(mo_obj.id)).unwrap();
    assert_eq!(
        mo_regs.len(),
        2,
        "distinct rule origins in one event must both be recorded: {mo_regs:?}"
    );
    assert_ne!(mo_regs[0].origin, mo_regs[1].origin);
}

/// F11 + M5 + Opp #4:
/// 1. Muse delivery dedup is stable across `MUSE_SESSION_ID` env toggles (keyed on acting session).
/// 2. Muse `background_running` (`pending: true`) does NOT claim a delivery key so completion applies.
/// 3. Provider reusing sequential `call_id` (`call_1`) for a DIFFERENT tool invocation is NOT suppressed.
#[test]
fn v13_delivery_key_muse_stability_pending_exclusion_and_call_id_reuse() {
    use bitrot_sanitation_core::rules::CaptureRuleAction;

    let mut w = World::new();
    w.config
        .recognize
        .rules
        .insert("shell-file-create".to_owned(), CaptureRuleAction::On);
    let scratch = format!("{HOME}/scratch");
    w.fs.dir(DEMO)
        .dir(&scratch)
        .file(format!("{scratch}/p1.txt"))
        .file(format!("{scratch}/p2.txt"));

    // 1. Muse `background_running` (`pending: true`) does not claim `delivery_key`,
    // so the subsequent `completed` event with the same `tool_use_id` applies!
    let muse_pending = serde_json::json!({
        "session_id": "muse-child-1",
        "tool_use_id": "muse_call_bg",
        "tool_name": "bash",
        "tool_input": { "command": "gh pr create --fill", "workdir": DEMO },
        "tool_response": {
            "execution_state": "background_running",
            "output": ""
        }
    })
    .to_string();
    let env_with_parent = HookEnv {
        muse_session_id: Some("muse-parent-1".to_owned()),
    };
    let r_pend = w.hook(
        Harness::Muse,
        "post-tool-use",
        muse_pending.as_bytes(),
        &env_with_parent,
    );
    assert_eq!(r_pend.outcome, HookOutcome::Ok);
    assert!(
        read(&w.store, |r| r.objects(None)).unwrap().is_empty(),
        "pending background command registers nothing"
    );

    let muse_done = serde_json::json!({
        "session_id": "muse-child-1",
        "tool_use_id": "muse_call_bg",
        "tool_name": "bash",
        "tool_input": { "command": "gh pr create --fill", "workdir": DEMO },
        "tool_response": {
            "exit_code": 0,
            "output": "https://github.com/acme/muse/pull/77\n"
        }
    })
    .to_string();
    let r_done = w.hook(
        Harness::Muse,
        "post-tool-use",
        muse_done.as_bytes(),
        &env_with_parent,
    );
    assert_eq!(r_done.outcome, HookOutcome::Ok);
    assert_eq!(
        read(&w.store, |r| r.objects(None)).unwrap().len(),
        1,
        "completion event MUST NOT be suppressed by earlier pending event"
    );

    // 2. Retrying the completed Muse event WITHOUT `MUSE_SESSION_ID` in env
    // still deduplicates because `delivery_key` uses acting session (`muse-child-1`)!
    let r_retry = w.hook(
        Harness::Muse,
        "post-tool-use",
        muse_done.as_bytes(),
        &HookEnv::default(),
    );
    assert_eq!(r_retry.outcome, HookOutcome::Ignored);
    assert_eq!(
        r_retry.ignored,
        Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery)
    );

    // 3. M5: provider reusing `call_1` on a DIFFERENT tool invocation (Pi `toolCallId`).
    let pi_1 = serde_json::json!({
        "type": "tool_result",
        "sessionId": "pi-ses-1",
        "toolCallId": "call_1",
        "cwd": scratch,
        "toolName": "bash",
        "input": { "command": format!("touch {scratch}/p1.txt") },
        "isError": false,
        "content": []
    })
    .to_string();
    let pi_2 = serde_json::json!({
        "type": "tool_result",
        "sessionId": "pi-ses-1",
        "toolCallId": "call_1",
        "cwd": scratch,
        "toolName": "bash",
        "input": { "command": format!("touch {scratch}/p2.txt") },
        "isError": false,
        "content": []
    })
    .to_string();
    let env = HookEnv::default();
    assert_eq!(
        w.hook(Harness::Pi, "post-tool-use", pi_1.as_bytes(), &env)
            .outcome,
        HookOutcome::Ok
    );
    assert_eq!(
        w.hook(Harness::Pi, "post-tool-use", pi_2.as_bytes(), &env)
            .outcome,
        HookOutcome::Ok,
        "reused call_id with a different command must NOT be falsely deduplicated"
    );
    assert!(
        read(&w.store, |r| r
            .object_by_locator("file", &format!("file:{scratch}/p1.txt")))
        .unwrap()
        .is_some()
    );
    assert!(
        read(&w.store, |r| r
            .object_by_locator("file", &format!("file:{scratch}/p2.txt")))
        .unwrap()
        .is_some()
    );

    // 4. MA07: Two Claude `Write` calls to the SAME path with a reused
    // `tool_use_id` (`toolu_reused`) and DIFFERENT `content` (e.g. cleaned and
    // recreated) normalize to identical `ToolUse::FileWrite`, yet MUST NOT be
    // falsely deduplicated because the pre-normalization invocation fingerprint
    // hashes canonicalized `tool_input`! Meanwhile an exact retry with
    // reordered JSON keys / extra whitespace MUST still deduplicate!
    let write_path = format!("{scratch}/reused-write.txt");
    w.fs.file(&write_path);
    let write_v1 = format!(
        r#"{{"session_id":"s-ma07","tool_use_id":"toolu_reused","cwd":"{scratch}","tool_name":"Write","tool_input":{{"file_path":"{write_path}","content":"alpha"}},"tool_response":{{"type":"create","filePath":"{write_path}"}}}}"#
    );
    let write_v1_reordered = format!(
        r#"{{  "tool_response": {{ "filePath": "{write_path}", "type": "create" }}, "tool_input": {{ "content": "alpha", "file_path": "{write_path}" }}, "tool_name": "Write", "cwd": "{scratch}", "tool_use_id": "toolu_reused", "session_id": "s-ma07", "retry_attempt": 2 }}"#
    );
    let write_v2 = format!(
        r#"{{"session_id":"s-ma07","tool_use_id":"toolu_reused","cwd":"{scratch}","tool_name":"Write","tool_input":{{"file_path":"{write_path}","content":"beta"}},"tool_response":{{"type":"create","filePath":"{write_path}"}}}}"#
    );
    let rw1 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        write_v1.as_bytes(),
        &env,
    );
    assert_eq!(rw1.outcome, HookOutcome::Ok);
    // Exact retry with reordered keys, whitespace, and outer retry metadata deduplicates!
    let rw1_dup = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        write_v1_reordered.as_bytes(),
        &env,
    );
    assert_eq!(
        rw1_dup.ignored,
        Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery),
        "reordered JSON keys / outer retry metadata must still deduplicate"
    );
    // Clean the object so lifetime advances, then fire write_v2 with same path & reused tool_use_id.
    let w_obj = read(&w.store, |r| {
        r.object_by_locator("file", &format!("file:{write_path}"))
    })
    .unwrap()
    .expect("write file registered");
    write(&w.store, |tx| {
        tx.set_status(
            w_obj.id,
            &bitrot_sanitation_core::model::StatusUpdate {
                status: Status::Cleaned,
                reason: "cleaned".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T10:00:00.000Z".to_owned(),
                now: "2026-11-14T10:00:00.000Z".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaned,
                    "2026-11-14T10:00:00.000Z",
                ),
            },
        )
    })
    .unwrap();
    let rw2 = w.hook(
        Harness::ClaudeCode,
        "post-tool-use",
        write_v2.as_bytes(),
        &env,
    );
    assert_eq!(
        rw2.outcome,
        HookOutcome::Ok,
        "distinct Write content with reused call_id must NOT be falsely deduplicated (MA07)"
    );
    let w_after = read(&w.store, |r| r.object(w_obj.id)).unwrap().unwrap();
    assert_eq!(
        w_after.status,
        Status::Active,
        "recreated file with distinct content revives cleanly"
    );
    assert_eq!(
        read(&w.store, |r| r.registrations(w_obj.id)).unwrap().len(),
        2
    );
}

/// F16: `dispatcher.after_commit` runs once for a committed delivery and ZERO
/// times on BOTH fast-path and in-tx race `DuplicateDelivery` paths.
#[test]
fn v13_duplicate_delivery_suppresses_after_commit_on_both_fast_and_in_tx_paths() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bitrot_sanitation_core::hook::dispatch::{Applied, HookDispatcher};
    use bitrot_sanitation_core::model::HookEventRow;
    use bitrot_sanitation_core::store::{StoreResult, StoreTx};

    struct CountingDispatcher<'a> {
        store: &'a InMemoryStore,
        after_commits: AtomicUsize,
        inject_race_during_gather: std::sync::atomic::AtomicBool,
    }
    impl HookDispatcher for CountingDispatcher<'_> {
        type Facts = ();
        fn gather(&self, _event: &bitrot_sanitation_core::hook::HookEvent) {
            if self.inject_race_during_gather.swap(false, Ordering::SeqCst) {
                // Simulate a concurrent worker committing the exact delivery_key
                // between fast read-only pre-check and `BEGIN IMMEDIATE`.
                let existing = read(self.store, |r| r.hook_events()).unwrap();
                let key = existing[0].delivery_key.clone().expect("first key");
                write(self.store, |tx| {
                    tx.insert_hook_event(&HookEventRow {
                        id: None,
                        session_id: None,
                        harness: Harness::ClaudeCode.slug(),
                        event: "post-tool-use".to_owned(),
                        outcome: HookOutcome::Ok,
                        plugin_version: None,
                        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
                        delivery_key: Some(key.replace("toolu_a", "toolu_b")),
                    })
                })
                .unwrap();
            }
        }
        fn apply(
            &self,
            _tx: &mut dyn StoreTx,
            _event: &bitrot_sanitation_core::hook::HookEvent,
            _facts: &(),
            _now: &str,
        ) -> StoreResult<Applied> {
            Ok(Applied::default())
        }
        fn after_commit(
            &self,
            _event: &bitrot_sanitation_core::hook::HookEvent,
            _applied: &Applied,
        ) {
            self.after_commits.fetch_add(1, Ordering::SeqCst);
        }
    }

    let store = InMemoryStore::new();
    let dispatcher = CountingDispatcher {
        store: &store,
        after_commits: AtomicUsize::new(0),
        inject_race_during_gather: std::sync::atomic::AtomicBool::new(false),
    };
    let env = HookEnv::default();
    let payload_a = br#"{"session_id":"s1","tool_use_id":"toolu_a","tool_name":"Bash","tool_input":{"command":"echo hi"},"tool_response":{"stdout":""}}"#;
    let payload_b = br#"{"session_id":"s1","tool_use_id":"toolu_b","tool_name":"Bash","tool_input":{"command":"echo hi"},"tool_response":{"stdout":""}}"#;

    // 1. First delivery commits -> after_commit runs once.
    let r1 = handle(
        Some(&store),
        &dispatcher,
        &HookRequest {
            harness: Harness::ClaudeCode,
            event: "post-tool-use",
            payload: payload_a,
            env: &env,
            plugin_version: None,
            received_at: "2026-11-14T09:00:00.000Z".to_owned(),
        },
    );
    assert_eq!(r1.outcome, HookOutcome::Ok);
    assert_eq!(dispatcher.after_commits.load(Ordering::SeqCst), 1);

    // 2. Fast-path duplicate -> after_commit NOT called (still 1).
    let r2 = handle(
        Some(&store),
        &dispatcher,
        &HookRequest {
            harness: Harness::ClaudeCode,
            event: "post-tool-use",
            payload: payload_a,
            env: &env,
            plugin_version: None,
            received_at: "2026-11-14T09:00:01.000Z".to_owned(),
        },
    );
    assert_eq!(
        r2.ignored,
        Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery)
    );
    assert_eq!(dispatcher.after_commits.load(Ordering::SeqCst), 1);

    // 3. In-tx race duplicate (`toolu_b` inserted during `gather`) -> after_commit NOT called (still 1).
    dispatcher
        .inject_race_during_gather
        .store(true, Ordering::SeqCst);
    let r3 = handle(
        Some(&store),
        &dispatcher,
        &HookRequest {
            harness: Harness::ClaudeCode,
            event: "post-tool-use",
            payload: payload_b,
            env: &env,
            plugin_version: None,
            received_at: "2026-11-14T09:00:02.000Z".to_owned(),
        },
    );
    assert_eq!(r3.outcome, HookOutcome::Ignored);
    assert_eq!(
        r3.ignored,
        Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery)
    );
    assert_eq!(
        dispatcher.after_commits.load(Ordering::SeqCst),
        1,
        "in-tx DuplicateDelivery must also suppress after_commit"
    );
}

/// P1: real end-to-end register -> guard -> close three-way canonical key
/// agreement across web URL variants, SSH transport ports (`:2222`,
/// `ssh.github.com:443`), `-R host:port/owner/repo`, `GH_REPO`, and `GH_HOST`.
#[test]
fn v13_register_guard_close_three_way_key_agreement() {
    let cases = [
        (
            "ssh://git@ghe.corp:2222/Acme/Demo.git",
            "https://GHE.CORP/Acme/Demo/pull/0042/files",
            "gh pr close 42",
            "pr:https://ghe.corp/acme/demo/pull/42",
        ),
        (
            "ssh://git@ssh.github.com:443/Acme/Demo.git",
            "http://www.github.com:80/ACME/DEMO/pull/42?w=1",
            "gh pr close 42",
            "pr:https://github.com/acme/demo/pull/42",
        ),
        (
            "https://github.com/unrelated/repo.git",
            "https://ghe.corp:8443/Acme/Demo/pull/99",
            "gh pr close 99 -R ghe.corp:8443/Acme/Demo",
            "pr:https://ghe.corp:8443/acme/demo/pull/99",
        ),
        (
            "https://github.com/unrelated/repo.git",
            "https://ghe.corp/Acme/Demo/pull/55",
            "GH_HOST=ghe.corp GH_REPO=Acme/Demo gh pr close 55",
            "pr:https://ghe.corp/acme/demo/pull/55",
        ),
        (
            "https://github.com/unrelated/repo.git",
            "https://ghe.corp/Acme/Demo/pull/66",
            "GH_HOST=ghe.corp gh api -X PATCH repos/Acme/Demo/pulls/66 -f state=closed",
            "pr:https://ghe.corp/acme/demo/pull/66",
        ),
    ];

    for (idx, (origin_url, reg_url, close_cmd, expected_key)) in cases.iter().enumerate() {
        let mut w = World::new();
        w.config.guard.mode = GuardMode::Block;
        w.fs.dir(DEMO).dir(format!("{DEMO}/.git"));
        w.git.repo(FakeRepo {
            common_dir: format!("{DEMO}/.git").into(),
            worktrees: vec![DEMO.into()],
            remotes: [("origin".to_owned(), (*origin_url).to_owned())].into(),
            refs: ["refs/heads/main".to_owned()].into(),
        });

        let env = HookEnv::default();
        // 1. Register via PostToolUse (`gh pr create` stdout).
        let create_payload = serde_json::json!({
            "session_id": format!("s-3way-{idx}"),
            "tool_use_id": format!("toolu_create_{idx}"),
            "cwd": DEMO,
            "tool_name": "Bash",
            "tool_input": { "command": "gh pr create --fill" },
            "tool_response": { "stdout": format!("{reg_url}\n") }
        })
        .to_string();
        assert_eq!(
            w.hook(
                Harness::ClaudeCode,
                "post-tool-use",
                create_payload.as_bytes(),
                &env,
            )
            .outcome,
            HookOutcome::Ok
        );
        let objs = read(&w.store, |r| r.objects(None)).unwrap();
        assert_eq!(objs.len(), 1, "case {idx}");
        assert_eq!(
            objs[0].locator_key, *expected_key,
            "register key mismatch case {idx}"
        );

        // 2. Guard via PreToolUse MUST match and warn/block on the registered PR.
        let pre_payload = serde_json::json!({
            "session_id": format!("s-3way-{idx}"),
            "tool_use_id": format!("toolu_close_{idx}"),
            "cwd": DEMO,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": close_cmd }
        })
        .to_string();
        let pre_report = w.hook(
            Harness::ClaudeCode,
            "pre-tool",
            pre_payload.as_bytes(),
            &env,
        );
        assert_eq!(pre_report.outcome, HookOutcome::Ok, "case {idx}");
        assert!(
            !matches!(pre_report.output, HookOutput::Nothing),
            "guard MUST match registered PR for case {idx} (`{close_cmd}`)"
        );

        // 3. Auto-close via PostToolUse MUST close the exact registered PR object.
        let post_payload = serde_json::json!({
            "session_id": format!("s-3way-{idx}"),
            "tool_use_id": format!("toolu_close_{idx}"),
            "cwd": DEMO,
            "tool_name": "Bash",
            "tool_input": { "command": close_cmd },
            "tool_response": { "stdout": "Closed pull request\n", "stderr": "", "interrupted": false }
        })
        .to_string();
        assert_eq!(
            w.hook(
                Harness::ClaudeCode,
                "post-tool-use",
                post_payload.as_bytes(),
                &env,
            )
            .outcome,
            HookOutcome::Ok
        );
        let after = read(&w.store, |r| r.object(objs[0].id)).unwrap().unwrap();
        assert_eq!(
            after.status,
            Status::Active,
            "unverified PR auto-close MUST stay live until verified for case {idx} (`{close_cmd}`)"
        );
        assert!(
            after.is_pending_unverified_close(),
            "unverified PR auto-close MUST record pending unverified close for case {idx} (`{close_cmd}`): {:?}",
            after.planes
        );
    }

    // MA04 + MJ2 + m1 end-to-end guard & close verification:
    // Unsafe/ambiguous shell env overrides MUST NOT falsely guard or auto-close
    // `origin`'s PR #42, whereas `true || export GH_REPO=other/repo; gh pr close 42`
    // MUST ignore the unreachable export and both guard & close `origin`'s PR #42!
    let mut w = World::new();
    w.config.guard.mode = GuardMode::Block;
    w.fs.dir(DEMO).dir(format!("{DEMO}/.git"));
    w.git.repo(FakeRepo {
        common_dir: format!("{DEMO}/.git").into(),
        worktrees: vec![DEMO.into()],
        remotes: [(
            "origin".to_owned(),
            "https://github.com/acme/origin-repo.git".to_owned(),
        )]
        .into(),
        refs: ["refs/heads/main".to_owned()].into(),
    });
    let env = HookEnv::default();
    let reg_payload = serde_json::json!({
        "session_id": "s-ma04",
        "tool_use_id": "toolu_ma04_reg",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": { "stdout": "https://github.com/acme/origin-repo/pull/42\n" }
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::ClaudeCode,
            "post-tool-use",
            reg_payload.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );
    let pr_id = read(&w.store, |r| r.objects(None)).unwrap()[0].id;

    for (idx, unsafe_cmd) in [
        r#"GH_HOST="$H" gh pr close 42"#,
        r#"GH_HOST=ghe.corp gh pr close 42"#,
        r#"GH_REPO=other/repo; gh pr close 42"#,
    ]
    .iter()
    .enumerate()
    {
        let pre = serde_json::json!({
            "session_id": "s-ma04",
            "tool_use_id": format!("toolu_ma04_pre_{idx}"),
            "cwd": DEMO,
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": unsafe_cmd }
        })
        .to_string();
        let pre_r = w.hook(Harness::ClaudeCode, "pre-tool", pre.as_bytes(), &env);
        assert!(
            matches!(pre_r.output, HookOutput::Nothing),
            "guard must not guess origin for `{unsafe_cmd}`: {:?}",
            pre_r.output
        );
        let post = serde_json::json!({
            "session_id": "s-ma04",
            "tool_use_id": format!("toolu_ma04_post_{idx}"),
            "cwd": DEMO,
            "tool_name": "Bash",
            "tool_input": { "command": unsafe_cmd },
            "tool_response": { "stdout": "Closed\n", "stderr": "", "interrupted": false }
        })
        .to_string();
        assert_eq!(
            w.hook(Harness::ClaudeCode, "post-tool-use", post.as_bytes(), &env)
                .outcome,
            HookOutcome::Ok
        );
        assert_eq!(
            read(&w.store, |r| r.object(pr_id)).unwrap().unwrap().status,
            Status::Active,
            "auto-close must not close origin PR for `{unsafe_cmd}`"
        );
    }

    // Statically unreachable `true || export GH_REPO=other/repo; gh pr close 42`
    // does NOT leak `other/repo`, so both guard and auto-close target `origin`'s PR #42!
    let unreachable_cmd = "true || export GH_REPO=other/repo; gh pr close 42";
    let pre_ok = serde_json::json!({
        "session_id": "s-ma04",
        "tool_use_id": "toolu_ma04_unreach",
        "cwd": DEMO,
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": unreachable_cmd }
    })
    .to_string();
    let pre_ok_r = w.hook(Harness::ClaudeCode, "pre-tool", pre_ok.as_bytes(), &env);
    assert!(
        !matches!(pre_ok_r.output, HookOutput::Nothing),
        "guard must still protect origin PR after unreachable export"
    );
    let post_ok = serde_json::json!({
        "session_id": "s-ma04",
        "tool_use_id": "toolu_ma04_unreach",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": unreachable_cmd },
        "tool_response": { "stdout": "Closed\n", "stderr": "", "interrupted": false }
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::ClaudeCode,
            "post-tool-use",
            post_ok.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );
    let after = read(&w.store, |r| r.object(pr_id)).unwrap().unwrap();
    assert_eq!(
        after.status,
        Status::Active,
        "unverified PR auto-close must keep PR live until verified after unreachable export"
    );
    assert!(
        after.is_pending_unverified_close(),
        "auto-close must record pending unverified close on origin PR after unreachable export: {:?}",
        after.planes
    );
}

/// P36-T06: compound shell commands whose trailing command/pipe/background/prefix
/// can mask a non-zero exit (plus force flags and harnesses without confirmed exit
/// status) MUST fail closed with `creation_proving = false`, while clean single
/// commands and `&&`-only chains still set `creation_proving = true`.
#[test]
fn p36_t06_compound_shell_creation_proving_hardening() {
    let w = World::new();
    let repo = PathBuf::from(DEMO);
    let git_dir = repo.join(".git");
    w.fs.dir(&repo).dir(&git_dir);

    let wt_masked = PathBuf::from("/r/wt-masked");
    let wt_force_b = PathBuf::from("/r/wt-force-b");
    let wt_conflict = PathBuf::from("/r/wt-conflict");
    let wt_detach_conflict = PathBuf::from("/r/wt-detach-conflict");
    let wt_clean = PathBuf::from("/r/wt-clean");
    let wt_pair_new = PathBuf::from("/r/wt-pair-new");
    let wt_pair_plain = PathBuf::from("/r/wt-pair-plain");
    let wt_dup_stage1 = PathBuf::from("/r/wt-dup-stage1");
    let wt_dup_stage2 = PathBuf::from("/r/wt-dup-stage2");
    let wt_dup_old = PathBuf::from("/r/wt-dup-old");
    let wt_dup_new = PathBuf::from("/r/wt-dup-new");
    for (idx, wt) in [
        &wt_masked,
        &wt_force_b,
        &wt_conflict,
        &wt_detach_conflict,
        &wt_clean,
        &wt_pair_new,
        &wt_pair_plain,
        &wt_dup_stage1,
        &wt_dup_stage2,
        &wt_dup_old,
        &wt_dup_new,
    ]
    .into_iter()
    .enumerate()
    {
        let admin = git_dir.join(format!("worktrees/wt-{idx}"));
        w.fs.dir(wt).file(wt.join(".git")).dir(&admin);
    }

    let all_branches = [
        "existing-seq",
        "existing-nl",
        "existing-and-seq",
        "existing-or",
        "existing-pipe",
        "existing-pipe-amp",
        "existing-pipe-and",
        "existing-bg",
        "existing-and-bg",
        "existing-force-f",
        "existing-force-long",
        "existing-co-seq",
        "existing-co-or",
        "existing-co-bigb",
        "existing-sw-seq",
        "existing-sw-or",
        "existing-sw-bigc",
        "existing-sw-force-create",
        "existing-wt-seq",
        "existing-wt-bigb",
        "existing-wt-conflict",
        "existing-wt-detach",
        "existing-wrap-inner",
        "existing-wrap-outer",
        "existing-wrap-pipe",
        "existing-trap-seq",
        "existing-trap-and",
        "existing-exec",
        "existing-source",
        "existing-dot",
        "existing-eval",
        "existing-builtin",
        "existing-alias",
        "existing-sete-and-seq",
        "existing-sete-seq",
        "existing-mixed-first",
        "new-mixed-last",
        "new-single",
        "new-trailing-semi",
        "new-and-ok",
        "new-cd-and",
        "new-cd-nl",
        "new-co-and",
        "new-sw-and",
        "new-wt-clean",
        "new-wt-pair",
        "existing-plain-base",
        "new-after-pipe",
        "new-wrapped",
        "codex-unknown",
        "codex-known",
        "muse-bg",
        "muse-ok",
        "dsh-bg",
        "dsh-ok",
        "existing-noexec",
        "existing-noexec-opt",
        "existing-env-split-eq",
        "existing-env-split-short",
        "existing-sudo-ll",
        "new-sudo-k",
        "new-sudo-uvagrant",
        "dup-stage1-proved",
        "dup-stage1-unproved",
        "dup-stage2-proved",
        "dup-wt-stage1",
        "dup-wt-stage2",
        "dup-wt-switched",
    ];
    let refs: std::collections::BTreeSet<String> = all_branches
        .iter()
        .map(|b| format!("refs/heads/{b}"))
        .chain(std::iter::once("refs/heads/main".to_owned()))
        .collect();
    w.git.repo(FakeRepo {
        common_dir: git_dir,
        worktrees: vec![
            repo.clone(),
            wt_masked.clone(),
            wt_force_b.clone(),
            wt_conflict.clone(),
            wt_detach_conflict.clone(),
            wt_clean.clone(),
            wt_pair_new.clone(),
            wt_pair_plain.clone(),
            wt_dup_stage1.clone(),
            wt_dup_stage2.clone(),
            wt_dup_old.clone(),
            wt_dup_new.clone(),
        ],
        remotes: Default::default(),
        refs,
    });

    let env = HookEnv::default();
    let mut seq = 0usize;
    let mut send_claude = |cmd: &str| {
        seq += 1;
        let payload = serde_json::json!({
            "session_id": "s-p36-t06",
            "tool_use_id": format!("toolu_p36_t06_{seq}"),
            "cwd": DEMO,
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
        })
        .to_string();
        assert_eq!(
            w.hook(
                Harness::ClaudeCode,
                "post-tool-use",
                payload.as_bytes(),
                &env
            )
            .outcome,
            HookOutcome::Ok,
            "cmd={cmd}"
        );
    };

    // 1. Masking compound commands & exit-hijacking prefixes -> captured but creation_proving == false.
    let masked_registered: Vec<(String, &str)> = vec![
        ("git branch existing-seq; true".into(), "existing-seq"),
        ("git branch existing-nl\ntrue".into(), "existing-nl"),
        (
            "git branch existing-and-seq && echo ok; true".into(),
            "existing-and-seq",
        ),
        ("git branch existing-pipe | cat".into(), "existing-pipe"),
        (
            "git branch existing-pipe-amp |& cat".into(),
            "existing-pipe-amp",
        ),
        (
            "git branch existing-pipe-and | cat && echo ok".into(),
            "existing-pipe-and",
        ),
        ("git branch existing-bg &".into(), "existing-bg"),
        (
            "git branch existing-and-bg && echo ok &".into(),
            "existing-and-bg",
        ),
        (
            "git checkout -b existing-co-seq; true".into(),
            "existing-co-seq",
        ),
        (
            "git switch -c existing-sw-seq; true".into(),
            "existing-sw-seq",
        ),
        (
            format!(
                "git worktree add -b existing-wt-seq {}; true",
                wt_masked.display()
            ),
            "existing-wt-seq",
        ),
        (
            "bash -c 'git branch existing-wrap-inner; true'".into(),
            "existing-wrap-inner",
        ),
        (
            "bash -c 'git branch existing-wrap-outer'; true".into(),
            "existing-wrap-outer",
        ),
        (
            "bash -c 'git branch existing-wrap-pipe' | cat".into(),
            "existing-wrap-pipe",
        ),
        (
            "trap 'exit 0' EXIT; git branch existing-trap-seq".into(),
            "existing-trap-seq",
        ),
        (
            "trap 'exit 0' EXIT && git branch existing-trap-and".into(),
            "existing-trap-and",
        ),
        (
            format!("exec true; git -C {DEMO} branch existing-exec"),
            "existing-exec",
        ),
        (
            format!("source helper.sh; git -C {DEMO} branch existing-source"),
            "existing-source",
        ),
        (
            format!(". helper.sh; git -C {DEMO} branch existing-dot"),
            "existing-dot",
        ),
        (
            format!("eval 'exit 0'; git -C {DEMO} branch existing-eval"),
            "existing-eval",
        ),
        (
            format!("builtin exit 0; git -C {DEMO} branch existing-builtin"),
            "existing-builtin",
        ),
        (
            "alias git=true; git branch existing-alias".into(),
            "existing-alias",
        ),
        (
            "set -e; git branch existing-sete-and-seq && echo ok; true".into(),
            "existing-sete-and-seq",
        ),
        (
            "set -e; git branch existing-sete-seq; true".into(),
            "existing-sete-seq",
        ),
        (
            "set -n; git branch existing-noexec".into(),
            "existing-noexec",
        ),
        (
            "set -o noexec; git branch existing-noexec-opt".into(),
            "existing-noexec-opt",
        ),
        (
            "git branch dup-stage1-unproved; git branch dup-stage1-unproved; true".into(),
            "dup-stage1-unproved",
        ),
    ];
    for (cmd, _) in &masked_registered {
        send_claude(cmd);
    }

    // 2. `||` lists, force-recreate flags, and conflicting worktree flags -> NOT registered as creation-proving branches.
    let uncaptured_branches: Vec<(String, &str)> = vec![
        ("git branch existing-or || true".into(), "existing-or"),
        ("git branch -f existing-force-f".into(), "existing-force-f"),
        (
            "git branch --force existing-force-long".into(),
            "existing-force-long",
        ),
        (
            "git checkout -b existing-co-or || true".into(),
            "existing-co-or",
        ),
        (
            "git checkout -B existing-co-bigb".into(),
            "existing-co-bigb",
        ),
        (
            "git switch -c existing-sw-or || true".into(),
            "existing-sw-or",
        ),
        ("git switch -C existing-sw-bigc".into(), "existing-sw-bigc"),
        (
            "git switch --force-create existing-sw-force-create".into(),
            "existing-sw-force-create",
        ),
        (
            format!(
                "git worktree add -B existing-wt-bigb {}",
                wt_force_b.display()
            ),
            "existing-wt-bigb",
        ),
        (
            format!(
                "git worktree add -b existing-wt-conflict -B existing-wt-conflict {}; true",
                wt_conflict.display()
            ),
            "existing-wt-conflict",
        ),
        (
            format!(
                "git worktree add -d -b existing-wt-detach {}; true",
                wt_detach_conflict.display()
            ),
            "existing-wt-detach",
        ),
        (
            "env --split-string=true git branch existing-env-split-eq".into(),
            "existing-env-split-eq",
        ),
        (
            "env -Strue git branch existing-env-split-short".into(),
            "existing-env-split-short",
        ),
        (
            "sudo -ll git branch existing-sudo-ll".into(),
            "existing-sudo-ll",
        ),
    ];
    for (cmd, _) in &uncaptured_branches {
        send_claude(cmd);
    }

    // 3. Positive exit-proved single commands and `&&`-only chains -> creation_proving == true.
    let proved_branches: Vec<(String, &str)> = vec![
        ("git branch new-single".into(), "new-single"),
        ("git branch new-trailing-semi;".into(), "new-trailing-semi"),
        ("git branch new-and-ok && echo ok".into(), "new-and-ok"),
        (
            format!("cd {DEMO} && git branch new-cd-and && echo ok"),
            "new-cd-and",
        ),
        (format!("cd {DEMO}\ngit branch new-cd-nl"), "new-cd-nl"),
        ("git checkout -b new-co-and && echo ok".into(), "new-co-and"),
        ("git switch -c new-sw-and && echo ok".into(), "new-sw-and"),
        (
            format!(
                "git worktree add -b new-wt-clean {} && echo ok",
                wt_clean.display()
            ),
            "new-wt-clean",
        ),
        (
            format!(
                "git worktree add -b new-wt-pair {} && git worktree add {} existing-plain-base",
                wt_pair_new.display(),
                wt_pair_plain.display()
            ),
            "new-wt-pair",
        ),
        (
            "git fetch | tail -n 5 && git checkout -b new-after-pipe".into(),
            "new-after-pipe",
        ),
        (
            "bash -c 'git branch new-wrapped && echo ok'".into(),
            "new-wrapped",
        ),
        (
            format!("sudo -k git -C {DEMO} branch new-sudo-k"),
            "new-sudo-k",
        ),
        (
            "sudo -uvagrant git branch new-sudo-uvagrant".into(),
            "new-sudo-uvagrant",
        ),
        (
            "false && git branch dup-stage1-proved; git branch dup-stage1-proved".into(),
            "dup-stage1-proved",
        ),
        (
            format!(
                "false && git -C {DEMO} branch dup-stage2-proved; git -C {DEMO}/. branch dup-stage2-proved"
            ),
            "dup-stage2-proved",
        ),
        (
            format!(
                "false && git worktree add -b dup-wt-stage1 {0}; git worktree add -b dup-wt-stage1 {0}",
                wt_dup_stage1.display()
            ),
            "dup-wt-stage1",
        ),
        (
            format!(
                "false && git worktree add -b dup-wt-stage2 {0}; git worktree add -b dup-wt-stage2 {0}/.",
                wt_dup_stage2.display()
            ),
            "dup-wt-stage2",
        ),
        (
            format!(
                "false && git worktree add -b dup-wt-switched {}; git worktree add -b dup-wt-switched {}",
                wt_dup_old.display(),
                wt_dup_new.display()
            ),
            "dup-wt-switched",
        ),
    ];
    for (cmd, _) in &proved_branches {
        send_claude(cmd);
    }

    // Mixed sequential command: first list is masked (`false`), final list is exit-proved (`true`).
    send_claude("git branch existing-mixed-first; git branch new-mixed-last");

    // 4. Harness-level exit certainty: Codex unknown exit, Muse background_running, DeepSeek background.
    let codex_unknown = serde_json::json!({
        "session_id": "s-codex",
        "tool_use_id": "toolu_codex_unknown",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "git branch codex-unknown" },
        "tool_response": "fatal: a branch named 'codex-unknown' already exists"
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::Codex,
            "post-tool-use",
            codex_unknown.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );
    let codex_known = serde_json::json!({
        "session_id": "s-codex",
        "tool_use_id": "toolu_codex_known",
        "cwd": DEMO,
        "tool_name": "Bash",
        "tool_input": { "command": "git branch codex-known" },
        "tool_response": { "stdout": "", "exit_code": 0 }
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::Codex,
            "post-tool-use",
            codex_known.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );

    let muse_bg = serde_json::json!({
        "session_id": "s-muse",
        "tool_use_id": "toolu_muse_bg",
        "cwd": DEMO,
        "tool_name": "bash",
        "tool_input": { "command": "git branch muse-bg" },
        "tool_response": { "execution_state": "background_running", "output": "" }
    })
    .to_string();
    assert_eq!(
        w.hook(Harness::Muse, "post-tool-use", muse_bg.as_bytes(), &env)
            .outcome,
        HookOutcome::Ok
    );
    let muse_ok = serde_json::json!({
        "session_id": "s-muse",
        "tool_use_id": "toolu_muse_ok",
        "cwd": DEMO,
        "tool_name": "bash",
        "tool_input": { "command": "git branch muse-ok" },
        "tool_response": { "exit_code": 0, "output": "" }
    })
    .to_string();
    assert_eq!(
        w.hook(Harness::Muse, "post-tool-use", muse_ok.as_bytes(), &env)
            .outcome,
        HookOutcome::Ok
    );

    let dsh_bg = serde_json::json!({
        "sessionId": "s-dsh",
        "cwd": DEMO,
        "tool": "bash",
        "callId": "call_dsh_bg",
        "input": { "command": "git branch dsh-bg" },
        "result": { "isError": false, "value": { "kind": "background" } }
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::DeepSeekHarness,
            "tool-after",
            dsh_bg.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );
    let dsh_ok = serde_json::json!({
        "sessionId": "s-dsh",
        "cwd": DEMO,
        "tool": "bash",
        "callId": "call_dsh_ok",
        "input": { "command": "git branch dsh-ok" },
        "result": { "isError": false, "value": { "exitCode": 0, "output": "" } }
    })
    .to_string();
    assert_eq!(
        w.hook(
            Harness::DeepSeekHarness,
            "tool-after",
            dsh_ok.as_bytes(),
            &env
        )
        .outcome,
        HookOutcome::Ok
    );

    // Inspect all stored objects.
    let objs = read(&w.store, |r| r.objects(None)).unwrap();
    let find_branch = |name: &str| {
        let suffix = format!("#refs/heads/{name}");
        objs.iter()
            .find(|o| o.type_key == "branch" && o.locator_key.ends_with(&suffix))
    };
    let find_wt = |p: &Path| {
        let prefix = format!("worktree:{}?repo=", p.display());
        objs.iter()
            .find(|o| o.type_key == "worktree" && o.locator_key.starts_with(&prefix))
    };

    for (cmd, br) in &masked_registered {
        let row = find_branch(br).unwrap_or_else(|| panic!("expected branch {br} for `{cmd}`"));
        assert!(
            !row.provenance.creation_proving,
            "masked command `{cmd}` MUST NOT set creation_proving=true on branch `{br}`"
        );
    }
    for (cmd, br) in &uncaptured_branches {
        assert!(
            find_branch(br).is_none(),
            "uncaptured/force command `{cmd}` MUST NOT register branch `{br}`"
        );
    }
    for (cmd, br) in &proved_branches {
        let row = find_branch(br).unwrap_or_else(|| panic!("expected branch {br} for `{cmd}`"));
        assert!(
            row.provenance.creation_proving,
            "exit-proved command `{cmd}` MUST set creation_proving=true on branch `{br}`"
        );
    }

    assert!(
        !find_branch("existing-mixed-first")
            .expect("existing-mixed-first")
            .provenance
            .creation_proving,
        "non-last sequential branch must have creation_proving=false"
    );
    assert!(
        find_branch("new-mixed-last")
            .expect("new-mixed-last")
            .provenance
            .creation_proving,
        "final sequential branch must have creation_proving=true"
    );

    // Worktree pairing checks.
    assert!(
        !find_wt(&wt_masked)
            .expect("wt_masked")
            .provenance
            .creation_proving,
        "masked `git worktree add -b ...; true` MUST NOT mark paired worktree creation_proving=true"
    );
    assert!(
        !find_wt(&wt_force_b)
            .expect("wt_force_b")
            .provenance
            .creation_proving,
        "`git worktree add -B` MUST NOT mark worktree creation_proving=true"
    );
    assert!(
        find_wt(&wt_conflict).is_none(),
        "conflicting `-b` + `-B` worktree add must not register"
    );
    assert!(
        find_wt(&wt_detach_conflict).is_none(),
        "conflicting `-d` + `-b` worktree add must not register"
    );
    assert!(
        find_wt(&wt_clean)
            .expect("wt_clean")
            .provenance
            .creation_proving,
        "clean `git worktree add -b ... && echo ok` MUST mark worktree creation_proving=true"
    );
    assert!(
        find_wt(&wt_pair_new)
            .expect("wt_pair_new")
            .provenance
            .creation_proving,
        "paired C102 worktree in `&&` chain MUST be creation_proving=true"
    );
    assert!(
        !find_wt(&wt_pair_plain)
            .expect("wt_pair_plain")
            .provenance
            .creation_proving,
        "unpaired C101 worktree in `&&` chain MUST stay creation_proving=false"
    );
    assert!(
        find_wt(&wt_dup_stage1)
            .expect("wt_dup_stage1")
            .provenance
            .creation_proving,
        "Stage 1 dedup must keep proved C102/C101 pair creation_proving=true"
    );
    assert!(
        find_wt(&wt_dup_stage2)
            .expect("wt_dup_stage2")
            .provenance
            .creation_proving,
        "Stage 2 canonical dedup must keep proved C102/C101 pair creation_proving=true"
    );
    assert!(
        !find_wt(&wt_dup_old)
            .expect("wt_dup_old")
            .provenance
            .creation_proving,
        "earlier unproved worktree must stay creation_proving=false when later proved branch uses a different worktree"
    );
    assert!(
        find_wt(&wt_dup_new)
            .expect("wt_dup_new")
            .provenance
            .creation_proving,
        "later proved worktree must become creation_proving=true after Stage 2 canonical dedup replaces unproved C102"
    );

    // Harness exit certainty checks.
    assert!(
        !find_branch("codex-unknown")
            .expect("codex-unknown")
            .provenance
            .creation_proving,
        "Codex plain-string response without exit code must stay creation_proving=false"
    );
    assert!(
        find_branch("codex-known")
            .expect("codex-known")
            .provenance
            .creation_proving,
        "Codex response with exit_code=0 must set creation_proving=true"
    );
    assert!(
        !find_branch("muse-bg")
            .expect("muse-bg")
            .provenance
            .creation_proving,
        "Muse background_running must stay creation_proving=false"
    );
    assert!(
        find_branch("muse-ok")
            .expect("muse-ok")
            .provenance
            .creation_proving,
        "Muse exit_code=0 must set creation_proving=true"
    );
    assert!(
        find_branch("dsh-bg").is_none(),
        "DeepSeek background command fails closed (must not register or mark creation_proving)"
    );
    assert!(
        find_branch("dsh-ok")
            .expect("dsh-ok")
            .provenance
            .creation_proving,
        "DeepSeek exitCode=0 must set creation_proving=true"
    );
}

/// L1B-LIFECYCLE: OpenCode `clearedFrom` is downgraded to `link_source = "inferred"`
/// and classified as `ScopeProvenance::Inferred` by `SCOPE_CTE`, setting
/// `via_inferred_link = Some("payload.clearedFrom")` in `object list` and denying
/// agent disposal authority (`K401` / `OtherSessions`), whereas Borg1 `cleared_from`
/// and Pi `clearedFrom` remain `link_source = "hook"` (`ScopeProvenance::Authoritative`)
/// with full disposal authority.
#[test]
fn l1b_opencode_cleared_from_inferred_provenance_vs_borg1_and_pi_authoritative() {
    use bitrot_sanitation_core::context::{Caller, SessionRef};
    use bitrot_sanitation_core::fakes::{
        FakeCheckpoints, FakeForge, FakeForgeEffects, FakeGitRun, FakeLocks, FakeSignals,
        FakeTrash, FixedTokens,
    };
    use bitrot_sanitation_core::model::{ScopeProvenance, Source};
    use bitrot_sanitation_core::ports::CleanPorts;
    use bitrot_sanitation_core::service::{
        CleanRequest, ListQuery, RegisterRequest, Scope, Services,
    };
    use bitrot_sanitation_core::types::RawLocator;

    fn make_svc(w: &World) -> Services<'_> {
        Services {
            store: &w.store,
            types: &w.types,
            ports: Ports {
                fs: &w.fs,
                git: &w.git,
            },
            clock: &w.clock,
            host: &w.host,
        }
    }

    // 1. OpenCode: inferred `clearedFrom` -> `ScopeProvenance::Inferred`,
    //    `via_inferred_link = Some("payload.clearedFrom")`, disposal authority denied (K401).
    let w = World::new();
    w.fs.dir("/w").file("/w/oc.txt");
    w.hook(
        Harness::OpenCode,
        "session-created",
        br#"{"data":{"sessionID":"oc_OLD"}}"#,
        &HookEnv::default(),
    );
    let oc_old = w.session(Harness::OpenCode, "oc_OLD").id;
    let obj_id = make_svc(&w)
        .register(
            &Caller {
                session: Some(SessionRef::Id(oc_old)),
                source: Source::Agent,
            },
            &RegisterRequest {
                type_key: "file".into(),
                raw: RawLocator::new("/w/oc.txt", "/w"),
                origin: "test".into(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap()
        .object
        .id;
    w.hook(
        Harness::OpenCode,
        "session-created",
        br#"{"data":{"sessionID":"oc_NEW"},"clearedFrom":"oc_OLD"}"#,
        &HookEnv::default(),
    );
    let oc_new = w.session(Harness::OpenCode, "oc_NEW").id;

    let prov = read(&w.store, |r| r.related_session_provenance(oc_new)).unwrap();
    assert!(
        prov.contains(&(oc_new, ScopeProvenance::Authoritative)),
        "self must be authoritative: {prov:?}"
    );
    assert!(
        prov.contains(&(oc_old, ScopeProvenance::Inferred)),
        "OpenCode clearedFrom target must be Inferred: {prov:?}"
    );
    let oc_caller = Caller {
        session: Some(SessionRef::Id(oc_new)),
        source: Source::Agent,
    };
    let listed = make_svc(&w)
        .object_list(
            &oc_caller,
            &ListQuery {
                scope: Scope::Caller,
                ..ListQuery::default()
            },
        )
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, obj_id);
    assert_eq!(
        listed[0].via_inferred_link.as_deref(),
        Some("payload.clearedFrom")
    );

    // Agent disposal attempt via `object_clean` from `oc_new` MUST refuse (K401 / OtherSessions).
    let git_run = FakeGitRun::new();
    let forge = FakeForge::new();
    let forge_fx = FakeForgeEffects::new();
    let trash = FakeTrash::new();
    let locks = FakeLocks::new();
    let signals = FakeSignals::new();
    let tokens = FixedTokens::new();
    let checkpoints = FakeCheckpoints::new();
    let clean_env = w.clean_env.clone().unwrap();
    let clean_ports = CleanPorts {
        at: &w.fs,
        fs: &w.fs,
        mounts: &w.fs,
        git: &git_run,
        forge: &forge_fx,
        trash: &trash,
        locks: &locks,
        signals: &signals,
        tokens: &tokens,
        checkpoints: &checkpoints,
        digest: &bitrot_sanitation_core::fakes::FakeDigest,
        env: &clean_env,
    };
    let confirm = |_: &str| Ok(true);
    let clean_report = make_svc(&w)
        .object_clean(
            &oc_caller,
            &CleanRequest {
                ids: &[obj_id],
                mode: None,
                dry_run: true,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: false,
                config: &w.config,
                confirm: &confirm,
                forge: &forge,
                liveness: &w.live,
                caller_cwd: None,
                from_sweep: true,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .expect("unified dry-run returns Ok(CleanReport)");
    let clean_err = clean_report
        .exit_error()
        .expect("OpenCode clearedFrom inferred link must deny agent disposal authority");
    assert_eq!(
        clean_err.code,
        bitrot_sanitation_core::ErrorCode::TargetChanged,
        "{clean_err:?}"
    );
    assert!(
        clean_err
            .message
            .contains("outside caller disposal authority"),
        "expected disposal-authority refusal, got: {clean_err:?}"
    );

    // 2. Contrast with Borg1 `cleared_from` and Pi `clearedFrom` -> Authoritative!
    for (harness, event, p_old, p_new, old_sid_str, new_sid_str) in [
        (
            Harness::Borg1,
            "session-start",
            br#"{"session_id":"b1_OLD","source":"startup"}"#.as_slice(),
            br#"{"session_id":"b1_NEW","source":"clear","cleared_from":"b1_OLD"}"#.as_slice(),
            "b1_OLD",
            "b1_NEW",
        ),
        (
            Harness::Pi,
            "session-start",
            br#"{"type":"session_start","reason":"startup","sessionId":"pi_OLD"}"#.as_slice(),
            br#"{"type":"session_start","reason":"new","sessionId":"pi_NEW","clearedFrom":"pi_OLD"}"#
                .as_slice(),
            "pi_OLD",
            "pi_NEW",
        ),
    ] {
        let w2 = World::new();
        w2.fs.dir("/w").file("/w/auth.txt");
        w2.hook(harness, event, p_old, &HookEnv::default());
        let old_id = w2.session(harness, old_sid_str).id;
        let oid = make_svc(&w2)
            .register(
                &Caller {
                    session: Some(SessionRef::Id(old_id)),
                    source: Source::Agent,
                },
                &RegisterRequest {
                    type_key: "file".into(),
                    raw: RawLocator::new("/w/auth.txt", "/w"),
                    origin: "test".into(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id;
        w2.hook(harness, event, p_new, &HookEnv::default());
        let new_id = w2.session(harness, new_sid_str).id;
        let prov2 = read(&w2.store, |r| r.related_session_provenance(new_id)).unwrap();
        assert!(
            prov2.contains(&(old_id, ScopeProvenance::Authoritative)),
            "{harness} clearedFrom must stay Authoritative: {prov2:?}"
        );
        let new_caller = Caller {
            session: Some(SessionRef::Id(new_id)),
            source: Source::Agent,
        };
        let listed2 = make_svc(&w2)
            .object_list(
                &new_caller,
                &ListQuery {
                    scope: Scope::Caller,
                    ..ListQuery::default()
                },
            )
            .unwrap();
        assert_eq!(listed2.len(), 1);
        assert_eq!(listed2[0].id, oid);
        assert_eq!(
            listed2[0].via_inferred_link, None,
            "{harness} clearedFrom must NOT mark via_inferred_link"
        );
        // Authoritative clearedFrom retains agent disposal authority (`dry_run` clean succeeds)!
        let env2 = w2.clean_env.clone().unwrap();
        let cp2 = CleanPorts {
            at: &w2.fs,
            fs: &w2.fs,
            mounts: &w2.fs,
            git: &git_run,
            forge: &forge_fx,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &bitrot_sanitation_core::fakes::FakeDigest,
            env: &env2,
        };
        make_svc(&w2)
            .object_clean(
                &new_caller,
                &CleanRequest {
                    ids: &[oid],
                    mode: None,
                    dry_run: true,
                    force: false,
                    force_agent: false,
                    overrides: &[],
                    reason: None,
                    yes: true,
                    expect_plan: None,
                    fail_fast: false,
                    no_input: true,
                    stdin_tty: false,
                    config: &w2.config,
                    confirm: &confirm,
                    forge: &forge,
                    liveness: &w2.live,
                    caller_cwd: None,
                    from_sweep: true,
                    sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                    human_tty_session_target: false,
                },
                &cp2,
            )
            .unwrap_or_else(|e| panic!("{harness} authoritative clearedFrom must retain disposal authority: {e:?}"));
    }
}
