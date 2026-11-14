//! A `Runtime` over `InMemoryStore` and the shipped fakes, for this crate's
//! tests: deterministic clock, host facts, and machine ID.

use std::sync::Arc;

use bitrot_sanitation_core::fakes::{FakeForge, FakeFs, FakeGit, FixedClock};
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
    pub forge: FakeForge,
    pub warnings: std::cell::RefCell<Vec<String>>,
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
            forge: FakeForge::new(),
            warnings: std::cell::RefCell::default(),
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
            forge: &self.forge,
            warn: &|w| self.warnings.borrow_mut().push(w.to_owned()),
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

/// P03-T07: `blocker add` stores canonical branch and cloud references,
/// and `blocker list` shows them readably.
#[test]
fn checked_references_are_canonical() {
    use bitrot_sanitation_core::fakes::FakeRepo;
    let mut h = scenario();
    h.fs.dir("/Users/s/r/x/.git").dir("/Users/s/r/x/src");
    h.git.repo(FakeRepo {
        common_dir: "/Users/s/r/x/.git".into(),
        worktrees: vec!["/Users/s/r/x".into()],
        remotes: std::collections::BTreeMap::new(),
        refs: ["refs/heads/main".to_owned(), "refs/heads/feat".to_owned()].into(),
    });
    h.env.cwd = Some("/Users/s/r/x/src".into());
    let add = |h: &Harness, extra: &[&str]| {
        let mut args = vec!["brot", "blocker", "add", "obj_2"];
        args.extend_from_slice(extra);
        h.ok(&args)
    };
    assert_eq!(
        add(
            &h,
            &[
                "--condition",
                "branch-merged",
                "--ref",
                "feat",
                "--base",
                "main"
            ]
        ),
        "blk_3  obj_2  checked  open  branch-merged refs/heads/feat at sha-refs/heads/feat into refs/heads/main in /Users/s/r/x/.git\n"
    );
    assert_eq!(
        add(
            &h,
            &[
                "--condition",
                "cloud-gone",
                "--ref",
                "gcp/p/us-central1/run.service/api"
            ]
        ),
        "blk_4  obj_2  checked  open  cloud-gone gcp/p/us-central1/run.service/api\n"
    );
    for bad in [
        &["--condition", "branch-merged", "--ref", "feat"][..],
        &["--condition", "cloud-gone", "--ref", "api"],
        &["--condition", "path-absent", "--ref", "x", "--base", "main"],
        &["--text", "wait", "--base", "main"],
    ] {
        let mut args = vec!["brot", "blocker", "add", "obj_2"];
        args.extend_from_slice(bad);
        assert_eq!(h.err(&args), "BROT201", "{bad:?}");
    }
}

/// P03-T05: `blocker evaluate` in every format; a satisfied blocker leaves
/// `blocker list`, and evaluated blockers show their "as of" time.
#[test]
fn blocker_evaluate_command() {
    use bitrot_sanitation_core::ports::PrState;
    let h = scenario();
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "path-absent",
        "--ref",
        "/Users/s/tmp/out.csv",
    ]);
    h.forge.pr("https://github.com/o/x/pull/12", PrState::Open);
    assert_eq!(
        h.ok(&["brot", "blocker", "evaluate"]),
        "blk_1  obj_1  pr-merged-or-closed https://github.com/o/x/pull/12  false\n\
         blk_3  obj_1  path-absent /Users/s/tmp/out.csv  false\n"
    );
    assert_eq!(
        h.ok(&["brot", "blocker", "list"]),
        "blk_2  obj_1  agent  open  \"wait for the demo\"\n\
         blk_1  obj_1  checked  open · as of 09:00Z  pr-merged-or-closed https://github.com/o/x/pull/12\n\
         blk_3  obj_1  checked  open · as of 09:00Z  path-absent /Users/s/tmp/out.csv\n"
    );
    h.forge
        .pr("https://github.com/o/x/pull/12", PrState::Merged);
    insta::assert_json_snapshot!(
        "blocker_evaluate",
        json(&h.ok(&["brot", "blocker", "evaluate", "--all", "-o", "json"]))
    );
    assert_eq!(
        h.ok(&["brot", "blocker", "list", "-o", "name"]),
        "blk_2\nblk_3\n"
    );
    h.fs.remove("/Users/s/tmp/out.csv");
    assert_eq!(
        h.ok(&["brot", "blocker", "evaluate", "--mine", "-o", "name"]),
        "blk_1\nblk_3\n",
        "satisfied blockers are re-checked too"
    );
    // The PR is reopened: its satisfied blocker reopens.
    h.forge.pr("https://github.com/o/x/pull/12", PrState::Open);
    assert_eq!(
        h.ok(&["brot", "blocker", "evaluate"]),
        "blk_1  obj_1  pr-merged-or-closed https://github.com/o/x/pull/12  false · open\n\
         blk_3  obj_1  path-absent /Users/s/tmp/out.csv  true\n"
    );
    // Resolving works on the open blk_1 and the satisfied blk_3 alike
    // (FR-OBJ-7b); resolved blockers are never evaluated.
    h.ok(&["brot", "blocker", "resolve", "blk_1"]);
    let v = json(&h.ok(&["brot", "blocker", "resolve", "blk_3", "--json"]));
    assert_eq!(v["blocker"]["state"], "resolved");
    assert_eq!(
        h.ok(&["brot", "blocker", "evaluate"]),
        "no checked blockers to evaluate in scope\n",
        "resolved blockers are never evaluated"
    );
    let forge_fails = scenario();
    forge_fails.forge.fail();
    let line = forge_fails.ok(&["brot", "blocker", "evaluate", "-o", "jsonl"]);
    let v = json(line.trim_end());
    assert_eq!(v["result"], "unknown");
    assert_eq!(v["blocker"]["state"], "open");
    assert_eq!(
        forge_fails.ok(&["brot", "blocker", "evaluate"]),
        "blk_1  obj_1  pr-merged-or-closed https://github.com/o/x/pull/12  unknown \
         (checking https://github.com/o/x/pull/12: gh: not logged in)\n"
    );
    assert_eq!(
        h.err(&["brot", "blocker", "evaluate", "--mine", "--all"]),
        "BROT201"
    );
}

/// P03 F1: a `branch-merged` blocker on a branch its base already contains
/// warns on stderr and carries the hint in JSON; `--quiet` drops the
/// stderr line only.
#[test]
fn a_fresh_branch_blocker_warns() {
    use bitrot_sanitation_core::fakes::FakeRepo;
    let mut h = scenario();
    h.fs.dir("/Users/s/r/x/.git");
    h.git.repo(FakeRepo {
        common_dir: "/Users/s/r/x/.git".into(),
        worktrees: vec!["/Users/s/r/x".into()],
        remotes: std::collections::BTreeMap::new(),
        refs: ["refs/heads/main".to_owned(), "refs/heads/feat".to_owned()].into(),
    });
    h.git.merged("refs/heads/feat", "refs/heads/main");
    h.env.cwd = Some("/Users/s/r/x".into());
    let args = |extra: &[&'static str]| {
        let mut a = vec![
            "brot",
            "blocker",
            "add",
            "obj_2",
            "--condition",
            "branch-merged",
            "--ref",
            "feat",
            "--base",
            "main",
        ];
        a.extend_from_slice(extra);
        a
    };
    let hint = "refs/heads/feat has no commits beyond refs/heads/main yet; blk_3 stays open \
                until the branch gets commits and they are merged";
    let out = h.ok(&args(&[]));
    assert!(
        out.contains("(already merged) into refs/heads/main"),
        "{out}"
    );
    assert_eq!(*h.warnings.borrow(), vec![hint.to_owned()]);
    let v = json(&h.ok(&args(&["--json"])));
    assert_eq!(
        v["hints"],
        serde_json::json!([hint.replace("blk_3", "blk_4")])
    );
    assert_eq!(h.warnings.borrow().len(), 2);
    h.ok(&args(&["-q"]));
    assert_eq!(
        h.warnings.borrow().len(),
        2,
        "--quiet drops the stderr line"
    );
    let v = json(&h.ok(&[
        "brot", "blocker", "add", "obj_2", "--text", "wait", "--json",
    ]));
    assert_eq!(v["hints"], serde_json::json!([]));
    assert_eq!(h.warnings.borrow().len(), 2);
}
