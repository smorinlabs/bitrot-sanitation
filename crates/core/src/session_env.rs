//! Which agent sessions the calling environment names (design §10.2).
//!
//! This follows "Finding the Current Session" of the Program Lineage Protocol,
//! revision 0.2 (`SPEC.md` §10.5 and §10.7 in
//! <https://github.com/smorinlabs/osc-7601-program-lineage>). An agent started
//! by another agent inherits the outer agent's variables, so the environment
//! can name several sessions, and nothing in it says which one is calling.

use crate::context::HarnessEnvEntry;
use crate::model::HarnessSlug;

/// The variables a program declares its own session in.
const DECLARED_APP: &str = "PROGRAM_LINEAGE_APP";
const DECLARED_ID: &str = "PROGRAM_LINEAGE_ID";
/// The prefix every variable of the protocol shares.
const DECLARED_PREFIX: &str = "PROGRAM_LINEAGE_";

/// Goose's session variable has a name any program may use, so it counts only
/// while [`GOOSE_MARKER`] is exactly `1`.
const GOOSE_SESSION: &str = "AGENT_SESSION_ID";
const GOOSE_MARKER: &str = "GOOSE_TERMINAL";

/// An agent that exports its session ID to the commands it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownAgent {
    /// The harness slug its sessions are stored under (`sessions.harness`).
    pub slug: &'static str,
    /// The variable that holds its session ID.
    pub env_var: &'static str,
}

const fn agent(slug: &'static str, env_var: &'static str) -> KnownAgent {
    KnownAgent { slug, env_var }
}

/// Every agent whose session variable `brot` reads, in the protocol's order.
///
/// This is wider than [`crate::harness_spec::HARNESS_SPECS`], which lists the
/// agents `brot` also has hooks for.
pub const KNOWN_AGENTS: &[KnownAgent] = &[
    agent("claude-code", "CLAUDE_CODE_SESSION_ID"),
    agent("codex", "CODEX_THREAD_ID"),
    agent("opencode", "OPENCODE_SESSION_ID"),
    agent("muse", "MUSE_SESSION_ID"),
    agent("pi", "PI_SESSION_ID"),
    agent("antigravity", "ANTIGRAVITY_CONVERSATION_ID"),
    agent("borg1", "BORG1_SESSION_ID"),
    agent("deepseek-harness", "DSH_SESSION_ID"),
    agent("goose", GOOSE_SESSION),
    agent("cursor", "CURSOR_CONVERSATION_ID"),
    agent("github-copilot", "COPILOT_AGENT_SESSION_ID"),
    agent("grok-build", "GROK_SESSION_ID"),
    agent("kimi-code", "KIMI_CODE_SESSION_ID"),
    agent("qwen-code", "QWEN_CODE_SESSION_ID"),
    agent("hermes-agent", "HERMES_SESSION_ID"),
    agent("kiro", "KIRO_SESSION_ID"),
    agent("amp", "AMP_CURRENT_THREAD_ID"),
    agent("droid", "FACTORY_SESSION_ID"),
];

/// Whether the environment read by `var` belongs to a Goose terminal.
#[must_use]
pub fn in_goose(var: impl Fn(&str) -> Option<String>) -> bool {
    var(GOOSE_MARKER).as_deref() == Some("1")
}

/// The agent sessions that may be calling: none, one, or several.
///
/// A program that follows the protocol declares its session. An agent variable
/// with a different value then belongs to an agent started later that does not
/// follow it, so that agent is the one calling. With several such agents the
/// order is unknown, and all of them are returned.
///
/// A declared program that is not a known agent, such as an editor, counts
/// only without a terminal on stdin: at a terminal, a person is typing.
#[must_use]
pub fn calling_sessions(
    var: impl Fn(&str) -> Option<String>,
    stdin_tty: bool,
) -> Vec<HarnessEnvEntry> {
    let in_goose = in_goose(&var);
    let mut agents: Vec<HarnessEnvEntry> = Vec::new();
    for known in KNOWN_AGENTS {
        if known.env_var == GOOSE_SESSION && !in_goose {
            continue;
        }
        if let Some(id) = var(known.env_var).filter(|v| !v.is_empty())
            && let Ok(harness) = HarnessSlug::try_new(known.slug)
        {
            agents.push(HarnessEnvEntry {
                env_var: known.env_var,
                harness,
                session_id: id,
            });
        }
    }

    let declared = declared_session(&var);
    let mut current: Vec<HarnessEnvEntry> = Vec::new();
    for entry in &agents {
        let is_declared = declared
            .as_ref()
            .is_some_and(|d| d.session_id == entry.session_id);
        // One ID in two variables is one session.
        let is_repeat = current.iter().any(|c| c.session_id == entry.session_id);
        if !is_declared && !is_repeat {
            current.push(entry.clone());
        }
    }
    if !current.is_empty() {
        return current;
    }

    let Some(declared) = declared else {
        return current;
    };
    let same_id = || {
        agents
            .iter()
            .filter(|a| a.session_id == declared.session_id)
    };
    let is_known = KNOWN_AGENTS
        .iter()
        .any(|k| k.slug == declared.harness.as_str());
    // The agent's own variable names the harness its hooks register.
    let own = if is_known {
        same_id().find(|a| a.harness == declared.harness)
    } else {
        same_id().next()
    };
    match own {
        Some(entry) => vec![entry.clone()],
        None if is_known || !stdin_tty => vec![declared],
        None => Vec::new(),
    }
}

/// The session declared in `PROGRAM_LINEAGE_APP` and `PROGRAM_LINEAGE_ID`,
/// when both are valid.
fn declared_session(var: impl Fn(&str) -> Option<String>) -> Option<HarnessEnvEntry> {
    let app = var(DECLARED_APP).filter(|v| is_token(v, 32))?;
    let id = var(DECLARED_ID).filter(|v| is_token(v, 128))?;
    Some(HarnessEnvEntry {
        env_var: DECLARED_ID,
        harness: HarnessSlug::try_new(&app).ok()?,
        session_id: id,
    })
}

/// The protocol's grammar for app names and session IDs.
fn is_token(value: &str, max_len: usize) -> bool {
    (1..=max_len).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

/// Whether the variable `name` can name a calling session, so that `brot`
/// must remove it before it starts a background child for another session.
///
/// Goose's variable counts only inside Goose. Elsewhere it may belong to any
/// program, and `brot` leaves it alone.
#[must_use]
pub fn names_calling_session(name: &str, in_goose: bool) -> bool {
    name == "BROT_SESSION"
        || name.starts_with(DECLARED_PREFIX)
        || KNOWN_AGENTS
            .iter()
            .any(|k| k.env_var == name && (in_goose || name != GOOSE_SESSION))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::Value;

    use super::*;
    use crate::harness_spec::HARNESS_SPECS;

    /// `harness:id` of each session found, and the variable it came from.
    fn found(env: &[(&str, &str)], stdin_tty: bool) -> Vec<(String, &'static str)> {
        let env: BTreeMap<&str, &str> = env.iter().copied().collect();
        calling_sessions(|k| env.get(k).map(|v| (*v).to_owned()), stdin_tty)
            .into_iter()
            .map(|e| (format!("{}:{}", e.harness, e.session_id), e.env_var))
            .collect()
    }

    fn one(session: &str, env_var: &'static str) -> Vec<(String, &'static str)> {
        vec![(session.to_owned(), env_var)]
    }

    #[test]
    fn the_published_protocol_cases_hold() {
        let doc: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/lineage-current-session.json"
        ))
        .expect("fixture");
        let cases = doc["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 11);
        for case in cases {
            let env: Vec<(&str, &str)> = case["env"]
                .as_object()
                .expect("env")
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().expect("value")))
                .collect();
            let expected: Vec<String> = case["expected"]
                .as_array()
                .expect("expected")
                .iter()
                .map(|s| {
                    format!(
                        "{}:{}",
                        s["app"].as_str().expect("app"),
                        s["id"].as_str().expect("id")
                    )
                })
                .collect();
            let got: Vec<String> = found(&env, false).into_iter().map(|(s, _)| s).collect();
            assert_eq!(got, expected, "case {}", case["name"]);
        }
    }

    #[test]
    fn every_built_in_harness_is_a_known_agent_under_its_own_slug() {
        for spec in HARNESS_SPECS {
            assert!(
                KNOWN_AGENTS.contains(&KnownAgent {
                    slug: spec.slug,
                    env_var: spec.session_env_var,
                }),
                "{} is missing from KNOWN_AGENTS",
                spec.slug
            );
        }
    }

    /// `brot` keys a session by harness and ID, the protocol by ID alone. An
    /// older launcher that declares `claude:c1` must not create a second row
    /// beside the `claude-code:c1` that the hooks register.
    #[test]
    fn an_agents_own_variable_decides_the_harness_of_a_declared_session() {
        let env = [
            ("PROGRAM_LINEAGE_APP", "claude"),
            ("PROGRAM_LINEAGE_ID", "c1"),
            ("CLAUDE_CODE_SESSION_ID", "c1"),
        ];
        assert_eq!(
            found(&env, false),
            one("claude-code:c1", "CLAUDE_CODE_SESSION_ID")
        );
        assert_eq!(
            found(&env, true),
            one("claude-code:c1", "CLAUDE_CODE_SESSION_ID")
        );
    }

    /// A person typing in a shell that an editor opened is still a person.
    #[test]
    fn a_declared_program_that_is_no_agent_counts_only_without_a_terminal() {
        let editor = [
            ("PROGRAM_LINEAGE_APP", "nvim"),
            ("PROGRAM_LINEAGE_ID", "n1"),
        ];
        assert_eq!(found(&editor, false), one("nvim:n1", "PROGRAM_LINEAGE_ID"));
        assert_eq!(found(&editor, true), []);

        let agent = [
            ("PROGRAM_LINEAGE_APP", "codex"),
            ("PROGRAM_LINEAGE_ID", "x1"),
        ];
        assert_eq!(found(&agent, true), one("codex:x1", "PROGRAM_LINEAGE_ID"));
    }

    #[test]
    fn a_declared_session_needs_a_valid_app_and_id() {
        let (long_app, long_id) = ("a".repeat(33), "i".repeat(129));
        for (app, id) in [
            ("", "c1"),
            ("codex", ""),
            ("two words", "c1"),
            ("codex", "c:1"),
            (long_app.as_str(), "c1"),
            ("codex", long_id.as_str()),
        ] {
            let env = [("PROGRAM_LINEAGE_APP", app), ("PROGRAM_LINEAGE_ID", id)];
            assert_eq!(found(&env, false), [], "{app}:{id}");
        }
        assert_eq!(found(&[("PROGRAM_LINEAGE_ID", "c1")], false), []);
        assert_eq!(found(&[("PROGRAM_LINEAGE_APP", "codex")], false), []);
    }

    /// An agent's own variable counts even with an unexpected value: ignoring
    /// it at a terminal would record the agent as `human`.
    #[test]
    fn an_agent_variable_counts_whatever_its_value_unless_empty() {
        assert_eq!(
            found(&[("CODEX_THREAD_ID", "odd value")], true),
            one("codex:odd value", "CODEX_THREAD_ID")
        );
        assert_eq!(found(&[("CODEX_THREAD_ID", "")], true), []);
    }

    #[test]
    fn background_children_drop_every_variable_that_can_name_a_session() {
        for agent in KNOWN_AGENTS {
            assert!(names_calling_session(agent.env_var, true), "{agent:?}");
        }
        for name in [
            "BROT_SESSION",
            "PROGRAM_LINEAGE_APP",
            "PROGRAM_LINEAGE_ID",
            "PROGRAM_LINEAGE_ANCESTORS",
        ] {
            assert!(names_calling_session(name, false), "{name}");
        }
        // Outside Goose, AGENT_SESSION_ID may belong to any program.
        assert!(!names_calling_session("AGENT_SESSION_ID", false));
        for name in ["PATH", "GOOSE_TERMINAL", "LINEAGE_BUILD", "BROT_DB"] {
            assert!(!names_calling_session(name, true), "{name}");
        }
    }
}
