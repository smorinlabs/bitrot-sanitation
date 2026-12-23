//! What `doctor` learns from a harness's own configuration about the brot
//! hook (design §10.5; FR-HOOK-9, 17), and the pure rule that recognizes a
//! brot hook declaration (`docs/hook-contract.md` §8).
//!
//! The facts come from [`HarnessConfigPort`]. The adapter reads files and
//! nothing else; this module holds the port, its in-memory fake, what it
//! reports, [`IntegrationReport`], and the matcher, so every harness uses one
//! rule without leaking harness configuration into engine ports or fakes
//! (ADR-0001 §3.2).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

use crate::harness_spec::doctor_display_name;
use crate::model::Harness;

/// Reads a harness's own configuration for the brot hook (design §10.5;
/// FR-HOOK-9, 17). Read-only: an adapter opens only the files design §10.5
/// names, writes, creates and repairs nothing, and runs no harness.
/// Infallible: a file it cannot read or understand gives
/// [`Declaration::Unknown`] with a fixed reason that never quotes the file.
pub trait HarnessConfigPort: Send + Sync {
    /// What `harness`'s configuration says about the brot hook.
    fn hook_config(&self, harness: Harness) -> HookConfig;
}

/// A [`HarnessConfigPort`] answering from an in-memory table: a harness not
/// set reads as not declared, with nothing read.
#[derive(Debug, Default)]
pub struct FakeHarnessConfig {
    configs: Mutex<BTreeMap<&'static str, HookConfig>>,
    calls: Mutex<Vec<Harness>>,
}

impl FakeHarnessConfig {
    /// Nothing declared anywhere.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `harness`'s configuration reads as `config`.
    pub fn set(&self, harness: Harness, config: HookConfig) -> &Self {
        self.configs
            .lock()
            .expect("fake harness config lock")
            .insert(harness.as_str(), config);
        self
    }

    /// Harnesses queried via [`HarnessConfigPort::hook_config`], in call order.
    #[must_use]
    pub fn calls(&self) -> Vec<Harness> {
        self.calls
            .lock()
            .expect("fake harness config calls lock")
            .clone()
    }
}

impl HarnessConfigPort for FakeHarnessConfig {
    fn hook_config(&self, harness: Harness) -> HookConfig {
        self.calls
            .lock()
            .expect("fake harness config calls lock")
            .push(harness);
        self.configs
            .lock()
            .expect("fake harness config lock")
            .get(harness.as_str())
            .cloned()
            .unwrap_or_else(|| HookConfig::not_declared("no configuration", Vec::new()))
    }
}

/// The harnesses brot has hook integrations for, in canonical report order.
pub const KNOWN_HARNESSES: [Harness; 8] = [
    Harness::ClaudeCode,
    Harness::Codex,
    Harness::Muse,
    Harness::OpenCode,
    Harness::Antigravity,
    Harness::Borg1,
    Harness::Pi,
    Harness::DeepSeekHarness,
];

/// Where the hook declarations are documented.
pub const HOOK_CONTRACT: &str = "docs/hook-contract.md";

/// The harness as people name it.
#[must_use]
pub fn harness_display_name(h: Harness) -> &'static str {
    doctor_display_name(h)
}

const fn harness_slot(h: Harness) -> usize {
    match h {
        Harness::ClaudeCode => 0,
        Harness::Codex => 1,
        Harness::Muse => 2,
        Harness::OpenCode => 3,
        Harness::Antigravity => 4,
        Harness::Borg1 => 5,
        Harness::Pi => 6,
        Harness::DeepSeekHarness => 7,
        Harness::Other => 8,
    }
}

/// Whether a discovered hook source lives at user scope or workspace scope
/// (`NEW-H2`, `H10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceScope {
    /// User-level configuration or user-installed plugin.
    #[default]
    User,
    /// Workspace/project-level configuration or project-scoped plugin.
    Workspace,
}

/// Whether a brot hook is declared in the configuration brot reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Declaration {
    /// At least one brot hook declaration was found.
    Declared,
    /// Every file brot reads for this harness was read and understood, and
    /// none declares a brot hook.
    NotDeclared,
    /// A file brot reads is unreadable or in an unexpected format, and no
    /// declaration was found elsewhere: brot cannot tell.
    Unknown,
}

/// Whether the harness will run a declared hook, where it has a consent
/// step: Claude Code enables plugins, Codex trusts hook definitions, Muse
/// approves plugin hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trust {
    /// Consent is recorded for every brot hook of this declaration.
    Trusted,
    /// Consent is recorded for some of its brot hooks, not all.
    PartlyTrusted,
    /// No consent is recorded.
    NotTrusted,
    /// The harness runs this kind of declaration without a consent step.
    NotApplicable,
    /// brot cannot tell.
    Unknown,
    /// The declarations disagree (harness-level summary only): see each
    /// source.
    Mixed,
}

/// What the OpenCode detection rule found in a plugin's source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceMatch {
    /// The file declares the brot hook.
    Declares,
    /// The file was understood and declares no brot hook.
    DoesNot,
    /// The file could not be read with certainty (an unclosed string,
    /// comment or regular expression): brot cannot tell.
    Uncertain,
    /// The file names `brot` in a string brot cannot check (`const BIN =
    /// "brot"`): brot cannot tell.
    Unclear,
}

impl Trust {
    /// The rule for a declaration with `trusted` of `total` brot hooks
    /// consented to.
    #[must_use]
    pub const fn of(trusted: usize, total: usize) -> Self {
        if total > 0 && trusted == total {
            Self::Trusted
        } else if trusted > 0 {
            Self::PartlyTrusted
        } else {
            Self::NotTrusted
        }
    }
}

/// One place that declares a brot hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookSource {
    /// The file holding the declaration.
    pub path: String,
    /// Exact OS path of the declaration when known (preserves non-UTF-8 bytes;
    /// falls back to `Path::new(&self.path)` when empty in unit-test fakes).
    #[serde(skip)]
    pub raw_path: PathBuf,
    /// User vs. workspace scope of this declaration (`H10`, `NEW-H2`).
    #[serde(skip)]
    pub scope: SourceScope,
    /// The plugin that ships it, when it comes from a plugin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// That plugin's version, as the harness's plugin registry records it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The brot events declared (`session-start`, …), sorted, without
    /// repeats; empty when the declaration does not name them.
    pub events: Vec<String>,
    /// Consent for this declaration.
    pub trust: Trust,
    /// Where that consent was read from, or why it is not known: fixed
    /// text, never file content.
    pub trust_reason: String,
}

impl HookSource {
    /// Exact OS path for identity comparison (`M7`).
    #[must_use]
    pub fn effective_path(&self) -> &Path {
        if self.raw_path.as_os_str().is_empty() {
            Path::new(&self.path)
        } else {
            &self.raw_path
        }
    }
}

/// What the adapter found for one harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookConfig {
    /// Whether a brot hook is declared.
    pub declaration: Declaration,
    /// Why, for `not-declared` and `unknown`: fixed text and paths, never
    /// file content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Every declaration found.
    pub sources: Vec<HookSource>,
    /// The fixed configuration files brot read, or tried to, in order.
    pub read: Vec<String>,
    /// How many plugin files found through a plugin registry were read
    /// besides; their paths are not reported, because they would list what
    /// else is installed. A brot declaration's own path is in `sources`.
    #[serde(skip_serializing_if = "is_zero")]
    pub plugin_files_read: usize,
    /// A settings file brot read that turns every hook off (Claude Code
    /// `disableAllHooks: true`), so no declaration runs whatever its
    /// consent says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_disabled: Option<String>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
const fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl HookConfig {
    /// A result with no declaration found.
    #[must_use]
    pub fn not_declared(reason: impl Into<String>, read: Vec<String>) -> Self {
        Self {
            declaration: Declaration::NotDeclared,
            reason: Some(reason.into()),
            sources: Vec::new(),
            read,
            plugin_files_read: 0,
            hooks_disabled: None,
        }
    }

    /// A result brot cannot judge.
    #[must_use]
    pub fn unknown(reason: impl Into<String>, read: Vec<String>) -> Self {
        Self {
            declaration: Declaration::Unknown,
            reason: Some(reason.into()),
            sources: Vec::new(),
            read,
            plugin_files_read: 0,
            hooks_disabled: None,
        }
    }

    /// The harness-level consent: absent when nothing is declared; the
    /// common value when every declaration agrees; otherwise `mixed`, so a
    /// declaration that will not run is never hidden behind one that will.
    #[must_use]
    pub fn trust(&self) -> Option<Trust> {
        let first = self.sources.first()?.trust;
        Some(if self.sources.iter().all(|s| s.trust == first) {
            first
        } else {
            Trust::Mixed
        })
    }
}

/// How to give consent or re-enable hooks for a harness. Returns one advice
/// line per distinct blocked cause so mixed causes (for example, a disabled
/// global Pi extension alongside an untrusted project Pi extension) all keep
/// actionable advice.
#[must_use]
pub fn consent_advice(h: Harness, sources: &[HookSource]) -> Vec<String> {
    let plugin = sources
        .iter()
        .find_map(|s| s.plugin.as_deref())
        .unwrap_or("<plugin>");
    match h {
        Harness::ClaudeCode => vec![format!(
            "enable the plugin in Claude Code: /plugin, then enable {plugin}"
        )],
        Harness::Codex => vec!["trust the hook in Codex: run /hooks in a Codex session".to_owned()],
        Harness::Muse => vec![format!(
            "approve the plugin's hooks: muse plugins approve {plugin}"
        )],
        Harness::Antigravity => vec![match sources.iter().find_map(|s| s.plugin.as_deref()) {
            Some(p) => format!("enable the plugin in Antigravity: agy plugin enable {p}"),
            None => format!(
                "enable the hook in Antigravity's hooks.json (remove \"enabled\": false); see {HOOK_CONTRACT}"
            ),
        }],
        Harness::OpenCode => vec![match sources.iter().find_map(|s| s.plugin.as_deref()) {
            Some(p) => format!(
                "enable the plugin in OpenCode: remove the \"-{p}\" entry from opencode.json / opencode.jsonc"
            ),
            None => format!(
                "enable the plugin in OpenCode: remove its disabled \"-…\" entry from opencode.json / opencode.jsonc; see {HOOK_CONTRACT}"
            ),
        }],
        Harness::Borg1 => vec![if sources
            .iter()
            .any(|s| s.trust_reason.contains("format = \"claude\""))
        {
            format!(
                "set format = \"claude\" on each brot hook in Borg One's config.toml; see {HOOK_CONTRACT} §2"
            )
        } else {
            format!(
                "trust the repository in Borg One (~/.borg1/trust.toml) or declare hooks in ~/.borg1/config.toml; see {HOOK_CONTRACT} §2"
            )
        }],
        Harness::Pi => {
            let mut lines = Vec::new();
            let has_disabled = sources
                .iter()
                .any(|s| s.trust_reason.starts_with("disabled in "));
            let has_never_policy = sources.iter().any(|s| {
                s.trust_reason
                    .starts_with("defaultProjectTrust is \"never\"")
            });
            let has_project_trust = sources.iter().any(|s| {
                !s.trust_reason.starts_with("disabled in ")
                    && !s
                        .trust_reason
                        .starts_with("defaultProjectTrust is \"never\"")
            });
            if has_disabled {
                lines.push(format!(
                    "enable the brot extension in Pi's settings.json; see {HOOK_CONTRACT}"
                ));
            }
            if has_never_policy {
                lines.push(
                    "Pi's defaultProjectTrust is \"never\"; change defaultProjectTrust in Pi's settings.json or install the trusted brot companion extension globally under ~/.pi/agent/extensions/ (see docs/setup.md)".to_owned(),
                );
            }
            if has_project_trust || lines.is_empty() {
                lines.push(
                    "trust the project in Pi (run pi in the project directory and choose Trust, or install the trusted brot companion extension globally under ~/.pi/agent/extensions/)".to_owned(),
                );
            }
            lines
        }
        Harness::DeepSeekHarness => {
            let mut custom_paths: Vec<&str> = Vec::new();
            let mut has_default = false;
            for s in sources {
                if let Some(path) = s.trust_reason.strip_prefix("disabled in ") {
                    if Path::new(path).file_name().and_then(|n| n.to_str())
                        == Some("cordis.patch.yml")
                    {
                        has_default = true;
                    } else if !custom_paths.contains(&path) {
                        custom_paths.push(path);
                    }
                }
            }
            let mut lines = Vec::new();
            for path in custom_paths {
                lines.push(format!(
                    "enable the brot plugin in {path} (remove disabled: true); see {HOOK_CONTRACT}"
                ));
            }
            if has_default || lines.is_empty() {
                lines.push(format!(
                    "enable the brot plugin in DeepSeek Harness's cordis.patch.yml (remove disabled: true); see {HOOK_CONTRACT}"
                ));
            }
            lines
        }
        Harness::Other => vec![format!("see {HOOK_CONTRACT}")],
    }
}

/// Concise single-line hook summary for one harness (never claims live events
/// fired from configuration alone).
#[must_use]
pub fn summarize_hook_status(harness: Harness, hc: &HookConfig) -> String {
    if let Some(disabled) = &hc.hooks_disabled {
        return format!("disabled in {disabled}");
    }
    match hc.declaration {
        Declaration::Declared => match hc.trust() {
            Some(Trust::Trusted | Trust::NotApplicable) => {
                "declared (configured; verify live events via 'brot doctor')".to_owned()
            }
            Some(Trust::NotTrusted | Trust::PartlyTrusted) => match harness {
                Harness::Codex => "declared (not trusted — open /hooks in Codex)".to_owned(),
                Harness::Muse => {
                    let raw_id = hc
                        .sources
                        .iter()
                        .find_map(|s| s.plugin.as_deref())
                        .unwrap_or("brot");
                    let pid = raw_id.split('@').next().unwrap_or(raw_id);
                    format!("declared (not approved — run 'muse plugins approve {pid}')")
                }
                Harness::Borg1 => "declared (untrusted repo — run 'borg1 trust allow')".to_owned(),
                Harness::Pi => {
                    let disabled_in_cfg = hc.sources.iter().any(|s| {
                        s.trust == Trust::NotTrusted && s.trust_reason.starts_with("disabled in ")
                    });
                    if disabled_in_cfg {
                        "declared (disabled in settings.json — re-enable brot extension)".to_owned()
                    } else {
                        "declared (project untrusted — trust project in Pi)".to_owned()
                    }
                }
                Harness::DeepSeekHarness => {
                    "declared (disabled in cordis.patch.yml — remove disabled: true)".to_owned()
                }
                _ => "declared (not trusted — run 'brot doctor')".to_owned(),
            },
            Some(Trust::Mixed) => "declared (mixed trust — run 'brot doctor')".to_owned(),
            Some(Trust::Unknown) | None => {
                "declared (trust/activity unverified — run 'brot doctor')".to_owned()
            }
        },
        Declaration::NotDeclared => match harness {
            Harness::Muse => "not declared (install brot Muse plugin)".to_owned(),
            Harness::Borg1 => {
                "not declared (merge hooks/borg1-hooks.toml into ~/.borg1/config.toml)".to_owned()
            }
            Harness::Pi => {
                "not declared (install brot Pi extension via 'pi install' or ~/.pi/agent/extensions/brot.ts)".to_owned()
            }
            Harness::DeepSeekHarness => {
                "not declared (install brot Cordis plugin via 'dsh plugin' or ~/.dsh/cordis.patch.yml)".to_owned()
            }
            _ => format!(
                "not declared (run 'brot skill install --harness {}')",
                harness.as_str()
            ),
        },
        Declaration::Unknown => "unknown (run 'brot doctor')".to_owned(),
    }
}

/// Concise read-only hook/config summary for one harness produced by
/// [`IntegrationReport::summary`], shared across `session current` and
/// diagnostics without exposing raw configuration file contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessIntegrationSummary {
    /// The harness.
    pub harness: Harness,
    /// Human-readable harness name.
    pub display_name: &'static str,
    /// Whether a brot hook is declared in the files brot reads.
    pub declaration: Declaration,
    /// Fixed explanation when `declaration != Declared`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declaration_reason: Option<String>,
    /// Harness-level consent across declarations; absent when none is declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
    /// Settings file turning all hooks off, when one does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_disabled: Option<String>,
    /// Number of discovered hook declaration sources.
    pub sources: usize,
    /// Single-line status summary.
    pub summary: String,
    /// Actionable next steps when hooks are missing, disabled, or untrusted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub advice: Vec<String>,
}

/// Lazy, read-only, per-harness hook configuration cache shared across
/// `doctor`, `skill status`, and `session current`.
///
/// Construction performs zero filesystem reads. Each harness is probed at most
/// once on first demand via [`Self::hook_config`], [`Self::summary`],
/// [`Self::for_harnesses`], or [`Self::all`], and the report itself implements
/// [`HarnessConfigPort`] so downstream inspectors share its cache transparently.
pub struct IntegrationReport<'a> {
    port: &'a dyn HarnessConfigPort,
    cache: [OnceLock<HookConfig>; 9],
}

impl<'a> IntegrationReport<'a> {
    /// Create a lazy report backed by `port`. Performs zero I/O until queried.
    #[must_use]
    pub fn new(port: &'a dyn HarnessConfigPort) -> Self {
        Self {
            port,
            cache: std::array::from_fn(|_| OnceLock::new()),
        }
    }

    /// Lazily inspect and cache `harness`'s hook configuration.
    #[must_use]
    pub fn hook_config(&self, harness: Harness) -> &HookConfig {
        self.cache[harness_slot(harness)].get_or_init(|| self.port.hook_config(harness))
    }

    /// Lazily inspect only the requested `harnesses` in caller order.
    #[must_use]
    pub fn for_harnesses(&self, harnesses: &[Harness]) -> Vec<(Harness, HookConfig)> {
        harnesses
            .iter()
            .map(|&h| (h, self.hook_config(h).clone()))
            .collect()
    }

    /// Lazily inspect all [`KNOWN_HARNESSES`] in canonical report order.
    #[must_use]
    pub fn all(&self) -> Vec<(Harness, HookConfig)> {
        self.for_harnesses(&KNOWN_HARNESSES)
    }

    /// Build a concise read-only [`HarnessIntegrationSummary`] for `harness`,
    /// probing only `harness`.
    #[must_use]
    pub fn summary(&self, harness: Harness) -> HarnessIntegrationSummary {
        let hc = self.hook_config(harness);
        let trust = hc.trust();
        let mut advice = Vec::new();
        match hc.declaration {
            Declaration::NotDeclared => {
                let name = harness_display_name(harness);
                advice.push(format!(
                    "install the brot plugin for {name}, which declares the hooks ({HOOK_CONTRACT} §2); brot never writes {name}'s configuration"
                ));
            }
            Declaration::Unknown => {
                let name = harness_display_name(harness);
                advice.push(format!(
                    "check {name}'s configuration by hand against {HOOK_CONTRACT} §2; brot did not change it"
                ));
            }
            Declaration::Declared => {
                if let Some(path) = &hc.hooks_disabled {
                    advice.push(format!(
                        "disableAllHooks is true in {path}, so no brot hook runs; remove that setting to let them run"
                    ));
                }
                let blocked: Vec<HookSource> = hc
                    .sources
                    .iter()
                    .filter(|s| matches!(s.trust, Trust::NotTrusted | Trust::PartlyTrusted))
                    .cloned()
                    .collect();
                if !blocked.is_empty() {
                    advice.extend(consent_advice(harness, &blocked));
                }
            }
        }
        HarnessIntegrationSummary {
            harness,
            display_name: harness_display_name(harness),
            declaration: hc.declaration,
            declaration_reason: hc.reason.clone(),
            trust,
            hooks_disabled: hc.hooks_disabled.clone(),
            sources: hc.sources.len(),
            summary: summarize_hook_status(harness, hc),
            advice,
        }
    }
}

impl HarnessConfigPort for IntegrationReport<'_> {
    fn hook_config(&self, harness: Harness) -> HookConfig {
        IntegrationReport::hook_config(self, harness).clone()
    }
}

/// What one hook command holds for the detection rule
/// (`docs/hook-contract.md` §8; P08-T03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandMatch {
    /// A brot hook for the harness: the event, empty when none is named.
    Hook(String),
    /// `brot` is a word in it, but not in a form the rule matches (`sudo
    /// brot …`, a heredoc body, `sh -c '…'`): brot cannot tell.
    Unclear,
    /// No brot hook and no `brot` word.
    NoHook,
}

/// Programs that run the command after them unchanged, each with the
/// options it may carry before that command: only options that take no
/// argument and still run it (`command -v` looks the name up instead, and
/// `env -u NAME` takes an argument, so neither is listed). `--` ends the
/// options of any of them; `env` may also be followed by `NAME=value`
/// assignments.
const WRAPPERS: &[(&str, &[&str])] = &[
    ("command", &["-p"]),
    ("env", &["-i", "-", "--ignore-environment"]),
    ("exec", &["-c", "-l", "-cl", "-lc"]),
    ("nohup", &[]),
    ("time", &["-p"]),
];

/// Shell reserved words after which a command starts, when unquoted.
const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "{", "!",
];

/// How deep subshells are followed.
const MAX_SUBSHELL_DEPTH: usize = 8;

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or_default()
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether `brot` is a word in `text`: a run of letters, digits, `_`, `-`
/// and `.` that is exactly `brot` (`/usr/bin/brot`, `"brot"`; not
/// `brotli`, `notbrot` or `brot.js`).
#[must_use]
pub fn names_brot(text: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || "_-.".contains(c)))
        .any(|w| w == "brot")
}

/// One word for the rule.
struct RuleWord<'a> {
    text: &'a str,
    /// An unquoted `NAME=value`.
    assigns: bool,
    /// Unquoted, so it can be a shell keyword.
    plain: bool,
}

/// The rule over one simple command: after any shell keywords (`shell`
/// only), any `NAME=value` prefix (`shell` only, and after `env`) and any
/// of [`WRAPPERS`] with their options, the program's last path component is
/// exactly `brot`, followed by `hook` and the exact harness name. Returns
/// the event, empty when none is named.
fn simple_command_event(words: &[RuleWord<'_>], harness: Harness, shell: bool) -> Option<String> {
    let mut i = 0;
    if shell {
        while words
            .get(i)
            .is_some_and(|w| w.plain && KEYWORDS.contains(&w.text))
        {
            i += 1;
        }
    }
    let mut assign = shell;
    while let Some(w) = words.get(i) {
        if assign && w.assigns {
            i += 1;
            continue;
        }
        let Some((name, options)) = WRAPPERS.iter().find(|(n, _)| *n == base(w.text)) else {
            break;
        };
        assign = *name == "env";
        i += 1;
        while let Some(o) = words.get(i) {
            if o.text == "--" {
                i += 1;
                break;
            }
            if !options.contains(&o.text) {
                break;
            }
            i += 1;
        }
    }
    let word = |k: usize| words.get(i + k).map(|w| w.text);
    (word(0).map(base) == Some("brot")
        && word(1) == Some("hook")
        && word(2) == Some(harness.as_str()))
    .then(|| word(3).unwrap_or_default().to_owned())
}

/// The detection rule (`docs/hook-contract.md` §8) over an argument vector
/// (a Muse plugin hook, a JSON or TOML `command` array): the vector is one
/// command, so `brot` must be its program, or follow one of [`WRAPPERS`].
/// [`CommandMatch::Unclear`] when it does not match but an element names
/// `brot`.
#[must_use]
pub fn argv_match<S: AsRef<str>>(argv: &[S], harness: Harness) -> CommandMatch {
    let words: Vec<RuleWord<'_>> = argv
        .iter()
        .map(|w| RuleWord {
            text: w.as_ref(),
            assigns: is_assignment(w.as_ref()),
            plain: false,
        })
        .collect();
    match simple_command_event(&words, harness, false) {
        Some(e) => CommandMatch::Hook(e),
        None if argv.iter().any(|w| names_brot(w.as_ref())) => CommandMatch::Unclear,
        None => CommandMatch::NoHook,
    }
}

/// [`argv_match`] as "declares?": the event, or `None` when the vector
/// declares no brot hook for `harness`.
#[must_use]
pub fn brot_hook_event<S: AsRef<str>>(argv: &[S], harness: Harness) -> Option<String> {
    match argv_match(argv, harness) {
        CommandMatch::Hook(e) => Some(e),
        CommandMatch::Unclear | CommandMatch::NoHook => None,
    }
}

/// The event of the first simple command of `command` that matches,
/// following subshells; `None` when none does or the text is not shell the
/// scanner can follow.
fn shell_hook(command: &str, harness: Harness, depth: usize) -> Option<String> {
    crate::recognize::lex::scan(command)?
        .commands
        .iter()
        .find_map(|(cmd, _)| {
            let words: Vec<RuleWord<'_>> = cmd
                .words
                .iter()
                .map(|w| RuleWord {
                    text: &w.text,
                    assigns: w.assigns.is_some(),
                    plain: !w.quoted,
                })
                .collect();
            simple_command_event(&words, harness, true).or_else(|| {
                (depth < MAX_SUBSHELL_DEPTH)
                    .then(|| {
                        cmd.subshells
                            .iter()
                            .find_map(|s| shell_hook(s, harness, depth + 1))
                    })
                    .flatten()
            })
        })
}

/// The detection rule over a shell command string (Claude Code, Codex and
/// Muse settings hooks). The string is scanned as shell, with the scanner
/// the recognizers use: quoting, comments, operators, redirections (their
/// targets are not words of the command) and heredocs (their bodies are
/// not commands). `brot` must be at a command position: the first word of
/// a simple command, inside a subshell too, after any unquoted shell
/// keyword (`if`, `then`, `else`, `elif`, `while`, `until`, `do`, `{`,
/// `!`), any `NAME=value` prefix and any of [`WRAPPERS`] with their listed
/// options. A string that names `brot` as a word but does not match, or
/// that the scanner cannot follow, is [`CommandMatch::Unclear`].
#[must_use]
pub fn command_match(command: &str, harness: Harness) -> CommandMatch {
    match shell_hook(command, harness, 0) {
        Some(e) => CommandMatch::Hook(e),
        None if names_brot(command) => CommandMatch::Unclear,
        None => CommandMatch::NoHook,
    }
}

/// [`command_match`] as "declares?": the event, or `None`.
#[must_use]
pub fn command_hook_event(command: &str, harness: Harness) -> Option<String> {
    match command_match(command, harness) {
        CommandMatch::Hook(e) => Some(e),
        CommandMatch::Unclear | CommandMatch::NoHook => None,
    }
}

/// A token of JavaScript-like source.
#[derive(Debug, PartialEq, Eq)]
enum Js {
    Str(String),
    /// A template literal (`` `…` ``), tagged or not.
    Tpl(String),
    Word(String),
    Punct(char),
}

/// Words after which `/` starts a regular expression, not a division.
const REGEX_AFTER: &[&str] = &[
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
];

/// Tokens of JavaScript-like source, comments removed. `None` when the
/// text cannot be read with certainty: an unclosed string, template,
/// comment or regular expression.
fn js_tokens(text: &str) -> Option<Vec<Js>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Js> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let rest: String = chars[i + 2..].iter().collect();
            let end = rest.find("*/")?;
            i += 2 + rest[..end].chars().count() + 2;
        } else if c == '\'' || c == '"' {
            let mut s = String::new();
            i += 1;
            loop {
                match *chars.get(i)? {
                    '\n' => return None,
                    '\\' => {
                        s.push(*chars.get(i + 1)?);
                        i += 2;
                    }
                    q if q == c => {
                        i += 1;
                        break;
                    }
                    other => {
                        s.push(other);
                        i += 1;
                    }
                }
            }
            out.push(Js::Str(s));
        } else if c == '`' {
            let mut s = String::new();
            let mut depth = 0usize;
            i += 1;
            loop {
                match *chars.get(i)? {
                    '\\' => {
                        s.push(*chars.get(i + 1)?);
                        i += 2;
                        continue;
                    }
                    '`' if depth == 0 => {
                        i += 1;
                        break;
                    }
                    '$' if chars.get(i + 1) == Some(&'{') => {
                        depth += 1;
                        s.push('$');
                    }
                    '}' if depth > 0 => {
                        depth -= 1;
                        s.push('}');
                    }
                    other => s.push(other),
                }
                i += 1;
            }
            out.push(Js::Tpl(s));
        } else if c == '/' {
            let regex = match out.last() {
                None => true,
                Some(Js::Punct(p)) => "(,=:[!&|?{};+-*%<>~^".contains(*p),
                Some(Js::Word(w)) => REGEX_AFTER.contains(&w.as_str()),
                Some(Js::Str(_) | Js::Tpl(_)) => false,
            };
            if regex {
                let mut class = false;
                i += 1;
                loop {
                    match *chars.get(i)? {
                        '\n' => return None,
                        '\\' => i += 1,
                        '[' => class = true,
                        ']' => class = false,
                        '/' if !class => break,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                while chars.get(i).is_some_and(char::is_ascii_alphabetic) {
                    i += 1;
                }
                out.push(Js::Word("/regex/".to_owned()));
            } else {
                out.push(Js::Punct('/'));
                i += 1;
            }
        } else if c.is_alphanumeric() || "_$.".contains(c) {
            let mut w = String::new();
            while chars
                .get(i)
                .is_some_and(|&c| c.is_alphanumeric() || "_$.".contains(c))
            {
                w.push(chars[i]);
                i += 1;
            }
            out.push(Js::Word(w));
        } else {
            out.push(Js::Punct(c));
            i += 1;
        }
    }
    Some(out)
}

/// The string elements an array literal starts with, from just after its
/// `[`.
fn array_strings(tokens: &[Js]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut k = 0;
    while let Some(Js::Str(s) | Js::Tpl(s)) = tokens.get(k) {
        out.push(s.as_str());
        if tokens.get(k + 1) != Some(&Js::Punct(',')) {
            break;
        }
        k += 2;
    }
    out
}

/// Whether a template literal runs as a tagged template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// Not a template, or a template right after an operator, a keyword
    /// or the start: a plain value.
    Untagged,
    /// Right after a name (`` $`…` ``, `` sh`…` ``): the tag function runs
    /// it, so it is code wherever it appears.
    Tagged,
    /// Right after `)` or `]` (`` $.cwd(d)`…` `` is tagged, `` if (x) `…` ``
    /// is not): brot cannot tell.
    Unsure,
}

/// The [`Tag`] of token `i`.
fn tag(tokens: &[Js], i: usize) -> Tag {
    if !matches!(tokens.get(i), Some(Js::Tpl(_))) {
        return Tag::Untagged;
    }
    match i.checked_sub(1).map(|k| &tokens[k]) {
        Some(Js::Word(w)) if w == "/regex/" => Tag::Unsure,
        Some(Js::Word(w)) if REGEX_AFTER.contains(&w.as_str()) => Tag::Untagged,
        Some(Js::Word(_)) => Tag::Tagged,
        Some(Js::Punct(')' | ']') | Js::Str(_) | Js::Tpl(_)) => Tag::Unsure,
        _ => Tag::Untagged,
    }
}

/// Whether a call named `name` logs its arguments: its last `.` part is
/// `log`, `info`, `warn`, `error`, `debug` or `trace` (`console.log`,
/// `client.app.log`, `logger.info`, a bare `log`).
fn is_logging_call(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or_default();
    matches!(last, "log" | "info" | "warn" | "error" | "debug" | "trace")
}

/// For each token, whether it is inside the arguments of a logging call:
/// its innermost enclosing call (a `(` right after a word) is one, through
/// any object, array or grouping brackets in between. A call or a
/// function body (`) {`, `=> {`) inside a logging call's arguments is not
/// logged; an arrow function's expression body (`() => expr`) is.
fn logged(tokens: &[Js]) -> Vec<bool> {
    let mut stack: Vec<bool> = Vec::new();
    let mut out = Vec::with_capacity(tokens.len());
    for (i, t) in tokens.iter().enumerate() {
        let inside = stack.last().copied().unwrap_or(false);
        out.push(inside);
        match t {
            Js::Punct('(') => stack.push(match i.checked_sub(1).map(|k| &tokens[k]) {
                Some(Js::Word(w)) => is_logging_call(w),
                _ => inside,
            }),
            // A function body (`) {`, `=> {`) runs code, not a logged
            // value.
            Js::Punct('{')
                if i.checked_sub(1).map(|k| &tokens[k]) == Some(&Js::Punct(')'))
                    || (i >= 2
                        && tokens[i - 1] == Js::Punct('>')
                        && tokens[i - 2] == Js::Punct('=')) =>
            {
                stack.push(false);
            }
            Js::Punct('[' | '{') => stack.push(inside),
            Js::Punct(')' | ']' | '}') => {
                stack.pop();
            }
            _ => {}
        }
    }
    out
}

/// The detection rule over a JavaScript/TypeScript plugin or extension's source
/// text (OpenCode, Pi, DeepSeek Harness Cordis plugins), comments removed
/// (`docs/hook-contract.md` §8): it declares the hook for `harness` when,
/// outside the arguments of a logging call ([`logged`]),
/// - a string literal is itself a shell command that matches
///   [`command_hook_event`] (`` $`brot hook opencode tool-after` ``,
///   `"brot hook pi " + e`, `"brot hook deepseek-harness " + e`);
/// - an array literal's leading string elements match [`brot_hook_event`]
///   (`["brot", "hook", "opencode", e]`); or
/// - a call's first argument is a `brot` string and its second an array
///   starting `"hook", "<harness>"` (`spawn("brot", ["hook", "pi", e])`,
///   `spawn("brot", ["hook", "deepseek-harness", e])`).
///
/// The logging rule applies to plain string and untagged template
/// literals only: a tagged template (`` $`…` ``, any `` tag`…` ``) runs its
/// text, so it counts wherever it appears; one brot cannot tell is tagged
/// (right after `)` or `]`) and that names brot gives
/// [`SourceMatch::Unclear`] inside a logging call.
///
/// Otherwise, a string literal outside a logging call that names `brot`
/// as a word ([`names_brot`]: `const BIN = "brot"`) gives
/// [`SourceMatch::Unclear`]; a logged string counts for nothing.
#[must_use]
pub fn js_plugin_match(text: &str, harness: Harness) -> SourceMatch {
    let Some(tokens) = js_tokens(text) else {
        return SourceMatch::Uncertain;
    };
    let logged = logged(&tokens);
    // A tagged template runs its text, so the logging rule skips it.
    let code = |i: usize| !logged[i] || tag(&tokens, i) == Tag::Tagged;
    let found = tokens.iter().enumerate().any(|(i, t)| {
        code(i)
            && match t {
                Js::Str(s) | Js::Tpl(s) => {
                    command_hook_event(s, harness).is_some()
                        || (i > 0
                            && tokens[i - 1] == Js::Punct('(')
                            && base(s) == "brot"
                            && tokens.get(i + 1) == Some(&Js::Punct(','))
                            && tokens.get(i + 2) == Some(&Js::Punct('['))
                            && {
                                let mut argv = vec![s.as_str()];
                                argv.extend(array_strings(&tokens[i + 3..]));
                                brot_hook_event(&argv, harness).is_some()
                            })
                }
                Js::Punct('[') => {
                    brot_hook_event(&array_strings(&tokens[i + 1..]), harness).is_some()
                }
                _ => false,
            }
    });
    // A string brot can check only as a value, or a template it cannot
    // tell is tagged, that names brot: unclear.
    let unclear = tokens.iter().enumerate().any(|(i, t)| {
        matches!(t, Js::Str(s) | Js::Tpl(s) if names_brot(s))
            && (code(i) || tag(&tokens, i) == Tag::Unsure)
    });
    if found {
        SourceMatch::Declares
    } else if unclear {
        SourceMatch::Unclear
    } else {
        SourceMatch::DoesNot
    }
}

/// [`js_plugin_match`] specialized to [`Harness::OpenCode`].
#[must_use]
pub fn opencode_plugin_match(text: &str) -> SourceMatch {
    js_plugin_match(text, Harness::OpenCode)
}

/// [`js_plugin_match`] specialized to [`Harness::Pi`].
#[must_use]
pub fn pi_extension_match(text: &str) -> SourceMatch {
    js_plugin_match(text, Harness::Pi)
}
/// [`opencode_plugin_match`] as "declares?": [`SourceMatch::Unclear`] is
/// reported as [`SourceMatch::DoesNot`].
#[must_use]
pub fn opencode_plugin_declares(text: &str) -> SourceMatch {
    match opencode_plugin_match(text) {
        SourceMatch::Unclear => SourceMatch::DoesNot,
        m => m,
    }
}

/// The literal string `id` property of an OpenCode plugin object (e.g.
/// `export default { id: "brot", … }` or `Plugin.define({ id: "brot", … })`),
/// comments removed. `None` when the file cannot be tokenized or declares no
/// literal string `id`.
#[must_use]
pub fn opencode_plugin_id(text: &str) -> Option<String> {
    let tokens = js_tokens(text)?;
    let is_id_key =
        |t: &Js| matches!(t, Js::Word(w) if w == "id") || matches!(t, Js::Str(s) if s == "id");
    for i in 0..tokens.len() {
        if matches!(&tokens[i], Js::Word(w) if w == "export")
            && matches!(tokens.get(i + 1), Some(Js::Word(w)) if w == "default")
        {
            let obj_start = match tokens.get(i + 2) {
                Some(Js::Punct('{')) => Some(i + 2),
                Some(Js::Word(_))
                    if tokens.get(i + 3) == Some(&Js::Punct('('))
                        && tokens.get(i + 4) == Some(&Js::Punct('{')) =>
                {
                    Some(i + 4)
                }
                _ => None,
            };
            if let Some(start) = obj_start {
                let mut depth = 0usize;
                for k in start..tokens.len() {
                    match &tokens[k] {
                        Js::Punct('{') => depth += 1,
                        Js::Punct('}') => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                break;
                            }
                        }
                        _ if depth == 1
                            && matches!(
                                tokens.get(k.saturating_sub(1)),
                                Some(Js::Punct('{' | ','))
                            )
                            && is_id_key(&tokens[k])
                            && tokens.get(k + 1) == Some(&Js::Punct(':')) =>
                        {
                            if let Some(Js::Str(s)) = tokens.get(k + 2)
                                && !s.is_empty()
                            {
                                return Some(s.clone());
                            }
                        }
                        _ => {}
                    }
                }
                return None;
            }
        }
    }
    for k in 1..tokens.len() {
        if matches!(tokens[k - 1], Js::Punct('{' | ','))
            && is_id_key(&tokens[k])
            && tokens.get(k + 1) == Some(&Js::Punct(':'))
            && let Some(Js::Str(s)) = tokens.get(k + 2)
            && !s.is_empty()
        {
            return Some(s.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declares(text: &str) -> bool {
        opencode_plugin_declares(text) == SourceMatch::Declares
    }

    #[test]
    fn the_argv_rule_needs_brot_hook_and_the_harness_in_a_row() {
        let ok: &[(&[&str], &str)] = &[
            (&["brot", "hook", "muse", "session-start"], "session-start"),
            (
                &["/opt/homebrew/bin/brot", "hook", "muse", "post-tool-use"],
                "post-tool-use",
            ),
            (&["env", "X=1", "brot", "hook", "muse", "x"], "x"),
            (&["brot", "hook", "muse"], ""),
        ];
        for (argv, event) in ok {
            assert_eq!(
                brot_hook_event(argv, Harness::Muse).as_deref(),
                Some(*event),
                "{argv:?}"
            );
        }
        let no: &[&[&str]] = &[
            &["brot", "hook", "codex", "session-start"],
            &["brotx", "hook", "muse", "x"],
            &["echo", "brot hook muse"],
            &["brot", "object", "hook", "muse"],
            &["python3", "capture.py", "muse", "SessionStart"],
            &[],
        ];
        for argv in no {
            assert_eq!(brot_hook_event(argv, Harness::Muse), None, "{argv:?}");
        }
    }

    #[test]
    fn the_command_rule_splits_like_a_shell() {
        assert_eq!(
            command_hook_event("brot hook claude-code session-start", Harness::ClaudeCode)
                .as_deref(),
            Some("session-start")
        );
        assert_eq!(
            command_hook_event(
                "'/Users/s/.cargo/bin/brot' hook claude-code post-tool-use 2>/dev/null",
                Harness::ClaudeCode
            )
            .as_deref(),
            Some("post-tool-use")
        );
        assert_eq!(
            command_hook_event("echo 'brot hook claude-code x'", Harness::ClaudeCode),
            None,
            "quoted text is one word"
        );
        assert_eq!(
            command_hook_event("brot hook claude-code 'x", Harness::ClaudeCode),
            None,
            "an unclosed quote declares nothing"
        );
    }

    #[test]
    fn the_opencode_rule_reads_literals_or_the_plain_command() {
        assert!(declares("await $`brot hook opencode tool-after`"));
        assert!(declares(
            "const p = Bun.spawn(['brot', 'hook', 'opencode', name], {stdin: 'pipe'})"
        ));
        assert!(declares(
            r#"spawn("/usr/local/bin/brot", ["hook", "opencode", "session-created"])"#
        ));
        assert!(!declares(
            "export default { id: 'other', async setup(ctx) { log('hook', 'opencode') } }"
        ));
        assert!(!declares(r#"spawn("brot", ["hook", "codex"])"#));
        assert!(!declares("const s = 'it\\'s brot"));
        assert!(
            declares(
                "// the plugin's shape\n/* it's */ run(\"brot\", [\"hook\", \"opencode\", e])"
            ),
            "an apostrophe in a comment opens no literal"
        );
    }

    #[test]
    fn the_pi_rule_reads_literals_and_rejects_other_harnesses() {
        assert_eq!(
            pi_extension_match(r#"spawn("brot", ["hook", "pi", event], { stdio: "pipe" })"#),
            SourceMatch::Declares
        );
        assert_eq!(
            pi_extension_match(r#"spawn("/opt/homebrew/bin/brot", ["hook", "pi", "pre-tool"])"#),
            SourceMatch::Declares
        );
        assert_eq!(
            pi_extension_match(r#"const argv = ["brot", "hook", "pi", "session-start"];"#),
            SourceMatch::Declares
        );
        assert_eq!(
            pi_extension_match(r#"spawn("brot", ["hook", "opencode", event])"#),
            SourceMatch::Unclear
        );
        assert_eq!(
            pi_extension_match(r#"const BIN = "brot"; spawn(BIN, ["hook", "pi", event])"#),
            SourceMatch::Unclear
        );
        assert_eq!(
            pi_extension_match(r#"console.log("brot hook pi session-start")"#),
            SourceMatch::DoesNot
        );
        assert_eq!(
            pi_extension_match("const s = 'unclosed brot"),
            SourceMatch::Uncertain
        );
    }

    fn source(trust: Trust) -> HookSource {
        HookSource {
            path: "/p".to_owned(),
            raw_path: PathBuf::from("/p"),
            scope: SourceScope::User,
            plugin: None,
            version: None,
            events: Vec::new(),
            trust,
            trust_reason: String::new(),
        }
    }

    #[test]
    fn per_declaration_consent_counts() {
        assert_eq!(Trust::of(2, 2), Trust::Trusted);
        assert_eq!(Trust::of(1, 2), Trust::PartlyTrusted);
        assert_eq!(Trust::of(0, 2), Trust::NotTrusted);
        assert_eq!(Trust::of(0, 0), Trust::NotTrusted);
    }

    /// Review G1(a): `brot` must be at a command position.
    #[test]
    fn brot_must_be_at_a_command_position() {
        let h = Harness::ClaudeCode;
        let yes = [
            ("brot hook claude-code session-start", "session-start"),
            (
                "cd /x && brot hook claude-code session-start",
                "session-start",
            ),
            ("true; brot hook claude-code x", "x"),
            ("false || brot hook claude-code x", "x"),
            ("cat p | brot hook claude-code x", "x"),
            ("X=1 Y=2 brot hook claude-code x", "x"),
            ("env X=1 brot hook claude-code x", "x"),
            ("exec /opt/homebrew/bin/brot hook claude-code x", "x"),
            ("command brot hook claude-code x", "x"),
            ("nohup brot hook claude-code x", "x"),
            ("true&&brot hook claude-code x", "x"),
        ];
        for (c, e) in yes {
            assert_eq!(command_hook_event(c, h).as_deref(), Some(e), "{c}");
        }
        let no = [
            "echo brot hook claude-code session-start",
            "grep -r brot hook claude-code .",
            "echo brot hook claude-code is installed",
            "echo '&&' brot hook claude-code x",
            "echo \\; brot hook claude-code x",
            "brot hook claude-code-next x",
            "notbrot hook claude-code x",
            "sudo brot hook claude-code x",
        ];
        for c in no {
            assert_eq!(command_hook_event(c, h), None, "{c}");
        }
        assert_eq!(
            brot_hook_event(&["echo", "brot", "hook", "muse"], Harness::Muse),
            None
        );
        assert_eq!(
            brot_hook_event(
                &["/usr/bin/env", "brot", "hook", "muse", "x"],
                Harness::Muse
            )
            .as_deref(),
            Some("x")
        );
    }

    /// Review G1(b), G2(a): OpenCode source is read as code.
    #[test]
    fn opencode_rule_reads_code_not_text() {
        let no = [
            "// TODO: call brot hook opencode\nexport default {}",
            "/* brot hook opencode */ export default {}",
            "const s = 'notbrot hook opencode-next'",
            "log('brot'); log('hook'); log('opencode')",
            "f('brot', 'hook', 'opencode')",
            "const a = ['x', 'brot', 'hook', 'opencode']",
        ];
        for t in no {
            assert_eq!(opencode_plugin_declares(t), SourceMatch::DoesNot, "{t}");
        }
        let yes = [
            "Bun.spawn(['brot', 'hook', 'opencode', e])",
            "spawn('/usr/local/bin/brot', ['hook', 'opencode', e], {})",
            "await $`brot hook opencode tool-after`",
            "execSync('brot hook opencode ' + e)",
            "const q = /'/g; Bun.spawn([\"brot\", \"hook\", \"opencode\", e])",
            "const r = a / b; const s = c / d; Bun.spawn(['brot', 'hook', 'opencode'])",
        ];
        for t in yes {
            assert_eq!(opencode_plugin_declares(t), SourceMatch::Declares, "{t}");
        }
        for t in ["const s = 'unclosed", "x = /abc\n", "/* never closed"] {
            assert_eq!(opencode_plugin_declares(t), SourceMatch::Uncertain, "{t}");
        }
    }

    /// Review G1(c): a mix of consent states is shown as mixed.
    #[test]
    fn a_mix_is_mixed_never_the_most_permissive() {
        let config = |ts: &[Trust]| HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources: ts.iter().copied().map(source).collect(),
            read: Vec::new(),
            plugin_files_read: 0,
            hooks_disabled: None,
        };
        assert_eq!(
            config(&[Trust::Trusted, Trust::Trusted]).trust(),
            Some(Trust::Trusted)
        );
        for mix in [
            [Trust::NotApplicable, Trust::NotTrusted],
            [Trust::Trusted, Trust::NotTrusted],
            [Trust::Trusted, Trust::NotApplicable],
            [Trust::Unknown, Trust::NotTrusted],
        ] {
            assert_eq!(config(&mix).trust(), Some(Trust::Mixed), "{mix:?}");
        }
    }

    /// P08-T03(a): shell keywords and the listed wrappers' options before
    /// `brot`, and a subshell, are command positions.
    #[test]
    fn keywords_wrapper_options_and_subshells_are_command_positions() {
        let h = Harness::ClaudeCode;
        let yes = [
            (
                "if command -v brot >/dev/null; then brot hook claude-code session-start; fi",
                "session-start",
            ),
            ("{ brot hook claude-code x; }", "x"),
            ("! brot hook claude-code x", "x"),
            ("env -i brot hook claude-code x", "x"),
            ("env -i X=1 brot hook claude-code x", "x"),
            ("time -p brot hook claude-code x", "x"),
            ("command -p brot hook claude-code x", "x"),
            ("exec -c brot hook claude-code x", "x"),
            ("nohup -- brot hook claude-code x", "x"),
            ("while true; do brot hook claude-code x; done", "x"),
            ("(cd /x && brot hook claude-code x)", "x"),
            (">/dev/null brot hook claude-code x", "x"),
            ("brot hook claude-code x 2>&1", "x"),
        ];
        for (c, e) in yes {
            assert_eq!(command_hook_event(c, h).as_deref(), Some(e), "{c}");
            assert_eq!(command_match(c, h), CommandMatch::Hook(e.to_owned()), "{c}");
        }
        assert_eq!(
            brot_hook_event(&["env", "-i", "brot", "hook", "muse", "x"], Harness::Muse).as_deref(),
            Some("x")
        );
    }

    /// P08-T03: a `brot` word the rule does not match is unclear, never a
    /// plain "no hook"; heredoc bodies and redirection targets are not
    /// commands.
    #[test]
    fn a_brot_word_the_rule_does_not_match_is_unclear() {
        let h = Harness::ClaudeCode;
        let unclear = [
            "cat <<EOF\nbrot hook claude-code x\nEOF",
            "cat <<-'EOF'\n\tbrot hook claude-code x\n\tEOF",
            "echo hi >& brot hook claude-code x",
            "echo hi > brot hook claude-code x",
            "command -v brot hook claude-code x",
            "env -u X brot hook claude-code x",
            "exec -a name brot hook claude-code x",
            "sudo brot hook claude-code x",
            "sh -c 'brot hook claude-code x'",
            "echo brot hook claude-code is installed",
            "'if' brot hook claude-code x",
            "brot hook claude-code 'x",
            "cat <<EOF\nbrot hook claude-code x\n",
        ];
        for c in unclear {
            assert_eq!(command_hook_event(c, h), None, "{c}");
            assert_eq!(command_match(c, h), CommandMatch::Unclear, "{c}");
        }
        for c in [
            "afplay /x.aiff",
            "brotli -d x",
            "notbrot hook claude-code x",
            "",
        ] {
            assert_eq!(command_match(c, h), CommandMatch::NoHook, "{c}");
        }
        assert_eq!(
            argv_match(&["sudo", "brot", "hook", "muse", "x"], Harness::Muse),
            CommandMatch::Unclear
        );
        assert_eq!(
            argv_match(&["/opt/x/brot.sh", "hook", "muse"], Harness::Muse),
            CommandMatch::NoHook
        );
    }

    /// P08-T03: an OpenCode string brot cannot check is unclear; one that
    /// is only logged is neither a declaration nor unclear.
    #[test]
    fn opencode_constants_are_unclear_and_logged_strings_do_not_count() {
        let unclear = [
            r#"const BIN = "brot"; spawn(BIN, ["hook", "opencode", e])"#,
            "f('brot', 'hook', 'opencode')",
            "const a = ['x', 'brot', 'hook', 'opencode']",
            "execSync('sudo brot hook opencode ' + e)",
        ];
        for t in [
            "console.log($.cwd(d)`brot hook opencode x`)",
            "console.log(a[0]`brot hook opencode x`)",
        ] {
            assert_eq!(opencode_plugin_match(t), SourceMatch::Unclear, "{t}");
        }
        for t in unclear {
            assert_eq!(opencode_plugin_match(t), SourceMatch::Unclear, "{t}");
            assert_eq!(opencode_plugin_declares(t), SourceMatch::DoesNot, "{t}");
        }
        let logged = [
            r#"console.log("brot hook opencode session-created")"#,
            "log('brot'); log('hook'); log('opencode')",
            r#"await client.app.log({ body: { message: "brot hook opencode " + e } })"#,
            "logger.info(['brot', 'hook', 'opencode', e])",
            r#"console.error("x", ("brot hook opencode x"))"#,
            "console.log(`brot hook opencode x`)",
            "console.log(await `brot hook opencode x`)",
        ];
        for t in logged {
            assert_eq!(opencode_plugin_match(t), SourceMatch::DoesNot, "{t}");
        }
        let still = [
            r#"console.log(spawn("brot", ["hook", "opencode", e]))"#,
            r#"if (ok) { Bun.spawn(["brot", "hook", "opencode", e]) }"#,
            "await $`brot hook opencode tool-after`; console.log('brot')",
            "logger.debug(() => { $`brot hook opencode x` })",
            "console.log(await $`brot hook opencode tool-after`)",
            "console.log(sh`brot hook opencode tool-after`)",
            "log(function () { spawn('brot', ['hook', 'opencode', e]) })",
        ];
        for t in still {
            assert_eq!(opencode_plugin_match(t), SourceMatch::Declares, "{t}");
        }
    }

    #[test]
    fn opencode_plugin_id_reads_literal_id() {
        assert_eq!(
            opencode_plugin_id("export default { id: 'brot', async setup() {} }").as_deref(),
            Some("brot")
        );
        assert_eq!(
            opencode_plugin_id(
                "// id: 'comment'\nexport default Plugin.define({ async setup() { const o = { id: 'inner' }; }, \"id\": \"brot-opencode\" });"
            )
            .as_deref(),
            Some("brot-opencode")
        );
        assert_eq!(
            opencode_plugin_id(
                "const plugin = { id: 'brot', async setup() {} }; export default plugin;"
            )
            .as_deref(),
            Some("brot")
        );
        assert_eq!(
            opencode_plugin_id("export default { async setup() { const o = { id: 'inner' }; } }"),
            None
        );
        assert_eq!(opencode_plugin_id("export default { id: SOME_VAR }"), None);
        assert_eq!(opencode_plugin_id("const s = 'unclosed"), None);
    }

    #[test]
    fn integration_report_is_lazy_and_memoizes_per_harness() {
        let port = FakeHarnessConfig::new();
        port.set(
            Harness::ClaudeCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![source(Trust::Trusted)],
                read: vec!["/c/settings.json".to_owned()],
                plugin_files_read: 0,
                hooks_disabled: None,
            },
        );
        let report = IntegrationReport::new(&port);
        assert!(
            port.calls().is_empty(),
            "constructing IntegrationReport must perform zero probes"
        );

        let first = report.summary(Harness::ClaudeCode);
        assert_eq!(first.declaration, Declaration::Declared);
        assert_eq!(first.trust, Some(Trust::Trusted));
        assert_eq!(first.sources, 1);
        assert_eq!(port.calls(), vec![Harness::ClaudeCode]);

        // Second lookup via both inherent method and HarnessConfigPort trait hits cache.
        let _ = report.hook_config(Harness::ClaudeCode);
        let _ = HarnessConfigPort::hook_config(&report, Harness::ClaudeCode);
        assert_eq!(
            port.calls(),
            vec![Harness::ClaudeCode],
            "repeated queries for the same harness must not re-probe"
        );

        // `all()` probes only the remaining 7 harnesses once each.
        let all = report.all();
        assert_eq!(all.len(), KNOWN_HARNESSES.len());
        assert_eq!(port.calls().len(), KNOWN_HARNESSES.len());
    }
}
