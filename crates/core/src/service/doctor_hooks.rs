//! `doctor`'s per-harness sections (design §8.3, §10.5; FR-HOOK-5a, 9, 17):
//! whether the brot hook is declared and trusted, the last event seen, and
//! whether explicit calls from the agent's shell are attributed.
//!
//! Both sections are machine-wide, whatever the scope flags. They read the
//! harness configuration through [`HarnessConfigPort`] and two narrow store
//! reads; they write nothing, and `--fix` changes nothing in them, because
//! brot never writes harness configuration (FR-HOOK-17).

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;

use crate::error::BrotError;
use crate::harness_config::{ConsentBlockCause, Declaration, HookConfig, HookSource, Trust};
use crate::model::{Harness, HookOutcome, format_ts};
use crate::ports::HarnessConfigPort;
use crate::store::{HookEventStats, RegistrationStats, StoreRead};

/// "Firing" means a `hook_events` row within this window (design §10.5).
/// Recent errors are counted over the same window.
pub const FIRING_WINDOW: SignedDuration = SignedDuration::from_hours(24);

/// "Recent" for the attribution check (FR-HOOK-5a): explicit registrations
/// are rarer than hook events, so the window is a week.
pub const ATTRIBUTION_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 7);

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
const fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Printed, in both sections, when a scope flag was given.
pub const MACHINE_WIDE_NOTE: &str =
    "machine-wide: --object, --type, --session and --all do not apply to this section";

/// Where the hook declarations are documented.
const CONTRACT: &str = "docs/hook-contract.md";

/// The last `hook_events` row of a harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastEvent {
    /// When the hook process received it.
    pub at: String,
    /// The event name, as the harness passed it.
    pub event: String,
    /// What happened.
    pub outcome: HookOutcome,
}

/// One harness's hook check (FR-HOOK-9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessHooks {
    /// The harness.
    pub harness: Harness,
    /// Whether a brot hook is declared in the files brot reads.
    pub declaration: Declaration,
    /// Why, when not `declared`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declaration_reason: Option<String>,
    /// Consent across its declarations; absent when none is declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
    /// Every declaration found.
    pub sources: Vec<HookSource>,
    /// The fixed configuration files read, or tried.
    pub read: Vec<String>,
    /// Plugin files read besides, counted, not named.
    #[serde(skip_serializing_if = "is_zero")]
    pub plugin_files_read: usize,
    /// The settings file that turns every hook off, when one does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_disabled: Option<String>,
    /// The newest event from this harness, however old.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event: Option<LastEvent>,
    /// Events in the firing window.
    pub events: usize,
    /// Of those, events that ended in `error`.
    pub errors: usize,
    /// Whether any event arrived in the firing window.
    pub firing: bool,
    /// The plugin version of the newest event that carried one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_version: Option<String>,
    /// What the user can do; brot changes nothing here.
    pub advice: Vec<String>,
}

/// The hooks section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HooksSection {
    /// The firing window, for example `24h`.
    pub window: String,
    /// Events counted since this time.
    pub since: String,
    /// Present when a scope flag was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_note: Option<&'static str>,
    /// Present when there is no database to count events in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events_note: Option<&'static str>,
    /// One entry per harness, in a fixed order.
    pub harnesses: Vec<HarnessHooks>,
}

/// The attribution verdict for one harness (FR-HOOK-5a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attribution {
    /// At least one explicit registration resolved to this harness's session.
    Working,
    /// The harness sent hook events and none of the explicit registrations
    /// resolved to it, while some arrived `unattributed`.
    Suspect,
    /// The harness sent hook events, and no explicit registration arrived
    /// at all.
    NoData,
    /// The harness sent no hook event in the window.
    NoHookEvents,
    /// The harness sent hook events and none of the explicit registrations
    /// resolved to it, while some arrived `unattributed`, and other
    /// harnesses sent hook events too: the unattributed ones cannot be
    /// tied to this harness.
    Unclear,
}

/// One harness's attribution check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessAttribution {
    /// The harness.
    pub harness: Harness,
    /// Its hook events in the window.
    pub hook_events: usize,
    /// Explicit registrations (`agent`, `agent-requested`) that resolved to
    /// one of its sessions in the window.
    pub resolved: usize,
    /// The verdict.
    pub verdict: Attribution,
    /// What a `suspect` verdict means and what to check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meaning: Option<String>,
}

/// The attribution section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttributionSection {
    /// The window, for example `7d`.
    pub window: String,
    /// Registrations counted since this time.
    pub since: String,
    /// Present when a scope flag was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_note: Option<&'static str>,
    /// Registrations with no session resolved, from any caller.
    pub unattributed: usize,
    /// Why they are not split by harness.
    pub note: &'static str,
    /// When any arrived: the possible causes, neutrally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unattributed_causes: Option<String>,
    /// One entry per harness, in a fixed order.
    pub harnesses: Vec<HarnessAttribution>,
}

/// Why unattributed registrations are not split by harness.
pub const UNATTRIBUTED_NOTE: &str =
    "an unattributed registration names no session, so it cannot be assigned to a harness";

/// The possible causes of unattributed registrations, machine-wide.
fn unattributed_causes() -> String {
    let vars: Vec<&str> = Harness::KNOWN
        .iter()
        .filter_map(|h| h.session_env_var())
        .collect();
    format!(
        "an agent shell may not pass its session to brot ({}, or the BROT_SESSION=opencode:<id> prefix), or brot ran with no terminal outside any agent (a script, a cron job, a pipe)",
        vars.join(", ")
    )
}

/// What the facade reads for the sections: the harness configuration.
/// Gathered before any transaction.
pub(super) fn gather(port: &dyn HarnessConfigPort) -> Vec<(Harness, HookConfig)> {
    Harness::KNOWN
        .iter()
        .map(|&h| (h, port.hook_config(h)))
        .collect()
}

fn window_label(d: SignedDuration) -> String {
    let hours = d.as_hours();
    if hours % 24 == 0 && hours >= 48 {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    }
}

fn since(now: Timestamp, window: SignedDuration) -> String {
    format_ts(now.checked_sub(window).unwrap_or(Timestamp::MIN))
}

/// Fallback consent advice when a declaration carries no structured
/// [`ConsentBlockCause`] (for example synthetic unit fixtures).
fn default_consent_advice(h: Harness, plugin: Option<&str>) -> String {
    let p = plugin.unwrap_or("<plugin>");
    match h {
        Harness::ClaudeCode => {
            format!("enable the plugin in Claude Code: /plugin, then enable {p}")
        }
        Harness::Codex => "trust the hook in Codex: run /hooks in a Codex session".to_owned(),
        Harness::Muse => format!("approve the plugin's hooks: muse plugins approve {p}"),
        Harness::OpenCode => match plugin {
            Some(p) => format!(
                "enable the plugin in OpenCode: remove the \"-{p}\" entry from opencode.json / opencode.jsonc"
            ),
            None => format!(
                "enable the plugin in OpenCode: remove its disabled \"-…\" entry from opencode.json / opencode.jsonc; see {CONTRACT}"
            ),
        },
        Harness::Antigravity => match plugin {
            Some(p) => format!("enable the plugin in Antigravity: agy plugin enable {p}"),
            None => format!(
                "enable the hook in Antigravity's hooks.json (remove \"enabled\": false); see {CONTRACT}"
            ),
        },
        Harness::Borg1 => format!(
            "trust the repository in Borg One (~/.borg1/trust.toml) or declare hooks in ~/.borg1/config.toml; see {CONTRACT} §2"
        ),
        Harness::Pi => {
            "trust the project in Pi (run pi in the project directory and choose Trust, or install the trusted brot companion extension globally under ~/.pi/agent/extensions/)".to_owned()
        }
        Harness::DeepSeekHarness => format!(
            "enable the brot plugin in DeepSeek Harness's cordis.patch.yml (remove disabled: true); see {CONTRACT}"
        ),
        Harness::Other => format!("see {CONTRACT}"),
    }
}

/// Actionable advice line for one `(Harness, ConsentBlockCause)` pair.
fn advice_for_cause(h: Harness, cause: &ConsentBlockCause, plugin: Option<&str>) -> String {
    let p = plugin.unwrap_or("<plugin>");
    match (h, cause) {
        (Harness::ClaudeCode, ConsentBlockCause::PluginDisabled) => {
            format!("enable the plugin in Claude Code: /plugin, then enable {p}")
        }
        (Harness::Codex, ConsentBlockCause::PluginDisabled) => format!(
            "enable the plugin in Codex's config.toml ([plugins] enabled = true); see {CONTRACT} §2"
        ),
        (Harness::Codex, ConsentBlockCause::HookUntrusted) => {
            "trust the hook in Codex: run /hooks in a Codex session".to_owned()
        }
        (
            Harness::Muse,
            ConsentBlockCause::PluginDisabled | ConsentBlockCause::PluginHookUnapproved,
        ) => format!("approve the plugin's hooks: muse plugins approve {p}"),
        (Harness::OpenCode, ConsentBlockCause::PluginDisabled) => match plugin {
            Some(p) => format!(
                "enable the plugin in OpenCode: remove the \"-{p}\" entry from opencode.json / opencode.jsonc"
            ),
            None => format!(
                "enable the plugin in OpenCode: remove its disabled \"-…\" entry from opencode.json / opencode.jsonc; see {CONTRACT}"
            ),
        },
        (Harness::Antigravity, ConsentBlockCause::PluginDisabled) => {
            format!("enable the plugin in Antigravity: agy plugin enable {p}")
        }
        (Harness::Antigravity, ConsentBlockCause::HookGroupDisabled) => format!(
            "enable the hook in Antigravity's hooks.json (remove \"enabled\": false); see {CONTRACT}"
        ),
        (Harness::Borg1, ConsentBlockCause::MissingClaudeFormat) => format!(
            "set format = \"claude\" on each brot hook in Borg One's config.toml; see {CONTRACT} §2"
        ),
        (Harness::Borg1, ConsentBlockCause::ProjectUntrusted) => format!(
            "trust the repository in Borg One (~/.borg1/trust.toml) or declare hooks in ~/.borg1/config.toml; see {CONTRACT} §2"
        ),
        (Harness::Pi, ConsentBlockCause::PluginDisabled) => {
            format!("enable the brot extension in Pi's settings.json; see {CONTRACT}")
        }
        (Harness::Pi, ConsentBlockCause::ProjectTrustNever) => {
            "Pi's defaultProjectTrust is \"never\"; change defaultProjectTrust in Pi's settings.json or install the trusted brot companion extension globally under ~/.pi/agent/extensions/ (see docs/setup.md)".to_owned()
        }
        (Harness::Pi, ConsentBlockCause::ProjectUntrusted) => {
            "trust the project in Pi (run pi in the project directory and choose Trust, or install the trusted brot companion extension globally under ~/.pi/agent/extensions/)".to_owned()
        }
        (Harness::DeepSeekHarness, ConsentBlockCause::PluginDisabled) => format!(
            "enable the brot plugin in DeepSeek Harness's cordis.patch.yml (remove disabled: true); see {CONTRACT}"
        ),
        (Harness::DeepSeekHarness, ConsentBlockCause::DisabledInPatchFile(path)) => format!(
            "enable the brot plugin in {path} (remove disabled: true); see {CONTRACT}"
        ),
        // Exhaustive over both `Harness` and `ConsentBlockCause` so adding a
        // new variant of either forces an explicit arm here.
        (
            Harness::ClaudeCode
            | Harness::Codex
            | Harness::Muse
            | Harness::OpenCode
            | Harness::Antigravity
            | Harness::Borg1
            | Harness::Pi
            | Harness::DeepSeekHarness
            | Harness::Other,
            ConsentBlockCause::PluginDisabled
            | ConsentBlockCause::DisabledInPatchFile(_)
            | ConsentBlockCause::HookUntrusted
            | ConsentBlockCause::PluginHookUnapproved
            | ConsentBlockCause::HookGroupDisabled
            | ConsentBlockCause::MissingClaudeFormat
            | ConsentBlockCause::ProjectUntrusted
            | ConsentBlockCause::ProjectTrustNever,
        ) => default_consent_advice(h, plugin),
    }
}

/// How to give consent, per harness. Returns one advice line per distinct
/// blocked cause so mixed causes (for example, an untrusted Borg One project
/// config missing `format = "claude"`, or a disabled global Pi extension
/// alongside an untrusted project Pi extension) all keep actionable advice.
fn consent_advice(h: Harness, sources: &[HookSource]) -> Vec<String> {
    let mut lines = Vec::new();
    for s in sources {
        for cause in &s.block_causes {
            let line = advice_for_cause(h, cause, s.plugin.as_deref());
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    if lines.is_empty() {
        let plugin = sources.iter().find_map(|s| s.plugin.as_deref());
        lines.push(default_consent_advice(h, plugin));
    }
    lines
}

/// The advice for a declared harness on a machine with no database: there
/// are no events to measure, so no event-derived advice (final review W3).
const NO_DATABASE_ADVICE: &str =
    "run 'brot doctor --fix' first; hooks record nothing until the database exists";

fn advice(
    h: Harness,
    config: &HookConfig,
    trust: Option<Trust>,
    events: usize,
    errors: usize,
    measured: bool,
) -> Vec<String> {
    let name = h.display_name();
    let mut out = Vec::new();
    match (config.declaration, trust) {
        (Declaration::NotDeclared, _) if events > 0 => out.push(format!(
            "events arrive, so a brot hook is declared somewhere brot does not read (for example project settings or managed hooks); see {CONTRACT} §8"
        )),
        (Declaration::NotDeclared, _) => out.push(format!(
            "install the brot plugin for {name}, which declares the hooks ({CONTRACT} §2); brot never writes {name}'s configuration"
        )),
        (Declaration::Unknown, _) => out.push(format!(
            "check {name}'s configuration by hand against {CONTRACT} §2; brot did not change it"
        )),
        (Declaration::Declared, _) => {
            if let Some(path) = &config.hooks_disabled {
                out.push(format!(
                    "disableAllHooks is true in {path}, so no brot hook runs; remove that setting to let them run"
                ));
            }
            // Every declaration that will not run keeps its advice, whatever
            // the others say (review G1).
            let blocked: Vec<HookSource> = config
                .sources
                .iter()
                .filter(|s| matches!(s.trust, Trust::NotTrusted | Trust::PartlyTrusted))
                .cloned()
                .collect();
            if !blocked.is_empty() {
                out.extend(consent_advice(h, &blocked));
            } else if trust == Some(Trust::Unknown) && events == 0 {
                for line in consent_advice(h, &config.sources) {
                    out.push(format!("if no event arrives, {line}"));
                }
            }
        }
    }
    if config.declaration == Declaration::Declared && !measured {
        out.push(NO_DATABASE_ADVICE.to_owned());
    } else if config.declaration == Declaration::Declared && events == 0 {
        out.push(format!(
            "no event in the last {}; start a new {name} session to check that the hook fires",
            window_label(FIRING_WINDOW)
        ));
    }
    if errors > 0 {
        out.push(format!(
            "{errors} event{} in the last {} ended in error; see hook.log in brot's state directory",
            if errors == 1 { "" } else { "s" },
            window_label(FIRING_WINDOW)
        ));
    }
    out
}

/// What a `suspect` verdict means (design §10.2).
fn suspect_meaning(h: Harness) -> String {
    let base = "explicit brot calls from the agent's shell arrive unattributed";
    let spec = h.spec();
    match (spec.session_env_var, spec.suspect_hint_extra) {
        (Some(var), Some(extra)) => format!("{base}: {var} may not reach the shell{extra}"),
        (Some(var), None) => format!("{base}: {var} may not reach the shell"),
        (None, _) => base.to_owned(),
    }
}

/// The hooks section from the gathered configuration and the firing-window
/// event counts. `events_note` says why there are no counts, when there is
/// no store to count in.
fn hooks_section(
    configs: &[(Harness, HookConfig)],
    firing: &[HookEventStats],
    now: Timestamp,
    scoped: bool,
    events_note: Option<&'static str>,
) -> HooksSection {
    let scope_note = scoped.then_some(MACHINE_WIDE_NOTE);
    let firing_since = since(now, FIRING_WINDOW);
    let stats = |all: &[HookEventStats], h: Harness| all.iter().find(|s| s.harness == h).cloned();
    let harnesses = configs
        .iter()
        .map(|(h, config)| {
            let (h, config) = (*h, config.clone());
            let s = stats(firing, h);
            let (events, errors) = s.as_ref().map_or((0, 0), |s| (s.events, s.errors));
            let trust = config.trust();
            HarnessHooks {
                harness: h,
                declaration: config.declaration,
                declaration_reason: config.reason.clone(),
                trust,
                advice: advice(h, &config, trust, events, errors, events_note.is_none()),
                sources: config.sources,
                read: config.read,
                plugin_files_read: config.plugin_files_read,
                hooks_disabled: config.hooks_disabled.clone(),
                last_event: s.as_ref().map(|s| LastEvent {
                    at: s.last.received_at.clone(),
                    event: s.last.event.clone(),
                    outcome: s.last.outcome,
                }),
                events,
                errors,
                firing: events > 0,
                plugin_version: s.and_then(|s| s.plugin_version),
            }
        })
        .collect();
    HooksSection {
        window: window_label(FIRING_WINDOW),
        since: firing_since,
        scope_note,
        events_note,
        harnesses,
    }
}

/// The hooks section for a machine with no database yet: the harness
/// configuration needs no store, so only the event counts are missing.
#[must_use]
pub fn hooks_without_store(
    port: &dyn HarnessConfigPort,
    now: Timestamp,
    scoped: bool,
) -> HooksSection {
    hooks_section(&gather(port), &[], now, scoped, Some(NO_EVENTS_YET))
}

/// Why a section built without a store has no event counts.
const NO_EVENTS_YET: &str = "no events recorded yet";

/// Both sections from the gathered configuration and the store.
///
/// # Errors
/// Storage failure.
pub(super) fn sections(
    r: &dyn StoreRead,
    configs: &[(Harness, HookConfig)],
    now: Timestamp,
    scoped: bool,
) -> Result<(HooksSection, AttributionSection), BrotError> {
    let firing = r.hook_event_stats(&since(now, FIRING_WINDOW))?;
    let hooks = hooks_section(configs, &firing, now, scoped, None);
    let attribution_since = since(now, ATTRIBUTION_WINDOW);
    let scope_note = scoped.then_some(MACHINE_WIDE_NOTE);
    let weekly = r.hook_event_stats(&attribution_since)?;
    let registrations = r.registration_stats(&attribution_since)?;
    let attribution = AttributionSection {
        window: window_label(ATTRIBUTION_WINDOW),
        since: attribution_since,
        scope_note,
        unattributed: registrations.unattributed,
        note: UNATTRIBUTED_NOTE,
        unattributed_causes: (registrations.unattributed > 0).then(unattributed_causes),
        harnesses: Harness::KNOWN
            .iter()
            .map(|&h| attribution_for(h, &weekly, &registrations))
            .collect(),
    };
    Ok((hooks, attribution))
}

fn attribution_for(
    h: Harness,
    weekly: &[HookEventStats],
    registrations: &RegistrationStats,
) -> HarnessAttribution {
    // Only a harness that alone sent hook events in the window can be
    // blamed for unattributed registrations (review G5).
    let sole = weekly.iter().filter(|s| s.events > 0).count() == 1;
    let hook_events = weekly
        .iter()
        .find(|s| s.harness == h)
        .map_or(0, |s| s.events);
    let resolved = registrations
        .resolved
        .iter()
        .find(|(k, _)| *k == h)
        .map_or(0, |(_, n)| *n);
    let verdict = match (hook_events, resolved, registrations.unattributed) {
        (0, 0, _) => Attribution::NoHookEvents,
        (_, 1.., _) => Attribution::Working,
        (_, 0, 1..) if sole => Attribution::Suspect,
        (_, 0, 1..) => Attribution::Unclear,
        (_, 0, 0) => Attribution::NoData,
    };
    HarnessAttribution {
        harness: h,
        hook_events,
        resolved,
        verdict,
        meaning: (verdict == Attribution::Suspect).then(|| suspect_meaning(h)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeHarnessConfig;
    use crate::model::{HookEventRow, NewObject, Source, StartSource, Status};
    use crate::store::{InMemoryStore, read, write};

    /// 2026-11-14T12:00:00Z.
    fn now() -> Timestamp {
        "2026-11-14T12:00:00Z".parse().expect("timestamp")
    }

    fn source(plugin: &str, trust: Trust) -> HookSource {
        let path = format!("/cfg/{plugin}/hooks.json");
        HookSource {
            raw_path: std::path::PathBuf::from(&path),
            scope: crate::harness_config::SourceScope::User,
            path,
            plugin: Some(plugin.to_owned()),
            version: Some("0.4.0".to_owned()),
            events: vec!["session-start".to_owned(), "post-tool-use".to_owned()],
            trust,
            trust_reason: "test".to_owned(),
            block_causes: Vec::new(),
        }
    }

    fn declared(trust: Trust) -> HookConfig {
        HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: vec![source("brot", trust)],
            read: vec!["/cfg/settings.json".to_owned()],
            plugin_files_read: 0,
            hooks_disabled: None,
        }
    }

    fn event(h: Harness, name: &str, outcome: HookOutcome, at: &str) -> HookEventRow {
        HookEventRow {
            id: None,
            session_id: None,
            harness: h,
            event: name.to_owned(),
            outcome,
            plugin_version: Some("0.4.0".to_owned()),
            received_at: at.to_owned(),
            delivery_key: None,
        }
    }

    fn run(
        store: &InMemoryStore,
        port: &FakeHarnessConfig,
        scoped: bool,
    ) -> (HooksSection, AttributionSection) {
        read(store, |r| sections(r, &gather(port), now(), scoped)).expect("sections")
    }

    fn entry(s: &HooksSection, h: Harness) -> &HarnessHooks {
        s.harnesses
            .iter()
            .find(|e| e.harness == h)
            .expect("harness entry")
    }

    /// Every state per harness: declared and trusted, declared and not
    /// trusted, not declared, unreadable, malformed (P04-T05).
    #[test]
    fn each_configuration_state_is_reported_with_what_to_do() {
        let store = InMemoryStore::new();
        write(&store, |tx| {
            for row in [
                event(
                    Harness::ClaudeCode,
                    "session-start",
                    HookOutcome::Ok,
                    "2026-11-14T11:00:00.000Z",
                ),
                event(
                    Harness::ClaudeCode,
                    "post-tool-use",
                    HookOutcome::Error,
                    "2026-11-14T11:30:00.000Z",
                ),
                // Older than the firing window: last event, not firing.
                event(
                    Harness::Codex,
                    "session-start",
                    HookOutcome::Ok,
                    "2026-11-12T09:00:00.000Z",
                ),
                // Not declared where brot reads, but events arrive.
                event(
                    Harness::OpenCode,
                    "tool-after",
                    HookOutcome::Ok,
                    "2026-11-14T10:00:00.000Z",
                ),
            ] {
                tx.insert_hook_event(&row)?;
            }
            Ok(())
        })
        .expect("seed");
        let port = FakeHarnessConfig::new();
        port.set(Harness::ClaudeCode, declared(Trust::Trusted))
            .set(Harness::Codex, declared(Trust::NotTrusted))
            .set(
                Harness::Muse,
                HookConfig::unknown(
                    "/m/settings.json could not be read (permission denied)",
                    vec!["/m/settings.json".to_owned()],
                ),
            )
            .set(
                Harness::OpenCode,
                HookConfig::not_declared(
                    "no plugin file under /o/plugins declares a brot hook",
                    vec!["/o/plugins".to_owned()],
                ),
            );
        let (hooks, _) = run(&store, &port, false);
        assert_eq!(hooks.window, "24h");
        assert_eq!(hooks.since, "2026-11-13T12:00:00.000Z");
        assert_eq!(hooks.scope_note, None);
        assert_eq!(
            hooks
                .harnesses
                .iter()
                .map(|e| e.harness)
                .collect::<Vec<_>>(),
            Harness::KNOWN,
            "fixed order"
        );

        let claude = entry(&hooks, Harness::ClaudeCode);
        assert_eq!(
            (claude.declaration, claude.trust),
            (Declaration::Declared, Some(Trust::Trusted))
        );
        assert_eq!((claude.events, claude.errors, claude.firing), (2, 1, true));
        assert_eq!(
            claude.last_event,
            Some(LastEvent {
                at: "2026-11-14T11:30:00.000Z".to_owned(),
                event: "post-tool-use".to_owned(),
                outcome: HookOutcome::Error,
            })
        );
        assert_eq!(claude.plugin_version.as_deref(), Some("0.4.0"));
        assert_eq!(
            claude.advice,
            ["1 event in the last 24h ended in error; see hook.log in brot's state directory"]
        );

        let codex = entry(&hooks, Harness::Codex);
        assert_eq!(
            (codex.declaration, codex.trust),
            (Declaration::Declared, Some(Trust::NotTrusted))
        );
        assert!(!codex.firing);
        assert_eq!(
            codex.last_event.as_ref().map(|e| e.at.as_str()),
            Some("2026-11-12T09:00:00.000Z")
        );
        assert_eq!(
            codex.advice,
            [
                "trust the hook in Codex: run /hooks in a Codex session",
                "no event in the last 24h; start a new Codex session to check that the hook fires",
            ]
        );

        let muse = entry(&hooks, Harness::Muse);
        assert_eq!((muse.declaration, muse.trust), (Declaration::Unknown, None));
        assert_eq!(
            muse.declaration_reason.as_deref(),
            Some("/m/settings.json could not be read (permission denied)")
        );
        assert_eq!(muse.last_event, None);
        assert_eq!(
            muse.advice,
            [
                "check Muse's configuration by hand against docs/hook-contract.md §2; brot did not change it"
            ]
        );

        let opencode = entry(&hooks, Harness::OpenCode);
        assert_eq!(opencode.declaration, Declaration::NotDeclared);
        assert!(opencode.firing);
        assert!(
            opencode.advice[0].starts_with(
                "events arrive, so a brot hook is declared somewhere brot does not read"
            )
        );

        let (hooks, attribution) = run(&store, &port, true);
        assert_eq!(hooks.scope_note, Some(MACHINE_WIDE_NOTE));
        assert_eq!(attribution.scope_note, Some(MACHINE_WIDE_NOTE));
    }

    /// The five configuration states for every harness, as the port can
    /// report them, and the first thing the report tells the user to do.
    /// Two cells never come from the real adapter: Codex is never
    /// `trusted` (brot cannot verify its trust hash), and OpenCode has no
    /// consent step, so it is never `not-trusted`. The section must still
    /// render them.
    #[test]
    fn every_state_for_every_harness() {
        let unreadable = || {
            HookConfig::unknown(
                "/f could not be read (permission denied)",
                vec!["/f".to_owned()],
            )
        };
        let malformed = || HookConfig::unknown("/f is not valid JSON", vec!["/f".to_owned()]);
        let none = || HookConfig::not_declared("no brot hook in /f", vec!["/f".to_owned()]);
        let install = |name: &str| {
            format!(
                "install the brot plugin for {name}, which declares the hooks (docs/hook-contract.md §2); brot never writes {name}'s configuration"
            )
        };
        let by_hand = |name: &str| {
            format!(
                "check {name}'s configuration by hand against docs/hook-contract.md §2; brot did not change it"
            )
        };
        let consent = [
            (
                Harness::ClaudeCode,
                "Claude Code",
                "enable the plugin in Claude Code: /plugin, then enable brot",
            ),
            (
                Harness::Codex,
                "Codex",
                "trust the hook in Codex: run /hooks in a Codex session",
            ),
            (
                Harness::Muse,
                "Muse",
                "approve the plugin's hooks: muse plugins approve brot",
            ),
            (
                Harness::OpenCode,
                "OpenCode",
                "enable the plugin in OpenCode: remove the \"-brot\" entry from opencode.json / opencode.jsonc",
            ),
            (
                Harness::Antigravity,
                "Antigravity",
                "enable the plugin in Antigravity: agy plugin enable brot",
            ),
            (
                Harness::Borg1,
                "Borg One",
                "trust the repository in Borg One (~/.borg1/trust.toml) or declare hooks in ~/.borg1/config.toml; see docs/hook-contract.md §2",
            ),
            (
                Harness::Pi,
                "Pi",
                "trust the project in Pi (run pi in the project directory and choose Trust, or install the trusted brot companion extension globally under ~/.pi/agent/extensions/)",
            ),
            (
                Harness::DeepSeekHarness,
                "DeepSeek Harness",
                "enable the brot plugin in DeepSeek Harness's cordis.patch.yml (remove disabled: true); see docs/hook-contract.md",
            ),
        ];
        for (h, name, enable) in consent {
            let silent = format!(
                "no event in the last 24h; start a new {name} session to check that the hook fires"
            );
            let cases: [(&str, HookConfig, Declaration, Option<Trust>, String); 5] = [
                (
                    "declared, trusted",
                    declared(Trust::Trusted),
                    Declaration::Declared,
                    Some(Trust::Trusted),
                    silent.clone(),
                ),
                (
                    "declared, not trusted",
                    declared(Trust::NotTrusted),
                    Declaration::Declared,
                    Some(Trust::NotTrusted),
                    enable.to_owned(),
                ),
                (
                    "not declared",
                    none(),
                    Declaration::NotDeclared,
                    None,
                    install(name),
                ),
                (
                    "unreadable",
                    unreadable(),
                    Declaration::Unknown,
                    None,
                    by_hand(name),
                ),
                (
                    "malformed",
                    malformed(),
                    Declaration::Unknown,
                    None,
                    by_hand(name),
                ),
            ];
            for (state, config, declaration, trust, first) in cases {
                let port = FakeHarnessConfig::new();
                let reason = config.reason.clone();
                port.set(h, config);
                let (hooks, _) = run(&InMemoryStore::new(), &port, false);
                let e = entry(&hooks, h);
                assert_eq!(
                    (e.declaration, e.trust),
                    (declaration, trust),
                    "{h} {state}"
                );
                assert_eq!(e.declaration_reason, reason, "{h} {state}");
                assert_eq!(e.advice.first(), Some(&first), "{h} {state}");
            }
        }
    }

    /// Final review W3: with no database there are no events to measure,
    /// so no event-derived advice; a declared harness is told to create the
    /// database first, and its trust advice is unchanged.
    #[test]
    fn without_a_store_declared_hooks_are_told_to_create_the_database() {
        let port = FakeHarnessConfig::new();
        port.set(Harness::ClaudeCode, declared(Trust::Trusted));
        port.set(Harness::Codex, declared(Trust::NotTrusted));
        let hooks = hooks_without_store(&port, now(), false);
        assert_eq!(hooks.events_note, Some("no events recorded yet"));
        let first = "run 'brot doctor --fix' first; hooks record nothing until the database exists";
        assert_eq!(entry(&hooks, Harness::ClaudeCode).advice, [first]);
        assert_eq!(
            entry(&hooks, Harness::Codex).advice,
            [
                "trust the hook in Codex: run /hooks in a Codex session",
                first
            ]
        );
        assert!(
            entry(&hooks, Harness::Muse).advice[0].starts_with("install the brot plugin"),
            "an install line is unchanged"
        );
        for e in &hooks.harnesses {
            assert!(
                e.advice.iter().all(|a| !a.contains("start a new")),
                "{:?}",
                e.advice
            );
        }
    }

    #[test]
    fn not_declared_and_partly_trusted_say_how_to_fix_it_by_hand() {
        let store = InMemoryStore::new();
        let port = FakeHarnessConfig::new();
        port.set(Harness::Muse, declared(Trust::PartlyTrusted));
        let (hooks, _) = run(&store, &port, false);
        assert_eq!(
            entry(&hooks, Harness::Muse).advice[0],
            "approve the plugin's hooks: muse plugins approve brot"
        );
        assert_eq!(
            entry(&hooks, Harness::ClaudeCode).advice,
            [
                "install the brot plugin for Claude Code, which declares the hooks (docs/hook-contract.md §2); brot never writes Claude Code's configuration"
            ]
        );
    }

    fn object(n: u32) -> NewObject {
        NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: format!("/w/f{n}"),
            locator_json: format!(r#"{{"path":"/w/f{n}"}}"#),
            status: Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: "2026-11-10T00:00:00.000Z".to_owned(),
        }
    }

    /// FR-HOOK-5a: counts in a stated window, a verdict per harness that
    /// sent hook events, and unattributed rows never assigned to a harness.
    #[test]
    fn attribution_counts_and_verdicts() {
        let store = InMemoryStore::new();
        write(&store, |tx| {
            let claude = tx.insert_session(
                Harness::ClaudeCode,
                "c",
                StartSource::Startup,
                "2026-11-10T00:00:00.000Z",
            )?;
            for (h, at) in [
                (Harness::ClaudeCode, "2026-11-14T11:00:00.000Z"),
                (Harness::Codex, "2026-11-06T11:00:00.000Z"),
                (Harness::OpenCode, "2026-11-13T11:00:00.000Z"),
            ] {
                tx.insert_hook_event(&event(h, "session-start", HookOutcome::Ok, at))?;
            }
            let regs = [
                (Some(claude), Source::Agent, "2026-11-12T00:00:00.000Z"),
                (None, Source::Unattributed, "2026-11-13T00:00:00.000Z"),
                (None, Source::Unattributed, "2026-11-14T00:00:00.000Z"),
                // Outside the 7-day window.
                (None, Source::Unattributed, "2026-11-06T00:00:00.000Z"),
            ];
            for (n, (s, source, at)) in (0..).zip(regs) {
                let id = tx.insert_object(&object(n))?;
                tx.insert_registration(id, s, source, "test", at)?;
            }
            Ok(())
        })
        .expect("seed");
        let (_, a) = run(&store, &FakeHarnessConfig::new(), false);
        assert_eq!(
            (a.window.as_str(), a.since.as_str()),
            ("7d", "2026-11-07T12:00:00.000Z")
        );
        assert_eq!(a.unattributed, 2);
        assert_eq!(a.note, UNATTRIBUTED_NOTE);
        let verdicts: Vec<(Harness, usize, usize, Attribution)> = a
            .harnesses
            .iter()
            .map(|e| (e.harness, e.hook_events, e.resolved, e.verdict))
            .collect();
        assert_eq!(
            verdicts,
            [
                (Harness::ClaudeCode, 1, 1, Attribution::Working),
                // Its only event is older than the window.
                (Harness::Codex, 0, 0, Attribution::NoHookEvents),
                (Harness::Muse, 0, 0, Attribution::NoHookEvents),
                // Claude Code sent hook events too, so the unattributed
                // rows cannot be tied to OpenCode (review G5).
                (Harness::OpenCode, 1, 0, Attribution::Unclear),
                (Harness::Antigravity, 0, 0, Attribution::NoHookEvents),
                (Harness::Borg1, 0, 0, Attribution::NoHookEvents),
                (Harness::Pi, 0, 0, Attribution::NoHookEvents),
                (Harness::DeepSeekHarness, 0, 0, Attribution::NoHookEvents),
            ]
        );
        assert_eq!(a.harnesses[3].meaning, None);
        let causes = a.unattributed_causes.as_deref().expect("causes");
        assert!(
            causes.contains("OPENCODE_SESSION_ID")
                && causes.contains("ANTIGRAVITY_CONVERSATION_ID")
                && causes.contains("BORG1_SESSION_ID")
                && causes.contains("PI_SESSION_ID")
                && causes.contains("DSH_SESSION_ID")
                && causes.contains("BROT_SESSION=opencode:<id>")
        );
        assert_eq!(a.harnesses[0].meaning, None);

        // No unattributed rows: a harness with events and no explicit call
        // has no data, not a fault.
        let empty = InMemoryStore::new();
        write(&empty, |tx| {
            tx.insert_hook_event(&event(
                Harness::Muse,
                "session-start",
                HookOutcome::Ok,
                "2026-11-14T11:00:00.000Z",
            ))
            .map(|_| ())
        })
        .expect("seed");
        let (_, a) = run(&empty, &FakeHarnessConfig::new(), false);
        assert_eq!(a.harnesses[2].verdict, Attribution::NoData);
    }

    /// Review G1(c): a not-trusted declaration keeps its advice whatever
    /// another declaration says, and the summary is `mixed`.
    #[test]
    fn a_not_trusted_source_keeps_its_advice_in_a_mix() {
        let mut config = declared(Trust::NotTrusted);
        config.sources[0].plugin = Some("brot@t4".to_owned());
        config.sources.push(HookSource {
            plugin: None,
            trust: Trust::NotApplicable,
            ..source("settings", Trust::NotApplicable)
        });
        let port = FakeHarnessConfig::new();
        port.set(Harness::ClaudeCode, config);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::ClaudeCode);
        assert_eq!(e.trust, Some(Trust::Mixed));
        assert_eq!(
            e.advice[0],
            "enable the plugin in Claude Code: /plugin, then enable brot@t4"
        );
    }

    /// Review G3: `disableAllHooks` is reported and comes first in the advice.
    #[test]
    fn hooks_disabled_in_settings_is_reported() {
        let mut config = declared(Trust::Trusted);
        config.hooks_disabled = Some("/c/settings.json".to_owned());
        let port = FakeHarnessConfig::new();
        port.set(Harness::ClaudeCode, config);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::ClaudeCode);
        assert_eq!(e.hooks_disabled.as_deref(), Some("/c/settings.json"));
        assert_eq!(
            e.advice[0],
            "disableAllHooks is true in /c/settings.json, so no brot hook runs; remove that setting to let them run"
        );
    }

    /// Review G5: an unattributed registration is blamed on a harness only
    /// when that harness is the only one with hook events in the window.
    #[test]
    fn unattributed_rows_blame_a_harness_only_when_it_is_the_only_one() {
        let seed = |harnesses: &[Harness]| {
            let store = InMemoryStore::new();
            write(&store, |tx| {
                for &h in harnesses {
                    tx.insert_hook_event(&event(
                        h,
                        "session-start",
                        HookOutcome::Ok,
                        "2026-11-14T11:00:00.000Z",
                    ))?;
                }
                let id = tx.insert_object(&object(1))?;
                tx.insert_registration(
                    id,
                    None,
                    Source::Unattributed,
                    "test",
                    "2026-11-14T00:00:00.000Z",
                )?;
                Ok(())
            })
            .expect("seed");
            store
        };
        let both = seed(&[Harness::ClaudeCode, Harness::Muse]);
        let (_, a) = run(&both, &FakeHarnessConfig::new(), false);
        assert_eq!(a.harnesses[0].verdict, Attribution::Unclear);
        assert_eq!(a.harnesses[2].verdict, Attribution::Unclear);
        assert!(a.harnesses.iter().all(|e| e.meaning.is_none()), "{a:?}");
        let causes = a
            .unattributed_causes
            .as_deref()
            .expect("machine-wide causes");
        assert!(
            causes.contains("CLAUDE_CODE_SESSION_ID") && causes.contains("script"),
            "{causes}"
        );

        let one = seed(&[Harness::Muse]);
        let (_, a) = run(&one, &FakeHarnessConfig::new(), false);
        assert_eq!(a.harnesses[2].verdict, Attribution::Suspect);
        assert!(
            a.harnesses[2]
                .meaning
                .as_deref()
                .is_some_and(|m| m.contains("MUSE_SESSION_ID"))
        );
        assert!(a.unattributed_causes.is_some());

        let (_, a) = run(&InMemoryStore::new(), &FakeHarnessConfig::new(), false);
        assert_eq!(a.unattributed_causes, None);
    }

    #[test]
    fn pi_consent_advice_separates_disabled_never_policy_and_project_trust() {
        // 1. A project path containing "disabled" with ProjectUntrusted must not
        //    trigger settings.json enablement advice.
        let mut path_with_disabled = declared(Trust::NotTrusted);
        path_with_disabled.sources[0].trust_reason =
            "no project trust recorded in /Users/disabled/.pi/agent/trust.json; trust the project in Pi"
                .to_owned();
        path_with_disabled.sources[0].block_causes = vec![ConsentBlockCause::ProjectUntrusted];
        let port = FakeHarnessConfig::new();
        port.set(Harness::Pi, path_with_disabled);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Pi);
        assert!(
            e.advice
                .iter()
                .any(|a| a.contains("run pi in the project directory and choose Trust")),
            "{:?}",
            e.advice
        );
        assert!(
            e.advice
                .iter()
                .all(|a| !a.contains("enable the brot extension in Pi's settings.json")),
            "{:?}",
            e.advice
        );

        // 2. defaultProjectTrust: "never" omits the non-existent Trust prompt and names the trusted companion.
        let mut never_policy = declared(Trust::NotTrusted);
        never_policy.sources[0].trust_reason =
            "defaultProjectTrust is \"never\" in /p/settings.json".to_owned();
        never_policy.sources[0].block_causes = vec![ConsentBlockCause::ProjectTrustNever];
        let port = FakeHarnessConfig::new();
        port.set(Harness::Pi, never_policy);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Pi);
        assert!(
            e.advice
                .iter()
                .any(|a| a.contains("defaultProjectTrust is \"never\"")
                    && a.contains("trusted brot companion extension")),
            "{:?}",
            e.advice
        );
        assert!(
            e.advice.iter().all(|a| !a.contains("choose Trust")),
            "{:?}",
            e.advice
        );

        // 3. Mixed disabled global extension + untrusted project extension emits both advice lines.
        let mut mixed = declared(Trust::NotTrusted);
        mixed.sources[0].trust_reason = "disabled in /p/settings.json".to_owned();
        mixed.sources[0].block_causes = vec![ConsentBlockCause::PluginDisabled];
        let mut project_src = source("/repo/.pi/extensions/brot.ts", Trust::NotTrusted);
        project_src.trust_reason =
            "no project trust recorded in /p/trust.json; trust the project in Pi".to_owned();
        project_src.block_causes = vec![ConsentBlockCause::ProjectUntrusted];
        mixed.sources.push(project_src);
        let port = FakeHarnessConfig::new();
        port.set(Harness::Pi, mixed);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Pi);
        assert!(
            e.advice
                .iter()
                .any(|a| a.contains("enable the brot extension in Pi's settings.json")),
            "{:?}",
            e.advice
        );
        assert!(
            e.advice
                .iter()
                .any(|a| a.contains("run pi in the project directory and choose Trust")),
            "{:?}",
            e.advice
        );
    }

    #[test]
    fn borg1_consent_advice_emits_both_trust_and_format_lines_when_both_blocked() {
        let mut both = declared(Trust::NotTrusted);
        both.sources[0].plugin = None;
        both.sources[0].trust_reason = "repository is not trusted; missing format".to_owned();
        both.sources[0].block_causes = vec![
            ConsentBlockCause::ProjectUntrusted,
            ConsentBlockCause::MissingClaudeFormat,
        ];
        let port = FakeHarnessConfig::new();
        port.set(Harness::Borg1, both);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Borg1);
        assert_eq!(
            &e.advice[..2],
            [
                "trust the repository in Borg One (~/.borg1/trust.toml) or declare hooks in ~/.borg1/config.toml; see docs/hook-contract.md §2",
                "set format = \"claude\" on each brot hook in Borg One's config.toml; see docs/hook-contract.md §2",
            ]
        );
    }

    #[test]
    fn antigravity_consent_advice_distinguishes_plugin_disabled_from_hook_group_disabled() {
        // An enabled plugin whose hooks.json has enabled: false must advise editing hooks.json,
        // not `agy plugin enable`.
        let mut group_off = declared(Trust::NotTrusted);
        group_off.sources[0].plugin = Some("brot".to_owned());
        group_off.sources[0].block_causes = vec![ConsentBlockCause::HookGroupDisabled];
        let port = FakeHarnessConfig::new();
        port.set(Harness::Antigravity, group_off);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Antigravity);
        assert_eq!(
            e.advice.first().map(String::as_str),
            Some(
                "enable the hook in Antigravity's hooks.json (remove \"enabled\": false); see docs/hook-contract.md"
            ),
            "{:?}",
            e.advice
        );

        // Both a disabled plugin and a disabled hook group emit both actionable lines.
        let mut both = declared(Trust::NotTrusted);
        both.sources[0].plugin = Some("brot".to_owned());
        both.sources[0].block_causes = vec![
            ConsentBlockCause::PluginDisabled,
            ConsentBlockCause::HookGroupDisabled,
        ];
        let port = FakeHarnessConfig::new();
        port.set(Harness::Antigravity, both);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::Antigravity);
        assert_eq!(
            &e.advice[..2],
            [
                "enable the plugin in Antigravity: agy plugin enable brot",
                "enable the hook in Antigravity's hooks.json (remove \"enabled\": false); see docs/hook-contract.md",
            ]
        );
    }

    #[test]
    fn deepseek_harness_disabled_advice_names_custom_bundle_patch_path() {
        let mut custom = declared(Trust::NotTrusted);
        custom.sources[0].trust_reason =
            "disabled in /home/u/.dsh/profiles/work/node_modules/my-bundle/hooks.yml".to_owned();
        custom.sources[0].block_causes = vec![ConsentBlockCause::DisabledInPatchFile(
            "/home/u/.dsh/profiles/work/node_modules/my-bundle/hooks.yml".to_owned(),
        )];
        let port = FakeHarnessConfig::new();
        port.set(Harness::DeepSeekHarness, custom);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::DeepSeekHarness);
        assert_eq!(
            e.advice.first().map(String::as_str),
            Some(
                "enable the brot plugin in /home/u/.dsh/profiles/work/node_modules/my-bundle/hooks.yml (remove disabled: true); see docs/hook-contract.md"
            ),
            "{:?}",
            e.advice
        );

        let mut standard = declared(Trust::NotTrusted);
        standard.sources[0].trust_reason = "disabled in /home/u/.dsh/cordis.patch.yml".to_owned();
        standard.sources[0].block_causes = vec![ConsentBlockCause::PluginDisabled];
        let port = FakeHarnessConfig::new();
        port.set(Harness::DeepSeekHarness, standard);
        let (hooks, _) = run(&InMemoryStore::new(), &port, false);
        let e = entry(&hooks, Harness::DeepSeekHarness);
        assert_eq!(
            e.advice.first().map(String::as_str),
            Some(
                "enable the brot plugin in DeepSeek Harness's cordis.patch.yml (remove disabled: true); see docs/hook-contract.md"
            ),
            "{:?}",
            e.advice
        );
    }
}
