//! Calling-context resolution (design §10.2; FR-HOOK-5, D-14).
//!
//! Pure: the front end gathers the inputs (flags, environment values, TTY
//! state) and this module decides the session and the trust level.

use crate::error::{BrotError, ErrorCode};
use crate::model::{Harness, SessionId, Source};

/// A reference to a session as a caller names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRef {
    /// `ses_<n>`: an existing brot session.
    Id(SessionId),
    /// `<harness>:<harness-session-id>`, or a harness variable.
    Harness(Harness, String),
}

impl SessionRef {
    /// Parse a `--session` / `BROT_SESSION` value: `ses_<n>` or
    /// `<harness>:<harness-session-id>`.
    ///
    /// # Errors
    /// `BROT201` when the value has neither form.
    pub fn parse(value: &str) -> Result<Self, BrotError> {
        if let Some(rest) = value.strip_prefix("ses_") {
            return rest
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && !rest.starts_with('+'))
                .map(|n| SessionRef::Id(SessionId(n)))
                .ok_or_else(|| bad_session(value));
        }
        let (harness, id) = value.split_once(':').ok_or_else(|| bad_session(value))?;
        let harness = harness.parse::<Harness>().map_err(|_| bad_session(value))?;
        if id.is_empty() {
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
        "harnesses: claude-code, codex, opencode, muse, antigravity, borg1, pi, deepseek-harness, other",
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
    /// `CLAUDE_CODE_SESSION_ID`.
    pub claude_code_session_id: Option<String>,
    /// `CODEX_THREAD_ID`.
    pub codex_thread_id: Option<String>,
    /// `MUSE_SESSION_ID`.
    pub muse_session_id: Option<String>,
    /// `OPENCODE_SESSION_ID`, which OpenCode 2.3.0 sets in the agent shell
    /// (captured, P04-TS01 D7).
    pub opencode_session_id: Option<String>,
    /// `ANTIGRAVITY_CONVERSATION_ID`, which Antigravity sets in the agent shell.
    pub antigravity_conversation_id: Option<String>,
    /// `BORG1_SESSION_ID`, which Borg One sets in the agent shell.
    pub borg1_session_id: Option<String>,
    /// `PI_SESSION_ID`, which Pi sets in the `bash` and `powershell` tool shells.
    pub pi_session_id: Option<String>,
    /// `DSH_SESSION_ID`, which DeepSeek Harness (`dsh`) sets in the agent shell.
    pub dsh_session_id: Option<String>,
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

/// Resolve the calling context.
///
/// Session order: `--session` → `BROT_SESSION` → `CLAUDE_CODE_SESSION_ID` →
/// `CODEX_THREAD_ID` → `MUSE_SESSION_ID` → `OPENCODE_SESSION_ID` →
/// `ANTIGRAVITY_CONVERSATION_ID` → `BORG1_SESSION_ID` → `PI_SESSION_ID` → `DSH_SESSION_ID`. Trust: `--as-human` (TTY only)
/// gives `human` with no session; a session gives `agent`, or
/// `agent-requested` with `--on-behalf-of user`; no session gives `human`
/// with a TTY on stdin and `unattributed` without one.
///
/// # Errors
/// - `BROT201` for a malformed session value, an `--on-behalf-of` other than
///   `user`, `--on-behalf-of` without a session, or both trust flags.
/// - `BROT402` for `--as-human` without a TTY on stdin.
pub fn resolve(inputs: &ContextInputs) -> Result<Caller, BrotError> {
    resolve_detailed(inputs).map(|r| r.caller)
}

/// Resolve the calling context along with its [`DetectionSource`] and ambient
/// agent environment metadata (P36 `Scope:` header and `--session` enforcement).
///
/// # Errors
/// Same as [`resolve`].
pub fn resolve_detailed(inputs: &ContextInputs) -> Result<ResolvedContext, BrotError> {
    let harness_vars: [(&'static str, Harness, &Option<String>); 8] = [
        (
            "CLAUDE_CODE_SESSION_ID",
            Harness::ClaudeCode,
            &inputs.claude_code_session_id,
        ),
        ("CODEX_THREAD_ID", Harness::Codex, &inputs.codex_thread_id),
        ("MUSE_SESSION_ID", Harness::Muse, &inputs.muse_session_id),
        (
            "OPENCODE_SESSION_ID",
            Harness::OpenCode,
            &inputs.opencode_session_id,
        ),
        (
            "ANTIGRAVITY_CONVERSATION_ID",
            Harness::Antigravity,
            &inputs.antigravity_conversation_id,
        ),
        ("BORG1_SESSION_ID", Harness::Borg1, &inputs.borg1_session_id),
        ("PI_SESSION_ID", Harness::Pi, &inputs.pi_session_id),
        (
            "DSH_SESSION_ID",
            Harness::DeepSeekHarness,
            &inputs.dsh_session_id,
        ),
    ];
    let has_ambient_agent_env = set(inputs.brot_session.as_ref()).is_some()
        || harness_vars
            .iter()
            .any(|(_, _, v)| set(v.as_ref()).is_some());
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
    } else if let Some((var_name, h, id)) = harness_vars
        .into_iter()
        .find_map(|(name, h, v)| set(v.as_ref()).map(|id| (name, h, id)))
    {
        (
            Some(SessionRef::Harness(h, id.to_owned())),
            Some(DetectionSource::EnvVar(var_name)),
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
        Some(SessionRef::Harness(harness, id.to_owned()))
    }

    /// P02-TS05: the resolution table (design §10.2, FR-HOOK-5).
    #[test]
    fn resolution_table() {
        let all = ContextInputs {
            flag: s("ses_4"),
            brot_session: s("codex:b"),
            claude_code_session_id: s("c"),
            codex_thread_id: s("d"),
            muse_session_id: s("e"),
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
                "Claude Code variable next",
                ContextInputs {
                    flag: None,
                    brot_session: None,
                    ..all.clone()
                },
                h(Harness::ClaudeCode, "c"),
                Source::Agent,
            ),
            (
                "Codex variable next",
                ContextInputs {
                    flag: None,
                    brot_session: None,
                    claude_code_session_id: None,
                    ..all.clone()
                },
                h(Harness::Codex, "d"),
                Source::Agent,
            ),
            (
                "Muse variable next",
                ContextInputs {
                    muse_session_id: s("e"),
                    opencode_session_id: s("f"),
                    ..ContextInputs::default()
                },
                h(Harness::Muse, "e"),
                Source::Agent,
            ),
            (
                "OpenCode variable next",
                ContextInputs {
                    opencode_session_id: s("ses_f"),
                    antigravity_conversation_id: s("agy-1"),
                    ..ContextInputs::default()
                },
                h(Harness::OpenCode, "ses_f"),
                Source::Agent,
            ),
            (
                "Antigravity variable next",
                ContextInputs {
                    antigravity_conversation_id: s("ec33ebf9-0cba-4100-8142-c61503f6c587"),
                    borg1_session_id: s("b1-1"),
                    pi_session_id: s("pi-1"),
                    dsh_session_id: s("session-dsh-1"),
                    ..ContextInputs::default()
                },
                h(Harness::Antigravity, "ec33ebf9-0cba-4100-8142-c61503f6c587"),
                Source::Agent,
            ),
            (
                "Borg One variable next",
                ContextInputs {
                    borg1_session_id: s("20261217-160000-abcdef12"),
                    pi_session_id: s("pi-1"),
                    dsh_session_id: s("session-dsh-1"),
                    ..ContextInputs::default()
                },
                h(Harness::Borg1, "20261217-160000-abcdef12"),
                Source::Agent,
            ),
            (
                "Pi variable next",
                ContextInputs {
                    pi_session_id: s("11111111-1111-4111-8111-111111111111"),
                    dsh_session_id: s("session-dsh-1"),
                    ..ContextInputs::default()
                },
                h(Harness::Pi, "11111111-1111-4111-8111-111111111111"),
                Source::Agent,
            ),
            (
                "DeepSeek Harness variable last",
                ContextInputs {
                    dsh_session_id: s("session-dsh-1"),
                    ..ContextInputs::default()
                },
                h(Harness::DeepSeekHarness, "session-dsh-1"),
                Source::Agent,
            ),
            (
                "empty values are unset",
                ContextInputs {
                    flag: s(""),
                    brot_session: s(""),
                    codex_thread_id: s("d"),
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
        for bad in ["nope", "ses_x", "ses_0", "claude:1", "codex:", "ses_+1"] {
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
        // Human at a TTY passing `--session ses_4` without agent env targets that session.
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

        // Agent (ambient CLAUDE_CODE_SESSION_ID) passing `--session ses_4` is NOT a human TTY target.
        let agent_flag = resolve_detailed(&ContextInputs {
            flag: s("ses_4"),
            claude_code_session_id: s("own"),
            stdin_tty: true,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(agent_flag.via, DetectionSource::SessionFlag);
        assert!(agent_flag.explicit_session_flag);
        assert!(agent_flag.has_ambient_agent_env);
        assert!(!agent_flag.is_human_tty_session_target());

        // Ambient env var alone reports the exact env var name.
        let env_agent = resolve_detailed(&ContextInputs {
            claude_code_session_id: s("abc"),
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

        // Plain human TTY without session flags.
        let human_tty = resolve_detailed(&ContextInputs {
            stdin_tty: true,
            ..ContextInputs::default()
        })
        .unwrap();
        assert_eq!(human_tty.via, DetectionSource::Tty);
        assert_eq!(human_tty.caller.source, Source::Human);

        // Unattributed non-TTY without session.
        let unattr = resolve_detailed(&ContextInputs::default()).unwrap();
        assert_eq!(unattr.via, DetectionSource::Unattributed);
        assert_eq!(unattr.caller.source, Source::Unattributed);
    }
}
