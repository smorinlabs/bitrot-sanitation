//! A `Runtime` over `InMemoryStore` and the shipped fakes, for this crate's
//! tests: deterministic clock, host facts, and machine ID.

use std::sync::Arc;

use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
use bitrot_sanitation_core::service::HostFacts;
use bitrot_sanitation_core::store::{InMemoryStore, Store};
use bitrot_sanitation_core::types::{TypeRegistry, builtin_registry};

use crate::{BuildInfo, CallEnv, CliError, Runtime};

pub struct Harness {
    pub store: Arc<InMemoryStore>,
    pub fs: FakeFs,
    pub git: FakeGit,
    pub clock: FixedClock,
    pub host: HostFacts,
    pub types: TypeRegistry,
    pub env: CallEnv,
    pub files: bitrot_sanitation_core::fakes::FakeDumpFiles,
}

impl Harness {
    pub fn new() -> Self {
        let fs = FakeFs::new();
        fs.dir("/Users/s/tmp").file("/Users/s/tmp/out.csv");
        Self {
            store: Arc::new(InMemoryStore::new()),
            fs,
            git: FakeGit::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "host-a".to_owned(),
                os_user: "s".to_owned(),
                brot_version: "0.2.0".to_owned(),
            },
            types: builtin_registry(),
            env: CallEnv {
                stdin_tty: true,
                cwd: Some("/Users/s".into()),
                ..CallEnv::default()
            },
            files: bitrot_sanitation_core::fakes::FakeDumpFiles::default(),
        }
    }

    pub fn run_with(&self, args: &[&str], info: &BuildInfo) -> (Result<(), CliError>, String) {
        let store = Arc::clone(&self.store);
        let open = move || Ok(Arc::clone(&store) as Arc<dyn Store>);
        let rt = Runtime {
            info,
            env: &self.env,
            types: &self.types,
            fs: &self.fs,
            git: &self.git,
            clock: &self.clock,
            host: &self.host,
            open_store: &open,
            init_logging: &|_| {},
            load_config: &|_, _| Ok(bitrot_sanitation_core::config::Config::default()),
            dump_files: &self.files,
        };
        let mut out = Vec::new();
        let result = crate::run(args.iter().copied(), &rt, &mut out);
        (result, String::from_utf8(out).expect("utf-8 output"))
    }

    /// Run and require success.
    pub fn ok(&self, args: &[&str]) -> String {
        let (result, out) = self.run_with(args, &INFO);
        if let Err(e) = result {
            panic!("{args:?} failed: {e}");
        }
        out
    }

    /// Run and require failure, returning the error code.
    pub fn err(&self, args: &[&str]) -> &'static str {
        match self.run_with(args, &INFO).0 {
            Err(CliError::Failure { error, .. }) => error.code.as_str(),
            other => panic!("{args:?} did not fail: {other:?}"),
        }
    }
}

pub const INFO: BuildInfo = BuildInfo {
    version: "0.2.0",
    commit: "abc1234",
    built: "2026-11-13T00:00:00Z",
};

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("JSON output")
}

/// The design deliverable (PROJECTS.md P02).
#[test]
fn deliverable_register_twice_is_idempotent() {
    let h = Harness::new();
    assert_eq!(
        h.ok(&[
            "brot",
            "object",
            "register",
            "tmp/out.csv",
            "--type",
            "file"
        ]),
        "obj_1  file  /Users/s/tmp/out.csv  active  (human)\n"
    );
    assert_eq!(
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/out.csv",
            "--type",
            "file"
        ]),
        "obj_1  file  /Users/s/tmp/out.csv  active  (human, 2 registrations)\n"
    );
}

/// A small, fixed history shared by the snapshot tests.
fn scenario() -> Harness {
    let h = Harness::new();
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
        "--note",
        "export for the demo",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "https://github.com/o/x/pull/12",
        "--type",
        "pr",
        "--session",
        "claude-code:7f3e",
    ]);
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "pr-merged-or-closed",
        "--ref",
        "https://github.com/o/x/pull/12",
    ]);
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_1",
        "--text",
        "wait for the demo",
    ]);
    h.ok(&["brot", "object", "link", "obj_1", "--depends-on", "obj_2"]);
    h
}

/// P02-TS06: the JSON schemas of `object list`, `object view`, and
/// `blocker list` (FR-STAT-4).
#[test]
fn json_output_snapshots() {
    let h = scenario();
    insta::assert_json_snapshot!(
        "object_list",
        json(&h.ok(&["brot", "object", "list", "-o", "json"]))
    );
    insta::assert_json_snapshot!(
        "object_view",
        json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]))
    );
    insta::assert_json_snapshot!(
        "blocker_list",
        json(&h.ok(&["brot", "blocker", "list", "-o", "json"]))
    );
}

#[test]
fn table_jsonl_and_name_formats() {
    let h = scenario();
    let list = h.ok(&["brot", "object", "list"]);
    assert_eq!(
        list,
        "obj_1  file  /Users/s/tmp/out.csv  blocked · as of 09:00Z  (human)\n\
         obj_2  pr  https://github.com/o/x/pull/12  active · as of 09:00Z  (agent)\n"
    );
    assert_eq!(
        h.ok(&["brot", "object", "list", "-o", "name"]),
        "obj_1\nobj_2\n"
    );
    let lines = h.ok(&["brot", "blocker", "list", "-o", "jsonl"]);
    assert_eq!(lines.lines().count(), 2);
    assert_eq!(json(lines.lines().next().unwrap())["kind"], "agent");
    assert_eq!(
        h.ok(&[
            "brot",
            "object",
            "list",
            "--session",
            "claude-code:7f3e",
            "-o",
            "name"
        ]),
        "obj_2\n",
        "a session sees its own objects (D-7)"
    );
    assert_eq!(
        h.ok(&["brot", "object", "list", "--status", "keep"]),
        "no objects in scope\n"
    );
}

#[test]
fn object_commands_round_trip() {
    let h = scenario();
    let v = json(&h.ok(&[
        "brot", "object", "update", "obj_2", "--status", "keep", "--json",
    ]));
    assert_eq!(v["object"]["status"], "keep");
    let v = json(&h.ok(&[
        "brot", "object", "note", "obj_2", "--text", "pinned", "--json",
    ]));
    assert_eq!(v["object"]["status_reason"], "updated: keep");
    let v = json(&h.ok(&["brot", "object", "validate", "obj_2", "--json"]));
    assert_eq!(v["object"]["needs_validation"], false);
    let v = json(&h.ok(&[
        "brot", "blocker", "resolve", "blk_1", "--note", "merged", "--json",
    ]));
    assert_eq!(v["blocker"]["state"], "resolved");
    assert_eq!(v["blocker"]["resolved_note"], "merged");

    assert_eq!(
        h.ok(&["brot", "object", "mark-cleaned", "obj_2"]),
        "obj_2  pr  https://github.com/o/x/pull/12  cleaned  (agent)  [not verifiable]\n"
    );
    h.fs.remove("/Users/s/tmp/out.csv");
    let v = json(&h.ok(&[
        "brot",
        "object",
        "mark-cleaned",
        "obj_1",
        "--note",
        "removed",
        "-o",
        "json",
    ]));
    assert_eq!(v["verified"], "gone");
    assert_eq!(v["object"]["status"], "cleaned");
    assert_eq!(
        h.ok(&["brot", "object", "list", "-o", "name"]),
        "",
        "cleaned objects are not outstanding"
    );

    let sessions = json(&h.ok(&["brot", "session", "list", "-o", "json"]));
    assert_eq!(sessions["sessions"][0]["harness_session_id"], "7f3e");
    assert_eq!(sessions["sessions"][0]["start_source"], "unknown");
    let view = json(&h.ok(&["brot", "session", "view", "ses_1", "-o", "json"]));
    assert_eq!(view["session"]["object_ids"], serde_json::json!(["obj_2"]));
}

#[test]
fn failures_map_to_codes() {
    let h = scenario();
    h.fs.file("/Users/s/tmp/out.csv");
    assert_eq!(h.err(&["brot", "object", "view", "obj_9"]), "BROT301");
    assert_eq!(h.err(&["brot", "object", "view", "blk_1"]), "BROT201");
    assert_eq!(
        h.err(&["brot", "object", "mark-cleaned", "obj_1"]),
        "BROT503"
    );
    assert_eq!(h.err(&["brot", "blocker", "add", "obj_1"]), "BROT201");
    assert_eq!(
        h.err(&[
            "brot",
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "path-absent"
        ]),
        "BROT201"
    );
    assert_eq!(
        h.err(&["brot", "object", "register", "x", "--type", "custom"]),
        "BROT201"
    );
    assert_eq!(
        h.err(&["brot", "object", "list", "--session", "nope"]),
        "BROT201"
    );
    assert_eq!(h.err(&["brot", "session", "view", "ses_9"]), "BROT301");
    let mut no_tty = Harness::new();
    no_tty.env.stdin_tty = false;
    assert_eq!(
        no_tty.err(&["brot", "--as-human", "object", "list"]),
        "BROT402"
    );
    let out = no_tty.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    assert_eq!(
        out,
        "obj_1  file  /Users/s/tmp/out.csv  active  (unattributed, needs validation)\n"
    );
    assert_eq!(
        no_tty.err(&["brot", "object", "validate", "obj_1"]),
        "BROT402"
    );
}
