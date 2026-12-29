//! P06-TS03: no hook code path can reach a `CommandPort` (FR-CLOUD-7d;
//! design §11). The guarantee is structural:
//!
//! 1. A check command runs only through a `CommandPort` passed to a call
//!    as `Checks::Run`. No struct the hook holds has one: `Services`,
//!    `Ports`, `EvalPorts`, `HookPorts` and `HookHandler` are destructured
//!    below field by field, without `..`, so adding a field to any of them
//!    (a `CommandPort` among them) stops this test from compiling until
//!    the change is reviewed here.
//! 2. The modules on the hook path never name the port, its adapters or
//!    fakes, or the types and calls that take one; and the production
//!    adapter is constructed only in `main` (and not for the session-start
//!    refresh child, which `tests/cli_cloud.rs` checks at run time).
use std::path::Path;

use bitrot_sanitation_core::ports::{EvalPorts, Ports};
use bitrot_sanitation_core::service::Services;
use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts};

/// Never called: it exists to stop compiling when a field is added.
#[allow(dead_code, reason = "a compile-time check of the structs' fields")]
fn shapes(h: &HookHandler<'_>, e: &EvalPorts<'_>) {
    let HookHandler {
        svc,
        ports,
        event_name: _,
        home: _,
        git_env: _,
        recognize: _,
        guard_config: _,
        clean_env: _,
        session_start_trigger: _,
        refresh: _,
    } = h;
    let Services {
        store: _,
        types: _,
        ports: local,
        clock: _,
        host: _,
    } = svc;
    let Ports { fs: _, git: _ } = local;
    let HookPorts {
        processes: _,
        liveness: _,
        records: _,
    } = ports;
    let EvalPorts { local: _, forge: _ } = e;
}

/// The hook holds `builtin_registry()`, so a type could carry a port into
/// it: the cloud type holds nothing at all.
#[test]
fn the_cloud_type_carries_no_port() {
    assert_eq!(
        std::mem::size_of::<bitrot_sanitation_core::types::CloudType>(),
        0
    );
}

const FORBIDDEN: &[&str] = &[
    "CommandPort",
    "WatchHost",
    "watch_tick",
    "lifecycle_tick",
    "watch_add",
    "CommandRun",
    "CommandExit",
    "SystemProcess",
    "FakeCommand",
    "Checks",
    "CloudChecks",
    "run_check",
    "check_command",
    "object_mark_cleaned",
    "blocker_refresh",
    "blocker_evaluate",
    "CheckCommand",
    "stored_argv",
    "ForgeEffects",
    "BranchPrInfo",
    "BranchProtection",
    "prs_for_branch",
    "open_prs_by_base",
    "branch_protection",
];

/// Also forbidden, except in the two facade files that legitimately name
/// it (`src/hook.rs` returns an `ExitCode`, `src/refresh.rs` spawns the
/// refresh child): nothing else on the hook path may start a process.
const NO_PROCESS: &str = "std::process";

/// Whether `text` holds `name` as a whole identifier (so `SystemProcess`
/// does not match the liveness adapter `SystemProcesses`).
fn names(text: &str, name: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + name.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn hook_modules_never_name_the_command_port() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![
        root.join("src/hook.rs"),
        root.join("src/refresh.rs"),
        root.join("crates/core/src/service/hook.rs"),
        root.join("crates/core/src/service/guard.rs"),
        root.join("crates/core/src/service/fyi.rs"),
        root.join("crates/core/src/service/liveness.rs"),
    ];
    rust_files(&root.join("crates/core/src/hook"), &mut files);
    rust_files(&root.join("crates/core/src/recognize"), &mut files);
    assert!(files.len() > 8, "{files:?}");
    for f in &files {
        let text = std::fs::read_to_string(f).expect("read source");
        for name in FORBIDDEN {
            assert!(
                !names(&text, name),
                "{} names `{name}`: the hook path must not reach a CommandPort (FR-CLOUD-7d)",
                f.display()
            );
        }
        let facade = f.ends_with("src/hook.rs") || f.ends_with("src/refresh.rs");
        assert!(
            facade || !names(&text, NO_PROCESS),
            "{} names `{NO_PROCESS}`: only the refresh spawn may start a process on the hook path",
            f.display()
        );
    }
}

#[test]
fn only_main_constructs_the_command_adapter() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let users: Vec<String> = files
        .iter()
        .filter(|f| {
            names(
                &std::fs::read_to_string(f).expect("read source"),
                "SystemProcess",
            )
        })
        .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let mut users = users;
    users.sort();
    assert_eq!(users, ["command.rs", "main.rs"]);
}
