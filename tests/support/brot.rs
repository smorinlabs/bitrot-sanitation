//! The P05 binary runner: `brot` with `HOME`, every `XDG_*` variable and
//! `BROT_DB` inside one scratch directory, no session variable, and no
//! `BROT_CONFIG` or `BROT_OUTPUT`. Frozen by the foundation.

use std::path::{Path, PathBuf};
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;

/// One isolated home for the binary.
pub struct Sandbox {
    /// The scratch directory (also `HOME`).
    pub dir: PathBuf,
    /// `BROT_DB`.
    pub db: PathBuf,
}

impl Sandbox {
    /// A fresh sandbox under the test temp directory.
    #[must_use]
    pub fn new(label: &str) -> Self {
        let dir = super::temp_dir(label);
        Self {
            db: dir.join("data").join("brot.db"),
            dir,
        }
    }

    /// `brot` with this sandbox's environment, run in `cwd` (the shared
    /// isolated directory when `None`).
    #[must_use]
    pub fn cmd_in(&self, cwd: Option<&Path>) -> Command {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(20))
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_CONFIG_DIRS", self.dir.join("config-dirs"))
            .env("XDG_DATA_HOME", self.dir.join("xdg-data"))
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("BROT_DB", &self.db)
            .env("GIT_CEILING_DIRECTORIES", super::sandbox_root())
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .current_dir(cwd.map_or_else(super::isolated_cwd, Path::to_path_buf));
        for key in super::SESSION_ENV
            .into_iter()
            .chain(super::HARNESS_CONFIG_ENV)
        {
            if key != "XDG_DATA_HOME" {
                cmd.env_remove(key);
            }
        }
        cmd
    }

    /// `brot <args>` in the shared isolated directory.
    #[must_use]
    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut c = self.cmd_in(None);
        c.args(args);
        c
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        super::cleanup_temp_dir(&self.dir);
    }
}
