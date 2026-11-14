//! Shared helpers for the facade's integration tests.
#![allow(dead_code, reason = "each test crate uses a different subset")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, empty, `realpath`-resolved directory under Cargo's per-target
/// temp dir. `realpath` matters on macOS, where `/var` and `/tmp` resolve
/// through `/private`.
pub fn temp_dir(label: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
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
