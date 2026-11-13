//! XDG paths for `brot` (design §13; R57).

use std::path::{Path, PathBuf};

use etcetera::BaseStrategy;

/// The namespace segment under every base directory: the binary name.
pub const TOOL_NAME: &str = "brot";

/// Every directory `brot` uses, resolved once at the composition root.
/// Resolution is pure: nothing is created here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    cache: PathBuf,
}

impl Dirs {
    /// Resolve from a base strategy. Tests pass their own strategy, since
    /// the process environment cannot be changed safely (edition 2024).
    pub fn from_strategy(s: &impl BaseStrategy) -> Self {
        let data = s.data_dir().join(TOOL_NAME);
        Self {
            config: s.config_dir().join(TOOL_NAME),
            state: s
                .state_dir()
                .map_or_else(|| data.clone(), |p| p.join(TOOL_NAME)),
            cache: s.cache_dir().join(TOOL_NAME),
            data,
        }
    }

    /// Resolve from the process environment (XDG variables on macOS too).
    ///
    /// # Errors
    /// When no home directory can be found.
    pub fn from_process_env() -> Result<Self, etcetera::HomeDirError> {
        Ok(Self::from_strategy(
            &etcetera::base_strategy::choose_base_strategy()?,
        ))
    }

    /// `$XDG_CONFIG_HOME/brot`.
    #[must_use]
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// `$XDG_DATA_HOME/brot`.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// `$XDG_STATE_HOME/brot`.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    /// `$XDG_CACHE_HOME/brot`.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    /// The default database path (`BROT_DB` overrides it; P02).
    #[must_use]
    pub fn database(&self) -> PathBuf {
        self.data.join("brot.db")
    }

    /// The user config file.
    #[must_use]
    pub fn user_config(&self) -> PathBuf {
        self.config.join("brot_config.toml")
    }

    /// The crash record (R67's sink, located by R57's state dir).
    #[must_use]
    pub fn crash_log(&self) -> PathBuf {
        self.state.join("crash.jsonl")
    }

    /// The hook failure log (FR-HOOK-8; P04).
    #[must_use]
    pub fn hook_log(&self) -> PathBuf {
        self.state.join("hook.log")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        state: Option<PathBuf>,
    }

    impl BaseStrategy for Fake {
        fn home_dir(&self) -> &Path {
            Path::new("/h")
        }
        fn config_dir(&self) -> PathBuf {
            "/h/.config".into()
        }
        fn data_dir(&self) -> PathBuf {
            "/h/.local/share".into()
        }
        fn cache_dir(&self) -> PathBuf {
            "/h/.cache".into()
        }
        fn state_dir(&self) -> Option<PathBuf> {
            self.state.clone()
        }
        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    #[test]
    fn namespaces_every_base_under_brot() {
        let d = Dirs::from_strategy(&Fake {
            state: Some("/h/.local/state".into()),
        });
        assert_eq!(d.database(), Path::new("/h/.local/share/brot/brot.db"));
        assert_eq!(
            d.user_config(),
            Path::new("/h/.config/brot/brot_config.toml")
        );
        assert_eq!(d.crash_log(), Path::new("/h/.local/state/brot/crash.jsonl"));
        assert_eq!(d.hook_log(), Path::new("/h/.local/state/brot/hook.log"));
        assert_eq!(d.cache_dir(), Path::new("/h/.cache/brot"));
    }

    #[test]
    fn state_falls_back_to_data_when_absent() {
        let d = Dirs::from_strategy(&Fake { state: None });
        assert_eq!(d.state_dir(), Path::new("/h/.local/share/brot"));
    }
}
