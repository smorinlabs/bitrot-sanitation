//! Calling-context resolution (design §10.2; FR-HOOK-5, D-14; ADR-0001 §3.2).
//!
//! Pure engine module: the front end gathers the inputs (flags, data-driven
//! harness session environment variables, TTY state) and this module decides
//! the session ([`HarnessSlug`]) and trust level without importing any
//! integration module.

use crate::error::{BrotError, ErrorCode};
use crate::model::{Harness, HarnessSlug, SessionId, Source};

/// One session that may be calling, as the environment names it (gathered by
/// [`crate::session_env::calling_sessions`] at the CLI/facade boundary, so
/// this module never hardcodes harness tables).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessEnvEntry {
    /// Environment variable name (for example `"CLAUDE_CODE_SESSION_ID"`).
    pub env_var: &'static str,
    /// Validated harness slug associated with `env_var`.
    pub harness: HarnessSlug,
    /// Raw session ID value read from the environment (empty counts as unset).
    pub session_id: String,
}

/// A reference to a session as a caller names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRef {
    /// `ses_<n>`: an existing brot session.
    Id(SessionId),
    /// `<harness>:<harness-session-id>`, or a harness variable.
    Harness(HarnessSlug, String),
}

impl SessionRef {
    /// Convenience constructor from a compiled [`Harness`] variant.
    #[must_use]
    pub fn from_harness(harness: Harness, id: impl Into<String>) -> Self {
        Self::Harness(harness.slug(), id.into())
    }

    /// Parse a `--session` / `BROT_SESSION` value: `ses_<n>` or
    /// `<harness>:<harness-session-id>`.
    ///
    /// Accepts any validated [`HarnessSlug`] without whitespace so sessions
    /// recorded by unknown future harnesses round-trip cleanly (ADR-0001 §2.4).
    ///
    /// # Errors
    /// `BROT201` when the value has neither form.
    pub fn parse(value: &str) -> Result<Self, BrotError> {
        if let Some(rest) = value.strip_prefix("ses_")
            && !value.contains(':')
        {
            return rest
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && !rest.starts_with('+'))
                .map(|n| SessionRef::Id(SessionId(n)))
                .ok_or_else(|| bad_session(value));
        }
        let (harness, id) = value.split_once(':').ok_or_else(|| bad_session(value))?;
        if harness.chars().any(char::is_whitespace) {
            return Err(bad_session(value));
        }
        let harness = HarnessSlug::try_new(harness).map_err(|_| bad_session(value))?;
        if id.is_empty() || id.chars().any(char::is_control) {
            return Err(bad_session(value));
        }
        Ok(SessionRef::Harness(harness, id.to_owned()))
    }
}

fn bad_session(value: &str) -> BrotError {
    BrotError::new(
        ErrorCode::Usage,
        format!("invalid session '{value}': expected ses_<n> or <harness>:<id>"),
    )
    .with_hint(
        "built-in harnesses: claude-code, codex, opencode, muse, antigravity, borg1, pi, deepseek-harness, other",
    )
}

/// Who is calling, as resolved once per invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The calling session, if any.
    pub session: Option<SessionRef>,
    /// The trust level actions are recorded with.
    pub source: Source,
}

/// How the calling context was detected (P36 `Scope:` diagnostic header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionSource {
    /// Explicit `--session <id>` on the command line.
    SessionFlag,
    /// Ambient session environment variable (`BROT_SESSION`, `CLAUDE_CODE_SESSION_ID`, etc.).
    EnvVar(&'static str),
    /// `--as-human` at a terminal.
    AsHumanFlag,
    /// Interactive terminal with no session variable.
    Tty,
    /// The environment names several agent sessions and the caller named none.
    SeveralSessions,
    /// Neither a session nor a terminal.
    Unattributed,
}

impl DetectionSource {
    /// Concise human- and machine-readable label (`--session`, `CLAUDE_CODE_SESSION_ID`, `tty`, ...).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DetectionSource::SessionFlag => "--session",
            DetectionSource::EnvVar(name) => name,
            DetectionSource::AsHumanFlag => "--as-human",
            DetectionSource::Tty => "tty",
            DetectionSource::SeveralSessions => "several agent sessions",
            DetectionSource::Unattributed => "no session, no tty",
        }
    }
}

/// Full context resolution result including detection source and whether an
/// ambient agent session was present alongside an explicit `--session` flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedContext {
    /// The resolved caller (`session` + `source`).
    pub caller: Caller,
    /// Where the session or caller identity came from.
    pub via: DetectionSource,
    /// True when `--session` was explicitly provided on the CLI (as opposed to
    /// `BROT_SESSION` or harness env vars).
    pub explicit_session_flag: bool,
    /// True when an ambient harness env var or `BROT_SESSION` was present in
    /// the calling environment (even if overridden by `--session`).
    pub has_ambient_agent_env: bool,
    /// Whether stdin was a terminal.
    pub stdin_tty: bool,
}

impl ResolvedContext {
    /// Whether this invocation represents a human at a terminal targeting an
    /// explicit `--session <id>` (no ambient agent session env var, TTY stdin).
    #[must_use]
    pub const fn is_human_tty_session_target(&self) -> bool {
        self.explicit_session_flag && !self.has_ambient_agent_env && self.stdin_tty
    }
}

/// The raw inputs to [`resolve`]. Empty strings count as unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextInputs {
    /// `--session`.
    pub flag: Option<String>,
    /// `BROT_SESSION`.
    pub brot_session: Option<String>,
    /// The sessions the environment says may be calling: none, one, or several.
    pub harness_env: Vec<HarnessEnvEntry>,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// `--as-human`.
    pub as_human: bool,
    /// `--on-behalf-of <who>`.
    pub on_behalf_of: Option<String>,
}

fn set(v: Option<&String>) -> Option<&str> {
    v.map(String::as_str).filter(|s| !s.is_empty())
}

/// The shell assignment that names `session` (`<harness>:<id>`) as the
/// caller's own. Quoted when needed, because an ID can hold a space.
#[must_use]
pub fn session_assignment(session: &str) -> String {
    format!("BROT_SESSION={}", shell_words::quote(session))
}

/// The error for a caller that must name its own session, because the
/// environment names all of `found`.
///
/// The hint gives each value ready to paste. A harness slug cannot be guessed
/// from its variable name, and a wrong one would start a second session.
#[must_use]
pub fn several_sessions(found: &[HarnessEnvEntry]) -> BrotError {
    let choices: Vec<String> = found
        .iter()
        .map(|e| session_assignment(&format!("{}:{}", e.harness, e.session_id)))
        .collect();
    BrotError::new(
        ErrorCode::TrustRefused,
        "multiple harness sessions are present",
    )
    .with_hint(format!(
        "name this agent's own session, not the one that started it, for this command only: {}",
        choices.join(" or ")
    ))
}

/// Resolve the calling context.
///
/// Session order: `--session` → `BROT_SESSION` → the one non-empty entry in
/// [`ContextInputs::harness_env`]. Trust: `--as-human` (TTY only) gives `human`
/// with no session; a session gives `agent`, or `agent-requested` with
/// `--on-behalf-of user`; no session gives `human` with a TTY on stdin and
/// `unattributed` without one. Several entries and no named session give
/// `unattributed` with no session, also with a TTY: an agent is calling.
///
/// # Errors
/// - `BROT201` for a malformed session value, an `--on-behalf-of` other than
///   `user`, `--on-behalf-of` without a session, or both trust flags.
/// - `BROT402` for `--as-human` without a TTY on stdin, or `--on-behalf-of`
///   with several entries and no named session.
pub fn resolve(inputs: &ContextInputs) -> Result<Caller, BrotError> {
    resolve_detailed(inputs).map(|r| r.caller)
}

/// Resolve the calling context along with its [`DetectionSource`] and ambient
/// agent environment metadata (P36 `Scope:` header and `--session` enforcement).
///
/// # Errors
/// Same as [`resolve`].
pub fn resolve_detailed(inputs: &ContextInputs) -> Result<ResolvedContext, BrotError> {
    let mut calling = inputs
        .harness_env
        .iter()
        .filter(|entry| !entry.session_id.is_empty());
    let first_harness_env = calling.next();
    let has_several = calling.next().is_some();
    let has_ambient_agent_env =
        set(inputs.brot_session.as_ref()).is_some() || first_harness_env.is_some();
    let explicit_session_flag = set(inputs.flag.as_ref()).is_some();

    let (session, session_via) = if let Some(v) = set(inputs.flag.as_ref()) {
        (
            Some(SessionRef::parse(v)?),
            Some(DetectionSource::SessionFlag),
        )
    } else if let Some(v) = set(inputs.brot_session.as_ref()) {
        (
            Some(SessionRef::parse(v)?),
            Some(DetectionSource::EnvVar("BROT_SESSION")),
        )
    } else if has_several {
        (None, Some(DetectionSource::SeveralSessions))
    } else if let Some(entry) = first_harness_env {
        (
            Some(SessionRef::Harness(
                entry.harness.clone(),
                entry.session_id.clone(),
            )),
            Some(DetectionSource::EnvVar(entry.env_var)),
        )
    } else {
        (None, None)
    };

    if inputs.as_human && inputs.on_behalf_of.is_some() {
        return Err(BrotError::new(
            ErrorCode::Usage,
            "--as-human and --on-behalf-of cannot be used together",
        ));
    }
    if inputs.as_human {
        if !inputs.stdin_tty {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                "--as-human is accepted only with a terminal on stdin",
            ));
        }
        return Ok(ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env,
            stdin_tty: inputs.stdin_tty,
        });
    }
    if let Some(who) = &inputs.on_behalf_of {
        if who != "user" {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!("invalid --on-behalf-of '{who}': the only accepted value is 'user'"),
            ));
        }
        if session_via == Some(DetectionSource::SeveralSessions) {
            return Err(several_sessions(&inputs.harness_env));
        }
        if session.is_none() {
            return Err(BrotError::new(
                ErrorCode::Usage,
                "--on-behalf-of user needs a calling session",
            )
            .with_hint("set --session or BROT_SESSION"));
        }
        return Ok(ResolvedContext {
            caller: Caller {
                session,
                source: Source::AgentRequested,
            },
            via: session_via.unwrap_or(DetectionSource::SessionFlag),
            explicit_session_flag,
            has_ambient_agent_env,
            stdin_tty: inputs.stdin_tty,
        });
    }
    let (source, via) = match (&session, inputs.stdin_tty) {
        (Some(_), _) => (
            Source::Agent,
            session_via.unwrap_or(DetectionSource::SessionFlag),
        ),
        (None, _) if session_via == Some(DetectionSource::SeveralSessions) => {
            (Source::Unattributed, DetectionSource::SeveralSessions)
        }
        (None, true) => (Source::Human, DetectionSource::Tty),
        (None, false) => (Source::Unattributed, DetectionSource::Unattributed),
    };
    Ok(ResolvedContext {
        caller: Caller { session, source },
        via,
        explicit_session_flag,
        has_ambient_agent_env,
        stdin_tty: inputs.stdin_tty,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    fn h(harness: Harness, id: &str) -> Option<SessionRef> {
        Some(SessionRef::from_harness(harness, id))
    }

    fn env_entry(env_var: &'static str, harness: Harness, id: &str) -> HarnessEnvEntry {
        HarnessEnvEntry {
            env_var,
            harness: harness.slug(),
            session_id: id.to_owned(),
        }
    }

    /// P02-TS05: the resolution table (design §10.2, FR-HOOK-5).
    #[test]
    fn resolution_table() {
        let all = ContextInputs {
            flag: s("ses_4"),
            brot_session: s("codex:b"),
            harness_env: vec![
                env_entry("CLAUDE_CODE_SESSION_ID", Harness::ClaudeCode, "c"),
                env_entry("CODEX_THREAD_ID", Harness::Codex, "d"),
                env_entry("MUSE_SESSION_ID", Harness::Muse, "e"),
            ],
            ..ContextInputs::default()
        };
        let rows: Vec<(&str, ContextInputs, Option<SessionRef>, Source)> = vec![
            (
                "flag wins",
                all.clone(),
                Some(SessionRef::Id(SessionId(4))),
                Source::Agent,
            ),
            (
                "BROT_SESSION next",
                ContextInputs {
                    flag: None,
                    ..all.clone()
                },
                h(Harness::Codex, "b"),
                Source::Agent,
            ),
            (
                "several harness env entries: no session is picked",
                ContextInputs {
                    flag: None,
                    brot_session: None,
                    ..all.clone()
                },
                None,
                Source::Unattributed,
            ),
            (
                "several harness env entries at a TTY: not a human",
                ContextInputs {
                    flag: None,
                    brot_session: None,
                    stdin_tty: true,
                    ..all.clone()
                },
                None,
                Source::Unattributed,
            ),
            (
                "empty earlier harness env entry is skipped",
                ContextInputs {
                    harness_env: vec![
                        env_entry("CLAUDE_CODE_SESSION_ID", Harness::ClaudeCode, ""),
                        env_entry("CODEX_THREAD_ID", Harness::Codex, "d"),
                    ],
                    ..ContextInputs::default()
                },
                h(Harness::Codex, "d"),
                Source::Agent,
            ),
            (
                "open-ended future harness slug in --session",
                ContextInputs {
                    flag: s("acme-future:thread-9"),
                    ..ContextInputs::default()
                },
                Some(SessionRef::Harness(
                    HarnessSlug::try_new("acme-future").expect("valid slug"),
                    "thread-9".to_owned(),
                )),
                Source::Agent,
            ),
            (
                "open-ended future harness slug in harness_env",
                ContextInputs {
                    harness_env: vec![HarnessEnvEntry {
                        env_var: "ACME_SESSION_ID",
                        harness: HarnessSlug::try_new("acme-future").expect("valid slug"),
                        session_id: "s-42".to_owned(),
                    }],
                    ..ContextInputs::default()
                },
                Some(SessionRef::Harness(
                    HarnessSlug::try_new("acme-future").expect("valid slug"),
                    "s-42".to_owned(),
                )),
                Source::Agent,
            ),
            (
                "empty values are unset",
                ContextInputs {
                    flag: s(""),
                    brot_session: s(""),
                    harness_env: vec![env_entry("CODEX_THREAD_ID", Harness::Codex, "d")],
                    ..ContextInputs::default()
                },
                h(Harness::Codex, "d"),
                Source::Agent,
            ),
            (
                "no session, TTY: human",
                ContextInputs {
                    stdin_tty: true,
                    ..ContextInputs::default()
                },
                None,
                Source::Human,
            ),
            (
                "no session, no TTY: unattributed",
                ContextInputs::default(),
                None,
                Source::Unattributed,
            ),
            (
                "--as-human with a TTY drops the session",
                ContextInputs {
                    stdin_tty: true,
                    as_human: true,
                    ..all.clone()
                },
                None,
                Source::Human,
            ),
            (
                "--on-behalf-of user",
                ContextInputs {
                    on_behalf_of: s("user"),
                    ..all.clone()
                },
                Some(SessionRef::Id(SessionId(4))),
                Source::AgentRequested,
            ),
            (
                "a session with a TTY is still the agent",
                ContextInputs {
                    stdin_tty: true,
                    ..all
                },
                Some(SessionRef::Id(SessionId(4))),
                Source::Agent,
            ),
        ];
        for (name, inputs, session, source) in rows {
            assert_eq!(
                resolve(&inputs),
                Ok(Caller { session, source }),
                "row: {name}"
            );
        }
    }

    #[test]
    fn refusals() {
        let code = |i: ContextInputs| resolve(&i).map_err(|e| e.code);
        assert_eq!(
            code(ContextInputs {
                as_human: true,
                ..ContextInputs::default()
            }),
            Err(ErrorCode::TrustRefused)
        );
        assert_eq!(
            code(ContextInputs {
                on_behalf_of: s("user"),
                ..ContextInputs::default()
            }),
            Err(ErrorCode::Usage)
        );
        assert_eq!(
            code(ContextInputs {
                flag: s("ses_1"),
                on_behalf_of: s("bob"),
                ..ContextInputs::default()
            }),
            Err(ErrorCode::Usage)
        );
        for bad in [
            "nope",
            "ses_x",
            "ses_0",
            ":1",
            "bad slug:1",
            "codex:",
            "codex:bad\nid",
            "ses_+1",
        ] {
            assert_eq!(
                code(ContextInputs {
                    flag: s(bad),
                    ..ContextInputs::default()
                }),
                Err(ErrorCode::Usage),
                "{bad}"
            );
        }
    }

    #[test]
    fn resolve_detailed_tracks_detection_source_and_human_tty_session_target() {
        let human_flag = resolve_detailed(&ContextInputs {
            flag: s("ses_4"),
            stdin_tty: true,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(human_flag.via, DetectionSource::SessionFlag);
        assert!(human_flag.explicit_session_flag);
        assert!(!human_flag.has_ambient_agent_env);
        assert!(human_flag.is_human_tty_session_target());

        let agent_flag = resolve_detailed(&ContextInputs {
            flag: s("ses_4"),
            harness_env: vec![env_entry(
                "CLAUDE_CODE_SESSION_ID",
                Harness::ClaudeCode,
                "own",
            )],
            stdin_tty: true,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(agent_flag.via, DetectionSource::SessionFlag);
        assert!(agent_flag.explicit_session_flag);
        assert!(agent_flag.has_ambient_agent_env);
        assert!(!agent_flag.is_human_tty_session_target());

        let env_agent = resolve_detailed(&ContextInputs {
            harness_env: vec![env_entry(
                "CLAUDE_CODE_SESSION_ID",
                Harness::ClaudeCode,
                "abc",
            )],
            stdin_tty: false,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(
            env_agent.via,
            DetectionSource::EnvVar("CLAUDE_CODE_SESSION_ID")
        );
        assert!(!env_agent.explicit_session_flag);
        assert!(env_agent.has_ambient_agent_env);

        let several = ContextInputs {
            harness_env: vec![
                env_entry("CLAUDE_CODE_SESSION_ID", Harness::ClaudeCode, "abc"),
                env_entry("CODEX_THREAD_ID", Harness::Codex, "d"),
            ],
            stdin_tty: true,
            ..ContextInputs::default()
        };
        let unclear = resolve_detailed(&several).unwrap();
        assert_eq!(unclear.via, DetectionSource::SeveralSessions);
        assert!(unclear.has_ambient_agent_env);
        let named = resolve_detailed(&ContextInputs {
            flag: s("codex:d"),
            ..several.clone()
        })
        .unwrap();
        assert_eq!(named.via, DetectionSource::SessionFlag);
        assert!(!named.is_human_tty_session_target());
        let requested = resolve_detailed(&ContextInputs {
            on_behalf_of: s("user"),
            ..several
        });
        assert_eq!(
            requested.map_err(|e| e.code),
            Err(ErrorCode::TrustRefused),
            "naming the session is what is missing, not a session"
        );

        let human_tty = resolve_detailed(&ContextInputs {
            stdin_tty: true,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(human_tty.via, DetectionSource::Tty);
        assert_eq!(human_tty.caller.source, Source::Human);

        let unattr = resolve_detailed(&ContextInputs::default()).unwrap();
        assert_eq!(unattr.via, DetectionSource::Unattributed);
        assert_eq!(unattr.caller.source, Source::Unattributed);
    }
}
