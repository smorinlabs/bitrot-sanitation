//! What the facade resolves once per run for the clean pipeline (design §9
//! "Identifiers", §9.1 step 6d).

use std::path::PathBuf;

/// Paths and identities that never change during one run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanEnv {
    /// `<db-dir>`: the directory that holds the database file, after
    /// `realpath` with the final component followed.
    pub db_dir: PathBuf,
    /// The database file, resolved the same way.
    pub db_file: PathBuf,
    /// The numeric ID of the user running brot (`<uid>`).
    pub uid: u32,
    /// `$HOME`.
    pub home: PathBuf,
    /// brot's data directory (`$XDG_DATA_HOME/brot/`).
    pub data_dir: PathBuf,
    /// The configuration paths the deny list protects: the user config
    /// directory, every system config file, the `BROT_CONFIG` file, and
    /// the project `.brot/` directory whose `brot_config.toml` this run
    /// loaded.
    pub config_paths: Vec<PathBuf>,
}

impl CleanEnv {
    /// `<db-dir>/locks/`.
    #[must_use]
    pub fn locks_dir(&self) -> PathBuf {
        self.db_dir.join("locks")
    }

    /// `<db-dir>/quarantine/`, the central area.
    #[must_use]
    pub fn central_area(&self) -> PathBuf {
        self.db_dir.join("quarantine")
    }

    /// `<db-dir>/backups/`.
    #[must_use]
    pub fn backups_dir(&self) -> PathBuf {
        self.db_dir.join("backups")
    }

    /// The beside-item area's name, `.brot-quarantine-<uid>` (design §9.5).
    #[must_use]
    pub fn beside_area_name(&self) -> String {
        format!(".brot-quarantine-{}", self.uid)
    }
}
