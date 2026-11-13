//! `brot` facade and composition root (design §1.1).
//!
//! The only place production adapters are constructed. The binary entry
//! point is `src/main.rs`; this library holds what it composes.

pub mod crash;
pub mod paths;

pub use bitrot_sanitation_cli::BuildInfo;

/// Build facts for this binary.
pub const BUILD_INFO: BuildInfo = BuildInfo {
    version: env!("CARGO_PKG_VERSION"),
    commit: env!("BROT_COMMIT"),
    built: env!("BROT_BUILT"),
};

/// The SQLite library version linked into this binary (bundled; V7).
#[must_use]
pub fn sqlite_version() -> &'static str {
    rusqlite::version()
}
