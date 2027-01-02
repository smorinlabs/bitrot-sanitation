//! `brot` facade and composition root (design §1.1).
//!
//! The only place production adapters are constructed. The binary entry
//! point is `src/main.rs`; this library holds what it composes.

pub mod adapters;
pub mod asset_output;
pub mod auto_purge;
pub mod clean_env;
pub mod command;
pub mod config;
pub mod crash;
pub mod dbio;
pub mod fs;
pub mod git_run;
pub mod harness_config;
pub mod hook;
pub mod locks;
pub mod logging;
pub mod mounts;
pub mod paths;
pub mod reconcile;
pub mod refresh;
pub mod session_env;
pub mod skill_install;
pub mod sqlite;
pub mod trash;
mod watch;

pub use bitrot_sanitation_cli::{BuildInfo, CAPABILITIES};

/// Build facts for this binary.
pub const BUILD_INFO: BuildInfo = BuildInfo {
    version: env!("CARGO_PKG_VERSION"),
    commit: env!("BROT_COMMIT"),
    built: env!("BROT_BUILT"),
    schema_version: crate::sqlite::latest_version(),
    capabilities: CAPABILITIES,
};

/// The SQLite library version linked into this binary (bundled; V7).
#[must_use]
pub fn sqlite_version() -> &'static str {
    rusqlite::version()
}

/// The database path: `BROT_DB` when set and non-empty, else the XDG
/// default (NFR-STO-5; design §13).
#[must_use]
pub fn database_path(
    dirs: &paths::Dirs,
    brot_db: Option<std::ffi::OsString>,
) -> std::path::PathBuf {
    brot_db
        .filter(|v| !v.is_empty())
        .map_or_else(|| dirs.database(), std::path::PathBuf::from)
}
