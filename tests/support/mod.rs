//! Shared helpers for the facade's integration tests.
#![allow(dead_code, reason = "each test crate uses a different subset")]

pub mod brot;
pub mod repo;
pub mod volumes;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, empty, `realpath`-resolved directory under Cargo's per-target
/// temp dir. `realpath` matters on macOS, where `/var` and `/tmp` resolve
/// through `/private`.
pub fn temp_dir(label: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = sandbox().join(format!(
        "{label}-{}-{n}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::canonicalize(&dir).expect("canonicalize temp dir")
}

/// A database path inside a fresh temp dir.
pub fn fresh_db(label: &str) -> PathBuf {
    temp_dir(label).join("brot.db")
}

/// Every file in `dir`, sorted (empty when `dir` is missing).
pub fn files_in(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| it.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// The variables that pick the caller's session (design §10.2); binary
/// tests remove them so they do not depend on the runner's environment.
pub const SESSION_ENV: [&str; 5] = [
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
];

/// The variables that locate each harness's own configuration, which
/// `doctor` reads (design §10.5). Binary tests that run `doctor` remove
/// them and set `HOME` to a temp directory, so the owner's real harness
/// configuration is never read.
pub const HARNESS_CONFIG_ENV: [&str; 4] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "XDG_DATA_HOME",
];

/// Point every configuration layer at an empty directory (design §13), so a
/// test never reads the real `~/.config/brot` or `/etc/xdg`. Pass the pairs
/// to `.envs(..)` and also remove `BROT_CONFIG`.
pub fn config_env() -> [(&'static str, PathBuf); 2] {
    let empty = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-config");
    [
        ("XDG_CONFIG_HOME", empty.join("home")),
        ("XDG_CONFIG_DIRS", empty.join("dirs")),
    ]
}

/// The parent of every test directory: `CARGO_TARGET_TMPDIR/sandbox`,
/// holding an empty `.git` directory. `CARGO_TARGET_TMPDIR` lies inside this
/// checkout, so without that marker the project-config walk (design §13)
/// from a test directory would climb to the checkout's root and read its
/// `.brot/brot_config.toml`, if one existed. git ignores an empty `.git`.
fn sandbox() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sandbox");
    std::fs::create_dir_all(root.join(".git")).expect("create sandbox");
    root
}

/// A working directory for binary tests that need none of their own; its
/// project-config walk ends inside the sandbox.
pub fn isolated_cwd() -> PathBuf {
    let dir = sandbox().join("cwd");
    std::fs::create_dir_all(&dir).expect("create cwd");
    std::fs::canonicalize(&dir).expect("canonicalize cwd")
}
