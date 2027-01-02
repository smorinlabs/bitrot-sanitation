//! A `Runtime` over `InMemoryStore` and the shipped fakes, for this crate's
//! tests: deterministic clock, host facts, and machine ID.

use std::sync::Arc;

use bitrot_sanitation_core::fakes::{
    FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLiveness,
    FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
};
use bitrot_sanitation_core::harness_config::FakeHarnessConfig;
use bitrot_sanitation_core::service::HostFacts;
use bitrot_sanitation_core::skill::{AssetFileState, AssetOutputPort};
use bitrot_sanitation_core::store::{InMemoryStore, Store};
use bitrot_sanitation_core::types::{TypeRegistry, builtin_registry};
use bitrot_sanitation_setup::FakeSkillInstall;

use crate::{BuildInfo, CallEnv, CliError, Runtime};

/// In-memory [`AssetOutputPort`] fake for `brot skill generate` unit tests.
#[derive(Default)]
pub struct FakeAssetOutput {
    files: std::cell::RefCell<
        std::collections::BTreeMap<(std::path::PathBuf, String), AssetFileState>,
    >,
}

impl FakeAssetOutput {
    /// Seed an existing file state under `(root, rel_path)`.
    pub fn seed(&self, root: impl Into<std::path::PathBuf>, rel_path: &str, state: AssetFileState) {
        self.files
            .borrow_mut()
            .insert((root.into(), rel_path.to_owned()), state);
    }

    /// Read stored file text at `(root, rel_path)`, if present as a regular file.
    #[must_use]
    pub fn file_text(&self, root: &std::path::Path, rel_path: &str) -> Option<String> {
        match self
            .files
            .borrow()
            .get(&(root.to_path_buf(), rel_path.to_owned()))
        {
            Some(AssetFileState::File(text)) => Some(text.clone()),
            _ => None,
        }
    }
}

impl AssetOutputPort for FakeAssetOutput {
    fn read_asset(
        &self,
        root: &std::path::Path,
        rel_path: &str,
    ) -> Result<AssetFileState, bitrot_sanitation_core::BrotError> {
        Ok(self
            .files
            .borrow()
            .get(&(root.to_path_buf(), rel_path.to_owned()))
            .cloned()
            .unwrap_or(AssetFileState::Missing))
    }

    fn write_asset(
        &self,
        root: &std::path::Path,
        rel_path: &str,
        content: &str,
    ) -> Result<(), bitrot_sanitation_core::BrotError> {
        self.files.borrow_mut().insert(
            (root.to_path_buf(), rel_path.to_owned()),
            AssetFileState::File(content.to_owned()),
        );
        Ok(())
    }
}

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
    pub files: bitrot_sanitation_core::fakes::FakeDumpFiles,
    pub config: bitrot_sanitation_core::config::Config,
    pub live: FakeLiveness,
    /// What the report-only `doctor` open finds: `None` current, `Some(0)`
    /// no database, `Some(v)` behind at `v`.
    pub schema_behind: Option<i64>,
    /// The database's filesystem type.
    pub filesystem: Option<String>,
    /// How many times the normal (migrating) open ran.
    pub opens: std::cell::Cell<usize>,
    /// The harnesses' configuration, for `doctor`.
    pub harness_config: FakeHarnessConfig,
    /// Harness skill/hook filesystem fake for `brot skill`.
    pub skill_install: FakeSkillInstall,
    /// In-memory generated asset output fake for `brot skill generate`.
    pub asset_output: FakeAssetOutput,
    /// Check commands (design §11).
    pub command: bitrot_sanitation_core::fakes::FakeCommand,
    /// P05: argument-level git.
    pub git_run: FakeGitRun,
    /// P05: forge effects.
    pub forge_effects: FakeForgeEffects,
    /// P05: the Trash.
    pub trash: FakeTrash,
    /// P05: advisory locks.
    pub locks: FakeLocks,
    /// P05: signals.
    pub signals: FakeSignals,
    /// P05: tokens.
    pub tokens: FixedTokens,
    /// P05: test checkpoints.
    pub checkpoints: FakeCheckpoints,
    /// P05: the pipeline's environment.
    pub clean_env: bitrot_sanitation_core::clean::CleanEnv,
    /// P05: the answers the prompt gives, in order (none left: declined).
    pub answers: std::cell::RefCell<Vec<bool>>,
    /// P05: the questions the prompt was asked.
    pub prompts: std::cell::RefCell<Vec<String>>,
    /// P05: how many times the read-only open ran.
    pub read_only_opens: std::cell::Cell<usize>,
    /// P05: why the clean environment could not be resolved.
    pub clean_error: Option<bitrot_sanitation_core::BrotError>,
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
            files: bitrot_sanitation_core::fakes::FakeDumpFiles::default(),
            config: bitrot_sanitation_core::config::Config::default(),
            live: FakeLiveness::new(),
            schema_behind: None,
            filesystem: Some("apfs".to_owned()),
            opens: std::cell::Cell::new(0),
            harness_config: FakeHarnessConfig::new(),
            skill_install: FakeSkillInstall::default(),
            asset_output: FakeAssetOutput::default(),
            command: bitrot_sanitation_core::fakes::FakeCommand::new(),
            git_run: FakeGitRun::new(),
            forge_effects: FakeForgeEffects::new(),
            trash: FakeTrash::new(),
            locks: FakeLocks::new(),
            signals: FakeSignals::new(),
            tokens: FixedTokens::new(),
            checkpoints: FakeCheckpoints::new(),
            clean_env: bitrot_sanitation_core::clean::CleanEnv {
                db_dir: "/Users/s/.local/share/brot".into(),
                db_file: "/Users/s/.local/share/brot/brot.db".into(),
                uid: FakeFs::UID,
                home: "/Users/s".into(),
                data_dir: "/Users/s/.local/share/brot".into(),
                config_paths: Vec::new(),
            },
            answers: std::cell::RefCell::default(),
            prompts: std::cell::RefCell::default(),
            read_only_opens: std::cell::Cell::new(0),
            clean_error: None,
        }
    }

    pub fn run_with(&self, args: &[&str], info: &BuildInfo) -> (Result<(), CliError>, String) {
        let prompt = |q: &str| {
            self.prompts.borrow_mut().push(q.to_owned());
            let mut answers = self.answers.borrow_mut();
            Ok(if answers.is_empty() {
                false
            } else {
                answers.remove(0)
            })
        };
        self.run_with_prompt(args, info, &prompt)
    }

    pub fn run_with_prompt(
        &self,
        args: &[&str],
        info: &BuildInfo,
        prompt: &dyn Fn(&str) -> Result<bool, bitrot_sanitation_core::BrotError>,
    ) -> (Result<(), CliError>, String) {
        let store = Arc::clone(&self.store);
        let opens = &self.opens;
        let open = move || {
            opens.set(opens.get() + 1);
            Ok(Arc::clone(&store) as Arc<dyn Store>)
        };
        let unmigrated_store = Arc::clone(&self.store);
        let behind = self.schema_behind;
        let open_unmigrated = move || {
            Ok(match behind {
                None => {
                    crate::UnmigratedStore::Current(Arc::clone(&unmigrated_store) as Arc<dyn Store>)
                }
                Some(0) => crate::UnmigratedStore::Missing,
                Some(v) => crate::UnmigratedStore::Behind(v),
            })
        };
        let filesystem = self.filesystem.clone();
        let database_facts = move || crate::DatabaseFacts {
            path: "/Users/s/.local/share/brot/brot.db".to_owned(),
            filesystem: filesystem.clone(),
            latest: 2,
        };
        let config = self.config.clone();
        let load_config =
            move |_: Option<&std::path::Path>, _: Option<&std::path::Path>| Ok(config.clone());
        let read_only_store = Arc::clone(&self.store);
        let read_only_opens = &self.read_only_opens;
        let open_read_only = move || {
            read_only_opens.set(read_only_opens.get() + 1);
            Ok(match behind {
                None => {
                    crate::UnmigratedStore::Current(Arc::clone(&read_only_store) as Arc<dyn Store>)
                }
                Some(0) => crate::UnmigratedStore::Missing,
                Some(v) => crate::UnmigratedStore::Behind(v),
            })
        };
        let clean = bitrot_sanitation_core::ports::CleanPorts {
            at: &self.fs,
            fs: &self.fs,
            mounts: &self.fs,
            git: &self.git_run,
            forge: &self.forge_effects,
            trash: &self.trash,
            locks: &self.locks,
            signals: &self.signals,
            tokens: &self.tokens,
            checkpoints: &self.checkpoints,
            digest: &bitrot_sanitation_core::fakes::FakeDigest,
            env: &self.clean_env,
        };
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
            watch_host: Some(&self.command),
            command: Some(&self.command),
            warn: &|w| self.warnings.borrow_mut().push(w.to_owned()),
            notice: None,
            spawn_auto_purge: None,
            spawn_auto_reconcile: None,
            load_config: &load_config,
            dump_files: &self.files,
            liveness: &self.live,
            open_unmigrated: &open_unmigrated,
            database_facts: &database_facts,
            harness_config: &self.harness_config,
            skill_install: &self.skill_install,
            asset_output: &self.asset_output,
            clean: &clean,
            prompt,
            clean_prompt: None,
            open_read_only: &open_read_only,
            clean_error: self.clean_error.as_ref(),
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
            Err(CliError::Failure { error, .. } | CliError::Reported { error, .. }) => {
                error.code.as_str()
            }
            other => panic!("{args:?} did not fail: {other:?}"),
        }
    }
}

pub const INFO: BuildInfo = BuildInfo {
    version: "0.2.0",
    commit: "abc1234",
    built: "2026-11-13T00:00:00Z",
    schema_version: 16,
    capabilities: crate::CAPABILITIES,
};

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("JSON output")
}

/// P26 F4: registering a path that does not exist yet is legal, so it is a
/// note on stderr and a `missing_on_disk` field, never a refusal.
#[test]
fn register_notes_a_missing_path() {
    let note = "/Users/s/tmp/later.csv does not exist; brot records it as gone when \
                'brot object clean' or 'brot doctor --fix' finds it missing";
    let h = Harness::new();
    let out = h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/later.csv",
        "--type",
        "file",
    ]);
    assert!(out.contains("tmp/later.csv"), "{out}");
    assert_eq!(*h.warnings.borrow(), vec![note.to_owned()]);

    let h = Harness::new();
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/later.csv",
        "--type",
        "file",
        "-q",
    ]);
    assert!(h.warnings.borrow().is_empty(), "-q drops the note");

    let h = Harness::new();
    let out = h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/later.csv",
        "--type",
        "file",
        "-o",
        "json",
    ]);
    let v = json(&out);
    assert_eq!(v["missing_on_disk"], serde_json::json!(true), "{out}");
    assert_eq!(*h.warnings.borrow(), vec![note.to_owned()]);

    let h = Harness::new();
    let out = h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
        "-o",
        "json",
    ]);
    assert!(json(&out).get("missing_on_disk").is_none(), "{out}");
    assert!(
        h.warnings.borrow().is_empty(),
        "an existing path has no note"
    );

    let h = Harness::new();
    let out = h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/nowhere",
        "--type",
        "directory",
        "-o",
        "json",
    ]);
    assert_eq!(
        json(&out)["missing_on_disk"],
        serde_json::json!(true),
        "{out}"
    );
    assert_eq!(h.warnings.borrow().len(), 1);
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
        h.err(&["brot", "object", "mark-cleaned", "obj_2"]),
        "BROT503",
        "a pinned object must be unpinned first"
    );
    h.ok(&["brot", "object", "update", "obj_2", "--status", "active"]);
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
fn usage_errors_carry_suggestion_values_and_path() {
    fn usage(args: &[&str]) -> (crate::BrotError, crate::OutputFormat) {
        match Harness::new().run_with(args, &INFO).0 {
            Err(CliError::Failure { error, format }) => (error, format),
            other => panic!("{args:?} did not fail: {other:?}"),
        }
    }
    let (e, _) = usage(&["brot", "object", "regster", "x"]);
    assert_eq!(
        e.message,
        "unrecognized subcommand 'regster'; did you mean 'register'?"
    );
    assert_eq!(e.hint.as_deref(), Some("run 'brot object --help'"));

    let (e, _) = usage(&["brot", "object", "update", "obj_1", "--status", "bogus"]);
    assert!(
        e.message
            .starts_with("invalid value 'bogus' for '--status <STATUS>'; possible values: "),
        "{}",
        e.message
    );
    assert!(e.message.contains("active"), "{}", e.message);
    assert_eq!(e.hint.as_deref(), Some("run 'brot object update --help'"));

    let (e, _) = usage(&["brot", "-o", "json", "object", "regster", "x"]);
    assert_eq!(e.hint.as_deref(), Some("run 'brot object --help'"));

    let (e, _) = usage(&["brot", "frob"]);
    assert_eq!(e.hint.as_deref(), Some("run 'brot --help'"));

    let (e, _) = usage(&[
        "brot", "--config", "/x", "object", "update", "obj_1", "--status", "bogus",
    ]);
    assert_eq!(e.hint.as_deref(), Some("run 'brot object update --help'"));

    // The machine form is exactly one JSON line carrying the hint, for
    // every spelling of the format option (P26 U3).
    let cases: [(&[&str], &str); 8] = [
        (
            &["brot", "-o", "json", "object", "regster", "x"],
            "brot object",
        ),
        (&["brot", "-ojson", "object", "regster", "x"], "brot object"),
        (
            &["brot", "-qo", "json", "object", "regster", "x"],
            "brot object",
        ),
        (
            &["brot", "-qojson", "object", "regster", "x"],
            "brot object",
        ),
        (
            &["brot", "-o=json", "object", "regster", "x"],
            "brot object",
        ),
        (
            &["brot", "--output=json", "object", "regster", "x"],
            "brot object",
        ),
        (
            &[
                "brot", "object", "-ojson", "update", "obj_1", "--status", "bogus",
            ],
            "brot object update",
        ),
        (
            &[
                "brot", "object", "update", "obj_1", "--status", "bogus", "-o", "json",
            ],
            "brot object update",
        ),
    ];
    for (args, path) in cases {
        let (e, format) = usage(args);
        assert_eq!(e.code.as_str(), "BROT201", "{args:?}");
        assert_eq!(e.code.exit().code(), 2, "{args:?}");
        assert_eq!(format, crate::OutputFormat::Json, "{args:?}");
        let mut buf = Vec::new();
        crate::render_failure(&e, format, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let v: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(v["error"]["code"], "BROT201", "{args:?}");
        assert_eq!(
            v["error"]["hint"],
            format!("run '{path} --help'"),
            "{args:?}"
        );
    }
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

/// P03-T05: without `on-demand` in `evaluate.triggers`, `blocker evaluate`
/// refuses with `BROT203` and makes no call.
#[test]
fn blocker_evaluate_refuses_without_the_on_demand_trigger() {
    use bitrot_sanitation_core::config::Trigger;
    let mut h = scenario();
    h.config.evaluate.triggers = vec![Trigger::SessionStart];
    assert_eq!(h.err(&["brot", "blocker", "evaluate"]), "BROT203");
    assert_eq!(h.err(&["brot", "blocker", "evaluate", "--all"]), "BROT203");
    assert!(h.forge.calls().is_empty(), "no network call");
    h.config.evaluate.triggers = vec![Trigger::OnDemand];
    h.ok(&["brot", "blocker", "evaluate"]);
    assert_eq!(h.forge.calls().len(), 1);
}

/// P04-T04: the session-start child (`--trigger session-start`) needs
/// `session-start` in `evaluate.triggers`, whatever `on-demand` says;
/// `scheduled` is not accepted on the command line.
#[test]
fn blocker_evaluate_with_the_session_start_trigger_follows_that_trigger() {
    use bitrot_sanitation_core::config::Trigger;
    let child = ["brot", "blocker", "evaluate", "--trigger", "session-start"];
    let mut h = scenario();
    h.config.evaluate.triggers = vec![Trigger::OnDemand];
    assert_eq!(h.err(&child), "BROT203");
    assert!(h.forge.calls().is_empty(), "no network call");
    h.config.evaluate.triggers = vec![Trigger::SessionStart];
    h.ok(&child);
    assert_eq!(h.forge.calls().len(), 1);
    assert_eq!(
        h.err(&["brot", "blocker", "evaluate", "--trigger", "on-demand"]),
        "BROT203"
    );
    assert_eq!(
        h.err(&["brot", "blocker", "evaluate", "--trigger", "scheduled"]),
        "BROT201"
    );
}

/// Review X6: a refresh the deadline cut before any check finished says so,
/// not "no checked blockers"; JSON carries `left` only when non-zero.
#[test]
fn a_refresh_cut_by_its_deadline_says_how_many_were_left() {
    use bitrot_sanitation_core::config::Trigger;
    let child = ["brot", "blocker", "evaluate", "--trigger", "session-start"];
    let mut h = scenario();
    h.config.evaluate.triggers = vec![Trigger::SessionStart];
    h.forge.expire_after(0);
    assert_eq!(
        h.ok(&child),
        "0 checked, 1 left: the refresh deadline stopped evaluation\n"
    );
    let json: serde_json::Value = serde_json::from_str(&h.ok(&[
        "brot",
        "blocker",
        "evaluate",
        "--trigger",
        "session-start",
        "-o",
        "json",
    ]))
    .unwrap();
    assert_eq!(json["left"], 1, "{json}");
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
                until the branch gets commits of its own and a merge commit brings them into \
                refs/heads/main; work fast-forwarded into the base does not count: resolve it \
                by hand, or use a pr-merged-or-closed blocker";
    let out = h.ok(&args(&[]));
    assert!(
        out.contains("(already merged) into refs/heads/main"),
        "{out}"
    );
    assert_eq!(*h.warnings.borrow(), vec![hint.to_owned()]);
    let v = json(&h.ok(&args(&["--json"])));
    assert_eq!(
        v["hints"],
        serde_json::json!([{
            "kind": "branch-not-ahead",
            "message": hint.replace("blk_3", "blk_4")
        }])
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
    assert!(
        v.get("hints").is_none(),
        "no hints, no key (as for listings)"
    );
    assert_eq!(h.warnings.borrow().len(), 2);
}

/// P03-TS01 at the CLI: the fork hint line and `hints[]`, and the
/// inferred-link marker (design §7).
#[test]
fn fork_hint_and_inferred_marker() {
    use bitrot_sanitation_core::model::{SessionId, SessionLinkRow};
    use bitrot_sanitation_core::store;

    let h = Harness::new();
    for (session, path) in [("A", "/Users/s/tmp/a"), ("F", "/Users/s/tmp/f")] {
        h.fs.file(path);
        h.ok(&[
            "brot",
            "object",
            "register",
            path,
            "--type",
            "file",
            "--session",
            &format!("claude-code:{session}"),
        ]);
    }
    let b = store::write(h.store.as_ref(), |tx| {
        let b = tx.insert_session(
            &bitrot_sanitation_core::model::Harness::ClaudeCode.slug(),
            "B-7f3e9a",
            bitrot_sanitation_core::model::StartSource::Clear,
            "2026-11-12T09:00:00.000Z",
        )?;
        let link = |src, dst, kind: &str, source: &str, rule: &str| SessionLinkRow {
            src,
            dst,
            kind: kind.to_owned(),
            link_source: source.to_owned(),
            rule: rule.to_owned(),
        };
        tx.insert_session_link(
            &link(
                b,
                SessionId(1),
                "continues",
                "inferred",
                "same-process-clear",
            ),
            "2026-11-12T09:00:00.000Z",
        )?;
        tx.insert_session_link(
            &link(
                SessionId(2),
                b,
                "forked_from",
                "hook",
                "payload.parent_session_id",
            ),
            "2026-11-12T09:00:00.000Z",
        )?;
        Ok(b)
    })
    .unwrap();
    assert_eq!(b, SessionId(3));

    assert_eq!(
        h.ok(&["brot", "object", "list", "--session", "ses_3"]),
        "obj_1  file  /Users/s/tmp/a  active · as of 09:00Z  (agent)  \
         (via inferred link: same-process-clear)\n"
    );
    assert_eq!(
        h.ok(&["brot", "object", "list", "--session", "ses_2"]),
        "obj_2  file  /Users/s/tmp/f  active · as of 09:00Z  (agent)\n\
         1 object in parent session ses_3 (claude-code B-7f…); use --session ses_3\n"
    );
    let v = json(&h.ok(&["brot", "object", "list", "--session", "ses_2", "--json"]));
    assert_eq!(v["objects"].as_array().unwrap().len(), 1);
    assert_eq!(
        v["hints"],
        serde_json::json!([{
            "kind": "fork-parent",
            "message": "1 object in parent session ses_3 (claude-code B-7f…); use --session ses_3",
            "session": "ses_3",
            "objects": 1
        }])
    );
    let v = json(&h.ok(&["brot", "object", "list", "--session", "ses_3", "--json"]));
    assert_eq!(v["objects"][0]["via_inferred_link"], "same-process-clear");
    assert!(v.get("hints").is_none(), "no hints, no key");
    assert_eq!(
        h.ok(&["brot", "object", "list", "--session", "ses_2", "-o", "name"]),
        "obj_2\n",
        "name output carries no hint"
    );
    assert_eq!(
        h.ok(&["brot", "blocker", "list", "--mine", "--session", "ses_2"]),
        "no unresolved blockers in scope\n\
         1 object in parent session ses_3 (claude-code B-7f…); use --session ses_3\n"
    );
    let sessions = json(&h.ok(&["brot", "session", "list", "--json"]));
    assert_eq!(sessions["sessions"][2]["cleanup"], "outstanding");
}

/// P03-TS04 at the CLI: `session list` checks liveness and flags orphans;
/// `session adopt` clears them; `session link` is human only.
#[test]
fn liveness_orphans_adopt_and_link() {
    use bitrot_sanitation_core::model::{SessionId, SessionProcess};
    use bitrot_sanitation_core::store;

    let h = Harness::new();
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
        "--session",
        "claude-code:dead",
    ]);
    store::write(h.store.as_ref(), |tx| {
        tx.set_session_process(
            SessionId(1),
            &SessionProcess {
                transcript_path: Some("/Users/s/.claude/t.jsonl".to_owned()),
                harness_pid: Some(4242),
                harness_pid_started: Some("Thu Nov 12 01:00:00 2026".to_owned()),
            },
        )
    })
    .unwrap();
    h.live.modified_at(
        "/Users/s/.claude/t.jsonl",
        "2026-11-12T02:00:00Z".parse().unwrap(),
    );

    // `session list` is strictly read-only: it reports `presumed-dead` in memory
    // without mutating `sessions.liveness` or `objects.orphaned`.
    assert_eq!(
        h.ok(&["brot", "session", "list"]),
        "ses_1  claude-code  dead  presumed-dead  outstanding  1 object\n"
    );
    assert_eq!(
        h.ok(&["brot", "object", "list"]),
        "obj_1  file  /Users/s/tmp/out.csv  active · as of 09:00Z  (agent)\n"
    );
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    assert_eq!(v["object"]["orphaned"], false);

    // `doctor --fix` persists the computed liveness and orphaned flag.
    h.ok(&["brot", "doctor", "--fix", "--all"]);
    assert_eq!(
        h.ok(&["brot", "object", "list"]),
        "obj_1  file  /Users/s/tmp/out.csv  active · as of 09:00Z  (agent, orphaned)\n"
    );
    let v = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    assert_eq!(v["object"]["orphaned"], true);
    assert_eq!(h.err(&["brot", "session", "adopt", "ses_1"]), "BROT201");
    assert_eq!(
        h.ok(&[
            "brot",
            "session",
            "adopt",
            "ses_1",
            "--session",
            "claude-code:heir"
        ]),
        "obj_1  file  /Users/s/tmp/out.csv  active · as of 09:00Z  (agent)\n"
    );
    assert_eq!(
        h.ok(&[
            "brot",
            "object",
            "list",
            "--session",
            "claude-code:heir",
            "-o",
            "name"
        ]),
        "obj_1\n",
        "adopted objects are in the adopter's scope"
    );
    assert_eq!(
        h.ok(&[
            "brot",
            "object",
            "adopt",
            "obj_1",
            "--session",
            "ses_2",
            "-o",
            "name"
        ]),
        "obj_1\n"
    );

    // The fake clock advances on every read, including recovery probes.
    // The rendered start time must be the one stored before linking.
    let started = store::read(h.store.as_ref(), |r| r.session(SessionId(2)))
        .unwrap()
        .unwrap()
        .started_at;
    assert_eq!(
        h.ok(&["brot", "session", "link", "ses_2", "--continues", "ses_1"]),
        format!(
            "ses_2  claude-code  heir  active  outstanding  1 object\n  \
         started: {started}\n  \
         ses_2 continues ses_1 (human: brot session link)\n  \
         object: obj_1\n"
        )
    );
    assert_eq!(
        h.err(&[
            "brot",
            "session",
            "link",
            "ses_1",
            "--spawned",
            "ses_2",
            "--session",
            "ses_2"
        ]),
        "BROT402"
    );
    assert_eq!(h.err(&["brot", "session", "link", "ses_1"]), "BROT201");
    let mut no_tty = Harness::new();
    no_tty.env.stdin_tty = false;
    assert_eq!(
        no_tty.err(&["brot", "session", "link", "ses_1", "--spawned", "ses_2"]),
        "BROT402"
    );
}

/// F5: the validation list has a heading, and each label says why.
#[test]
fn validation_section_has_heading_and_trust_label() {
    let mut h = Harness::new();
    h.env.stdin_tty = false;
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    let out = h.ok(&["brot", "blocker", "list", "--all"]);
    assert!(out.contains("needs validation (1):"), "{out}");
    assert!(out.contains("registered outside any session"), "{out}");

    h.ok(&["brot", "object", "register", "tmp/b.csv", "--type", "file"]);
    h.ok(&["brot", "db", "export", "--output-file", "/x/e.json"]);
    let bytes = h.files.files.lock().expect("lock")[std::path::Path::new("/x/e.json")].clone();
    let mut to = Harness::new();
    to.env.stdin_tty = false;
    to.files
        .files
        .lock()
        .expect("lock")
        .insert("/in.json".into(), bytes);
    to.ok(&["brot", "db", "import", "--file", "/in.json"]);
    let out = to.ok(&["brot", "blocker", "list", "--all"]);
    assert!(out.contains("needs validation (2):"), "{out}");
    assert!(out.contains("imported; verify before cleanup"), "{out}");
}

/// FR-OBJ-5c: `blocker list` also lists validation work, after the
/// blockers, in table, json, and jsonl; `name` lists blockers only.
#[test]
fn blocker_list_shows_validation_work() {
    let mut h = Harness::new();
    h.env.stdin_tty = false;
    h.fs.file("/Users/s/tmp/gone.csv");
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/gone.csv",
        "--type",
        "file",
    ]);
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_1",
        "--text",
        "wait for the demo",
    ]);
    h.fs.remove("/Users/s/tmp/gone.csv");
    h.ok(&["brot", "object", "mark-cleaned", "obj_2"]);

    // Unattributed callers without `--all` do not silently widen globally.
    assert!(
        h.ok(&["brot", "blocker", "list", "--mine"])
            .contains("unresolved-attribution"),
        "unattributed blocker list --mine must report unresolved-attribution"
    );

    assert_eq!(
        h.ok(&["brot", "blocker", "list", "--all"]),
        "blk_1  obj_1  agent  open  \"wait for the demo\"\n\
         needs validation (1):\n  \
         obj_1  file  /Users/s/tmp/out.csv  blocked · as of 09:00Z  \
         (unattributed, needs validation)  \
         registered outside any session; verify before cleanup\n"
    );
    let v = json(&h.ok(&["brot", "blocker", "list", "--all", "--json"]));
    assert_eq!(v["blockers"].as_array().unwrap().len(), 1);
    let nv = v["needs_validation"].as_array().unwrap();
    assert_eq!(nv.len(), 1, "cleaned objects are hidden");
    assert_eq!(nv[0]["id"], "obj_1");
    assert_eq!(nv[0]["kind"], "needs-validation");
    assert_eq!(
        nv[0]["label"],
        "registered outside any session; verify before cleanup"
    );
    let lines = h.ok(&["brot", "blocker", "list", "--all", "-o", "jsonl"]);
    let lines: Vec<_> = lines.lines().map(json).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["kind"], "agent");
    assert_eq!(lines[1]["kind"], "needs-validation");
    assert_eq!(
        h.ok(&["brot", "blocker", "list", "--all", "-o", "name"]),
        "blk_1\n"
    );

    h.env.stdin_tty = true;
    h.ok(&["brot", "object", "validate", "obj_1"]);
    assert_eq!(
        h.ok(&["brot", "blocker", "list"]),
        "blk_1  obj_1  agent  open  \"wait for the demo\"\n"
    );
    let v = json(&h.ok(&["brot", "blocker", "list", "--json"]));
    assert!(v.get("needs_validation").is_none(), "no work, no key");
}

/// `session list` judges staleness by `liveness.stale-after` (design §13,
/// §10.4): the transcript below is 7 h old, dead under the 6 h default and
/// alive under 12 h.
#[test]
fn session_list_uses_the_configured_stale_after() {
    use bitrot_sanitation_core::model::{SessionId, SessionProcess};
    use bitrot_sanitation_core::store;

    let mut h = Harness::new();
    h.config = bitrot_sanitation_core::rules::resolve_config(&[
        bitrot_sanitation_core::config::LayerTable {
            layer: bitrot_sanitation_core::config::Layer::User,
            origin: "/u/brot_config.toml".to_owned(),
            table: serde_json::json!({ "liveness": { "stale-after": "12h" } }),
        },
    ])
    .unwrap();
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
        "--session",
        "claude-code:slow",
    ]);
    store::write(h.store.as_ref(), |tx| {
        tx.set_session_process(
            SessionId(1),
            &SessionProcess {
                transcript_path: Some("/Users/s/.claude/t.jsonl".to_owned()),
                harness_pid: Some(4242),
                harness_pid_started: Some("Thu Nov 12 01:00:00 2026".to_owned()),
            },
        )
    })
    .unwrap();
    h.live.modified_at(
        "/Users/s/.claude/t.jsonl",
        "2026-11-12T02:00:00Z".parse().unwrap(),
    );
    let out = h.ok(&["brot", "session", "list"]);
    assert!(out.contains("  active  "), "{out}");
    assert!(!out.contains("presumed-dead"), "{out}");
}

/// The scenario's file, now blocked by a merged PR, plus a missing file.
fn doctor_scenario() -> Harness {
    use bitrot_sanitation_core::ports::PrState;
    let h = scenario();
    h.ok(&["brot", "blocker", "resolve", "blk_2"]);
    h.fs.file("/Users/s/tmp/gone.txt");
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/gone.txt",
        "--type",
        "file",
    ]);
    h.fs.remove("/Users/s/tmp/gone.txt");
    h.forge
        .pr("https://github.com/o/x/pull/12", PrState::Merged);
    h
}

/// The table without the machine-wide hook and attribution sections, which
/// `doctor_reports_hook_sections_in_every_format` covers: from the
/// `hooks per harness` header up to the closing changes line.
fn without_hook_sections(out: &str) -> String {
    let mut keep = true;
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines() {
        if line.starts_with("hooks per harness") {
            keep = false;
        }
        if !keep
            && (line.starts_with("no changes")
                || line.contains(" change; ")
                || line.contains(" changes; ")
                || line.ends_with(" applied"))
        {
            keep = true;
        }
        if keep {
            lines.push(line);
        }
    }
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn action_count(h: &Harness) -> usize {
    use bitrot_sanitation_core::store;
    store::read(h.store.as_ref(), |r| r.actions(None))
        .unwrap()
        .len()
}

/// P03-T04: the PROJECTS.md P03 deliverable shape, in every format.
#[test]
fn doctor_reports_in_every_format() {
    let h = doctor_scenario();
    assert_eq!(
        without_hook_sections(&h.ok(&["brot", "doctor"])),
        "obj_1  stored=blocked  computed=active  (blk_1 satisfied: pr-merged-or-closed true)  fix recommended\n\
         obj_2  stored=active  computed=active  ok\n\
         obj_3  stored=active  computed=gone  (found missing by doctor)  fix recommended\n\
         2 changes; run 'brot doctor --fix' to apply\n"
    );
    insta::assert_json_snapshot!("doctor", json(&h.ok(&["brot", "doctor", "-o", "json"])));
    let lines = h.ok(&["brot", "doctor", "-o", "jsonl"]);
    let kinds: Vec<String> = lines
        .lines()
        .map(|l| json(l)["kind"].as_str().unwrap().to_owned())
        .collect();
    let hooks = ["hooks"; 8];
    let attribution = ["attribution"; 8];
    let want: Vec<&str> = ["object", "object", "object", "session"]
        .into_iter()
        .chain(hooks)
        .chain(attribution)
        .chain(["summary"])
        .collect();
    assert_eq!(kinds, want);
    assert_eq!(h.ok(&["brot", "doctor", "-o", "name"]), "obj_1\nobj_3\n");
    assert_eq!(
        without_hook_sections(&h.ok(&["brot", "doctor", "--object", "obj_2", "--type", "pr"])),
        "obj_2  stored=active  computed=active  ok\nno changes\n"
    );
    assert_eq!(h.err(&["brot", "doctor", "--object", "obj_9"]), "BROT301");
    assert_eq!(
        h.err(&["brot", "doctor", "--object", "obj_1", "--all"]),
        "BROT201"
    );
}

/// The hook configuration states the section snapshots show, one harness
/// each: declared and trusted (Claude Code), declared with trust unknown
/// (Codex), declared and partly approved (Muse), unreadable (OpenCode).
fn hook_states(h: &Harness) {
    use bitrot_sanitation_core::harness_config::{Declaration, HookConfig, HookSource, Trust};
    use bitrot_sanitation_core::model::Harness as H;
    let declared = |path: &str, plugin: Option<&str>, trust, why: &str| HookConfig {
        declaration: Declaration::Declared,
        reason: None,
        sources: vec![HookSource {
            path: path.to_owned(),
            raw_path: std::path::PathBuf::from(path),
            scope: bitrot_sanitation_core::harness_config::SourceScope::User,
            plugin: plugin.map(str::to_owned),
            version: plugin.map(|_| "0.4.0".to_owned()),
            events: vec!["post-tool-use".to_owned(), "session-start".to_owned()],
            trust,
            trust_reason: why.to_owned(),
        }],
        read: vec![path.to_owned()],
        plugin_files_read: 0,
        hooks_disabled: None,
    };
    h.harness_config
        .set(
            H::ClaudeCode,
            declared(
                "/Users/s/.claude/plugins/cache/t4/brot/0.4.0/hooks/hooks.json",
                Some("brot@t4"),
                Trust::Trusted,
                "enabled in /Users/s/.claude/settings.json enabledPlugins",
            ),
        )
        .set(
            H::Codex,
            declared(
                "/Users/s/.codex/hooks.json",
                None,
                Trust::Unknown,
                "Codex records trust as a hash of each hook definition (/Users/s/.codex/config.toml [hooks.state]); brot does not compute it",
            ),
        )
        .set(
            H::Muse,
            declared(
                "/Users/s/.local/share/muse/plugins/cache/local/brot/0d1e/package/.muse-plugin/plugin.json",
                Some("brot"),
                Trust::PartlyTrusted,
                "approval recorded for 1 of 2 brot hooks in /Users/s/.config/muse/settings.json runtime_capabilities (the recorded hash is not checked)",
            ),
        )
        .set(
            H::OpenCode,
            HookConfig::unknown(
                "/Users/s/.config/opencode/plugins could not be read (permission denied)",
                vec!["/Users/s/.config/opencode/plugins".to_owned()],
            ),
        );
    bitrot_sanitation_core::store::write(h.store.as_ref(), |tx| {
        use bitrot_sanitation_core::model::{HookEventRow, HookOutcome};
        let row =
            |harness: H, event: &str, outcome, version: Option<&str>, at: &str| HookEventRow {
                id: None,
                session_id: None,
                harness: harness.slug(),
                event: event.to_owned(),
                outcome,
                plugin_version: version.map(str::to_owned),
                received_at: at.to_owned(),
                delivery_key: None,
            };
        for r in [
            row(
                H::ClaudeCode,
                "session-start",
                HookOutcome::Ok,
                Some("0.4.0"),
                "2026-11-12T08:00:00.000Z",
            ),
            row(
                H::ClaudeCode,
                "post-tool-use",
                HookOutcome::Error,
                Some("0.4.0"),
                "2026-11-12T08:30:00.000Z",
            ),
            row(
                H::Muse,
                "session-start",
                HookOutcome::Ok,
                None,
                "2026-11-10T08:00:00.000Z",
            ),
            row(
                H::OpenCode,
                "tool-after",
                HookOutcome::Ok,
                None,
                "2026-11-12T07:00:00.000Z",
            ),
        ] {
            tx.insert_hook_event(&r)?;
        }
        Ok(())
    })
    .unwrap();
}

/// P04-T05 (FR-HOOK-5a, 9): the hook and attribution sections in every
/// format; machine-wide, said so under a scope flag; `name` unchanged.
#[test]
fn doctor_reports_hook_sections_in_every_format() {
    let mut h = doctor_scenario();
    hook_states(&h);
    // An explicit call with no session and no terminal: unattributed.
    h.fs.file("/Users/s/tmp/u.txt");
    h.env.stdin_tty = false;
    h.ok(&["brot", "object", "register", "tmp/u.txt", "--type", "file"]);
    // One resolved from the agent shell's environment: attribution works
    // for Claude Code. (The scenario's `--session` registration does not
    // count: a flag says nothing about the environment.)
    h.fs.file("/Users/s/tmp/a.txt");
    h.env.set_harness_session(
        bitrot_sanitation_core::model::Harness::ClaudeCode,
        Some("7f3e"),
    );
    h.ok(&["brot", "object", "register", "tmp/a.txt", "--type", "file"]);
    h.env
        .set_harness_session(bitrot_sanitation_core::model::Harness::ClaudeCode, None);
    h.env.stdin_tty = true;
    insta::assert_snapshot!("doctor_hooks_table", h.ok(&["brot", "doctor"]));
    insta::assert_json_snapshot!(
        "doctor_hooks_json",
        json(&h.ok(&["brot", "doctor", "-o", "json"]))["doctor"]
            .as_object()
            .map(|d| serde_json::json!({"hooks": d["hooks"], "attribution": d["attribution"]}))
    );
    let lines: Vec<serde_json::Value> = h
        .ok(&["brot", "doctor", "-o", "jsonl"])
        .lines()
        .map(json)
        .filter(|l| l["kind"] != "object" && l["kind"] != "session")
        .collect();
    insta::assert_json_snapshot!("doctor_hooks_jsonl", lines);
    assert_eq!(
        h.ok(&["brot", "doctor", "-o", "name"]),
        "obj_1\nobj_3\n",
        "name lists objects to fix; the hook sections have nothing brot may fix"
    );
    let scoped = h.ok(&["brot", "doctor", "--type", "file"]);
    assert_eq!(
        scoped.matches("  note: machine-wide: --object, --type, --session and --all do not apply to this section\n").count(),
        2,
        "{scoped}"
    );
    assert!(!h.ok(&["brot", "doctor"]).contains("note: machine-wide"));
}

/// Final review W3: with no database, the table shows no event counts and
/// no "start a new session" advice, which would be measurements of
/// nothing; a declared harness is told to create the database first.
#[test]
fn doctor_without_database_shows_no_event_measurements() {
    use bitrot_sanitation_core::harness_config::{Declaration, HookConfig, HookSource, Trust};
    use bitrot_sanitation_core::model::Harness as H;
    let mut h = doctor_scenario();
    h.harness_config.set(
        H::ClaudeCode,
        HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: vec![HookSource {
                path: "/c/plugin/hooks.json".to_owned(),
                raw_path: std::path::PathBuf::from("/c/plugin/hooks.json"),
                scope: bitrot_sanitation_core::harness_config::SourceScope::User,
                plugin: Some("brot@t4".to_owned()),
                version: Some("0.3.0".to_owned()),
                events: Vec::new(),
                trust: Trust::Trusted,
                trust_reason: "enabled".to_owned(),
            }],
            read: Vec::new(),
            plugin_files_read: 0,
            hooks_disabled: None,
        },
    );
    h.schema_behind = Some(0);
    let out = h.ok(&["brot", "doctor"]);
    // P26 U5: no events are counted, so the header names no window.
    assert!(
        out.contains("\nhooks per harness (machine-wide):\n"),
        "{out}"
    );
    assert!(!out.contains("events since"), "{out}");
    assert!(out.contains("  no events recorded yet\n"), "{out}");
    assert!(out.contains("  claude-code  declared, trusted\n"), "{out}");
    assert!(
        out.contains("    from /c/plugin/hooks.json (plugin brot@t4 0.3.0): trusted; enabled\n"),
        "{out}"
    );
    assert!(
        out.contains(
            "    to do: run 'brot doctor --fix' first; hooks record nothing until the database exists\n"
        ),
        "{out}"
    );
    assert!(!out.contains("no event seen"), "{out}");
    assert!(!out.contains("24h:"), "{out}");
    assert!(!out.contains("start a new"), "{out}");
}

/// Review G6, G3: values from a database row or a file reach the terminal
/// without control characters; `disableAllHooks` shows on the harness line.
#[test]
fn doctor_table_prints_no_control_characters() {
    use bitrot_sanitation_core::harness_config::{Declaration, HookConfig, HookSource, Trust};
    use bitrot_sanitation_core::model::{Harness as H, HookEventRow, HookOutcome};
    let h = doctor_scenario();
    h.harness_config.set(
        H::ClaudeCode,
        HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: vec![HookSource {
                path: "/c/\u{1b}[2Jplugin/hooks.json".to_owned(),
                raw_path: std::path::PathBuf::from("/c/\u{1b}[2Jplugin/hooks.json"),
                scope: bitrot_sanitation_core::harness_config::SourceScope::User,
                plugin: Some("brot@t4".to_owned()),
                version: None,
                events: Vec::new(),
                trust: Trust::Trusted,
                trust_reason: "enabled\u{7}".to_owned(),
            }],
            read: Vec::new(),
            plugin_files_read: 0,
            hooks_disabled: Some("/c/settings\u{1b}.json".to_owned()),
        },
    );
    bitrot_sanitation_core::store::write(h.store.as_ref(), |tx| {
        tx.insert_hook_event(&HookEventRow {
            id: None,
            session_id: None,
            harness: H::ClaudeCode.slug(),
            event: "post\u{1b}]0;pwned\u{7}-tool".to_owned(),
            outcome: HookOutcome::Ok,
            plugin_version: Some("0.4\u{1b}[31m".to_owned()),
            received_at: "2026-11-12T08:00:00.000Z".to_owned(),
            delivery_key: None,
        })
        .map(|_| ())
    })
    .unwrap();
    let out = h.ok(&["brot", "doctor"]);
    assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
    assert!(
        out.contains("  claude-code  declared, trusted, hooks disabled by disableAllHooks in /c/settings?.json"),
        "{out}"
    );
}

/// P03-TS02 through the CLI: report-only writes zero rows (FR-STAT-9 amended
/// by ADR-0001 Q5.A); `--fix` writes the corrections and then nothing is left
/// to fix.
#[test]
fn doctor_fix_applies_what_the_report_recommends() {
    use bitrot_sanitation_core::store;
    let h = doctor_scenario();
    let snapshot = || {
        store::read(h.store.as_ref(), |r| r.snapshot())
            .unwrap()
            .tables
    };
    let before = snapshot();
    h.ok(&["brot", "doctor"]);
    let after = snapshot();
    assert_eq!(
        after, before,
        "report-only doctor must write zero rows (including action_log)"
    );
    let opens = h.opens.get();
    h.ok(&["brot", "doctor"]);
    assert_eq!(
        h.opens.get(),
        opens,
        "report-only never takes the migrating open"
    );

    assert_eq!(
        without_hook_sections(&h.ok(&["brot", "doctor", "--fix"])),
        "obj_1  stored=blocked  computed=active  (blk_1 satisfied: pr-merged-or-closed true)  fixed\n\
         obj_2  stored=active  computed=active  ok\n\
         obj_3  stored=active  computed=gone  (found missing by doctor)  fixed\n\
         2 changes applied\n"
    );
    assert_eq!(h.opens.get(), opens + 1);
    assert_eq!(
        h.ok(&["brot", "object", "list", "--status", "gone", "-o", "name"]),
        "obj_3\n"
    );
    assert!(h.ok(&["brot", "doctor"]).ends_with("no changes\n"));
}

/// A schema behind fails closed with `BROT501` and writes nothing; a missing
/// database is reported with exit 0 and creates nothing; `--fix` takes the
/// migrating open (design §4; ADR-0001 §3.2 / Q5.A).
#[test]
fn doctor_reports_a_schema_behind_and_fix_migrates() {
    let mut h = doctor_scenario();
    let (n, opens) = (action_count(&h), h.opens.get());
    h.schema_behind = Some(1);
    assert_eq!(h.err(&["brot", "doctor"]), "BROT501");
    assert_eq!(h.err(&["brot", "doctor", "--json"]), "BROT501");
    assert_eq!(
        (action_count(&h), h.opens.get()),
        (n, opens),
        "nothing written"
    );
    h.schema_behind = Some(0);
    assert!(h.ok(&["brot", "doctor"]).starts_with(
        "no database at /Users/s/.local/share/brot/brot.db yet: run 'brot db init' or 'brot doctor --fix' to create it; hooks record nothing until it exists\n"
    ));
    assert_eq!(action_count(&h), n);
    h.schema_behind = Some(1);
    let out = h.ok(&["brot", "doctor", "--fix"]);
    assert!(out.starts_with("schema migrated (v1 → v2)\n"), "{out}");
    assert_eq!(h.opens.get(), opens + 1);
}

#[test]
fn doctor_warns_about_a_network_filesystem() {
    let mut h = doctor_scenario();
    h.filesystem = Some("nfs".to_owned());
    assert!(h.ok(&["brot", "doctor"]).starts_with(
        "warning: /Users/s/.local/share/brot/brot.db is on a network filesystem (nfs); \
         SQLite needs every process on one host\n"
    ));
    let v = json(&h.ok(&["brot", "doctor", "--json"]));
    assert_eq!(v["doctor"]["database"]["network"], true);
}

/// FR-STAT-10 and P03-T05: `--all` warns on stderr before its network
/// calls (`-q` drops it); without `on-demand`, evaluation is skipped and
/// said so, and the rest of the report still runs.
#[test]
fn doctor_network_warning_and_disabled_evaluation() {
    use bitrot_sanitation_core::config::Trigger;
    let mut h = doctor_scenario();
    h.ok(&["brot", "doctor", "--all", "--session", "claude-code:7f3e"]);
    assert_eq!(
        *h.warnings.borrow(),
        vec!["evaluating 1 checked blocker; this makes network calls".to_owned()]
    );
    h.warnings.borrow_mut().clear();
    h.ok(&["brot", "doctor", "--all", "-q"]);
    assert!(h.warnings.borrow().is_empty());

    let calls = h.forge.calls().len();
    h.config.evaluate.triggers = vec![Trigger::SessionStart];
    let out = h.ok(&["brot", "doctor", "--all"]);
    assert!(
        out.starts_with("blocker evaluation skipped: evaluate.triggers does not include on-demand"),
        "{out}"
    );
    assert!(out.contains("obj_3  stored=active  computed=gone"), "{out}");
    assert_eq!(h.forge.calls().len(), calls, "no network call");
    assert!(h.warnings.borrow().is_empty());
}

/// The liveness, cleaning, and `--discover` sections of the table.
#[test]
fn doctor_sessions_cleaning_and_discover_sections() {
    use bitrot_sanitation_core::fakes::FakeRepo;
    use bitrot_sanitation_core::model::{SessionId, SessionProcess, Status, StatusUpdate};
    use bitrot_sanitation_core::store;
    let mut h = Harness::new();
    h.fs.dir("/Users/s/r/x/.git").dir("/Users/s/r/x-fix");
    h.git.repo(FakeRepo {
        common_dir: "/Users/s/r/x/.git".into(),
        worktrees: vec!["/Users/s/r/x".into(), "/Users/s/r/x-fix".into()],
        remotes: std::collections::BTreeMap::new(),
        refs: ["refs/heads/main".to_owned(), "refs/heads/fix".to_owned()].into(),
    });
    h.git.symbolic("HEAD", "refs/heads/main");
    h.env.cwd = Some("/Users/s/r/x".into());
    h.ok(&[
        "brot",
        "object",
        "register",
        ".",
        "--type",
        "worktree",
        "--session",
        "claude-code:dead",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/out.csv",
        "--type",
        "file",
    ]);
    store::write(h.store.as_ref(), |tx| {
        tx.set_session_process(
            SessionId(1),
            &SessionProcess {
                transcript_path: Some("/Users/s/.claude/t.jsonl".to_owned()),
                harness_pid: Some(4242),
                harness_pid_started: Some("then".to_owned()),
            },
        )?;
        tx.set_status(
            bitrot_sanitation_core::model::ObjectId(2),
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "claimed".to_owned(),
                needs_validation: false,
                checked_at: "t".to_owned(),
                now: "t".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "t",
                ),
            },
        )
    })
    .unwrap();
    h.live.modified_at(
        "/Users/s/.claude/t.jsonl",
        "2026-11-12T02:00:00Z".parse().unwrap(),
    );
    assert_eq!(
        without_hook_sections(&h.ok(&["brot", "doctor", "--discover"])),
        "obj_1  stored=active  computed=active  (orphaned: no active session has it)  fix recommended\n\
         obj_2  stored=cleaning  computed=cleaning  ok\n\
         \x20 note: stuck in cleaning\n\
         ses_1  liveness active → presumed-dead  (PID 4242 gone; transcript stale for 25200s)  fix recommended\n\
         1 object stuck in cleaning (obj_2); 'brot doctor --fix' would recover them from their claim rows and phase markers; see the recovery lines (design §8.3)\n\
         obj_2  recovery: ended-needing-validation  fix recommended\n\
         \x20 note: 'brot doctor --fix --object obj_2' would end it: ended-needing-validation\n\
         discover: candidates (not registered):\n\
         \x20 branch  /Users/s/r/x/.git#refs/heads/fix  brot object register --type branch --repo /Users/s/r/x/.git -- refs/heads/fix\n\
         \x20 worktree  /Users/s/r/x-fix?repo=/Users/s/r/x/.git  brot object register /Users/s/r/x-fix --type worktree\n\
         3 changes; run 'brot doctor --fix' to apply\n"
    );
    let v = json(&h.ok(&["brot", "doctor", "--discover", "--json"]));
    assert_eq!(
        v["doctor"]["discover"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    h.ok(&["brot", "doctor", "--fix", "--discover"]);
    assert_eq!(
        h.ok(&["brot", "object", "list", "-o", "name"]),
        "obj_1\nobj_2\n",
        "candidates are never registered"
    );
    assert_eq!(
        json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]))["object"]["orphaned"],
        true
    );
    assert!(h.ok(&["brot", "doctor"]).ends_with("no changes\n"));
}

/// D2: every emitted register command, run as printed, registers exactly
/// its candidate; branch names that look like refs or options included.
#[test]
fn discover_register_commands_register_exactly_their_candidates() {
    use bitrot_sanitation_core::fakes::FakeRepo;
    let mut h = Harness::new();
    h.fs.dir("/Users/s/r/x/.git").dir("/Users/s/r/x-fix");
    h.git.repo(FakeRepo {
        common_dir: "/Users/s/r/x/.git".into(),
        worktrees: vec!["/Users/s/r/x".into(), "/Users/s/r/x-fix".into()],
        remotes: std::collections::BTreeMap::new(),
        refs: [
            "refs/heads/main",
            "refs/heads/refs/heads/twin",
            "refs/heads/refs/x",
            "refs/heads/-dash",
            "refs/heads/fix",
        ]
        .map(str::to_owned)
        .into(),
    });
    h.git.symbolic("HEAD", "refs/heads/main");
    h.env.cwd = Some("/Users/s/r/x".into());
    h.ok(&["brot", "object", "register", ".", "--type", "worktree"]);
    let v = json(&h.ok(&["brot", "doctor", "--discover", "--json"]));
    let candidates = v["doctor"]["discover"]["candidates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(candidates.len(), 5, "{candidates:#?}");
    for c in &candidates {
        let command = c["register"].as_str().unwrap();
        assert!(
            !command.contains(['\'', '"']),
            "plain words only: {command}"
        );
        let args: Vec<&str> = command.split(' ').collect();
        let registered = json(&h.ok(&[&args[..1], &["--json"], &args[1..]].concat()));
        assert_eq!(
            registered["object"]["locator"], c["locator"],
            "{command} registered something else"
        );
        assert_eq!(registered["object"]["type"], c["type"]);
    }
    let v = json(&h.ok(&["brot", "doctor", "--discover", "--json"]));
    assert_eq!(v["doctor"]["discover"]["candidates"], serde_json::json!([]));
}

/// Review E6: after an `unknown` check, the line says so instead of
/// presenting the old state as confirmed at that time.
#[test]
fn an_unknown_last_check_is_shown_as_unknown() {
    use bitrot_sanitation_core::ports::PrState;
    let h = scenario();
    h.forge
        .pr("https://github.com/o/x/pull/12", PrState::Merged);
    h.ok(&["brot", "blocker", "evaluate"]);
    let view = h.ok(&["brot", "object", "view", "obj_1"]);
    assert!(view.contains("satisfied · as of 09:00Z"), "{view}");
    h.forge.fail();
    h.ok(&["brot", "blocker", "evaluate"]);
    let view = h.ok(&["brot", "object", "view", "obj_1"]);
    assert!(
        view.contains("satisfied · last check unknown at 09:00Z"),
        "{view}"
    );
    assert!(!view.contains("satisfied · as of"), "{view}");

    let open = scenario();
    open.forge.fail();
    open.ok(&["brot", "blocker", "evaluate"]);
    let list = open.ok(&["brot", "blocker", "list"]);
    assert!(
        list.contains("open · last check unknown at 09:00Z"),
        "{list}"
    );
}

/// Follow-up 3: a signal during doctor's evaluation fails with its own
/// code (exit 130; 143 for SIGTERM, 129 for SIGHUP), prints no report, and
/// writes nothing.
#[test]
fn a_cancelled_doctor_prints_and_writes_nothing() {
    let h = doctor_scenario();
    h.forge.cancel_after(1);
    let n = action_count(&h);
    for args in [
        &["brot", "doctor"][..],
        &["brot", "doctor", "--fix"],
        &["brot", "doctor", "--json"],
    ] {
        match h.run_with(args, &INFO) {
            (Err(CliError::Failure { error, .. }), out) => {
                assert_eq!(error.code.as_str(), "BROT901", "{args:?}");
                assert_eq!(error.code.exit().code(), 130);
                assert!(out.is_empty(), "{args:?} printed {out}");
            }
            other => panic!("{args:?}: {other:?}"),
        }
    }
    assert_eq!(action_count(&h), n);
}

/// P08-T04: table output replaces every control character in a value from
/// a database row (a newline too, so a value cannot forge a row); JSON and
/// JSONL keep the exact value, escaped; `name` prints IDs only.
#[test]
fn table_output_replaces_control_characters_in_values() {
    let h = Harness::new();
    let path = "/Users/s/tmp/a\u{1b}[2Jb\u{7}c\rd\ne.csv";
    h.fs.file(path);
    let note = "see \u{1b}]0;pwned\u{7} this\r\nfake row";
    h.ok(&[
        "brot", "object", "register", path, "--type", "file", "--note", note,
    ]);
    h.ok(&[
        "brot",
        "blocker",
        "add",
        "obj_1",
        "--text",
        "wait\u{1b}[31m\nfor\rit",
    ]);
    let clean = |out: &str| {
        assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
    };
    let list = h.ok(&["brot", "object", "list"]);
    clean(&list);
    assert_eq!(list.lines().count(), 1, "{list}");
    assert!(list.contains("/Users/s/tmp/a?[2Jb?c?d?e.csv"), "{list}");
    let view = h.ok(&["brot", "object", "view", "obj_1"]);
    clean(&view);
    assert!(view.contains("see ?]0;pwned? this??fake row"), "{view}");
    assert!(view.contains("\"wait?[31m?for?it\""), "{view}");
    assert!(!view.lines().any(|l| l.starts_with("fake row")), "{view}");
    let blockers = h.ok(&["brot", "blocker", "list"]);
    clean(&blockers);
    assert_eq!(blockers.lines().count(), 1, "{blockers}");

    let doc = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    assert_eq!(doc["object"]["locator"], path);
    assert_eq!(doc["object"]["notes"][0]["body"], note);
    let line = h.ok(&["brot", "object", "list", "-o", "jsonl"]);
    assert_eq!(line.lines().count(), 1);
    assert_eq!(json(&line)["locator"], path);
    assert_eq!(h.ok(&["brot", "object", "list", "-o", "name"]), "obj_1\n");
}

/// P09-T02 (P06 review F14): table output also replaces the invisible and
/// direction-changing code points, each with `?`; JSON keeps the value.
#[test]
fn table_output_replaces_invisible_and_direction_changing_code_points() {
    const LISTED: &[char] = &[
        '\u{00AD}',
        '\u{034F}',
        '\u{061C}',
        '\u{115F}',
        '\u{1160}',
        '\u{180E}',
        '\u{200B}',
        '\u{200D}',
        '\u{200F}',
        '\u{2028}',
        '\u{2029}',
        '\u{202A}',
        '\u{202C}',
        '\u{202E}',
        '\u{2060}',
        '\u{2064}',
        '\u{2069}',
        '\u{206A}',
        '\u{206F}',
        '\u{3164}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{FEFF}',
        '\u{FFA0}',
        '\u{E0000}',
        '\u{E0041}',
        '\u{E0FFF}',
    ];
    let h = Harness::new();
    h.fs.file("/w/a.txt");
    let note: String = LISTED.iter().flat_map(|c| ['x', *c]).collect();
    h.ok(&[
        "brot", "object", "register", "/w/a.txt", "--type", "file", "--note", &note,
    ]);
    let view = h.ok(&["brot", "object", "view", "obj_1"]);
    assert!(!view.chars().any(|c| LISTED.contains(&c)), "{view:?}");
    assert!(view.contains(&"x?".repeat(LISTED.len())), "{view:?}");
    // Next to them, ordinary letters and marks are kept.
    for kept in [
        "\u{e9}",
        "\u{4e2d}",
        "\u{1F600}",
        "\u{2010}",
        "\u{FE10}",
        "\u{E1000}",
    ] {
        assert!(
            !crate::render::replaced(kept.chars().next().unwrap()),
            "{kept:?}"
        );
    }
    let doc = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    assert_eq!(doc["object"]["notes"][0]["body"], note.as_str());
}

/// P08 review: a newline inside a doctor value (a plugin file's path, an
/// install path) never starts a row; only doctor's own line ends do.
#[test]
fn doctor_table_newlines_in_values_forge_no_row() {
    use bitrot_sanitation_core::harness_config::{Declaration, HookConfig, HookSource, Trust};
    use bitrot_sanitation_core::model::Harness as H;
    let h = doctor_scenario();
    let before = h.ok(&["brot", "doctor"]).lines().count();
    h.harness_config.set(
        H::OpenCode,
        HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: vec![HookSource {
                path: "/o/plugins/a\nFORGED  claude-code  declared, trusted.js".to_owned(),
                raw_path: std::path::PathBuf::from(
                    "/o/plugins/a\nFORGED  claude-code  declared, trusted.js",
                ),
                scope: bitrot_sanitation_core::harness_config::SourceScope::User,
                plugin: None,
                version: None,
                events: Vec::new(),
                trust: Trust::NotTrusted,
                trust_reason: "x\nFORGED reason".to_owned(),
            }],
            read: Vec::new(),
            plugin_files_read: 0,
            hooks_disabled: Some("/c/a\r\nFORGED".to_owned()),
        },
    );
    let out = h.ok(&["brot", "doctor"]);
    assert!(!out.lines().any(|l| l.starts_with("FORGED")), "{out}");
    assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
    assert!(out.contains("a?FORGED"), "{out}");
    assert!(out.lines().count() >= before, "{out}");
}

/// P05 (design §9.3): a dry run opens the store read-only and never the
/// migrating way, whatever it then answers for an object that is not
/// registered.
#[test]
fn a_dry_run_opens_read_only() {
    let h = Harness::new();
    let before = h.opens.get();
    let _code = h.err(&["brot", "object", "clean", "obj_1", "--dry-run"]);
    assert_eq!(
        h.opens.get(),
        before,
        "a dry run never takes the migrating open"
    );
    assert_eq!(h.read_only_opens.get(), 1);
}

/// Design §9.2: `object list` shows `! overridden` while any `override`
/// action names the object, and JSON carries `overridden` only then.
#[test]
fn an_overridden_object_is_tagged() {
    let h = scenario();
    let machine_id = bitrot_sanitation_core::store::read(h.store.as_ref(), |r| r.machine_id())
        .expect("machine id");
    bitrot_sanitation_core::store::write(h.store.as_ref(), |tx| {
        tx.append_action(&bitrot_sanitation_core::model::ActionRow {
            id: None,
            ts: "2026-11-14T09:00:00.000Z".to_owned(),
            action: bitrot_sanitation_core::model::Action::Override,
            object_id: Some(bitrot_sanitation_core::model::ObjectId(2)),
            session_id: None,
            harness: None,
            trust: bitrot_sanitation_core::model::Source::Human,
            hostname: "h".to_owned(),
            machine_id: machine_id.clone(),
            os_user: "s".to_owned(),
            brot_version: "0.5.0".to_owned(),
            detail: "{}".to_owned(),
        })
    })
    .expect("override action");
    let list = h.ok(&["brot", "object", "list"]);
    assert!(list.contains("(agent, ! overridden)"), "{list}");
    assert!(
        !list.lines().next().unwrap_or("").contains("overridden"),
        "{list}"
    );
    let v = json(&h.ok(&["brot", "object", "list", "-o", "json"]));
    assert_eq!(v["objects"][1]["overridden"], true);
    assert!(v["objects"][0].get("overridden").is_none());
}

/// An unresolvable `<db-dir>` fails every P05 command, before any store
/// opens, and leaves the other commands alone.
#[test]
fn an_unresolved_clean_env_fails_the_p05_commands() {
    let mut h = Harness::new();
    h.clean_error = Some(bitrot_sanitation_core::BrotError::new(
        bitrot_sanitation_core::ErrorCode::Io,
        "resolving the database directory: denied",
    ));
    for args in [
        &["brot", "object", "clean", "obj_1", "--dry-run"][..],
        &["brot", "object", "restore", "obj_1"],
        &["brot", "quarantine", "list"],
    ] {
        assert_eq!(h.err(args), "BROT101", "{args:?}");
    }
    assert_eq!((h.opens.get(), h.read_only_opens.get()), (0, 0));
    h.ok(&["brot", "object", "list"]);
}

/// Variadic `brot object validate <id>...`: single ID keeps `{"object": ...}`,
/// multiple IDs validate atomically in one transaction (deduplicating repeats)
/// and return `{"objects": [...]}`; a failing ID rolls back the whole batch.
#[test]
fn object_validate_accepts_multiple_ids_atomically() {
    let mut h = Harness::new();
    h.fs.file("/Users/s/tmp/a.txt")
        .file("/Users/s/tmp/b.txt")
        .file("/Users/s/tmp/c.txt");
    h.env.stdin_tty = false;
    h.ok(&[
        "brot",
        "object",
        "register",
        "--type",
        "file",
        "/Users/s/tmp/a.txt",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "--type",
        "file",
        "/Users/s/tmp/b.txt",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "--type",
        "file",
        "/Users/s/tmp/c.txt",
    ]);
    h.env.stdin_tty = true;

    // Atomic rollback: invalid second ID must leave obj_1 needing validation.
    assert_eq!(
        h.err(&["brot", "object", "validate", "obj_1", "obj_999"]),
        "BROT301"
    );
    let view = json(&h.ok(&["brot", "object", "view", "obj_1", "--json"]));
    assert_eq!(view["object"]["needs_validation"], true);

    // Multiple IDs with a duplicate: deduplicated, returns `{"objects": [...]}`.
    let batch = json(&h.ok(&[
        "brot", "object", "validate", "obj_1", "obj_2", "obj_1", "-o", "json",
    ]));
    let objs = batch["objects"].as_array().expect("objects array");
    assert_eq!(objs.len(), 2);
    assert_eq!(objs[0]["id"], "obj_1");
    assert_eq!(objs[0]["needs_validation"], false);
    assert_eq!(objs[1]["id"], "obj_2");
    assert_eq!(objs[1]["needs_validation"], false);

    // Single ID preserves the existing `{"object": ...}` response shape.
    let single = json(&h.ok(&[
        "brot", "object", "validate", "obj_3", "--keep", "-o", "json",
    ]));
    assert_eq!(single["object"]["id"], "obj_3");
    assert_eq!(single["object"]["needs_validation"], false);
    assert_eq!(single["object"]["status"], "keep");
}

#[test]
fn maintain_declined_tty_prompt_does_not_mutate_reconcile() {
    use bitrot_sanitation_core::model::{ObjectId, Status};
    use bitrot_sanitation_core::store;

    let mut h = Harness::new();
    h.env.stdin_tty = true;
    h.fs.file("/Users/s/.local/share/brot/brot.db");
    h.fs.file("/Users/s/tmp/exp.bin");
    h.fs.file("/Users/s/tmp/stale.txt");
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/exp.bin",
        "--type",
        "file",
    ]);
    h.ok(&["brot", "object", "clean", "obj_1", "--yes"]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/stale.txt",
        "--type",
        "file",
    ]);
    h.fs.remove("/Users/s/tmp/stale.txt");

    // Declining the TTY prompt must abort with BROT205 BEFORE reconcile mutates obj_2.
    h.answers.borrow_mut().push(false);
    assert_eq!(
        h.err(&["brot", "maintain", "--local-only", "--older-than", "0s"]),
        "BROT205"
    );
    assert_eq!(h.prompts.borrow().len(), 1);
    let obj2 = store::read(h.store.as_ref(), |r| r.object(ObjectId(2)))
        .unwrap()
        .unwrap();
    assert_eq!(
        obj2.status,
        Status::Active,
        "declining maintain purge prompt must not commit reconcile changes"
    );

    // Accepting the TTY prompt prompts once, reconciles obj_2, and purges obj_1.
    h.prompts.borrow_mut().clear();
    h.answers.borrow_mut().push(true);
    let out = json(&h.ok(&[
        "brot",
        "maintain",
        "--local-only",
        "--older-than",
        "0s",
        "-o",
        "json",
    ]));
    assert_eq!(h.prompts.borrow().len(), 1, "must prompt only once");
    assert_eq!(
        out["maintain"]["reconcile"]["reconciled_open"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        out["maintain"]["purge"]["purged"].as_array().unwrap().len(),
        1
    );
    let obj2_after = store::read(h.store.as_ref(), |r| r.object(ObjectId(2)))
        .unwrap()
        .unwrap();
    assert_eq!(obj2_after.status, Status::Gone);
}

#[test]
fn maintain_tty_prompt_only_purges_listed_items_when_another_arrives_during_prompt() {
    use bitrot_sanitation_core::model::{ObjectId, QuarantineState, Status};
    use bitrot_sanitation_core::store;

    let mut h = Harness::new();
    h.env.stdin_tty = true;
    h.fs.file("/Users/s/.local/share/brot/brot.db");
    h.fs.file("/Users/s/tmp/first.bin");
    h.fs.file("/Users/s/tmp/concurrent.bin");
    h.fs.file("/Users/s/tmp/stale.txt");

    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/first.bin",
        "--type",
        "file",
    ]);
    h.ok(&["brot", "object", "clean", "obj_1", "--yes"]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/concurrent.bin",
        "--type",
        "file",
    ]);
    h.ok(&[
        "brot",
        "object",
        "register",
        "tmp/stale.txt",
        "--type",
        "file",
    ]);
    h.fs.remove("/Users/s/tmp/stale.txt");

    // While the interactive maintain prompt is waiting for confirmation on
    // `obj_1`, another agent cleans `obj_2` into quarantine. Accepting `y`
    // must purge ONLY `obj_1` (shown in the prompt) and leave `obj_2` held.
    let prompt_cb = |q: &str| {
        assert!(q.contains("obj_1"), "prompt must list obj_1: {q}");
        assert!(!q.contains("obj_2"), "prompt must not list obj_2 yet: {q}");
        h.ok(&["brot", "object", "clean", "obj_2", "--yes"]);
        Ok(true)
    };
    let (res, out_str) = h.run_with_prompt(
        &[
            "brot",
            "maintain",
            "--local-only",
            "--older-than",
            "0s",
            "-o",
            "json",
        ],
        &INFO,
        &prompt_cb,
    );
    res.expect("maintain should succeed");
    let out = json(&out_str);
    let purged: Vec<&str> = out["maintain"]["purge"]["purged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["object"].as_str().unwrap())
        .collect();
    assert_eq!(purged, ["obj_1"], "must purge ONLY the listed item: {out}");
    assert_eq!(
        out["maintain"]["reconcile"]["reconciled_open"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let held = store::read(h.store.as_ref(), |r| {
        r.quarantine_items(&[QuarantineState::Held])
    })
    .unwrap();
    assert_eq!(
        held.iter().map(|i| i.object_id).collect::<Vec<_>>(),
        vec![ObjectId(2)],
        "concurrently quarantined obj_2 must remain held"
    );
    let obj3 = store::read(h.store.as_ref(), |r| r.object(ObjectId(3)))
        .unwrap()
        .unwrap();
    assert_eq!(obj3.status, Status::Gone);
}

#[test]
fn watch_pid_identity_all_any_unknown_and_read_only() {
    let h = Harness::new();
    h.live.process(11, "first").process(12, "second");
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "11",
        "--pid",
        "12",
    ]);
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "11",
        "--pid",
        "12",
        "--any",
    ]);
    h.live.process(11, "replacement");
    let opens = h.opens.get();
    assert!(
        h.ok(&["brot", "watch", "view", "watch_1"])
            .contains("armed")
    );
    assert!(h.ok(&["brot", "watch", "list"]).contains("watch_2"));
    assert_eq!(opens, h.opens.get());
    assert!(
        h.ok(&["brot", "watch", "run", "watch_1", "--once"])
            .contains("waiting")
    );
    let done = h.ok(&["brot", "watch", "run", "watch_2", "--once"]);
    assert!(
        done.contains("reused") && done.contains("unknown"),
        "{done}"
    );
    h.live.fail();
    assert!(
        h.run_with(&["brot", "watch", "run", "watch_1", "--once"], &INFO)
            .1
            .contains("held")
    );
}

#[test]
fn watch_cancel_and_expiry_are_terminal() {
    let h = Harness::new();
    h.live.process(11, "original");
    for _ in 0..2 {
        h.ok(&[
            "brot",
            "watch",
            "create",
            "--no-start",
            "--pid",
            "11",
            "--expires-in",
            "1",
        ]);
    }
    h.ok(&["brot", "watch", "cancel", "watch_1"]);
    h.live.kill(11);
    h.clock.advance("2s".parse().expect("duration"));
    for (id, state) in [("watch_1", "cancelled"), ("watch_2", "expired")] {
        assert!(
            h.run_with(&["brot", "watch", "run", id, "--once"], &INFO)
                .1
                .contains(state)
        );
    }
}

#[test]
fn watch_callback_needs_an_unambiguous_human_tty_and_explicit_consent() {
    let mut h = Harness::new();
    h.live.process(18, "started");

    let args = [
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "18",
        "--exec",
        "/Users/s/tmp/out.csv",
        "--yes",
    ];
    assert_eq!(h.err(&args[..8]), "BROT205");
    h.env.stdin_tty = false;
    assert_eq!(h.err(&args), "BROT402");
    h.env.stdin_tty = true;
    h.env.brot_session = Some("codex:owner".into());
    assert_eq!(h.err(&args), "BROT402");
    assert_eq!(h.err(&[&args[..], &["--as-human"]].concat()), "BROT402");
    h.env.brot_session = None;
    h.command.answer(
        "/Users/s/tmp/out.csv",
        bitrot_sanitation_core::ports::CommandExit::Code(0),
    );
    h.ok(&[&args[..], &["--", "$(touch no)", "$PID"]].concat());
    h.live.kill(18);
    assert!(h.command.calls().is_empty());
    h.ok(&["brot", "watch", "view", "watch_1"]);
    assert!(h.command.calls().is_empty());
    for _ in 0..2 {
        let result = &json(
            &h.run_with(
                &["brot", "watch", "run", "watch_1", "--once", "-o", "json"],
                &INFO,
            )
            .1,
        )["watch"];
        assert_eq!(result["state"], "completed", "{result}");
        assert_eq!(result["result"]["exit"], 0);
    }
    assert_eq!(
        h.command.calls(),
        [vec!["/Users/s/tmp/out.csv", "$(touch no)", "$PID"]]
    );
}

#[test]
fn watch_callback_timeout_is_logged_and_never_replayed() {
    let h = Harness::new();
    h.live.process(18, "started");
    h.command.answer(
        "/Users/s/tmp/out.csv",
        bitrot_sanitation_core::ports::CommandExit::TimedOut,
    );
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "18",
        "--exec",
        "/Users/s/tmp/out.csv",
        "--timeout",
        "1",
        "--yes",
    ]);
    h.live.kill(18);
    for _ in 0..2 {
        let result = &json(
            &h.run_with(
                &["brot", "watch", "run", "watch_1", "--once", "-o", "json"],
                &INFO,
            )
            .1,
        )["watch"];
        assert_eq!(result["state"], "failed");
        assert_eq!(result["result"]["exit"], "timeout");
    }
    assert_eq!(h.command.timeouts(), [std::time::Duration::from_secs(1)]);
}

#[test]
fn watch_timeout_and_expiry_are_distinct_and_auditable() {
    let h = Harness::new();
    h.live.process(11, "original");
    let args = [
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "11",
        "--trigger-timeout",
        "2s",
        "--expires-in",
        "1h",
        "--name",
        "build",
    ];
    h.ok(&args);
    assert_eq!(
        h.err(&[&args[..], &["--on-timeout", "evaluate"]].concat()),
        "BROT201"
    );
    h.clock.advance("3s".parse().expect("elapsed"));
    let (r, out) = h.run_with(
        &["brot", "watch", "run", "watch_1", "--once", "-o", "json"],
        &INFO,
    );
    assert!(r.is_err());
    assert_eq!(json(&out)["watch"]["state"], "timed-out");
    h.live.kill(11);
    assert!(
        h.ok(&[
            "brot",
            "watch",
            "history",
            "watch_1",
            "--outcome",
            "timed-out"
        ])
        .contains("no action")
    );
    assert!(!h.ok(&["brot", "watch", "list"]).contains("build"));
    assert!(
        h.ok(&["brot", "watch", "list", "--all", "--pid", "11"])
            .contains("build")
    );
}

#[test]
fn watch_changed_callback_and_incomplete_directory_probes_hold_without_delivery() {
    let h = Harness::new();
    h.live.process(11, "first");
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "11",
        "--exec",
        "tmp/out.csv",
        "--yes",
    ]);
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--path-unused",
        "tmp",
    ]);
    h.live.kill(11);
    h.fs.write("/Users/s/tmp/out.csv", b"replacement");
    for id in ["watch_1", "watch_2"] {
        let (r, out) = h.run_with(&["brot", "watch", "run", id, "--once"], &INFO);
        assert!(r.is_err() && out.contains("held"));
    }
    assert!(h.command.calls().is_empty());
}

#[test]
fn watch_modified_saved_arguments_are_never_executed() {
    use bitrot_sanitation_core::store;
    let h = Harness::new();
    h.live.process(91, "build");
    h.ok(&[
        "brot",
        "watch",
        "create",
        "--no-start",
        "--pid",
        "91",
        "--exec",
        "tmp/out.csv",
        "--yes",
        "--",
        "approved",
    ]);
    store::write(h.store.as_ref(), |tx| {
        let key = "watch.v1.1";
        let mut watch = json(&tx.meta_get(key)?.expect("saved"));
        watch["action"]["argv"][1] = serde_json::json!("changed");
        tx.meta_set(key, &watch.to_string())
    })
    .expect("corrupt fixed arguments");
    h.live.kill(91);
    let (r, out) = h.run_with(&["brot", "watch", "run", "watch_1", "--once"], &INFO);
    assert!(r.is_err() && out.contains("held"));
    assert!(h.command.calls().is_empty());
}
