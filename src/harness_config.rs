//! The read-only harness configuration adapter for `doctor` (design §10.5;
//! FR-HOOK-9, 17; V6).
//!
//! It reads only the files design §10.5 names for the installed versions
//! (Claude Code 2.1.325, Codex 0.169.0, Muse 1.4.20, OpenCode 2.5.1,
//! Antigravity 1.5.16, Borg One, Pi 1.10.0, DeepSeek Harness 0.3.0-rc.4), and in
//! them looks only for a brot hook declaration, by the rule in
//! [`bitrot_sanitation_core::harness_config`]. It runs no harness, opens
//! every file read-only with a size bound, and writes, creates, and repairs
//! nothing. A reason never quotes a file: a parse error's text can echo the
//! line it failed on, and these files hold credentials, so only fixed text
//! and paths are reported.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use bitrot_sanitation_core::harness_config::{
    CommandMatch, ConsentBlockCause, Declaration, HookConfig, HookSource, SourceMatch, SourceScope,
    Trust, argv_match, command_match, js_plugin_match, names_brot, opencode_plugin_id,
    opencode_plugin_match, pi_extension_match,
};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::HarnessConfigPort;
use serde_json::{Map, Value};

/// The most bytes read from one configuration file.
const MAX_FILE: u64 = 1024 * 1024;
/// The most plugin installs (Claude Code, Muse) or plugin files (OpenCode)
/// read.
const MAX_PLUGINS: usize = 200;
/// OpenCode plugin file extensions.
const PLUGIN_EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "ts", "mts", "cts"];

/// The harness configuration directories, resolved once from the
/// environment. `None` when neither the harness's variable nor `HOME`
/// gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessConfigFiles {
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    pub claude_code: Option<PathBuf>,
    /// `CODEX_HOME`, else `~/.codex`.
    pub codex: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME/muse`, else `~/.config/muse`.
    pub muse_config: Option<PathBuf>,
    /// `$XDG_DATA_HOME/muse`, else `~/.local/share/muse`.
    pub muse_data: Option<PathBuf>,
    /// `OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else
    /// `~/.config/opencode`.
    pub opencode: Option<PathBuf>,
    /// `$XDG_CACHE_HOME/opencode`, else `~/.cache/opencode` (OpenCode's
    /// cached npm/git plugin packages).
    pub opencode_cache: Option<PathBuf>,
    /// `~/.opencode`, scanned when `OPENCODE_CONFIG_DIR` is not set
    /// (OpenCode also auto-discovers `~/.opencode/plugins/`).
    pub opencode_home: Option<PathBuf>,
    /// `~/.gemini/config` (Antigravity global `hooks.json`, `config.json`,
    /// and `plugins/`).
    pub antigravity: Option<PathBuf>,
    /// `~/.borg1` (Borg One global `config.toml` and `trust.toml`).
    pub borg1: Option<PathBuf>,
    /// `PI_CODING_AGENT_DIR`, else `~/.pi/agent` (Pi global `extensions/`,
    /// `settings.json`, `trust.json`, and installed `packages`).
    pub pi: Option<PathBuf>,
    /// `DSH_HOME`, else `~/.dsh` (DeepSeek Harness `cordis.patch.yml` and
    /// `profiles/*/{cordis.patch.yml,package.json}`).
    pub deepseek_harness: Option<PathBuf>,
    /// Optional workspace root whose workspace-level hook/plugin files are
    /// also scanned (Antigravity `.agents/`, OpenCode `opencode.json[c]` and
    /// `.opencode/`, Borg One `.borg1/config.toml`, and Pi `.pi/`).
    pub workspace: Option<PathBuf>,
    /// `HOME`, for expanding `~/` paths inside Pi's `settings.json`.
    home: Option<PathBuf>,
}

impl HarnessConfigFiles {
    /// Resolve from `var` (the process environment, or a test's table). An
    /// empty value is unset.
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let get = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = get("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        let config_home = get("XDG_CONFIG_HOME").or_else(|| under_home(".config"));
        let data_home = get("XDG_DATA_HOME").or_else(|| under_home(".local/share"));
        let cache_home = get("XDG_CACHE_HOME").or_else(|| under_home(".cache"));
        let opencode_override = get("OPENCODE_CONFIG_DIR");
        let pi = match var("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_env(raw, home.as_deref()),
            None => under_home(".pi/agent"),
        };
        // DeepSeek Harness treats whitespace-only `DSH_HOME` as unset,
        // preserves whitespace in nonblank values, and expands leading
        // `~` / `~/` against `HOME` (`resolveDshHome`).
        let deepseek_harness = var("DSH_HOME")
            .and_then(|v| {
                if v.to_str().is_some_and(|s| s.trim().is_empty()) {
                    return None;
                }
                expand_tilde_env(v, home.as_deref())
            })
            .or_else(|| under_home(".dsh"));
        Self {
            claude_code: get("CLAUDE_CONFIG_DIR").or_else(|| under_home(".claude")),
            codex: get("CODEX_HOME").or_else(|| under_home(".codex")),
            muse_config: config_home.as_ref().map(|d| d.join("muse")),
            muse_data: data_home.map(|d| d.join("muse")),
            opencode: opencode_override
                .clone()
                .or_else(|| config_home.map(|d| d.join("opencode"))),
            opencode_cache: cache_home.map(|d| d.join("opencode")),
            opencode_home: opencode_override
                .is_none()
                .then(|| under_home(".opencode"))
                .flatten(),
            antigravity: under_home(".gemini/config"),
            borg1: under_home(".borg1"),
            pi,
            deepseek_harness,
            workspace: None,
            home,
        }
    }

    /// Also scan workspace-level hooks and plugins (Antigravity `<cwd>/.agents`,
    /// OpenCode `<cwd>/opencode.json[c]` and `<cwd>/.opencode`, Borg One
    /// `<repo>/.borg1`, and Pi `<cwd>/.pi`).
    #[must_use]
    pub fn with_workspace(mut self, cwd: Option<PathBuf>) -> Self {
        self.workspace = cwd;
        self
    }
}

impl HarnessConfigPort for HarnessConfigFiles {
    fn hook_config(&self, harness: Harness) -> HookConfig {
        let no_dir = |var: &str| {
            HookConfig::unknown(
                format!("no configuration directory: neither {var} nor HOME is set"),
                Vec::new(),
            )
        };
        match harness {
            Harness::ClaudeCode => self.claude_code.as_deref().map_or_else(
                || no_dir("CLAUDE_CONFIG_DIR"),
                |dir| claude_code(dir, self.workspace.as_deref()),
            ),
            Harness::Codex => self.codex.as_deref().map_or_else(
                || no_dir("CODEX_HOME"),
                |dir| codex(dir, self.workspace.as_deref()),
            ),
            Harness::Muse => match (&self.muse_config, &self.muse_data) {
                (Some(c), Some(d)) => muse(c, d),
                _ => no_dir("XDG_CONFIG_HOME/XDG_DATA_HOME"),
            },
            Harness::OpenCode => self.opencode.as_deref().map_or_else(
                || no_dir("OPENCODE_CONFIG_DIR"),
                |dir| {
                    opencode(
                        dir,
                        self.opencode_cache.as_deref(),
                        self.opencode_home.as_deref(),
                        self.workspace.as_deref(),
                    )
                },
            ),
            Harness::Antigravity => self.antigravity.as_deref().map_or_else(
                || HookConfig::unknown("no configuration directory: HOME is not set", Vec::new()),
                |dir| antigravity(dir, self.workspace.as_deref()),
            ),
            Harness::Borg1 => self.borg1.as_deref().map_or_else(
                || HookConfig::unknown("no configuration directory: HOME is not set", Vec::new()),
                |dir| borg1(dir, self.workspace.as_deref()),
            ),
            Harness::Pi => self.pi.as_deref().map_or_else(
                || no_dir("PI_CODING_AGENT_DIR"),
                |dir| pi(dir, self.home.as_deref(), self.workspace.as_deref()),
            ),
            Harness::DeepSeekHarness => self
                .deepseek_harness
                .as_deref()
                .map_or_else(|| no_dir("DSH_HOME"), deepseek_harness),
            Harness::Other => {
                HookConfig::not_declared("brot has no hook for this harness", Vec::new())
            }
        }
    }
}

/// How a file is named in the report: by its path when it is one of the
/// fixed files design §10.5 names, or by a label when it is a plugin's file
/// found through a registry, whose path would reveal what else is
/// installed.
struct Named<'a> {
    path: &'a Path,
    shown: bool,
    name: String,
}

/// A fixed file, reported by its path.
fn fixed(path: &Path) -> Named<'_> {
    Named {
        path,
        shown: true,
        name: path.display().to_string(),
    }
}

/// A plugin's file, reported only as `label`.
fn plugin_file<'a>(path: &'a Path, label: String) -> Named<'a> {
    Named {
        path,
        shown: false,
        name: label,
    }
}

/// The findings for one harness, turned into a [`HookConfig`] at the end.
#[derive(Default)]
struct Scan {
    read: Vec<String>,
    plugin_files: usize,
    sources: Vec<HookSource>,
    failures: Vec<String>,
    hooks_disabled: Option<String>,
}

/// What a read gave: `Ok(None)` for a missing file; `Err(())` when it
/// failed, the reason already noted.
type Found<T> = Result<Option<T>, ()>;

impl Scan {
    /// Read the file (at most [`MAX_FILE`] bytes, read-only), noting it.
    fn bytes(&mut self, f: &Named<'_>) -> Found<Vec<u8>> {
        if f.shown {
            self.read.push(f.name.clone());
        } else {
            self.plugin_files += 1;
        }
        read_bounded(f.path).map_err(|why| self.fail(f, why))
    }

    /// Read and parse the file as JSON.
    fn json(&mut self, f: &Named<'_>) -> Found<Value> {
        match self.bytes(f)? {
            None => Ok(None),
            Some(b) => match serde_json::from_slice::<Value>(&b) {
                Ok(v) => Ok(Some(v)),
                // The parse error's text is not kept: it can quote the file.
                Err(_) => {
                    self.fail(f, "is not valid JSON");
                    Err(())
                }
            },
        }
    }

    /// Read the file as a JSON object.
    fn object(&mut self, f: &Named<'_>) -> Found<Map<String, Value>> {
        match self.json(f)? {
            None => Ok(None),
            Some(Value::Object(o)) => Ok(Some(o)),
            Some(_) => {
                self.shape(f, "not an object");
                Err(())
            }
        }
    }

    /// Read and parse the file as a JSONC object (comments and trailing commas
    /// allowed; parse errors are never quoted).
    fn jsonc_object(&mut self, f: &Named<'_>) -> Found<Map<String, Value>> {
        match self.bytes(f)? {
            None => Ok(None),
            Some(b) => {
                let Ok(clean) = strip_jsonc(&b) else {
                    self.fail(f, "is not valid JSONC");
                    return Err(());
                };
                match serde_json::from_slice::<Value>(&clean) {
                    Ok(Value::Object(o)) => Ok(Some(o)),
                    Ok(_) => {
                        self.shape(f, "not an object");
                        Err(())
                    }
                    Err(_) => {
                        self.fail(f, "is not valid JSONC");
                        Err(())
                    }
                }
            }
        }
    }

    fn fail(&mut self, f: &Named<'_>, what: impl std::fmt::Display) {
        self.failures.push(format!("{} {what}", f.name));
    }

    /// The file holds a `brot` command the detection rule cannot check
    /// (P08-T03): fixed text, never the command.
    fn unclear(&mut self, f: &Named<'_>) {
        self.failures.push(format!("{}: {UNCLEAR}", f.name));
    }

    fn shape(&mut self, f: &Named<'_>, what: &str) {
        self.fail(f, format!("is not in the expected format ({what})"));
    }

    fn finish(self, none: String) -> HookConfig {
        let mut config = if !self.sources.is_empty() {
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: self.sources,
                read: self.read,
                plugin_files_read: 0,
                hooks_disabled: None,
            }
        } else if self.failures.is_empty() {
            HookConfig::not_declared(none, self.read)
        } else {
            HookConfig::unknown(self.failures.join("; "), self.read)
        };
        config.plugin_files_read = self.plugin_files;
        config.hooks_disabled = self.hooks_disabled;
        config
    }
}

/// The text of a failed read, without the path (the caller names the
/// file).
fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let fail = |e: &std::io::Error| format!("could not be read ({})", e.kind());
    // The type first, so a FIFO or device is never opened; the open is
    // non-blocking as well, in case the path changes in between.
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(&e)),
        Ok(m) if !m.is_file() => return Err("is not a regular file".to_owned()),
        Ok(_) => {}
    }
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(&e)),
    };
    if !file.metadata().map_err(|e| fail(&e))?.is_file() {
        return Err("is not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| fail(&e))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_FILE {
        return Err("is larger than 1 MiB".to_owned());
    }
    Ok(Some(bytes))
}

/// A value copied from a harness file into the report (a plugin name, a
/// version, an event name): kept only when it is at most 64 characters of
/// `[A-Za-z0-9._@:+-]`, so no file can put arbitrary text in the report.
fn token(s: &str) -> Option<String> {
    (!s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@:+-".contains(c)))
    .then(|| s.to_owned())
}

/// Why a file with a `brot` command the rule cannot check is `unknown`.
const UNCLEAR: &str = "a brot command is present but not in a form brot can check";

/// The rule's result for one `command` value: a shell string or an
/// argument vector.
fn command_event(command: Option<&Value>, harness: Harness) -> CommandMatch {
    match command {
        Some(Value::String(c)) => command_match(c, harness),
        Some(Value::Array(argv)) => {
            let argv: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
            argv_match(&argv, harness)
        }
        _ => CommandMatch::NoHook,
    }
}

/// What the `command` values of one file declare.
#[derive(Default)]
struct Commands {
    /// The brot events, without repeats.
    events: Vec<String>,
    /// At least one brot hook was found.
    found: bool,
    /// At least one command names `brot` in a form the rule cannot check.
    unclear: bool,
}

impl Commands {
    /// Add one command's result. A hook with no event named counts as
    /// found and adds no name.
    fn push(&mut self, hit: CommandMatch) {
        match hit {
            CommandMatch::Hook(e) => {
                self.found = true;
                if let Some(e) = token(&e)
                    && !self.events.contains(&e)
                {
                    self.events.push(e);
                }
            }
            CommandMatch::Unclear => self.unclear = true,
            CommandMatch::NoHook => {}
        }
    }
}

/// The brot commands of a settings-style `hooks` object (Claude Code,
/// Codex `hooks.json`, Muse settings): `{"<Event>": [{"matcher", "hooks":
/// [{"type", "command"}]}]}`. `Err` when its shape is not that.
fn settings_hooks(hooks: &Value, harness: Harness) -> Result<Commands, &'static str> {
    let groups = hooks.as_object().ok_or("hooks is not an object")?;
    let mut out = Commands::default();
    for list in groups.values() {
        for group in list.as_array().ok_or("an event is not a list")? {
            let handlers = group
                .get("hooks")
                .and_then(Value::as_array)
                .ok_or("an event entry has no hooks list")?;
            for h in handlers {
                out.push(command_event(h.get("command"), harness));
            }
        }
    }
    Ok(out)
}

fn source(
    path: &Path,
    plugin: Option<&str>,
    version: Option<&str>,
    events: Vec<String>,
    trust: Trust,
    why: String,
    block_causes: Vec<ConsentBlockCause>,
) -> HookSource {
    source_scoped(
        path,
        SourceScope::User,
        plugin,
        version,
        events,
        trust,
        why,
        block_causes,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal HookSource builder mirroring HookSource fields"
)]
fn source_scoped(
    path: &Path,
    scope: SourceScope,
    plugin: Option<&str>,
    version: Option<&str>,
    mut events: Vec<String>,
    trust: Trust,
    why: String,
    block_causes: Vec<ConsentBlockCause>,
) -> HookSource {
    events.sort();
    HookSource {
        path: path.display().to_string(),
        raw_path: path.to_path_buf(),
        scope,
        plugin: plugin.and_then(token),
        version: version.and_then(token),
        events,
        trust,
        trust_reason: why,
        block_causes,
    }
}

/// A settings file's own `hooks` (no consent step for settings hooks).
fn settings_source(scan: &mut Scan, path: &Path, settings: &Map<String, Value>, harness: Harness) {
    settings_source_scoped(scan, path, SourceScope::User, settings, harness);
}

fn settings_source_scoped(
    scan: &mut Scan,
    path: &Path,
    scope: SourceScope,
    settings: &Map<String, Value>,
    harness: Harness,
) {
    let Some(h) = settings.get("hooks") else {
        return;
    };
    match settings_hooks(h, harness) {
        Err(what) => scan.shape(&fixed(path), what),
        Ok(c) => {
            if c.unclear {
                scan.unclear(&fixed(path));
            }
            if c.found {
                scan.sources.push(source_scoped(
                    path,
                    scope,
                    None,
                    None,
                    c.events,
                    Trust::NotApplicable,
                    "settings hooks run without a consent step".to_owned(),
                    Vec::new(),
                ));
            }
        }
    }
}

/// Claude Code: `settings.json` (`hooks`, `enabledPlugins`), the plugin
/// registry `plugins/installed_plugins.json` (`plugins.<name>[] = {scope,
/// installPath, version, …}`), and each installed plugin's
/// `hooks/hooks.json`, plus optional workspace `<ws>/.claude/settings.json`.
/// A plugin runs when `enabledPlugins.<name>` is true.
fn claude_code(dir: &Path, workspace: Option<&Path>) -> HookConfig {
    let mut scan = Scan::default();
    let settings_path = dir.join("settings.json");
    let registry_path = dir.join("plugins").join("installed_plugins.json");
    let settings = scan.object(&fixed(&settings_path));
    if let Ok(Some(s)) = &settings {
        settings_source(&mut scan, &settings_path, s, Harness::ClaudeCode);
        // Claude Code's documented switch for every hook; nothing else in
        // the settings is interpreted (no capture confirms its effect).
        if s.get("disableAllHooks").and_then(Value::as_bool) == Some(true) {
            scan.hooks_disabled = Some(settings_path.display().to_string());
        }
    }
    let settings_name = settings_path.display().to_string();
    let enabled = |name: &str| -> (Trust, String, Vec<ConsentBlockCause>) {
        match &settings {
            Err(()) => (
                Trust::Unknown,
                format!("{settings_name} could not be read"),
                vec![ConsentBlockCause::PluginDisabled],
            ),
            Ok(None) => (
                Trust::Unknown,
                format!("there is no {settings_name}"),
                vec![ConsentBlockCause::PluginDisabled],
            ),
            Ok(Some(s)) => match s
                .get("enabledPlugins")
                .and_then(|m| m.get(name))
                .and_then(Value::as_bool)
            {
                Some(true) => (
                    Trust::Trusted,
                    format!("enabled in {settings_name} enabledPlugins"),
                    Vec::new(),
                ),
                Some(false) => (
                    Trust::NotTrusted,
                    format!("disabled in {settings_name} enabledPlugins"),
                    vec![ConsentBlockCause::PluginDisabled],
                ),
                None => (
                    Trust::Unknown,
                    format!("not listed in {settings_name} enabledPlugins"),
                    vec![ConsentBlockCause::PluginDisabled],
                ),
            },
        }
    };
    if let Ok(Some(registry)) = scan.object(&fixed(&registry_path)) {
        let mut installs = Vec::new();
        match registry.get("plugins").and_then(Value::as_object) {
            None => scan.shape(&fixed(&registry_path), "no plugins object"),
            Some(plugins) => {
                for (name, list) in plugins {
                    match list.as_array() {
                        None => scan.shape(&fixed(&registry_path), "a plugin entry is not a list"),
                        Some(list) => installs.extend(list.iter().map(|i| (name, i))),
                    }
                }
            }
        }
        if installs.len() > MAX_PLUGINS {
            scan.fail(
                &fixed(&registry_path),
                format!("lists more than {MAX_PLUGINS} installs; not every one was read"),
            );
        }
        for (name, install) in installs.into_iter().take(MAX_PLUGINS) {
            let scope = install
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("user");
            // H10: Check project/local `projectPath` BEFORE reading plugin files
            // so a broken/malformed plugin in repo A never affects repo B.
            if scope != "user"
                && let Some(pp) = install.get("projectPath").and_then(Value::as_str)
            {
                let matches_ws = workspace.is_some_and(|ws| {
                    let ws_canon = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
                    let pp_path = Path::new(pp);
                    let pp_canon =
                        std::fs::canonicalize(pp_path).unwrap_or_else(|_| pp_path.to_path_buf());
                    ws_canon == pp_canon
                });
                if !matches_ws {
                    continue;
                }
            }
            let Some(root) = install
                .get("installPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            else {
                scan.shape(
                    &fixed(&registry_path),
                    "an install has no absolute installPath",
                );
                continue;
            };
            let hooks_path = root.join("hooks").join("hooks.json");
            let file = plugin_file(
                &hooks_path,
                format!(
                    "a plugin's hooks/hooks.json listed in {}",
                    registry_path.display()
                ),
            );
            let Ok(Some(hooks)) = scan.object(&file) else {
                continue;
            };
            let Some(h) = hooks.get("hooks") else {
                scan.shape(&file, "no hooks object");
                continue;
            };
            let events = match settings_hooks(h, Harness::ClaudeCode) {
                Err(what) => {
                    scan.shape(&file, what);
                    continue;
                }
                Ok(c) => {
                    if c.unclear {
                        scan.unclear(&file);
                    }
                    if !c.found {
                        continue;
                    }
                    c.events
                }
            };
            let (trust, why, causes) = if scope == "user" {
                enabled(name)
            } else {
                (
                    Trust::Unknown,
                    format!(
                        "installed for scope {}; that scope's settings are not read",
                        if matches!(scope, "project" | "local") {
                            scope
                        } else {
                            "other than user"
                        }
                    ),
                    vec![ConsentBlockCause::PluginDisabled],
                )
            };
            let version = install.get("version").and_then(Value::as_str);
            let source_scope = if scope == "user" {
                SourceScope::User
            } else {
                SourceScope::Workspace
            };
            scan.sources.push(source_scoped(
                &hooks_path,
                source_scope,
                Some(name),
                version,
                events,
                trust,
                why,
                causes,
            ));
        }
    }
    if let Some(ws) = workspace {
        let ws_claude = ws.join(".claude");
        if ws_claude != dir {
            let ws_settings = ws_claude.join("settings.json");
            if let Ok(Some(s)) = scan.object(&fixed(&ws_settings)) {
                settings_source_scoped(
                    &mut scan,
                    &ws_settings,
                    SourceScope::Workspace,
                    &s,
                    Harness::ClaudeCode,
                );
            }
        }
    }
    let none = format!(
        "no brot hook command (brot hook claude-code …) in {settings_name} or in the \
         hooks/hooks.json of the plugins listed in {}",
        registry_path.display()
    );
    scan.finish(none)
}

/// The brot commands of a `config.toml` `[hooks]` table, and whether any
/// `[hooks.state.*]` entry records a `trusted_hash`. `Err` when the shape
/// is not the documented one.
fn codex_toml(hooks: &toml::Table) -> Result<(Commands, bool), &'static str> {
    let (mut commands, mut trusted) = (Commands::default(), false);
    for (key, value) in hooks {
        if key == "state" {
            let state = value.as_table().ok_or("hooks.state is not a table")?;
            trusted = state.values().any(|v| {
                v.get("trusted_hash")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|h| !h.is_empty())
            });
            continue;
        }
        for group in value.as_array().ok_or("a [hooks] event is not a list")? {
            let handlers = group
                .get("hooks")
                .and_then(toml::Value::as_array)
                .ok_or("a [hooks] entry has no hooks list")?;
            for h in handlers {
                commands.push(match h.get("command") {
                    Some(toml::Value::String(c)) => command_match(c, Harness::Codex),
                    Some(toml::Value::Array(a)) => {
                        let argv: Vec<&str> = a.iter().filter_map(toml::Value::as_str).collect();
                        argv_match(&argv, Harness::Codex)
                    }
                    _ => CommandMatch::NoHook,
                });
            }
        }
    }
    Ok((commands, trusted))
}

/// Codex: `hooks.json` (settings shape) and `config.toml` (`[hooks]`, with
/// trust in `[hooks.state."<path>:<event>:<n>:<n>"] trusted_hash`). Codex
/// runs a non-managed hook only once its definition's hash is trusted;
/// brot does not compute that hash, so trust is "not trusted" only when no
/// trust is recorded at all, and otherwise unknown.
fn codex(dir: &Path, workspace: Option<&Path>) -> HookConfig {
    let mut scan = Scan::default();
    let hooks_path = dir.join("hooks.json");
    let config_path = dir.join("config.toml");
    let mut found: Vec<(PathBuf, SourceScope, Vec<String>)> = Vec::new();
    if let Ok(Some(v)) = scan.object(&fixed(&hooks_path)) {
        match v.get("hooks").map(|h| settings_hooks(h, Harness::Codex)) {
            None => scan.shape(&fixed(&hooks_path), "no hooks object"),
            Some(Err(what)) => scan.shape(&fixed(&hooks_path), what),
            Some(Ok(c)) => {
                if c.unclear {
                    scan.unclear(&fixed(&hooks_path));
                }
                if c.found {
                    found.push((hooks_path.clone(), SourceScope::User, c.events));
                }
            }
        }
    }
    // `None`: the trust state could not be read.
    let mut config: Option<toml::Table> = None;
    let trusted: Option<bool> = match scan.bytes(&fixed(&config_path)) {
        Err(()) => None,
        Ok(None) => Some(false),
        Ok(Some(b)) => match std::str::from_utf8(&b)
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
        {
            None => {
                // The TOML error's text quotes the failing line: not kept.
                scan.fail(&fixed(&config_path), "is not valid TOML");
                None
            }
            Some(table) => match config.insert(table).get("hooks") {
                None => Some(false),
                Some(toml::Value::Table(hooks)) => match codex_toml(hooks) {
                    Err(what) => {
                        scan.shape(&fixed(&config_path), what);
                        None
                    }
                    Ok((c, trusted)) => {
                        if c.unclear {
                            scan.unclear(&fixed(&config_path));
                        }
                        if c.found {
                            found.push((config_path.clone(), SourceScope::User, c.events));
                        }
                        Some(trusted)
                    }
                },
                Some(_) => {
                    scan.shape(&fixed(&config_path), "hooks is not a table");
                    None
                }
            },
        },
    };
    if let Some(ws) = workspace {
        let ws_codex = ws.join(".codex");
        if ws_codex != dir {
            let ws_hooks = ws_codex.join("hooks.json");
            if let Ok(Some(v)) = scan.object(&fixed(&ws_hooks)) {
                match v.get("hooks").map(|h| settings_hooks(h, Harness::Codex)) {
                    None => scan.shape(&fixed(&ws_hooks), "no hooks object"),
                    Some(Err(what)) => scan.shape(&fixed(&ws_hooks), what),
                    Some(Ok(c)) => {
                        if c.unclear {
                            scan.unclear(&fixed(&ws_hooks));
                        }
                        if c.found {
                            found.push((ws_hooks, SourceScope::Workspace, c.events));
                        }
                    }
                }
            }
            let ws_config = ws_codex.join("config.toml");
            if let Ok(Some(b)) = scan.bytes(&fixed(&ws_config)) {
                match std::str::from_utf8(&b)
                    .ok()
                    .and_then(|t| t.parse::<toml::Table>().ok())
                {
                    None => scan.fail(&fixed(&ws_config), "is not valid TOML"),
                    Some(table) => match table.get("hooks") {
                        None => {}
                        Some(toml::Value::Table(hooks)) => match codex_toml(hooks) {
                            Err(what) => scan.shape(&fixed(&ws_config), what),
                            Ok((c, _)) => {
                                if c.unclear {
                                    scan.unclear(&fixed(&ws_config));
                                }
                                if c.found {
                                    found.push((ws_config, SourceScope::Workspace, c.events));
                                }
                            }
                        },
                        Some(_) => scan.shape(&fixed(&ws_config), "hooks is not a table"),
                    },
                }
            }
        }
    }
    let config_name = config_path.display();
    let (trust, why, causes) = match trusted {
        None => (
            Trust::Unknown,
            format!("{config_name} could not be read, so its hook trust is unknown"),
            vec![ConsentBlockCause::HookUntrusted],
        ),
        Some(false) => (
            Trust::NotTrusted,
            format!("{config_name} records no hook trust ([hooks.state])"),
            vec![ConsentBlockCause::HookUntrusted],
        ),
        Some(true) => (
            Trust::Unknown,
            format!(
                "Codex records trust as a hash of each hook definition ({config_name} \
                 [hooks.state]); brot does not compute it"
            ),
            vec![ConsentBlockCause::HookUntrusted],
        ),
    };
    for (path, scope, events) in found {
        scan.sources.push(source_scoped(
            &path,
            scope,
            None,
            None,
            events,
            trust,
            why.clone(),
            causes.clone(),
        ));
    }
    if let Some(table) = &config {
        codex_plugins(&mut scan, dir, table, &config_name.to_string());
    }
    let none = format!(
        "no brot hook command (brot hook codex …) in {}, in {config_name} [hooks], or in \
         the hook files of the plugins enabled there",
        hooks_path.display()
    );
    scan.finish(none)
}

/// The hook files a Codex plugin manifest names: its `hooks` entry (a
/// `./`-prefixed path or a list of them, inside the plugin root), or the
/// default `hooks/hooks.json`. Inline hook objects are not read.
fn codex_hook_files(manifest: Option<&Map<String, Value>>) -> Vec<String> {
    let inside = |p: &str| {
        p.strip_prefix("./")
            .filter(|rest| {
                !Path::new(rest)
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            })
            .map(str::to_owned)
    };
    match manifest.and_then(|m| m.get("hooks")) {
        None => vec!["hooks/hooks.json".to_owned()],
        Some(Value::String(p)) => inside(p).into_iter().collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .filter_map(inside)
            .collect(),
        Some(_) => Vec::new(),
    }
}

/// Codex plugins: each `[plugins."<plugin>@<marketplace>"]` in `config.toml`,
/// cached under `plugins/cache/<marketplace>/<plugin>/<version>/`. A plugin
/// hook runs only when the plugin is enabled and its definition is trusted
/// (`[hooks.state."<plugin>@<marketplace>:<file>:…"]`); brot does not compute
/// the hash, so recorded trust is unknown and no recorded trust is not trusted.
fn codex_plugins(scan: &mut Scan, dir: &Path, config: &toml::Table, config_name: &str) {
    let Some(plugins) = config.get("plugins").and_then(toml::Value::as_table) else {
        return;
    };
    let state: Vec<&str> = config
        .get("hooks")
        .and_then(|h| h.get("state"))
        .and_then(toml::Value::as_table)
        .map(|t| {
            t.iter()
                .filter(|(_, v)| {
                    v.get("trusted_hash")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|h| !h.is_empty())
                })
                .map(|(k, _)| k.as_str())
                .collect()
        })
        .unwrap_or_default();
    for (key, entry) in plugins.iter().take(MAX_PLUGINS) {
        let Some((name, marketplace)) = key.split_once('@') else {
            continue;
        };
        let plain = |s: &str| !s.is_empty() && !s.contains(['/', '\\']) && s != "." && s != "..";
        if !plain(name) || !plain(marketplace) {
            continue;
        }
        let enabled = entry
            .get("enabled")
            .and_then(toml::Value::as_bool)
            .unwrap_or(true);
        let cache = dir
            .join("plugins")
            .join("cache")
            .join(marketplace)
            .join(name);
        let Ok(versions) = std::fs::read_dir(&cache) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = versions
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        versions.sort();
        for root in versions.into_iter().take(MAX_PLUGINS) {
            let manifest_path = root.join(".codex-plugin").join("plugin.json");
            let manifest = scan
                .object(&plugin_file(
                    &manifest_path,
                    format!("a plugin manifest enabled in {config_name}"),
                ))
                .ok()
                .flatten();
            let version = manifest
                .as_ref()
                .and_then(|m| m.get("version"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            for rel in codex_hook_files(manifest.as_ref()) {
                let hooks_path = root.join(&rel);
                let file = plugin_file(
                    &hooks_path,
                    format!("a plugin hook file enabled in {config_name}"),
                );
                let Ok(Some(hooks)) = scan.object(&file) else {
                    continue;
                };
                let Some(h) = hooks.get("hooks") else {
                    scan.shape(&file, "no hooks object");
                    continue;
                };
                let events = match settings_hooks(h, Harness::Codex) {
                    Err(what) => {
                        scan.shape(&file, what);
                        continue;
                    }
                    Ok(c) => {
                        if c.unclear {
                            scan.unclear(&file);
                        }
                        if !c.found {
                            continue;
                        }
                        c.events
                    }
                };
                let prefix = format!("{key}:{rel}:");
                let (trust, why, causes) = if !enabled {
                    (
                        Trust::NotTrusted,
                        format!("disabled in {config_name} [plugins]"),
                        vec![ConsentBlockCause::PluginDisabled],
                    )
                } else if state.iter().any(|k| k.starts_with(&prefix)) {
                    (
                        Trust::Unknown,
                        format!(
                            "Codex records trust as a hash of each hook definition ({config_name} \
                             [hooks.state]); brot does not compute it"
                        ),
                        vec![ConsentBlockCause::HookUntrusted],
                    )
                } else {
                    (
                        Trust::NotTrusted,
                        format!(
                            "{config_name} records no trust for this plugin's hooks; run /hooks in Codex"
                        ),
                        vec![ConsentBlockCause::HookUntrusted],
                    )
                };
                scan.sources.push(source(
                    &hooks_path,
                    Some(key),
                    version.as_deref(),
                    events,
                    trust,
                    why,
                    causes,
                ));
            }
        }
    }
}

/// Whether Muse records approval for plugin `id`'s hook `hook`:
/// `runtime_capabilities."plugin:<id>:hook:<hook>"` is enabled with a
/// trusted definition hash.
fn muse_approved(caps: &Map<String, Value>, id: &str, hook: &str) -> bool {
    caps.get(&format!("plugin:{id}:hook:{hook}"))
        .is_some_and(|a| {
            a.get("enabled").and_then(Value::as_bool) == Some(true)
                && a.get("trusted_definition_hash")
                    .and_then(Value::as_str)
                    .is_some_and(|h| !h.is_empty())
        })
}

/// Muse: `settings.json` (settings-style `hooks`, and plugin hook approval
/// in `runtime_capabilities`), the plugin registry `plugins/installed.json`
/// (`plugins.<id> = {enabled, version, cache_path}`, `cache_path` relative
/// to the data directory), and each plugin's `.muse-plugin/plugin.json`
/// (`capabilities.hooks[] = {id, event, command: [argv…]}`).
fn muse(config: &Path, data: &Path) -> HookConfig {
    let mut scan = Scan::default();
    let settings_path = config.join("settings.json");
    let registry_path = data.join("plugins").join("installed.json");
    let settings = scan.object(&fixed(&settings_path));
    if let Ok(Some(s)) = &settings {
        settings_source(&mut scan, &settings_path, s, Harness::Muse);
    }
    let settings_name = settings_path.display().to_string();
    let empty = Map::new();
    // `None`: the approvals could not be read.
    let caps: Option<&Map<String, Value>> = match &settings {
        Err(()) => None,
        Ok(None) => Some(&empty),
        Ok(Some(s)) => Some(
            s.get("runtime_capabilities")
                .and_then(Value::as_object)
                .unwrap_or(&empty),
        ),
    };
    if let Ok(Some(registry)) = scan.object(&fixed(&registry_path)) {
        let plugins = match registry.get("plugins").and_then(Value::as_object) {
            Some(p) => p.clone(),
            None => {
                scan.shape(&fixed(&registry_path), "no plugins object");
                Map::new()
            }
        };
        if plugins.len() > MAX_PLUGINS {
            scan.fail(
                &fixed(&registry_path),
                format!("lists more than {MAX_PLUGINS} plugins; not every one was read"),
            );
        }
        for (id, p) in plugins.iter().take(MAX_PLUGINS) {
            let Some(cache) = p.get("cache_path").and_then(Value::as_str) else {
                scan.shape(&fixed(&registry_path), "a plugin has no cache_path");
                continue;
            };
            let manifest_path = data.join(cache).join(".muse-plugin").join("plugin.json");
            let file = plugin_file(
                &manifest_path,
                format!(
                    "a plugin's .muse-plugin/plugin.json listed in {}",
                    registry_path.display()
                ),
            );
            let Ok(Some(manifest)) = scan.object(&file) else {
                continue;
            };
            let hooks = match manifest.get("capabilities").and_then(|c| c.get("hooks")) {
                None => continue,
                Some(Value::Array(h)) => h,
                Some(_) => {
                    scan.shape(&file, "capabilities.hooks is not a list");
                    continue;
                }
            };
            let (mut commands, mut ids) = (Commands::default(), Vec::new());
            for h in hooks {
                let hit = command_event(h.get("command"), Harness::Muse);
                if matches!(hit, CommandMatch::Hook(_)) {
                    ids.push(h.get("id").and_then(Value::as_str).unwrap_or_default());
                }
                commands.push(hit);
            }
            if commands.unclear {
                scan.unclear(&file);
            }
            if ids.is_empty() {
                continue;
            }
            let events = commands.events;
            let (trust, why, causes) = if p.get("enabled").and_then(Value::as_bool) == Some(false) {
                (
                    Trust::NotTrusted,
                    format!("the plugin is disabled in {}", registry_path.display()),
                    vec![ConsentBlockCause::PluginDisabled],
                )
            } else if let Some(caps) = caps {
                let approved = ids.iter().filter(|h| muse_approved(caps, id, h)).count();
                let trust = Trust::of(approved, ids.len());
                let causes = if trust == Trust::Trusted {
                    Vec::new()
                } else {
                    vec![ConsentBlockCause::PluginHookUnapproved]
                };
                (
                    trust,
                    format!(
                        "approval recorded for {approved} of {} brot hooks in {settings_name} \
                             runtime_capabilities (the recorded hash is not checked)",
                        ids.len()
                    ),
                    causes,
                )
            } else {
                (
                    Trust::Unknown,
                    format!("{settings_name} could not be read"),
                    vec![ConsentBlockCause::PluginHookUnapproved],
                )
            };
            let version = p.get("version").and_then(Value::as_str);
            scan.sources.push(source(
                &manifest_path,
                Some(id),
                version,
                events,
                trust,
                why,
                causes,
            ));
        }
    }
    let none = format!(
        "no brot hook (brot hook muse …) in {settings_name} hooks or in the plugins listed in {}",
        registry_path.display()
    );
    scan.finish(none)
}

/// Strip UTF-8 BOM, `//` and `/* ... */` comments, and trailing commas before
/// `}` or `]` outside double-quoted strings. Returns `Err(())` on an unclosed
/// string or block comment (never quoting file content).
fn strip_jsonc(raw: &[u8]) -> Result<Vec<u8>, ()> {
    let b = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let mut no_comments = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                no_comments.push(b'"');
                i += 1;
                loop {
                    let ch = *b.get(i).ok_or(())?;
                    no_comments.push(ch);
                    i += 1;
                    if ch == b'\\' {
                        let esc = *b.get(i).ok_or(())?;
                        no_comments.push(esc);
                        i += 1;
                    } else if ch == b'"' {
                        break;
                    }
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut closed = false;
                while i + 1 < b.len() {
                    if b[i] == b'*' && b[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err(());
                }
                no_comments.push(b' ');
            }
            other => {
                no_comments.push(other);
                i += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(no_comments.len());
    let mut i = 0;
    while i < no_comments.len() {
        match no_comments[i] {
            b'"' => {
                out.push(b'"');
                i += 1;
                loop {
                    let ch = *no_comments.get(i).ok_or(())?;
                    out.push(ch);
                    i += 1;
                    if ch == b'\\' {
                        let esc = *no_comments.get(i).ok_or(())?;
                        out.push(esc);
                        i += 1;
                    } else if ch == b'"' {
                        break;
                    }
                }
            }
            b',' => {
                let mut j = i + 1;
                while matches!(no_comments.get(j), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    j += 1;
                }
                if !matches!(no_comments.get(j), Some(b'}' | b']')) {
                    out.push(b',');
                }
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Simple `*` wildcard matching (used for OpenCode's `-<pattern>` plugin
/// disables such as `-*`, `-brot`, `-brot-*`).
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A relative path strictly inside a package root (no leading `/`, no `\`, no
/// `..` or prefix components).
fn safe_rel_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\\') || raw.starts_with('/') {
        return None;
    }
    let mut s = raw;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty() {
        return None;
    }
    let p = Path::new(s);
    if !p
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(p.to_path_buf())
}

/// Validate an npm package name (`pkg` or `@scope/pkg`) so joining it onto
/// `node_modules/` cannot escape.
fn safe_npm_pkg_name(name: &str) -> Option<&str> {
    let valid_part = |s: &str| !s.is_empty() && !s.contains(['/', '\\']) && s != "." && s != "..";
    if let Some(rest) = name.strip_prefix('@') {
        let (scope, pkg) = rest.split_once('/')?;
        (valid_part(scope) && valid_part(pkg)).then_some(name)
    } else {
        valid_part(name).then_some(name)
    }
}

/// Bounded display token for an OpenCode plugin package name: accepts `token()`
/// directly, or the unscoped part of `@scope/name`, or `fallback`.
fn opencode_pkg_token(name: Option<&str>, fallback: Option<&str>) -> Option<String> {
    if let Some(n) = name {
        if let Some(t) = token(n) {
            return Some(t);
        }
        if let Some((_, unscoped)) = n.strip_prefix('@').and_then(|r| r.split_once('/'))
            && let Some(t) = token(unscoped)
        {
            return Some(t);
        }
    }
    fallback.and_then(token)
}

/// Resolve a safe relative entry path from a `package.json` `exports` value.
fn opencode_export_entry(val: &Value) -> Option<PathBuf> {
    match val {
        Value::String(s) => safe_rel_path(s),
        Value::Object(map) => {
            if map.contains_key("./server") || map.contains_key(".") {
                for key in ["./server", "."] {
                    if let Some(sub) = map.get(key)
                        && let Some(p) = opencode_export_entry(sub)
                    {
                        return Some(p);
                    }
                }
                return None;
            }
            for cond in ["bun", "import", "default", "node"] {
                if let Some(sub) = map.get(cond)
                    && let Some(p) = opencode_export_entry(sub)
                {
                    return Some(p);
                }
            }
            None
        }
        _ => None,
    }
}

/// Resolve a package directory's entry file strictly inside `root`.
/// When `package.json` explicitly specifies `exports` or `main` and it is
/// invalid or escapes `root`, returns `None` rather than falling back.
fn opencode_pkg_entry(root: &Path, pkg: Option<&Map<String, Value>>) -> Option<PathBuf> {
    if let Some(p) = pkg {
        if let Some(exp) = p.get("exports") {
            return opencode_export_entry(exp).map(|rel| root.join(rel));
        }
        if let Some(main) = p.get("main") {
            return main
                .as_str()
                .and_then(safe_rel_path)
                .map(|rel| root.join(rel));
        }
    }
    for name in [
        "index.js",
        "index.mjs",
        "index.cjs",
        "index.ts",
        "index.mts",
        "index.cts",
    ] {
        let p = root.join(name);
        if std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
            return Some(p);
        }
    }
    None
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode a `file://` URI to an absolute local path.
fn parse_file_uri(spec: &str) -> Option<PathBuf> {
    let rest = spec.strip_prefix("file://")?;
    let path_str = rest
        .strip_prefix("localhost")
        .filter(|s| s.starts_with('/'))
        .unwrap_or(rest);
    if !path_str.starts_with('/') {
        return None;
    }
    let bytes = path_str.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(hv), Some(lv)) = (hex_val(h), hex_val(l))
        {
            out.push((hv << 4) | lv);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().map(PathBuf::from)
}

/// Resolve a local plugin specifier (`./...`, `../...`, `/...`, `file://...`)
/// relative to `base_dir`, or return `None` when `spec` is a package specifier.
fn resolve_local_spec(spec: &str, base_dir: &Path) -> Option<PathBuf> {
    if spec.starts_with("file://") {
        parse_file_uri(spec)
    } else if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        Some(base_dir.join(spec))
    } else if spec.starts_with('/') {
        Some(PathBuf::from(spec))
    } else {
        None
    }
}

/// Whether an OpenCode plugin specifier (package name, git URL, or local path)
/// contains `brot` as an alphanumeric segment (`brot-opencode`,
/// `@smorinlabs/brot-opencode`, `github:…::path:plugins/brot/opencode`; not
/// `brotli` or `notbrot`).
fn opencode_spec_names_brot(spec: &str) -> bool {
    spec.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case("brot"))
}

/// Split an npm package specifier into `(name, version)` (e.g.
/// `@scope/pkg@1.2.3` -> `("@scope/pkg", Some("1.2.3"))`).
fn split_npm_spec(spec: &str) -> (&str, Option<&str>) {
    let search_from = usize::from(spec.starts_with('@'));
    match spec[search_from..].rfind('@') {
        Some(rel) => {
            let idx = search_from + rel;
            let (name, ver) = spec.split_at(idx);
            let ver = &ver[1..];
            (name, (!ver.is_empty()).then_some(ver))
        }
        None => (spec, None),
    }
}

/// Locate a cached OpenCode package under `<cache_root>/npm/<slug>/<ver>/`
/// matching `spec`. Reads wrapper manifests silently so unrelated broken cache
/// entries never taint `doctor` or reveal unrelated package names.
fn find_cached_opencode_pkg(cache_root: &Path, spec: &str) -> Option<(PathBuf, String)> {
    let npm_dir = cache_root.join("npm");
    let slugs = std::fs::read_dir(&npm_dir).ok()?;
    let mut slug_dirs: Vec<PathBuf> = slugs
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .collect();
    slug_dirs.sort();
    let (req_name, req_ver) = split_npm_spec(spec);
    for slug in slug_dirs.into_iter().take(MAX_PLUGINS) {
        let Ok(vers) = std::fs::read_dir(&slug) else {
            continue;
        };
        let mut ver_dirs: Vec<PathBuf> = vers
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_dir()))
            .collect();
        // Prefer the newest timestamp / highest version directory first.
        ver_dirs.sort_by(|a, b| {
            let key = |p: &Path| {
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_owned();
                let num = name.parse::<u64>().ok();
                (num, name)
            };
            key(b).cmp(&key(a))
        });
        for ver_dir in ver_dirs.into_iter().take(MAX_PLUGINS) {
            let Ok(Some(bytes)) = read_bounded(&ver_dir.join("package.json")) else {
                continue;
            };
            let Ok(Value::Object(wrapper)) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let Some(deps) = wrapper.get("dependencies").and_then(Value::as_object) else {
                continue;
            };
            let ver_name = ver_dir.file_name().and_then(|s| s.to_str());
            for (dep_name, dep_val) in deps {
                let Some(dep_val) = dep_val.as_str() else {
                    continue;
                };
                let Some(safe_name) = safe_npm_pkg_name(dep_name) else {
                    continue;
                };
                let pkg_dir = ver_dir.join("node_modules").join(safe_name);
                if !std::fs::metadata(&pkg_dir).is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                let exact = dep_val == spec;
                let by_name = dep_name == req_name
                    && (req_ver.is_none()
                        || req_ver == Some("latest")
                        || req_ver == Some(dep_val)
                        || req_ver == ver_name
                        || read_bounded(&pkg_dir.join("package.json"))
                            .ok()
                            .flatten()
                            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                            .and_then(|v| {
                                v.get("version")
                                    .and_then(Value::as_str)
                                    .map(|s| Some(s) == req_ver)
                            })
                            .unwrap_or(false));
                if exact || by_name {
                    return Some((pkg_dir, safe_name.to_owned()));
                }
            }
        }
    }
    None
}

/// One discovered OpenCode plugin declaring `brot`, kept before disablement
/// rules from `opencode.json[c]` are applied.
struct OpenCodeCandidate {
    key: PathBuf,
    path: PathBuf,
    scope: SourceScope,
    plugin: Option<String>,
    version: Option<String>,
    ids: Vec<String>,
    seq: usize,
}

/// Metadata attached to one scanned OpenCode plugin file.
struct OpenCodeFileMeta<'a> {
    plugin: Option<String>,
    version: Option<String>,
    extra_ids: &'a [String],
    seq: usize,
}

#[derive(Default)]
struct OpenCodeScan {
    candidates: Vec<OpenCodeCandidate>,
    disables: Vec<(String, String, usize)>,
    unreadable_configs: Vec<(String, usize)>,
    seen_dirs: Vec<PathBuf>,
    seen_configs: Vec<PathBuf>,
    current_scope: SourceScope,
    seq: usize,
}

impl OpenCodeScan {
    fn next_seq(&mut self) -> usize {
        self.seq += 1;
        self.seq
    }

    fn canonical_key(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn push_candidate(&mut self, incoming: OpenCodeCandidate) {
        if let Some(existing) = self.candidates.iter_mut().find(|c| c.key == incoming.key) {
            existing.seq = existing.seq.max(incoming.seq);
            if existing.plugin.is_none() {
                existing.plugin = incoming.plugin;
            }
            if existing.version.is_none() {
                existing.version = incoming.version;
            }
            for id in incoming.ids {
                if !existing.ids.contains(&id) {
                    existing.ids.push(id);
                }
            }
        } else {
            self.candidates.push(incoming);
        }
    }

    fn scan_plugin_file(
        &mut self,
        scan: &mut Scan,
        path: &Path,
        label: String,
        meta: OpenCodeFileMeta<'_>,
    ) {
        let file = plugin_file(path, label);
        let Ok(Some(b)) = scan.bytes(&file) else {
            return;
        };
        let text = String::from_utf8_lossy(&b);
        match opencode_plugin_match(&text) {
            SourceMatch::DoesNot => {}
            SourceMatch::Uncertain => scan.fail(&file, "could not be parsed with certainty"),
            SourceMatch::Unclear => scan.unclear(&file),
            SourceMatch::Declares => {
                let stem = path.file_stem().and_then(|s| s.to_str());
                let plugin = meta.plugin.or_else(|| stem.and_then(token));
                let mut ids = Vec::new();
                for id in meta.extra_ids {
                    if !id.is_empty() && !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
                if let Some(p) = &plugin
                    && !ids.contains(p)
                {
                    ids.push(p.clone());
                }
                if let Some(s) = stem {
                    let s = s.to_owned();
                    if !ids.contains(&s) {
                        ids.push(s);
                    }
                }
                if let Some(js_id) = opencode_plugin_id(&text)
                    && !ids.contains(&js_id)
                {
                    ids.push(js_id);
                }
                self.push_candidate(OpenCodeCandidate {
                    key: Self::canonical_key(path),
                    path: path.to_path_buf(),
                    scope: self.current_scope,
                    plugin,
                    version: meta.version.and_then(|v| token(&v)),
                    ids,
                    seq: meta.seq,
                });
            }
        }
    }

    fn scan_pkg_dir(
        &mut self,
        scan: &mut Scan,
        root: &Path,
        label_origin: &str,
        extra_ids: &[String],
        seq: usize,
    ) {
        let pkg_path = root.join("package.json");
        let pkg_file = plugin_file(&pkg_path, format!("a plugin package.json {label_origin}"));
        let pkg = match scan.object(&pkg_file) {
            Ok(p) => p,
            Err(()) => return,
        };
        let Some(entry) = opencode_pkg_entry(root, pkg.as_ref()) else {
            return;
        };
        let pkg_name = pkg
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str);
        let version = pkg
            .as_ref()
            .and_then(|m| m.get("version"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let dir_name = root.file_name().and_then(|s| s.to_str());
        let plugin_hint = opencode_pkg_token(pkg_name, dir_name);
        let mut ids: Vec<String> = extra_ids.to_vec();
        if let Some(n) = pkg_name {
            ids.push(n.to_owned());
        }
        if let Some(d) = dir_name {
            ids.push(d.to_owned());
        }
        self.scan_plugin_file(
            scan,
            &entry,
            format!("a plugin file {label_origin}"),
            OpenCodeFileMeta {
                plugin: plugin_hint,
                version,
                extra_ids: &ids,
                seq,
            },
        );
    }

    fn scan_plugins_dir(&mut self, scan: &mut Scan, plugins_dir: &Path) {
        let key = Self::canonical_key(plugins_dir);
        if self.seen_dirs.contains(&key) {
            return;
        }
        self.seen_dirs.push(key);
        scan.read.push(plugins_dir.display().to_string());
        let entries = match std::fs::read_dir(plugins_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                scan.failures.push(format!(
                    "{} could not be read ({})",
                    plugins_dir.display(),
                    e.kind()
                ));
                return;
            }
        };
        let mut items: Vec<(PathBuf, bool)> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter_map(|p| {
                let is_dir = std::fs::metadata(&p).is_ok_and(|m| m.is_dir());
                if is_dir {
                    let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
                    (!name.starts_with('.')
                        && name != "node_modules"
                        && std::fs::symlink_metadata(p.join("package.json")).is_ok())
                    .then_some((p, true))
                } else {
                    p.extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| PLUGIN_EXTENSIONS.contains(&x))
                        .then_some((p, false))
                }
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        if items.len() > MAX_PLUGINS {
            scan.failures.push(format!(
                "{} holds more than {MAX_PLUGINS} plugin files; not every one was read",
                plugins_dir.display()
            ));
        }
        let origin = format!("in {}", plugins_dir.display());
        for (path, is_dir) in items.into_iter().take(MAX_PLUGINS) {
            if is_dir {
                self.scan_pkg_dir(scan, &path, &origin, &[], 0);
            } else {
                self.scan_plugin_file(
                    scan,
                    &path,
                    format!("a plugin file {origin}"),
                    OpenCodeFileMeta {
                        plugin: None,
                        version: None,
                        extra_ids: &[],
                        seq: 0,
                    },
                );
            }
        }
    }

    fn scan_config_file(&mut self, scan: &mut Scan, path: &Path, cache: Option<&Path>) {
        let key = Self::canonical_key(path);
        if self.seen_configs.contains(&key) {
            return;
        }
        self.seen_configs.push(key);
        let file = fixed(path);
        let cfg = match scan.jsonc_object(&file) {
            Ok(Some(o)) => o,
            Ok(None) => return,
            Err(()) => {
                let seq = self.next_seq();
                self.unreadable_configs
                    .push((path.display().to_string(), seq));
                return;
            }
        };
        let Some(raw_plugins) = cfg.get("plugins") else {
            return;
        };
        let Some(list) = raw_plugins.as_array() else {
            let seq = self.next_seq();
            self.unreadable_configs
                .push((path.display().to_string(), seq));
            scan.shape(&file, "plugins is not a list");
            return;
        };
        if list.len() > MAX_PLUGINS {
            scan.fail(
                &file,
                format!("lists more than {MAX_PLUGINS} plugins; not every one was read"),
            );
        }
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let config_display = path.display().to_string();
        let origin = format!("listed in {config_display}");
        for entry in list.iter().take(MAX_PLUGINS) {
            let spec = match entry {
                Value::String(s) => s.as_str(),
                Value::Array(a) => match a.first().and_then(Value::as_str) {
                    Some(s) => s,
                    None => {
                        scan.shape(&file, "a plugins entry is not a string or [spec, options]");
                        continue;
                    }
                },
                Value::Object(o) => match o.get("package").and_then(Value::as_str) {
                    Some(s) => s,
                    None => {
                        scan.shape(&file, "a plugins object has no package string");
                        continue;
                    }
                },
                _ => {
                    scan.shape(&file, "a plugins entry is not a string, tuple, or object");
                    continue;
                }
            };
            let seq = self.next_seq();
            if spec == "*" {
                continue;
            }
            if let Some(pattern) = spec.strip_prefix('-') {
                if !pattern.is_empty() {
                    self.disables
                        .push((pattern.to_owned(), config_display.clone(), seq));
                }
                continue;
            }
            if let Some(local) = resolve_local_spec(spec, base_dir) {
                match std::fs::metadata(&local) {
                    Ok(m) if m.is_dir() => {
                        self.scan_pkg_dir(scan, &local, &origin, &[spec.to_owned()], seq);
                    }
                    Ok(_) => {
                        let extra = [spec.to_owned()];
                        self.scan_plugin_file(
                            scan,
                            &local,
                            format!("a local plugin {origin}"),
                            OpenCodeFileMeta {
                                plugin: None,
                                version: None,
                                extra_ids: &extra,
                                seq,
                            },
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if opencode_spec_names_brot(spec) {
                            scan.fail(&file, "lists a missing local plugin naming brot");
                        }
                    }
                    Err(_) => {
                        if opencode_spec_names_brot(spec) {
                            scan.fail(&file, "lists an unreadable local plugin naming brot");
                        }
                    }
                }
                continue;
            }
            if let Some((pkg_dir, pkg_name)) = cache.and_then(|c| find_cached_opencode_pkg(c, spec))
            {
                self.scan_pkg_dir(scan, &pkg_dir, &origin, &[spec.to_owned(), pkg_name], seq);
            } else if opencode_spec_names_brot(spec) {
                scan.fail(
                    &file,
                    "lists an uncached package plugin naming brot; start OpenCode so it caches the package",
                );
            }
        }
    }

    fn finish(self, mut scan: Scan, none: String) -> HookConfig {
        for c in self.candidates {
            let disabled = self.disables.iter().rev().find(|(pat, _, d_seq)| {
                *d_seq > c.seq
                    && (c.ids.iter().any(|id| wildcard_match(pat, id))
                        || (c.ids.is_empty() && pat == "*"))
            });
            let (trust, why, causes) = if let Some((_, cfg, _)) = disabled {
                (
                    Trust::NotTrusted,
                    format!("disabled in {cfg} plugins"),
                    vec![ConsentBlockCause::PluginDisabled],
                )
            } else if let Some((cfg, _)) = self
                .unreadable_configs
                .iter()
                .rev()
                .find(|(_, u_seq)| *u_seq > c.seq)
            {
                (
                    Trust::Unknown,
                    format!("{cfg} could not be read"),
                    vec![ConsentBlockCause::PluginDisabled],
                )
            } else {
                (
                    Trust::NotApplicable,
                    "OpenCode loads plugins without a consent step".to_owned(),
                    Vec::new(),
                )
            };
            scan.sources.push(source_scoped(
                &c.path,
                c.scope,
                c.plugin.as_deref(),
                c.version.as_deref(),
                Vec::new(),
                trust,
                why,
                causes,
            ));
        }
        scan.finish(none)
    }
}

/// OpenCode: plugin files and package directories in `<config>/plugins/` (plus
/// `~/.opencode/plugins/` when `OPENCODE_CONFIG_DIR` is unset), `"plugins"`
/// entries in `opencode.json` / `opencode.jsonc` (local paths, cached npm/git
/// packages under `$XDG_CACHE_HOME/opencode/npm/`, and `"-<pattern>"`
/// disables), and optional workspace `opencode.json[c]` / `.opencode/`.
fn opencode(
    dir: &Path,
    cache: Option<&Path>,
    opencode_home: Option<&Path>,
    workspace: Option<&Path>,
) -> HookConfig {
    let mut scan = Scan::default();
    let mut state = OpenCodeScan {
        current_scope: SourceScope::User,
        ..Default::default()
    };
    let plugins = dir.join("plugins");
    state.scan_plugins_dir(&mut scan, &plugins);
    if let Some(home_dir) = opencode_home {
        state.scan_plugins_dir(&mut scan, &home_dir.join("plugins"));
    }
    state.scan_config_file(&mut scan, &dir.join("opencode.json"), cache);
    state.scan_config_file(&mut scan, &dir.join("opencode.jsonc"), cache);
    if let Some(ws) = workspace {
        state.current_scope = SourceScope::Workspace;
        state.scan_plugins_dir(&mut scan, &ws.join(".opencode").join("plugins"));
        state.scan_config_file(&mut scan, &ws.join("opencode.json"), cache);
        state.scan_config_file(&mut scan, &ws.join("opencode.jsonc"), cache);
        state.scan_config_file(
            &mut scan,
            &ws.join(".opencode").join("opencode.json"),
            cache,
        );
        state.scan_config_file(
            &mut scan,
            &ws.join(".opencode").join("opencode.jsonc"),
            cache,
        );
    }
    let none = format!(
        "no OpenCode plugin declaring a brot hook found in {} or in opencode.json[c]",
        plugins.display()
    );
    state.finish(scan, none)
}

/// What one Antigravity `hooks.json` declares, tracking whether each matched
/// brot hook sits in an enabled or disabled (`"enabled": false`) hook group.
#[derive(Default)]
struct AntigravityCommands {
    commands: Commands,
    enabled: usize,
    total: usize,
}

impl AntigravityCommands {
    fn push_handler(&mut self, handler: &Value, group_enabled: bool) -> Result<(), &'static str> {
        let obj = handler
            .as_object()
            .ok_or("a hook handler is not an object")?;
        if obj
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|t| t == "command")
        {
            let hit = command_event(obj.get("command"), Harness::Antigravity);
            if matches!(hit, CommandMatch::Hook(_)) {
                self.total += 1;
                if group_enabled {
                    self.enabled += 1;
                }
            }
            self.commands.push(hit);
        }
        Ok(())
    }

    fn hook_group_trust(&self, active_reason: &str) -> (Trust, String, Vec<ConsentBlockCause>) {
        if self.total > 0 && self.enabled == self.total {
            (Trust::NotApplicable, active_reason.to_owned(), Vec::new())
        } else if self.enabled == 0 {
            (
                Trust::NotTrusted,
                "disabled in hooks.json (enabled: false)".to_owned(),
                vec![ConsentBlockCause::HookGroupDisabled],
            )
        } else {
            (
                Trust::PartlyTrusted,
                format!(
                    "{} of {} brot hooks enabled in hooks.json",
                    self.enabled, self.total
                ),
                vec![ConsentBlockCause::HookGroupDisabled],
            )
        }
    }
}

/// Parse Antigravity's `hooks.json` object: top-level named hook groups, each
/// with optional `"enabled"` (default `true`), grouped arrays for `PreToolUse`
/// and `PostToolUse` (`[{"matcher", "hooks": [{"type", "command"}]}]`), and
/// flat handler arrays for `SessionStart`, `PreInvocation`, `PostInvocation`,
/// and `Stop` (`[{"type", "command"}]`).
fn antigravity_hooks(root: &Map<String, Value>) -> Result<AntigravityCommands, &'static str> {
    const GROUPED: [&str; 2] = ["PreToolUse", "PostToolUse"];
    const FLAT: [&str; 4] = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
    let mut out = AntigravityCommands::default();
    for (name, spec) in root {
        if name == "$schema" && spec.is_string() {
            continue;
        }
        let spec = spec.as_object().ok_or("a hook entry is not an object")?;
        let group_enabled = match spec.get("enabled") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("enabled is not a boolean"),
        };
        for key in GROUPED {
            let Some(list) = spec.get(key) else {
                continue;
            };
            for group in list.as_array().ok_or("an event is not a list")? {
                let handlers = group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .ok_or("an event entry has no hooks list")?;
                for h in handlers {
                    out.push_handler(h, group_enabled)?;
                }
            }
        }
        for key in FLAT {
            let Some(list) = spec.get(key) else {
                continue;
            };
            for h in list.as_array().ok_or("an event is not a list")? {
                out.push_handler(h, group_enabled)?;
            }
        }
    }
    Ok(out)
}

/// What `~/.gemini/config/config.json`'s `plugins` map says about installed
/// Antigravity plugins.
enum AntigravityPluginConfig {
    /// Parsed `plugins` map (empty when `config.json` or `plugins` is absent).
    Loaded(Map<String, Value>),
    /// `config.json` was unreadable, malformed, or had a non-object `plugins`.
    Unreadable,
}

impl AntigravityPluginConfig {
    fn enabled(&self, dir_name: &str) -> Result<Option<bool>, ()> {
        match self {
            Self::Unreadable => Err(()),
            Self::Loaded(plugins) => Ok(plugins
                .get(dir_name)
                .and_then(|p| p.get("enabled"))
                .and_then(Value::as_bool)),
        }
    }
}

/// Read one standalone Antigravity `hooks.json` (global `~/.gemini/config/hooks.json`
/// or workspace `<cwd>/.agents/hooks.json`).
fn antigravity_hooks_file(scan: &mut Scan, path: &Path, scope: SourceScope) {
    let file = fixed(path);
    let Ok(Some(map)) = scan.object(&file) else {
        return;
    };
    match antigravity_hooks(&map) {
        Err(what) => scan.shape(&file, what),
        Ok(c) => {
            if c.commands.unclear {
                scan.unclear(&file);
            }
            if c.commands.found {
                let (trust, why, causes) = c.hook_group_trust(
                    "Antigravity runs enabled hooks.json declarations without a consent step",
                );
                scan.sources.push(source_scoped(
                    path,
                    scope,
                    None,
                    None,
                    c.commands.events,
                    trust,
                    why,
                    causes,
                ));
            }
        }
    }
}

/// Read an Antigravity plugin's manifest: `.antigravity-plugin/plugin.json`
/// takes precedence over root `plugin.json`.
fn antigravity_manifest(
    scan: &mut Scan,
    root: &Path,
    plugins_dir: &Path,
) -> Found<Map<String, Value>> {
    for rel in [".antigravity-plugin/plugin.json", "plugin.json"] {
        let path = root.join(rel);
        let file = plugin_file(
            &path,
            format!("a plugin manifest in {}", plugins_dir.display()),
        );
        match scan.object(&file) {
            Ok(Some(m)) => return Ok(Some(m)),
            Ok(None) => {}
            Err(()) => return Err(()),
        }
    }
    Ok(None)
}

/// Scan `<plugins_dir>/*/hooks.json` for Antigravity plugins declaring brot
/// hooks, respecting plugin enablement in `config.json` and each plugin's
/// manifest (`disabled: true`) as well as `"enabled": false` in `hooks.json`.
fn antigravity_plugins(
    scan: &mut Scan,
    plugins_dir: &Path,
    scope: SourceScope,
    cfg: &AntigravityPluginConfig,
    config_name: &str,
) {
    scan.read.push(plugins_dir.display().to_string());
    let entries = match std::fs::read_dir(plugins_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            scan.failures.push(format!(
                "{} could not be read ({})",
                plugins_dir.display(),
                e.kind()
            ));
            return;
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .collect();
    dirs.sort();
    if dirs.len() > MAX_PLUGINS {
        scan.failures.push(format!(
            "{} holds more than {MAX_PLUGINS} plugin directories; not every one was read",
            plugins_dir.display()
        ));
    }
    for root in dirs.into_iter().take(MAX_PLUGINS) {
        let hooks_path = root.join("hooks.json");
        let file = plugin_file(
            &hooks_path,
            format!("a plugin's hooks.json in {}", plugins_dir.display()),
        );
        let Ok(Some(map)) = scan.object(&file) else {
            continue;
        };
        let parsed = match antigravity_hooks(&map) {
            Err(what) => {
                scan.shape(&file, what);
                continue;
            }
            Ok(c) => {
                if c.commands.unclear {
                    scan.unclear(&file);
                }
                if !c.commands.found {
                    continue;
                }
                c
            }
        };
        let manifest_result = antigravity_manifest(scan, &root, plugins_dir);
        let manifest = manifest_result.as_ref().ok().and_then(Option::as_ref);
        let dir_name = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let plugin_name = manifest
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(dir_name);
        let version = manifest
            .and_then(|m| m.get("version"))
            .and_then(Value::as_str);
        let manifest_disabled = manifest
            .and_then(|m| m.get("disabled"))
            .and_then(Value::as_bool)
            == Some(true);
        let plugin_causes = || {
            let mut causes = vec![ConsentBlockCause::PluginDisabled];
            if parsed.total > 0 && parsed.enabled < parsed.total {
                causes.push(ConsentBlockCause::HookGroupDisabled);
            }
            causes
        };
        let (trust, why, causes) = match cfg.enabled(dir_name) {
            Err(()) => (
                Trust::Unknown,
                format!("{config_name} could not be read"),
                plugin_causes(),
            ),
            Ok(Some(false)) => (
                Trust::NotTrusted,
                format!("disabled in {config_name} plugins"),
                plugin_causes(),
            ),
            Ok(Some(true)) => parsed
                .hook_group_trust("Antigravity runs enabled plugin hooks without a consent step"),
            Ok(None) => {
                if manifest_result.is_err() {
                    (
                        Trust::Unknown,
                        "the plugin manifest could not be read".to_owned(),
                        plugin_causes(),
                    )
                } else if manifest_disabled {
                    (
                        Trust::NotTrusted,
                        "the plugin manifest declares disabled: true".to_owned(),
                        plugin_causes(),
                    )
                } else {
                    parsed.hook_group_trust(
                        "Antigravity runs enabled plugin hooks without a consent step",
                    )
                }
            }
        };
        scan.sources.push(source_scoped(
            &hooks_path,
            scope,
            Some(plugin_name),
            version,
            parsed.commands.events,
            trust,
            why,
            causes,
        ));
    }
}

/// Antigravity: global `~/.gemini/config/hooks.json`, installed plugins under
/// `~/.gemini/config/plugins/*/hooks.json` (enablement from
/// `~/.gemini/config/config.json` `plugins.<dir>.enabled` overriding each
/// plugin manifest's `disabled`), and optional workspace hooks under
/// `<cwd>/.agents/hooks.json` and `<cwd>/.agents/plugins/*/hooks.json`.
fn antigravity(dir: &Path, workspace: Option<&Path>) -> HookConfig {
    let mut scan = Scan::default();
    let hooks_path = dir.join("hooks.json");
    let config_path = dir.join("config.json");
    let plugins_dir = dir.join("plugins");
    antigravity_hooks_file(&mut scan, &hooks_path, SourceScope::User);
    let cfg = match scan.object(&fixed(&config_path)) {
        Err(()) => AntigravityPluginConfig::Unreadable,
        Ok(None) => AntigravityPluginConfig::Loaded(Map::new()),
        Ok(Some(obj)) => match obj.get("plugins") {
            None => AntigravityPluginConfig::Loaded(Map::new()),
            Some(Value::Object(p)) => AntigravityPluginConfig::Loaded(p.clone()),
            Some(_) => {
                scan.shape(&fixed(&config_path), "plugins is not an object");
                AntigravityPluginConfig::Unreadable
            }
        },
    };
    let config_name = config_path.display().to_string();
    antigravity_plugins(
        &mut scan,
        &plugins_dir,
        SourceScope::User,
        &cfg,
        &config_name,
    );
    if let Some(ws) = workspace {
        let agents = ws.join(".agents");
        antigravity_hooks_file(
            &mut scan,
            &agents.join("hooks.json"),
            SourceScope::Workspace,
        );
        antigravity_plugins(
            &mut scan,
            &agents.join("plugins"),
            SourceScope::Workspace,
            &cfg,
            &config_name,
        );
    }
    let none = match workspace {
        Some(ws) => format!(
            "no brot hook command (brot hook antigravity …) in {}, in the hooks.json of the \
             plugins in {}, or under {}",
            hooks_path.display(),
            plugins_dir.display(),
            ws.join(".agents").display(),
        ),
        None => format!(
            "no brot hook command (brot hook antigravity …) in {} or in the hooks.json of the \
             plugins in {}",
            hooks_path.display(),
            plugins_dir.display(),
        ),
    };
    scan.finish(none)
}

/// What one Borg One `config.toml` `[hooks]` table declares, tracking whether
/// each matched brot hook sets `format = "claude"` (Borg One defaults to
/// `"simple"`, which does not send Claude-format JSON payloads).
#[derive(Default)]
struct Borg1Commands {
    commands: Commands,
    claude_format: usize,
    total: usize,
}

impl Borg1Commands {
    fn format_issue(&self) -> Option<String> {
        let missing = self.total.saturating_sub(self.claude_format);
        if missing == 0 {
            None
        } else if self.claude_format == 0 {
            Some(
                "brot hooks in config.toml require format = \"claude\" (Borg One defaults to \"simple\")"
                    .to_owned(),
            )
        } else {
            Some(format!(
                "{missing} of {} brot hooks in config.toml omit format = \"claude\" (Borg One defaults to \"simple\")",
                self.total
            ))
        }
    }
}

/// Effective enablement of a Cordis patch entry (`disabled` field).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisabledState {
    Enabled,
    Disabled,
    Dynamic,
}

/// One inserted plugin entry from a DeepSeek Harness `cordis.patch.yml`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CordisEntry {
    id: Option<String>,
    name: String,
    /// Own `disabled` state on the entry itself.
    disabled: DisabledState,
    /// Enclosing `group: true` ancestors (outermost first): `(group_id, initial_disabled)`.
    ancestors: Vec<(Option<String>, DisabledState)>,
}

/// Parsed subset of a DeepSeek Harness `cordis.patch.yml` needed for `doctor`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CordisPatch {
    inserts: Vec<CordisEntry>,
    overrides: Vec<(String, DisabledState)>,
}

/// Override entries from one Cordis patch layer (bundle patch, profile patch, or home patch).
enum OverrideLayer {
    Loaded {
        path: String,
        overrides: Vec<(String, DisabledState)>,
    },
    Unreadable {
        path: String,
    },
}

impl OverrideLayer {
    fn loaded(path: String, overrides: Vec<(String, DisabledState)>) -> Self {
        Self::Loaded { path, overrides }
    }

    fn empty(path: String) -> Self {
        Self::Loaded {
            path,
            overrides: Vec::new(),
        }
    }

    fn unreadable(path: String) -> Self {
        Self::Unreadable { path }
    }
}

/// Parse Borg One's `[hooks]` table: optional `monitor_inherits_bash_hooks`
/// boolean plus `[[hooks.<Event>]]` arrays of tables (`command`, optional
/// `format`).
fn borg1_toml(hooks: &toml::Table) -> Result<Borg1Commands, &'static str> {
    let mut out = Borg1Commands::default();
    for (key, value) in hooks {
        if key == "monitor_inherits_bash_hooks" {
            if !value.is_bool() {
                return Err("hooks.monitor_inherits_bash_hooks is not a boolean");
            }
            continue;
        }
        let list = value.as_array().ok_or("a [hooks] event is not a list")?;
        for item in list {
            let table = item.as_table().ok_or("a [hooks] entry is not a table")?;
            let hit = match table.get("command") {
                Some(toml::Value::String(c)) => command_match(c, Harness::Borg1),
                Some(toml::Value::Array(a)) => {
                    let argv: Vec<&str> = a.iter().filter_map(toml::Value::as_str).collect();
                    argv_match(&argv, Harness::Borg1)
                }
                _ => CommandMatch::NoHook,
            };
            if matches!(hit, CommandMatch::Hook(_)) {
                out.total += 1;
                if table.get("format").and_then(toml::Value::as_str) == Some("claude") {
                    out.claude_format += 1;
                }
            }
            out.commands.push(hit);
        }
    }
    Ok(out)
}

/// DeepSeek Harness (`dsh`): home-level `$DSH_HOME/cordis.patch.yml`, per-profile
/// `$DSH_HOME/profiles/<name>/cordis.patch.yml`, and installed out-of-tree bundle
/// patches listed in `$DSH_HOME/profiles/<name>/package.json` (`dsh.profile.bundles`).
/// Every inserted local JS/TS plugin file is read read-only and checked with
/// [`js_plugin_match`] for `brot hook deepseek-harness`.
fn deepseek_harness(dir: &Path) -> HookConfig {
    let mut scan = Scan::default();
    let home_patch_path = dir.join("cordis.patch.yml");
    let profiles_dir = dir.join("profiles");

    let home_file = fixed(&home_patch_path);
    let home_patch = match scan.bytes(&home_file) {
        Ok(Some(bytes)) => match parse_cordis_patch(&bytes) {
            Ok(p) => Ok(Some(p)),
            Err(why) => {
                scan.shape(&home_file, why);
                Err(())
            }
        },
        Ok(None) => Ok(None),
        Err(()) => Err(()),
    };
    let home_name = home_patch_path.display().to_string();
    let home_layer = match &home_patch {
        Ok(Some(p)) => OverrideLayer::loaded(home_name.clone(), p.overrides.clone()),
        Ok(None) => OverrideLayer::empty(home_name),
        Err(()) => OverrideLayer::unreadable(home_name),
    };

    if let Ok(Some(patch)) = &home_patch {
        dsh_check_inserts(
            &mut scan,
            &home_file,
            &home_patch_path,
            patch,
            None,
            None,
            &[&home_layer],
        );
    }

    scan.read.push(profiles_dir.display().to_string());
    match std::fs::read_dir(&profiles_dir) {
        Ok(entries) => {
            let mut dirs = Vec::new();
            let mut enum_failed = false;
            for entry in entries {
                match entry {
                    Ok(e) => {
                        let path = e.path();
                        match std::fs::metadata(&path) {
                            Ok(m) if m.is_dir() => dirs.push(path),
                            Ok(_) => {}
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => enum_failed = true,
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => enum_failed = true,
                }
            }
            if enum_failed {
                scan.failures.push(format!(
                    "{} had an entry that could not be inspected",
                    profiles_dir.display()
                ));
            }
            dirs.sort();
            if dirs.len() > MAX_PLUGINS {
                scan.failures.push(format!(
                    "{} holds more than {MAX_PLUGINS} profile directories; not every one was read",
                    profiles_dir.display()
                ));
            }
            for profile_dir in dirs.into_iter().take(MAX_PLUGINS) {
                dsh_profile(&mut scan, &profile_dir, &profiles_dir, &home_layer);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            scan.failures.push(format!(
                "{} could not be read ({})",
                profiles_dir.display(),
                e.kind()
            ));
        }
    }

    let none = format!(
        "no Cordis plugin declaring a brot hook (brot hook deepseek-harness …) in {} or in the \
         profiles under {}",
        home_patch_path.display(),
        profiles_dir.display(),
    );
    scan.finish(none)
}

/// Inspect one DeepSeek Harness profile directory: its `cordis.patch.yml` and
/// any non-builtin bundles declared in its `package.json` (`dsh.profile.bundles`).
fn dsh_profile(
    scan: &mut Scan,
    profile_dir: &Path,
    profiles_dir: &Path,
    home_layer: &OverrideLayer,
) {
    let profile_patch_path = profile_dir.join("cordis.patch.yml");
    let profile_file = plugin_file(
        &profile_patch_path,
        format!("a profile cordis.patch.yml in {}", profiles_dir.display()),
    );
    let profile_patch = match scan.bytes(&profile_file) {
        Ok(Some(bytes)) => match parse_cordis_patch(&bytes) {
            Ok(p) => Ok(Some(p)),
            Err(why) => {
                scan.shape(&profile_file, why);
                Err(())
            }
        },
        Ok(None) => Ok(None),
        Err(()) => Err(()),
    };
    let profile_name = profile_patch_path.display().to_string();
    let profile_layer = match &profile_patch {
        Ok(Some(p)) => OverrideLayer::loaded(profile_name, p.overrides.clone()),
        Ok(None) => OverrideLayer::empty(profile_name),
        Err(()) => OverrideLayer::unreadable(profile_name),
    };

    // 1. Installed out-of-tree bundles listed in `<profile>/package.json`.
    let pkg_path = profile_dir.join("package.json");
    let pkg_file = plugin_file(
        &pkg_path,
        format!("a profile package.json in {}", profiles_dir.display()),
    );
    if let Ok(Some(pkg)) = scan.object(&pkg_file)
        && let Some(bundles) = pkg
            .get("dsh")
            .and_then(|d| d.get("profile"))
            .and_then(|p| p.get("bundles"))
            .and_then(Value::as_array)
    {
        if bundles.len() > MAX_PLUGINS {
            scan.fail(
                &pkg_file,
                format!("lists more than {MAX_PLUGINS} bundles; not every one was read"),
            );
        }
        for spec in bundles.iter().filter_map(Value::as_str).take(MAX_PLUGINS) {
            if spec.starts_with("@deepseek-ai/") || !valid_npm_package(spec) {
                continue;
            }
            let bundle_dir = profile_dir.join("node_modules").join(spec);
            let bundle_pkg_path = bundle_dir.join("package.json");
            let bundle_pkg_file = plugin_file(
                &bundle_pkg_path,
                format!("a bundle manifest in {}", profiles_dir.display()),
            );
            let Ok(Some(bundle_pkg)) = scan.object(&bundle_pkg_file) else {
                continue;
            };
            let bundle_ver = bundle_pkg
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let bundle_name = bundle_pkg
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(spec);
            let patch_rels = dsh_bundle_patch_files(&bundle_pkg);
            let mut loaded_patches: Vec<(PathBuf, Option<CordisPatch>)> =
                Vec::with_capacity(patch_rels.len());
            let mut bundle_layers: Vec<OverrideLayer> = Vec::with_capacity(patch_rels.len());
            for rel in patch_rels {
                let patch_path = bundle_dir.join(&rel);
                let patch_path_str = patch_path.display().to_string();
                let patch_file = plugin_file(
                    &patch_path,
                    format!("a bundle cordis.patch.yml in {}", profiles_dir.display()),
                );
                match scan.bytes(&patch_file) {
                    Ok(Some(bytes)) => match parse_cordis_patch(&bytes) {
                        Ok(patch) => {
                            bundle_layers.push(OverrideLayer::loaded(
                                patch_path_str,
                                patch.overrides.clone(),
                            ));
                            loaded_patches.push((patch_path, Some(patch)));
                        }
                        Err(why) => {
                            scan.shape(&patch_file, why);
                            bundle_layers.push(OverrideLayer::unreadable(patch_path_str));
                            loaded_patches.push((patch_path, None));
                        }
                    },
                    Ok(None) => {
                        bundle_layers.push(OverrideLayer::empty(patch_path_str));
                        loaded_patches.push((patch_path, None));
                    }
                    Err(()) => {
                        bundle_layers.push(OverrideLayer::unreadable(patch_path_str));
                        loaded_patches.push((patch_path, None));
                    }
                }
            }
            for (idx, (patch_path, maybe_patch)) in loaded_patches.iter().enumerate() {
                let Some(patch) = maybe_patch else {
                    continue;
                };
                let patch_file = plugin_file(
                    patch_path,
                    format!("a bundle cordis.patch.yml in {}", profiles_dir.display()),
                );
                let mut layers: Vec<&OverrideLayer> = bundle_layers[idx..].iter().collect();
                layers.push(&profile_layer);
                layers.push(home_layer);
                dsh_check_inserts(
                    scan,
                    &patch_file,
                    patch_path,
                    patch,
                    Some(profile_dir),
                    Some((&bundle_dir, bundle_name, bundle_ver.as_deref())),
                    &layers,
                );
            }
        }
    }

    // 2. Profile's own `cordis.patch.yml`.
    if let Ok(Some(patch)) = &profile_patch {
        dsh_check_inserts(
            scan,
            &profile_file,
            &profile_patch_path,
            patch,
            Some(profile_dir),
            None,
            &[&profile_layer, home_layer],
        );
    }
}

/// Extract `./`-prefixed patch paths inside the bundle from `dsh.bundle.patch`.
fn dsh_bundle_patch_files(manifest: &Map<String, Value>) -> Vec<String> {
    let inside = |p: &str| {
        let rest = p.strip_prefix("./").unwrap_or(p);
        (!rest.is_empty()
            && !Path::new(rest).is_absolute()
            && !Path::new(rest)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_))))
        .then(|| rest.to_owned())
    };
    match manifest
        .get("dsh")
        .and_then(|d| d.get("bundle"))
        .and_then(|b| b.get("patch"))
    {
        Some(Value::String(p)) => inside(p).into_iter().collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .filter_map(inside)
            .collect(),
        _ => Vec::new(),
    }
}

fn dsh_check_inserts(
    scan: &mut Scan,
    patch_file: &Named<'_>,
    patch_path: &Path,
    patch: &CordisPatch,
    profile_dir: Option<&Path>,
    bundle: Option<(&Path, &str, Option<&str>)>,
    override_layers: &[&OverrideLayer],
) {
    let patch_dir = patch_path.parent().unwrap_or_else(|| Path::new("/"));
    let origin_path = patch_path.display().to_string();
    if patch.inserts.len() > MAX_PLUGINS {
        scan.fail(
            patch_file,
            format!("lists more than {MAX_PLUGINS} entries; not every one was read"),
        );
    }
    for entry in patch.inserts.iter().take(MAX_PLUGINS) {
        if entry.name == "cordis:group"
            || entry.name == "cordis:include"
            || entry.name.starts_with("@deepseek-ai/")
        {
            continue;
        }
        let resolved = resolve_dsh_plugin_path(
            &entry.name,
            patch_dir,
            profile_dir,
            bundle.map(|(dir, name, _)| (dir, name)),
        );
        let Some(plugin_path) = resolved else {
            if names_brot(&entry.name) {
                scan.unclear(patch_file);
            }
            continue;
        };
        if !plugin_path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| PLUGIN_EXTENSIONS.contains(&x))
        {
            continue;
        }
        let file = plugin_file(
            &plugin_path,
            format!("a plugin referenced in {}", patch_file.name),
        );
        let Ok(Some(bytes)) = scan.bytes(&file) else {
            continue;
        };
        match js_plugin_match(&String::from_utf8_lossy(&bytes), Harness::DeepSeekHarness) {
            SourceMatch::DoesNot => {}
            SourceMatch::Uncertain => scan.fail(&file, "could not be parsed with certainty"),
            SourceMatch::Unclear => scan.unclear(&file),
            SourceMatch::Declares => {
                let (trust, why, causes) = dsh_entry_trust(entry, &origin_path, override_layers);
                let plugin_name = entry
                    .id
                    .as_deref()
                    .or_else(|| bundle.map(|(_, name, _)| name))
                    .or_else(|| plugin_path.file_stem().and_then(|s| s.to_str()));
                let version = bundle
                    .and_then(|(_, _, v)| v.map(str::to_owned))
                    .or_else(|| dsh_sibling_version(&plugin_path));
                scan.sources.push(source(
                    &plugin_path,
                    plugin_name,
                    version.as_deref(),
                    Vec::new(),
                    trust,
                    why,
                    causes,
                ));
            }
        }
    }
}

/// Resolve one Cordis node's effective `disabled` state and the patch path
/// that supplied it across ascending-precedence override layers. On an
/// unreadable layer, returns `Err((reason, layer_path))`.
fn dsh_node_state(
    id: Option<&str>,
    initial: DisabledState,
    origin_path: &str,
    layers: &[&OverrideLayer],
) -> Result<(DisabledState, String), (String, String)> {
    let mut state = Ok((initial, origin_path.to_owned()));
    if let Some(id) = id {
        for layer in layers {
            match layer {
                OverrideLayer::Loaded { path, overrides } => {
                    if let Some((_, next)) = overrides.iter().rev().find(|(k, _)| k == id) {
                        state = Ok((*next, path.clone()));
                    }
                }
                OverrideLayer::Unreadable { path } => {
                    state = Err((format!("{path} could not be read"), path.clone()));
                }
            }
        }
    }
    state
}

/// Classify a DeepSeek Harness patch file path as either the standard
/// `cordis.patch.yml` (`PluginDisabled`) or a custom bundle patch file
/// (`DisabledInPatchFile`).
fn dsh_block_cause(where_path: &str) -> ConsentBlockCause {
    if Path::new(where_path).file_name().and_then(|n| n.to_str()) == Some("cordis.patch.yml") {
        ConsentBlockCause::PluginDisabled
    } else {
        ConsentBlockCause::DisabledInPatchFile(where_path.to_owned())
    }
}

/// Classify a matched DeepSeek Harness plugin entry: evaluate enclosing groups
/// first (children of a disabled group never initialize, even if a child
/// override sets `disabled: false`), then the entry itself.
fn dsh_entry_trust(
    entry: &CordisEntry,
    origin_path: &str,
    layers: &[&OverrideLayer],
) -> (Trust, String, Vec<ConsentBlockCause>) {
    let mut ancestor_unknown: Option<(String, String)> = None;
    for (anc_id, anc_initial) in &entry.ancestors {
        match dsh_node_state(anc_id.as_deref(), *anc_initial, origin_path, layers) {
            Ok((DisabledState::Disabled, path)) => {
                return dsh_trust_for_state(DisabledState::Disabled, &path);
            }
            Ok((DisabledState::Dynamic, path)) => {
                if ancestor_unknown.is_none() {
                    let why = dsh_trust_for_state(DisabledState::Dynamic, &path).1;
                    ancestor_unknown = Some((why, path));
                }
            }
            Ok((DisabledState::Enabled, _)) => {}
            Err((why, path)) => {
                if ancestor_unknown.is_none() {
                    ancestor_unknown = Some((why, path));
                }
            }
        }
    }
    let own = dsh_node_state(entry.id.as_deref(), entry.disabled, origin_path, layers);
    if let Ok((DisabledState::Disabled, path)) = &own {
        return dsh_trust_for_state(DisabledState::Disabled, path);
    }
    if let Some((why, path)) = ancestor_unknown {
        return (Trust::Unknown, why, vec![dsh_block_cause(&path)]);
    }
    match own {
        Ok((state, path)) => dsh_trust_for_state(state, &path),
        Err((why, path)) => (Trust::Unknown, why, vec![dsh_block_cause(&path)]),
    }
}

fn dsh_trust_for_state(
    state: DisabledState,
    where_path: &str,
) -> (Trust, String, Vec<ConsentBlockCause>) {
    match state {
        DisabledState::Enabled => (
            Trust::NotApplicable,
            "DeepSeek Harness loads Cordis plugins in cordis.patch.yml without a consent step"
                .to_owned(),
            Vec::new(),
        ),
        DisabledState::Disabled => (
            Trust::NotTrusted,
            format!("disabled in {where_path}"),
            vec![dsh_block_cause(where_path)],
        ),
        DisabledState::Dynamic => (
            Trust::Unknown,
            format!("disabled is a dynamic !!js expression in {where_path}"),
            vec![dsh_block_cause(where_path)],
        ),
    }
}

/// Best-effort version read from a `package.json` beside a matched `brot` plugin.
fn dsh_sibling_version(plugin_path: &Path) -> Option<String> {
    let pkg_path = plugin_path.parent()?.join("package.json");
    let bytes = read_bounded(&pkg_path).ok().flatten()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Whether `spec` is a plain npm package name (`pkg` or `@scope/pkg`) with no
/// traversal components.
fn valid_npm_package(spec: &str) -> bool {
    if spec.is_empty() || spec.contains('\\') {
        return false;
    }
    let plain = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains('/');
    if let Some(rest) = spec.strip_prefix('@') {
        rest.split_once('/')
            .is_some_and(|(scope, name)| plain(scope) && plain(name))
    } else {
        plain(spec)
    }
}

/// Split an npm specifier (`pkg`, `pkg/sub`, `@scope/pkg`, `@scope/pkg/sub`)
/// into `(package_name, optional_subpath)`.
fn split_npm_specifier(spec: &str) -> Option<(String, Option<&str>)> {
    if spec.is_empty() || spec.contains('\\') {
        return None;
    }
    let mut parts = spec.split('/');
    let pkg = if spec.starts_with('@') {
        let scope = parts.next()?;
        let name = parts.next()?;
        let combined = format!("{scope}/{name}");
        if !valid_npm_package(&combined) {
            return None;
        }
        combined
    } else {
        let name = parts.next()?;
        if !valid_npm_package(name) {
            return None;
        }
        name.to_owned()
    };
    let rest_offset = pkg.len();
    let sub = spec
        .get(rest_offset..)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|r| !r.is_empty());
    Some((pkg, sub))
}

/// Decode a local `file:///...` URL into a filesystem path (Unix).
fn decode_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path_str = if let Some(p) = rest.strip_prefix("localhost/") {
        format!("/{p}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let bytes = path_str.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok().map(PathBuf::from)
}

/// Resolve a plugin `name` from a `cordis.patch.yml` entry to a local file path.
fn resolve_dsh_plugin_path(
    spec: &str,
    patch_dir: &Path,
    profile_dir: Option<&Path>,
    bundle: Option<(&Path, &str)>,
) -> Option<PathBuf> {
    let candidate = if spec.starts_with("file://") {
        decode_file_url(spec)?
    } else if Path::new(spec).is_absolute() {
        PathBuf::from(spec)
    } else if let Some(rel) = spec.strip_prefix("./") {
        patch_dir.join(rel)
    } else if spec.starts_with("../") {
        patch_dir.join(spec)
    } else {
        let (pkg, sub) = split_npm_specifier(spec)?;
        let pkg_dir = match bundle {
            Some((dir, name)) if name == pkg => dir.to_path_buf(),
            _ => profile_dir?.join("node_modules").join(&pkg),
        };
        return resolve_npm_entry(&pkg_dir, sub);
    };
    if std::fs::metadata(&candidate).is_ok_and(|m| m.is_dir()) {
        resolve_npm_entry(&candidate, None)
    } else {
        Some(candidate)
    }
}

/// Resolve the JS/TS entry point inside a package directory using `package.json`.
fn resolve_npm_entry(pkg_dir: &Path, subpath: Option<&str>) -> Option<PathBuf> {
    let safe_join = |rel: &str| -> Option<PathBuf> {
        let stripped = rel.strip_prefix("./").unwrap_or(rel);
        if stripped.is_empty()
            || Path::new(stripped).is_absolute()
            || Path::new(stripped)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        Some(pkg_dir.join(stripped))
    };
    if let Ok(Some(bytes)) = read_bounded(&pkg_dir.join("package.json"))
        && let Ok(Value::Object(pkg)) = serde_json::from_slice::<Value>(&bytes)
    {
        let export_key = match subpath {
            Some(s) => format!("./{s}"),
            None => ".".to_owned(),
        };
        if let Some(exports) = pkg.get("exports") {
            let target = match exports {
                Value::String(s) if subpath.is_none() => Some(s.as_str()),
                Value::Object(map) => {
                    if let Some(entry) = map.get(&export_key) {
                        extract_export_target(entry)
                    } else if subpath.is_none() && map.keys().all(|k| !k.starts_with('.')) {
                        extract_export_target(exports)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(t) = target {
                return safe_join(t);
            }
        }
        if subpath.is_none()
            && let Some(main) = pkg.get("main").and_then(Value::as_str)
            && let Some(p) = safe_join(main)
        {
            return Some(p);
        }
    }
    if let Some(sub) = subpath {
        return safe_join(sub);
    }
    for fallback in ["index.mjs", "index.js"] {
        let p = pkg_dir.join(fallback);
        if std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
            return Some(p);
        }
    }
    None
}

fn extract_export_target(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        Value::Object(m) => m
            .get("import")
            .or_else(|| m.get("default"))
            .and_then(extract_export_target),
        _ => None,
    }
}

/// Parse a DeepSeek Harness `cordis.patch.yml` (JSON or YAML patch array).
/// Returns only the inserted plugin rows and `id -> disabled` overrides; never
/// quotes file content in its error reason.
fn parse_cordis_patch(bytes: &[u8]) -> Result<CordisPatch, &'static str> {
    let raw = std::str::from_utf8(bytes).map_err(|_| "is not valid UTF-8")?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("is empty (use [] for an empty patch list)");
    }
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        let value: Value = serde_json::from_str(trimmed).map_err(|_| "is not valid JSON/YAML")?;
        return parse_cordis_patch_json(&value);
    }
    parse_cordis_patch_yaml(text)
}

fn parse_cordis_patch_json(value: &Value) -> Result<CordisPatch, &'static str> {
    let arr = value
        .as_array()
        .ok_or("must be a top-level list of patch entries")?;
    let mut out = CordisPatch::default();
    for item in arr {
        let obj = item.as_object().ok_or("a patch entry is not an object")?;
        if let Some(ins) = obj.get("insert") {
            let list = ins.as_array().ok_or("insert is not a list")?;
            collect_json_entries(list, &[], &mut out.inserts)?;
        } else if let Some(id) = obj.get("id").and_then(Value::as_str)
            && !id.is_empty()
            && let Some(d) = obj.get("disabled")
        {
            out.overrides.push((id.to_owned(), disabled_from_json(d)));
        }
    }
    Ok(out)
}

/// Read one Borg One `config.toml` and extract its brot hook commands.
fn borg1_config_file(scan: &mut Scan, path: &Path) -> Option<Borg1Commands> {
    let file = fixed(path);
    let Ok(Some(bytes)) = scan.bytes(&file) else {
        return None;
    };
    let Some(table) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
    else {
        // Never quote TOML parse errors: config.toml can hold provider credentials.
        scan.fail(&file, "is not valid TOML");
        return None;
    };
    match table.get("hooks") {
        None => None,
        Some(toml::Value::Table(hooks)) => match borg1_toml(hooks) {
            Err(what) => {
                scan.shape(&file, what);
                None
            }
            Ok(parsed) => {
                if parsed.commands.unclear {
                    scan.unclear(&file);
                }
                parsed.commands.found.then_some(parsed)
            }
        },
        Some(_) => {
            scan.shape(&file, "hooks is not a table");
            None
        }
    }
}

/// Parsed `[projects]` map from `~/.borg1/trust.toml`.
enum Borg1TrustStore {
    Loaded(std::collections::BTreeMap<String, bool>),
    Unreadable,
}

fn borg1_trust_store(scan: &mut Scan, trust_path: &Path) -> Borg1TrustStore {
    let file = fixed(trust_path);
    let bytes = match scan.bytes(&file) {
        Err(()) => return Borg1TrustStore::Unreadable,
        Ok(None) => return Borg1TrustStore::Loaded(std::collections::BTreeMap::new()),
        Ok(Some(b)) => b,
    };
    let Some(table) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
    else {
        scan.fail(&file, "is not valid TOML");
        return Borg1TrustStore::Unreadable;
    };
    match table.get("projects") {
        None => Borg1TrustStore::Loaded(std::collections::BTreeMap::new()),
        Some(toml::Value::Table(projects)) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, v) in projects {
                let Some(b) = v.as_bool() else {
                    scan.shape(&file, "a [projects] trust value is not a boolean");
                    return Borg1TrustStore::Unreadable;
                };
                out.insert(k.clone(), b);
            }
            Borg1TrustStore::Loaded(out)
        }
        Some(_) => {
            scan.shape(&file, "projects is not a table");
            Borg1TrustStore::Unreadable
        }
    }
}

/// Resolve the repository root Borg One uses for project hooks and `trust.toml`:
/// `workspace` directly when `<workspace>/.borg1/config.toml` is present, else
/// the nearest ancestor holding `.git`, else `workspace`.
fn borg1_project_root(workspace: &Path) -> PathBuf {
    let direct = workspace.join(".borg1/config.toml");
    if !matches!(
        std::fs::metadata(&direct),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    ) {
        return workspace.to_path_buf();
    }
    for dir in workspace.ancestors() {
        if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
            return dir.to_path_buf();
        }
    }
    workspace.to_path_buf()
}

/// Borg One: global `~/.borg1/config.toml` (always loaded, no consent step) and
/// optional project `<repo>/.borg1/config.toml` gated on `~/.borg1/trust.toml`
/// `[projects]` keyed by canonical repository root.
fn borg1(dir: &Path, workspace: Option<&Path>) -> HookConfig {
    let mut scan = Scan::default();
    let user_config = dir.join("config.toml");
    let trust_path = dir.join("trust.toml");
    if let Some(parsed) = borg1_config_file(&mut scan, &user_config) {
        let (trust, why, causes) = match parsed.format_issue() {
            None => (
                Trust::NotApplicable,
                "Borg One runs user hooks in config.toml without a consent step".to_owned(),
                Vec::new(),
            ),
            Some(issue) => (
                Trust::Unknown,
                issue,
                vec![ConsentBlockCause::MissingClaudeFormat],
            ),
        };
        scan.sources.push(source(
            &user_config,
            None,
            None,
            parsed.commands.events,
            trust,
            why,
            causes,
        ));
    }
    let project_config = workspace.map(|ws| {
        let root = borg1_project_root(ws);
        (root.clone(), root.join(".borg1/config.toml"))
    });
    if let Some((ref repo_root, ref proj_cfg)) = project_config
        && let Some(parsed) = borg1_config_file(&mut scan, proj_cfg)
    {
        let trust_name = trust_path.display().to_string();
        let store = borg1_trust_store(&mut scan, &trust_path);
        let fmt_issue = parsed.format_issue();
        let with_format = |mut causes: Vec<ConsentBlockCause>| {
            if fmt_issue.is_some() {
                causes.push(ConsentBlockCause::MissingClaudeFormat);
            }
            causes
        };
        let (trust, why, causes) = match std::fs::canonicalize(repo_root)
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
        {
            None => (
                Trust::Unknown,
                format!(
                    "cannot canonicalize {} to check {trust_name}",
                    repo_root.display()
                ),
                with_format(vec![ConsentBlockCause::ProjectUntrusted]),
            ),
            Some(key) => match store {
                Borg1TrustStore::Unreadable => (
                    Trust::Unknown,
                    format!("{trust_name} could not be read"),
                    with_format(vec![ConsentBlockCause::ProjectUntrusted]),
                ),
                Borg1TrustStore::Loaded(map) => match map.get(&key) {
                    Some(true) => match fmt_issue {
                        None => (
                            Trust::Trusted,
                            format!("trusted in {trust_name} [projects]"),
                            Vec::new(),
                        ),
                        Some(issue) => (
                            Trust::Unknown,
                            format!("trusted in {trust_name} [projects], but {issue}"),
                            vec![ConsentBlockCause::MissingClaudeFormat],
                        ),
                    },
                    Some(false) => {
                        let mut msg = format!("explicitly untrusted in {trust_name} [projects]");
                        if let Some(issue) = fmt_issue.as_deref() {
                            msg.push_str("; ");
                            msg.push_str(issue);
                        }
                        (
                            Trust::NotTrusted,
                            msg,
                            with_format(vec![ConsentBlockCause::ProjectUntrusted]),
                        )
                    }
                    None => {
                        let mut msg =
                            format!("repository is not trusted in {trust_name} [projects]");
                        if let Some(issue) = fmt_issue.as_deref() {
                            msg.push_str("; ");
                            msg.push_str(issue);
                        }
                        (
                            Trust::NotTrusted,
                            msg,
                            with_format(vec![ConsentBlockCause::ProjectUntrusted]),
                        )
                    }
                },
            },
        };
        scan.sources.push(source_scoped(
            proj_cfg,
            SourceScope::Workspace,
            None,
            None,
            parsed.commands.events,
            trust,
            why,
            causes,
        ));
    }
    let none = match project_config {
        Some((_, ref proj_cfg)) => format!(
            "no brot hook command (brot hook borg1 …) in {} or {}",
            user_config.display(),
            proj_cfg.display(),
        ),
        None => format!(
            "no brot hook command (brot hook borg1 …) in {}",
            user_config.display(),
        ),
    };
    scan.finish(none)
}

/// Expand a leading `~` or `~/` in a path-valued environment variable using
/// `home`. Returns `None` when `~` is used but `HOME` is unset, avoiding a
/// silent fallback to a relative `./~` directory.
fn expand_tilde_env(raw: OsString, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(s) = raw.to_str() {
        if s == "~" {
            return home.map(Path::to_path_buf);
        }
        if let Some(rest) = s.strip_prefix("~/") {
            return home.map(|h| h.join(rest));
        }
    }
    Some(PathBuf::from(raw))
}

/// One candidate Pi extension file found during discovery.
struct PiCandidate {
    path: PathBuf,
    plugin: Option<String>,
    version: Option<String>,
    disabled_by: Option<String>,
}

/// Shared manifest/package inspection budget across Pi global and project
/// scopes so discovery stays bounded by [`MAX_PLUGINS`] before candidate
/// inspection runs.
struct PiBudget {
    manifests_remaining: usize,
    exhausted: bool,
}

impl PiBudget {
    const fn new() -> Self {
        Self {
            manifests_remaining: MAX_PLUGINS,
            exhausted: false,
        }
    }

    fn take_manifest(&mut self, scan: &mut Scan, scope_label: &str) -> bool {
        if self.manifests_remaining == 0 {
            if !self.exhausted {
                self.exhausted = true;
                scan.failures.push(format!(
                    "{scope_label} references more than {MAX_PLUGINS} Pi packages; not every one was read"
                ));
            }
            return false;
        }
        self.manifests_remaining -= 1;
        true
    }
}

/// Recursion cap for nested Pi manifest/extension directories so cyclic
/// symlinks inside a package cannot loop indefinitely.
const MAX_PI_DIR_DEPTH: usize = 4;

/// Context threaded through Pi extension directory walks.
#[derive(Clone, Copy)]
struct PiDirScope<'a> {
    plugin: Option<&'a str>,
    version: Option<&'a str>,
    disabled_by: Option<&'a str>,
    contain_root: Option<&'a Path>,
    depth: usize,
}

/// Whether `path` escapes `contain_root` after resolving symlinks (or cannot
/// be canonicalized while containment is active).
fn pi_escapes_root(contain_root: Option<&Path>, path: &Path) -> bool {
    let Some(bound) = contain_root else {
        return false;
    };
    !std::fs::canonicalize(path).is_ok_and(|c| c.starts_with(bound))
}

/// A safe relative path inside a package manifest: no absolute root and no
/// `..` traversal.
fn is_safe_relative(rel: &Path) -> bool {
    !rel.is_absolute()
        && rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn is_pi_ext_file(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| PLUGIN_EXTENSIONS.contains(&x))
}

fn expand_pi_path(raw: &str, base: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map(|h| h.join(rest));
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        Some(base.join(p))
    }
}

/// Pick a safe plugin name token (falling back to the unscoped suffix of a
/// scoped npm package name like `@scope/brot-pi` or the file/directory stem).
fn pi_plugin_name(primary: Option<&str>, fallback: Option<&str>) -> Option<String> {
    if let Some(name) = primary {
        if let Some(t) = token(name) {
            return Some(t);
        }
        if let Some(unscoped) = name.rsplit('/').next().and_then(token) {
            return Some(unscoped);
        }
    }
    fallback.and_then(token)
}

/// Resolve one Pi package source (`npm:`, `git:`, URL, or local path) to a
/// local path without network access.
fn pi_package_root(scope_dir: &Path, home: Option<&Path>, src: &str) -> Option<PathBuf> {
    if let Some(spec) = src.strip_prefix("npm:") {
        let pkg = if let Some(rest) = spec.strip_prefix('@') {
            let (scope, after) = rest.split_once('/')?;
            let name = after.split('@').next().unwrap_or(after);
            if scope.is_empty() || name.is_empty() {
                return None;
            }
            format!("@{scope}/{name}")
        } else {
            let name = spec.split('@').next().unwrap_or(spec);
            if name.is_empty() {
                return None;
            }
            name.to_owned()
        };
        let rel = Path::new(&pkg);
        return is_safe_relative(rel).then(|| scope_dir.join("npm/node_modules").join(rel));
    }
    let git_spec = src.strip_prefix("git:");
    let is_git_url = git_spec.is_some()
        || src.starts_with("https://")
        || src.starts_with("http://")
        || src.starts_with("ssh://")
        || src.starts_with("git@");
    if is_git_url {
        let raw = git_spec.unwrap_or(src);
        let (host, rest) = if let Some(after) = raw
            .strip_prefix("https://")
            .or_else(|| raw.strip_prefix("http://"))
            .or_else(|| raw.strip_prefix("ssh://"))
        {
            let (authority, path) = after.split_once('/')?;
            let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let host = if let Some(after_lbracket) = host_port.strip_prefix('[') {
                let (h, tail) = after_lbracket.split_once(']')?;
                if !tail.is_empty() && !tail.starts_with(':') {
                    return None;
                }
                h
            } else {
                host_port.split_once(':').map_or(host_port, |(h, _)| h)
            };
            (host, path)
        } else if let Some(after) = raw.strip_prefix("git@") {
            after.split_once(':')?
        } else {
            raw.split_once('/')?
        };
        let without_ref = rest.split('@').next().unwrap_or(rest);
        let trimmed = without_ref.trim_end_matches('/');
        let repo = trimmed.strip_suffix(".git").unwrap_or(trimmed);
        if host.is_empty() || repo.is_empty() {
            return None;
        }
        let host_path = Path::new(host);
        let repo_path = Path::new(repo);
        if !is_safe_relative(host_path) || !is_safe_relative(repo_path) {
            return None;
        }
        return Some(scope_dir.join("git").join(host_path).join(repo_path));
    }
    expand_pi_path(src, scope_dir, home)
}

fn is_globstar(seg: &str) -> bool {
    seg.len() >= 2 && seg.bytes().all(|b| b == b'*')
}

/// Match a single path segment (no `/`) against a glob segment with `*` and `?`.
fn seg_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Iterative, segment-aware path glob matching supporting `**` (zero or more
/// full path segments), `*` (single segment), and `?` (single non-`/` char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    let text = text.strip_prefix("./").unwrap_or(text);
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let txt_segs: Vec<&str> = text.split('/').collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;
    while ti < txt_segs.len() {
        if pi < pat_segs.len() && is_globstar(pat_segs[pi]) {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi < pat_segs.len() && seg_match(pat_segs[pi], txt_segs[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < pat_segs.len() && is_globstar(pat_segs[pi]) {
        pi += 1;
    }
    pi == pat_segs.len()
}

fn pi_matches_exact_path(
    raw: &str,
    path: &Path,
    base: &Path,
    home: Option<&Path>,
    canon_path: Option<&Path>,
    rel: Option<&str>,
    file_name: &str,
) -> bool {
    if let Some(target) = expand_pi_path(raw, base, home) {
        if target == path {
            return true;
        }
        if let (Some(cp), Ok(ct)) = (canon_path, std::fs::canonicalize(&target))
            && cp == ct
        {
            return true;
        }
    }
    let clean = raw.strip_prefix("./").unwrap_or(raw);
    rel == Some(clean) || file_name == clean
}

/// Precedence outcome for a candidate path against Pi `+path` / `-path` /
/// `!glob` filter entries: `-path` wins last, `+path` overrides `!glob`, and
/// `!glob` excludes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PiFilterMatch {
    ForceExcluded,
    ForceIncluded,
    GlobExcluded,
    Neutral,
}

fn pi_filter_match(
    path: &Path,
    base: &Path,
    home: Option<&Path>,
    patterns: &[String],
) -> PiFilterMatch {
    let canon_path = std::fs::canonicalize(path).ok();
    let rel = path
        .strip_prefix(base)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();

    let mut force_included = false;
    let mut glob_excluded = false;

    for pat in patterns {
        if let Some(raw) = pat.strip_prefix('-') {
            if pi_matches_exact_path(
                raw,
                path,
                base,
                home,
                canon_path.as_deref(),
                rel.as_deref(),
                file_name,
            ) {
                return PiFilterMatch::ForceExcluded;
            }
        } else if let Some(raw) = pat.strip_prefix('+') {
            if pi_matches_exact_path(
                raw,
                path,
                base,
                home,
                canon_path.as_deref(),
                rel.as_deref(),
                file_name,
            ) {
                force_included = true;
            }
        } else if let Some(glob) = pat.strip_prefix('!')
            && (rel.as_deref().is_some_and(|r| glob_match(glob, r)) || glob_match(glob, file_name))
        {
            glob_excluded = true;
        }
    }

    if force_included {
        PiFilterMatch::ForceIncluded
    } else if glob_excluded {
        PiFilterMatch::GlobExcluded
    } else {
        PiFilterMatch::Neutral
    }
}

/// Whether `path` is excluded by Pi `-path`, `+path`, and `!glob` patterns
/// relative to `base`.
fn pi_is_excluded(path: &Path, base: &Path, home: Option<&Path>, patterns: &[String]) -> bool {
    matches!(
        pi_filter_match(path, base, home, patterns),
        PiFilterMatch::ForceExcluded | PiFilterMatch::GlobExcluded
    )
}

/// Collect Pi extension files from a `package.json` `pi.extensions` list inside
/// `root`, enforcing symlink containment within `root`.
fn pi_collect_manifest_entries(
    scan: &mut Scan,
    root: &Path,
    entries: &[Value],
    dir_label: &str,
    scope: PiDirScope<'_>,
    budget: &mut PiBudget,
    out: &mut Vec<PiCandidate>,
) {
    if scope.depth > MAX_PI_DIR_DEPTH {
        return;
    }
    let Ok(root_canon) = std::fs::canonicalize(root) else {
        return;
    };
    if entries.len() > MAX_PLUGINS {
        scan.failures.push(format!(
            "{dir_label} lists more than {MAX_PLUGINS} manifest entries; not every one was read"
        ));
    }
    for entry in entries.iter().take(MAX_PLUGINS) {
        let Some(raw) = entry.as_str() else {
            continue;
        };
        if raw.starts_with('-') || raw.starts_with('!') {
            continue;
        }
        let clean = raw.strip_prefix('+').unwrap_or(raw);
        let clean = clean.strip_prefix("./").unwrap_or(clean);
        let rel = Path::new(clean);
        if !is_safe_relative(rel) {
            continue;
        }
        let target = root.join(rel);
        if pi_escapes_root(Some(&root_canon), &target) {
            continue;
        }
        match std::fs::metadata(&target) {
            Ok(m) if m.is_file() && is_pi_ext_file(&target) => {
                out.push(PiCandidate {
                    plugin: pi_plugin_name(
                        scope.plugin,
                        target.file_stem().and_then(|s| s.to_str()),
                    ),
                    version: scope.version.map(str::to_owned),
                    path: target,
                    disabled_by: scope.disabled_by.map(str::to_owned),
                });
            }
            Ok(m) if m.is_dir() => {
                pi_collect_extensions_dir(
                    scan,
                    &target,
                    false,
                    Some(dir_label),
                    PiDirScope {
                        contain_root: Some(&root_canon),
                        depth: scope.depth + 1,
                        ..scope
                    },
                    budget,
                    out,
                );
            }
            _ => {}
        }
    }
}

/// Collect extension files under an `extensions/` directory (direct `*.{ts,js}`,
/// `*/index.{ts,js}`, or `*/package.json` `pi.extensions`).
fn pi_collect_extensions_dir(
    scan: &mut Scan,
    dir: &Path,
    record_fixed: bool,
    dir_label: Option<&str>,
    scope: PiDirScope<'_>,
    budget: &mut PiBudget,
    out: &mut Vec<PiCandidate>,
) {
    if scope.depth > MAX_PI_DIR_DEPTH {
        return;
    }
    if record_fixed {
        scan.read.push(dir.display().to_string());
    }
    let failure_name = || dir_label.map_or_else(|| dir.display().to_string(), str::to_owned);
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            scan.failures.push(format!(
                "{} could not be read ({})",
                failure_name(),
                e.kind()
            ));
            return;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => paths.push(e.path()),
            Err(e) => {
                scan.failures.push(format!(
                    "{} could not be read ({})",
                    failure_name(),
                    e.kind()
                ));
                return;
            }
        }
    }
    paths.sort();
    if paths.len() > MAX_PLUGINS {
        scan.failures.push(format!(
            "{} holds more than {MAX_PLUGINS} entries; not every one was read",
            failure_name()
        ));
    }
    for path in paths.into_iter().take(MAX_PLUGINS) {
        if pi_escapes_root(scope.contain_root, &path) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() && is_pi_ext_file(&path) {
            let stem = path.file_stem().and_then(|s| s.to_str());
            out.push(PiCandidate {
                path: path.clone(),
                plugin: pi_plugin_name(scope.plugin, stem),
                version: scope.version.map(str::to_owned),
                disabled_by: scope.disabled_by.map(str::to_owned),
            });
        } else if meta.is_dir() {
            let dir_name = path.file_name().and_then(|s| s.to_str());
            let pkg_path = path.join("package.json");
            let manifest_label = format!("a Pi package manifest under {}", failure_name());
            match std::fs::symlink_metadata(&pkg_path) {
                Ok(_) => {
                    if !pi_escapes_root(scope.contain_root, &pkg_path) {
                        if !budget.take_manifest(scan, &failure_name()) {
                            break;
                        }
                        if let Ok(Some(pkg)) = scan.object(&plugin_file(&pkg_path, manifest_label))
                            && let Some(ext_list) = pkg
                                .get("pi")
                                .and_then(|p| p.get("extensions"))
                                .and_then(Value::as_array)
                        {
                            let name = pkg
                                .get("name")
                                .and_then(Value::as_str)
                                .or(scope.plugin)
                                .or(dir_name);
                            let version =
                                pkg.get("version").and_then(Value::as_str).or(scope.version);
                            let nested_label =
                                format!("a Pi extension directory under {}", failure_name());
                            pi_collect_manifest_entries(
                                scan,
                                &path,
                                ext_list,
                                &nested_label,
                                PiDirScope {
                                    plugin: name,
                                    version,
                                    depth: scope.depth + 1,
                                    ..scope
                                },
                                budget,
                                out,
                            );
                            continue;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    scan.failures
                        .push(format!("{manifest_label} could not be read ({})", e.kind()));
                    continue;
                }
            }
            for idx in ["index.ts", "index.js", "index.mts", "index.mjs"] {
                let idx_path = path.join(idx);
                if !pi_escapes_root(scope.contain_root, &idx_path)
                    && std::fs::metadata(&idx_path).is_ok_and(|m| m.is_file())
                {
                    out.push(PiCandidate {
                        path: idx_path,
                        plugin: pi_plugin_name(scope.plugin, dir_name),
                        version: scope.version.map(str::to_owned),
                        disabled_by: scope.disabled_by.map(str::to_owned),
                    });
                    break;
                }
            }
        }
    }
}

/// Collect extension files from a Pi package root (single-file local extension,
/// `package.json` `pi.extensions`, or conventional `<root>/extensions/`).
fn pi_collect_package_root(
    scan: &mut Scan,
    root: &Path,
    settings_name: &str,
    filter: Option<&[Value]>,
    budget: &mut PiBudget,
    out: &mut Vec<PiCandidate>,
) {
    let meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            scan.failures.push(format!(
                "a Pi package listed in {settings_name} could not be read ({})",
                e.kind()
            ));
            return;
        }
    };

    let disabled_all = filter.is_some_and(<[Value]>::is_empty);
    let disabled_reason = format!("disabled in {settings_name} packages");
    let disabled_by = disabled_all.then_some(disabled_reason.as_str());

    let mut found = Vec::new();
    let filter_base: &Path = if meta.is_file() {
        if !is_pi_ext_file(root) {
            return;
        }
        let stem = root.file_stem().and_then(|s| s.to_str());
        found.push(PiCandidate {
            path: root.to_path_buf(),
            plugin: pi_plugin_name(None, stem),
            version: None,
            disabled_by: disabled_by.map(str::to_owned),
        });
        root.parent().unwrap_or(root)
    } else if meta.is_dir() {
        if !budget.take_manifest(scan, settings_name) {
            return;
        }
        let Ok(root_canon) = std::fs::canonicalize(root) else {
            return;
        };
        let dir_name = root.file_name().and_then(|s| s.to_str());
        let pkg_path = root.join("package.json");
        let manifest_label = format!("a Pi package manifest listed in {settings_name}");
        let manifest = match std::fs::symlink_metadata(&pkg_path) {
            Ok(_) if !pi_escapes_root(Some(&root_canon), &pkg_path) => scan
                .object(&plugin_file(&pkg_path, manifest_label))
                .ok()
                .flatten(),
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                scan.failures
                    .push(format!("{manifest_label} could not be read ({})", e.kind()));
                None
            }
        };
        let pkg_name = manifest
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .or(dir_name);
        let version = manifest
            .as_ref()
            .and_then(|m| m.get("version"))
            .and_then(Value::as_str);

        if let Some(ext_list) = manifest
            .as_ref()
            .and_then(|m| m.get("pi"))
            .and_then(|p| p.get("extensions"))
            .and_then(Value::as_array)
        {
            let dir_label = format!("a Pi package directory listed in {settings_name}");
            pi_collect_manifest_entries(
                scan,
                root,
                ext_list,
                &dir_label,
                PiDirScope {
                    plugin: pkg_name,
                    version,
                    disabled_by,
                    contain_root: Some(&root_canon),
                    depth: 1,
                },
                budget,
                &mut found,
            );
        } else {
            let conv = root.join("extensions");
            if !pi_escapes_root(Some(&root_canon), &conv) {
                let dir_label =
                    format!("a Pi package extensions directory listed in {settings_name}");
                pi_collect_extensions_dir(
                    scan,
                    &conv,
                    false,
                    Some(&dir_label),
                    PiDirScope {
                        plugin: pkg_name,
                        version,
                        disabled_by,
                        contain_root: Some(&root_canon),
                        depth: 1,
                    },
                    budget,
                    &mut found,
                );
            }
        }
        root
    } else {
        return;
    };

    if let Some(filters) = filter
        && !filters.is_empty()
    {
        let patterns: Vec<String> = filters
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let positive: Vec<&str> = patterns
            .iter()
            .filter(|p| !p.starts_with('-') && !p.starts_with('!') && !p.starts_with('+'))
            .map(String::as_str)
            .collect();
        for c in &mut found {
            let disabled = match pi_filter_match(&c.path, filter_base, None, &patterns) {
                PiFilterMatch::ForceExcluded | PiFilterMatch::GlobExcluded => true,
                PiFilterMatch::ForceIncluded => false,
                PiFilterMatch::Neutral => {
                    !positive.is_empty() && {
                        let rel = c
                            .path
                            .strip_prefix(filter_base)
                            .ok()
                            .map(|p| p.to_string_lossy().replace('\\', "/"));
                        let fname = c
                            .path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or_default();
                        !positive.iter().any(|p| {
                            let clean = p.strip_prefix("./").unwrap_or(p);
                            rel.as_deref()
                                .is_some_and(|r| r == clean || glob_match(clean, r))
                                || glob_match(clean, fname)
                        })
                    }
                }
            };
            if disabled {
                c.disabled_by = Some(disabled_reason.clone());
            }
        }
    }
    out.extend(found);
}

/// Collect candidate extension files in one Pi scope (global `~/.pi/agent` or
/// project `<cwd>/.pi`), returning `(candidates, scope_filters)`.
fn pi_collect_scope(
    scan: &mut Scan,
    scope_dir: &Path,
    home: Option<&Path>,
    settings: Option<&Map<String, Value>>,
    settings_path: &Path,
    budget: &mut PiBudget,
) -> (Vec<PiCandidate>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut scope_filters = Vec::new();
    let settings_name = settings_path.display().to_string();

    // 1. Auto-discovered extensions under `<scope_dir>/extensions/`.
    pi_collect_extensions_dir(
        scan,
        &scope_dir.join("extensions"),
        true,
        None,
        PiDirScope {
            plugin: None,
            version: None,
            disabled_by: None,
            contain_root: None,
            depth: 0,
        },
        budget,
        &mut candidates,
    );

    let Some(settings) = settings else {
        return (candidates, scope_filters);
    };

    // 2. Explicit `extensions` array in `settings.json`.
    if let Some(list) = settings.get("extensions") {
        if let Some(arr) = list.as_array() {
            if arr.len() > MAX_PLUGINS {
                scan.fail(
                    &fixed(settings_path),
                    format!("lists more than {MAX_PLUGINS} extensions; not every one was read"),
                );
            }
            for item in arr.iter().take(MAX_PLUGINS) {
                let Some(raw) = item.as_str() else {
                    continue;
                };
                if raw.starts_with('-') || raw.starts_with('!') {
                    scope_filters.push(raw.to_owned());
                    continue;
                }
                if raw.starts_with('+') {
                    scope_filters.push(raw.to_owned());
                }
                let clean = raw.strip_prefix('+').unwrap_or(raw);
                let Some(path) = expand_pi_path(clean, scope_dir, home) else {
                    continue;
                };
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() && is_pi_ext_file(&path) => {
                        let stem = path.file_stem().and_then(|s| s.to_str());
                        candidates.push(PiCandidate {
                            path: path.clone(),
                            plugin: pi_plugin_name(None, stem),
                            version: None,
                            disabled_by: None,
                        });
                    }
                    Ok(m) if m.is_dir() => {
                        let dir_name = path.file_name().and_then(|s| s.to_str());
                        let pkg_path = path.join("package.json");
                        let manifest_label =
                            format!("a Pi package manifest listed in {settings_name}");
                        let dir_label =
                            format!("a Pi extension directory listed in {settings_name}");
                        let manifest = match std::fs::symlink_metadata(&pkg_path) {
                            Ok(_) => {
                                if !budget.take_manifest(scan, &settings_name) {
                                    break;
                                }
                                scan.object(&plugin_file(&pkg_path, manifest_label))
                                    .ok()
                                    .flatten()
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                            Err(e) => {
                                scan.failures.push(format!(
                                    "{manifest_label} could not be read ({})",
                                    e.kind()
                                ));
                                continue;
                            }
                        };
                        if let Some(pkg) = manifest
                            && let Some(ext_list) = pkg
                                .get("pi")
                                .and_then(|p| p.get("extensions"))
                                .and_then(Value::as_array)
                        {
                            let name = pkg.get("name").and_then(Value::as_str).or(dir_name);
                            let version = pkg.get("version").and_then(Value::as_str);
                            pi_collect_manifest_entries(
                                scan,
                                &path,
                                ext_list,
                                &dir_label,
                                PiDirScope {
                                    plugin: name,
                                    version,
                                    disabled_by: None,
                                    contain_root: None,
                                    depth: 1,
                                },
                                budget,
                                &mut candidates,
                            );
                        } else {
                            pi_collect_extensions_dir(
                                scan,
                                &path,
                                false,
                                Some(&dir_label),
                                PiDirScope {
                                    plugin: None,
                                    version: None,
                                    disabled_by: None,
                                    contain_root: None,
                                    depth: 1,
                                },
                                budget,
                                &mut candidates,
                            );
                        }
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        scan.failures.push(format!(
                            "a Pi extension entry listed in {settings_name} could not be read ({})",
                            e.kind()
                        ));
                    }
                    _ => {}
                }
            }
        } else {
            scan.shape(&fixed(settings_path), "extensions is not a list");
        }
    }

    // 3. Installed `packages` in `settings.json` (local paths, `npm:`, `git:`).
    if let Some(list) = settings.get("packages") {
        if let Some(arr) = list.as_array() {
            if arr.len() > MAX_PLUGINS {
                scan.fail(
                    &fixed(settings_path),
                    format!("lists more than {MAX_PLUGINS} packages; not every one was read"),
                );
            }
            for item in arr.iter().take(MAX_PLUGINS) {
                let (src, filter) = match item {
                    Value::String(s) => (s.as_str(), None),
                    Value::Object(obj) => {
                        let Some(s) = obj.get("source").and_then(Value::as_str) else {
                            continue;
                        };
                        let filter = obj
                            .get("extensions")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice);
                        (s, filter)
                    }
                    _ => continue,
                };
                if let Some(root) = pi_package_root(scope_dir, home, src) {
                    pi_collect_package_root(
                        scan,
                        &root,
                        &settings_name,
                        filter,
                        budget,
                        &mut candidates,
                    );
                    if budget.exhausted {
                        break;
                    }
                }
            }
        } else {
            scan.shape(&fixed(settings_path), "packages is not a list");
        }
    }

    (candidates, scope_filters)
}

/// Evaluate Pi project trust for `workspace` from `<agent_dir>/trust.json`
/// (nearest ancestor match) and global `settings.json` `defaultProjectTrust`.
fn pi_project_trust(
    scan: &mut Scan,
    agent_dir: &Path,
    global_settings: &Found<Map<String, Value>>,
    global_settings_path: &Path,
    workspace: &Path,
) -> (Trust, String, Vec<ConsentBlockCause>) {
    let trust_path = agent_dir.join("trust.json");
    let trust_name = trust_path.display().to_string();
    let map = match scan.object(&fixed(&trust_path)) {
        Err(()) => {
            return (
                Trust::Unknown,
                format!("{trust_name} could not be read"),
                vec![ConsentBlockCause::ProjectUntrusted],
            );
        }
        Ok(m) => m,
    };
    if let Some(map) = map {
        let mut entries: Vec<(PathBuf, bool)> = Vec::new();
        for (k, v) in &map {
            match v {
                Value::Bool(b) => {
                    let p = PathBuf::from(k);
                    let canon = std::fs::canonicalize(&p).unwrap_or(p);
                    entries.push((canon, *b));
                }
                Value::Null => {}
                _ => {
                    scan.shape(&fixed(&trust_path), "a trust entry is not a boolean");
                    return (
                        Trust::Unknown,
                        format!("{trust_name} has a non-boolean trust value"),
                        vec![ConsentBlockCause::ProjectUntrusted],
                    );
                }
            }
        }
        let target = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        for ancestor in target.ancestors() {
            if let Some((_, decision)) = entries.iter().find(|(k, _)| k == ancestor) {
                return if *decision {
                    (
                        Trust::Trusted,
                        format!("project trusted in {trust_name}"),
                        Vec::new(),
                    )
                } else {
                    (
                        Trust::NotTrusted,
                        format!("project marked untrusted in {trust_name}"),
                        vec![ConsentBlockCause::ProjectUntrusted],
                    )
                };
            }
        }
    }
    let settings_name = global_settings_path.display().to_string();
    match global_settings {
        Err(()) => (
            Trust::Unknown,
            format!("{settings_name} could not be read"),
            vec![ConsentBlockCause::ProjectUntrusted],
        ),
        Ok(Some(s)) => match s.get("defaultProjectTrust") {
            None => (
                Trust::NotTrusted,
                format!("no project trust recorded in {trust_name}; trust the project in Pi"),
                vec![ConsentBlockCause::ProjectUntrusted],
            ),
            Some(Value::String(v)) if v == "always" => (
                Trust::Trusted,
                format!("defaultProjectTrust is \"always\" in {settings_name}"),
                Vec::new(),
            ),
            Some(Value::String(v)) if v == "never" => (
                Trust::NotTrusted,
                format!("defaultProjectTrust is \"never\" in {settings_name}"),
                vec![ConsentBlockCause::ProjectTrustNever],
            ),
            Some(Value::String(v)) if v == "ask" => (
                Trust::NotTrusted,
                format!("no project trust recorded in {trust_name}; trust the project in Pi"),
                vec![ConsentBlockCause::ProjectUntrusted],
            ),
            Some(_) => (
                Trust::Unknown,
                format!("{settings_name} has an unexpected defaultProjectTrust value"),
                vec![ConsentBlockCause::ProjectUntrusted],
            ),
        },
        Ok(None) => (
            Trust::NotTrusted,
            format!("no project trust recorded in {trust_name}; trust the project in Pi"),
            vec![ConsentBlockCause::ProjectUntrusted],
        ),
    }
}

/// Inspect collected Pi candidates with `pi_extension_match`, deduplicating by
/// canonical path within one scope and enforcing `MAX_PLUGINS`.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper threading scan state and trust resolver"
)]
fn pi_inspect_candidates<F>(
    scan: &mut Scan,
    candidates: Vec<PiCandidate>,
    exclusions: &[String],
    scope_dir: &Path,
    source_scope: SourceScope,
    home: Option<&Path>,
    settings_path: &Path,
    seen: &mut HashSet<PathBuf>,
    remaining: &mut usize,
    mut trust_for: F,
) where
    F: FnMut(&mut Scan, Option<&str>) -> (Trust, String, Vec<ConsentBlockCause>),
{
    let settings_name = settings_path.display().to_string();
    let label_dir = scope_dir.display().to_string();
    for c in candidates {
        let key = std::fs::canonicalize(&c.path).unwrap_or_else(|_| c.path.clone());
        if !seen.insert(key) {
            continue;
        }
        if *remaining == 0 {
            scan.failures.push(format!(
                "{label_dir} holds more than {MAX_PLUGINS} extension files; not every one was read"
            ));
            break;
        }
        *remaining -= 1;
        let file = plugin_file(&c.path, format!("a Pi extension file under {label_dir}"));
        let Ok(Some(bytes)) = scan.bytes(&file) else {
            continue;
        };
        match pi_extension_match(&String::from_utf8_lossy(&bytes)) {
            SourceMatch::DoesNot => {}
            SourceMatch::Uncertain => scan.fail(&file, "could not be parsed with certainty"),
            SourceMatch::Unclear => scan.unclear(&file),
            SourceMatch::Declares => {
                let disabled = c.disabled_by.clone().or_else(|| {
                    pi_is_excluded(&c.path, scope_dir, home, exclusions)
                        .then(|| format!("disabled in {settings_name}"))
                });
                let (trust, why, causes) = trust_for(scan, disabled.as_deref());
                scan.sources.push(source_scoped(
                    &c.path,
                    source_scope,
                    c.plugin.as_deref(),
                    c.version.as_deref(),
                    Vec::new(),
                    trust,
                    why,
                    causes,
                ));
            }
        }
    }
}

/// Pi: global `$PI_CODING_AGENT_DIR` (default `~/.pi/agent`) `extensions/`,
/// `settings.json` (`extensions`, `packages`), and optional project-local
/// `<cwd>/.pi/` gated by `<agent_dir>/trust.json` and global
/// `defaultProjectTrust`.
fn pi(dir: &Path, home: Option<&Path>, workspace: Option<&Path>) -> HookConfig {
    let mut scan = Scan::default();
    let mut budget = PiBudget::new();
    let mut remaining = MAX_PLUGINS;

    let settings_path = dir.join("settings.json");
    let global_settings = scan.object(&fixed(&settings_path));
    let (global_candidates, global_exclusions) = pi_collect_scope(
        &mut scan,
        dir,
        home,
        global_settings.as_ref().ok().and_then(Option::as_ref),
        &settings_path,
        &mut budget,
    );
    let mut global_seen = HashSet::new();
    pi_inspect_candidates(
        &mut scan,
        global_candidates,
        &global_exclusions,
        dir,
        SourceScope::User,
        home,
        &settings_path,
        &mut global_seen,
        &mut remaining,
        |_, disabled| match disabled {
            Some(why) => (
                Trust::NotTrusted,
                why.to_owned(),
                vec![ConsentBlockCause::PluginDisabled],
            ),
            None => (
                Trust::NotApplicable,
                "Pi loads global extensions without a consent step".to_owned(),
                Vec::new(),
            ),
        },
    );

    if let Some(ws) = workspace {
        let project_dir = ws.join(".pi");
        let project_settings_path = project_dir.join("settings.json");
        let project_settings = scan.object(&fixed(&project_settings_path));
        let (project_candidates, project_exclusions) = pi_collect_scope(
            &mut scan,
            &project_dir,
            home,
            project_settings.as_ref().ok().and_then(Option::as_ref),
            &project_settings_path,
            &mut budget,
        );
        let mut project_seen = HashSet::new();
        let mut cached_trust: Option<(Trust, String, Vec<ConsentBlockCause>)> = None;
        pi_inspect_candidates(
            &mut scan,
            project_candidates,
            &project_exclusions,
            &project_dir,
            SourceScope::Workspace,
            home,
            &project_settings_path,
            &mut project_seen,
            &mut remaining,
            |scan, disabled| {
                if let Some(why) = disabled {
                    return (
                        Trust::NotTrusted,
                        why.to_owned(),
                        vec![ConsentBlockCause::PluginDisabled],
                    );
                }
                cached_trust
                    .get_or_insert_with(|| {
                        pi_project_trust(scan, dir, &global_settings, &settings_path, ws)
                    })
                    .clone()
            },
        );
    }

    let none = match workspace {
        Some(ws) => format!(
            "no Pi extension in {}, in {} (extensions/packages), or under {} declares a brot hook",
            dir.join("extensions").display(),
            settings_path.display(),
            ws.join(".pi").display(),
        ),
        None => format!(
            "no Pi extension in {} or in {} (extensions/packages) declares a brot hook",
            dir.join("extensions").display(),
            settings_path.display(),
        ),
    };
    scan.finish(none)
}

fn collect_json_entries(
    list: &[Value],
    ancestors: &[(Option<String>, DisabledState)],
    out: &mut Vec<CordisEntry>,
) -> Result<(), &'static str> {
    for item in list {
        let obj = item
            .as_object()
            .ok_or("an inserted entry is not an object")?;
        let own_disabled = obj
            .get("disabled")
            .map_or(DisabledState::Enabled, disabled_from_json);
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(name) = obj.get("name").and_then(Value::as_str)
            && !name.is_empty()
        {
            out.push(CordisEntry {
                id: id.clone(),
                name: name.to_owned(),
                disabled: own_disabled,
                ancestors: ancestors.to_vec(),
            });
        }
        if obj.get("group").and_then(Value::as_bool) == Some(true)
            && let Some(children) = obj.get("config").and_then(Value::as_array)
        {
            let mut child_ancestors = ancestors.to_vec();
            child_ancestors.push((id, own_disabled));
            collect_json_entries(children, &child_ancestors, out)?;
        }
    }
    Ok(())
}

fn disabled_from_json(v: &Value) -> DisabledState {
    match v {
        Value::Bool(true) => DisabledState::Disabled,
        Value::Bool(false) | Value::Null => DisabledState::Enabled,
        _ => DisabledState::Dynamic,
    }
}

/// A preprocessed non-blank, non-comment YAML line with its leading indentation.
#[derive(Debug)]
struct YamlLine<'a> {
    indent: usize,
    text: &'a str,
}

/// Strip YAML comments outside single/double quotes and reject unclosed quotes.
fn strip_yaml_comment(line: &str) -> Result<&str, &'static str> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'\'') => {
                if b == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            Some(b'"') => {
                if b == b'\\' {
                    if i + 1 >= bytes.len() {
                        return Err("unclosed double-quoted string");
                    }
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    quote = None;
                }
            }
            _ => match b {
                b'\'' | b'"' => quote = Some(b),
                b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                    return Ok(line[..i].trim_end());
                }
                _ => {}
            },
        }
        i += 1;
    }
    if quote.is_some() {
        return Err("unclosed quoted string");
    }
    Ok(line.trim_end())
}

/// Whether the value portion of a YAML `key: value` line opens a block scalar
/// (`|`, `|-`, `|+`, `>`, `>-`, `>+`, with optional chomping/indent digit).
fn is_block_scalar(val: &str) -> bool {
    let mut chars = val.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '|' | '>') {
        return false;
    }
    chars.all(|c| matches!(c, '-' | '+' | '1'..='9'))
}

/// Preprocess YAML lines, skipping blanks, full-line comments, and block scalar
/// bodies so multiline prompt strings do not look like YAML structure.
fn yaml_lines(text: &str) -> Result<Vec<YamlLine<'_>>, &'static str> {
    let mut out = Vec::new();
    let mut skip_block_indent: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        if line.as_bytes().get(indent) == Some(&b'\t') {
            return Err("tabs are not allowed for YAML indentation");
        }
        let body = &line[indent..];
        if let Some(block_indent) = skip_block_indent {
            if body.trim().is_empty() || indent > block_indent {
                continue;
            }
            skip_block_indent = None;
        }
        if body.trim().is_empty() || body.starts_with('#') || body == "---" || body == "..." {
            continue;
        }
        let clean = strip_yaml_comment(body)?;
        if clean.is_empty() {
            continue;
        }
        // Check if this line starts a block scalar value (e.g. `section: |`).
        let kv_target = clean.strip_prefix("- ").map_or(clean, str::trim_start);
        if let Some((_, val)) = split_yaml_kv(kv_target)
            && is_block_scalar(val)
        {
            skip_block_indent = Some(indent);
        }
        out.push(YamlLine {
            indent,
            text: clean,
        });
    }
    Ok(out)
}

/// Split `key: value` outside quotes (requiring whitespace or end-of-line after `:`).
fn split_yaml_kv(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    if bytes.first().is_some_and(|&b| matches!(b, b'{' | b'[')) {
        return None;
    }
    for i in 0..bytes.len() {
        if bytes[i] == b':' && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) {
            let key = s[..i].trim();
            if !key.is_empty() {
                let val = s[i + 1..].trim();
                return Some((key, val));
            }
        }
    }
    None
}

/// Decode a YAML scalar string (single-quoted, double-quoted, or plain),
/// rejecting unclosed flow delimiters or unknown single-bang tags like `!js`.
fn decode_yaml_scalar(val: &str) -> Result<String, &'static str> {
    let s = val.trim();
    if s.starts_with('!') && !s.starts_with("!!") {
        return Err("unsupported YAML tag");
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        return serde_json::from_str::<String>(s).map_err(|_| "invalid double-quoted string");
    }
    if s.starts_with('[') && !s.ends_with(']') || s.starts_with('{') && !s.ends_with('}') {
        return Err("unclosed flow collection");
    }
    Ok(s.to_owned())
}

fn parse_yaml_disabled(val: &str) -> Result<DisabledState, &'static str> {
    let s = val.trim();
    if s.starts_with("!!js") {
        return Ok(DisabledState::Dynamic);
    }
    if s.starts_with('!') {
        return Err("unsupported YAML tag");
    }
    match s {
        "true" | "True" | "TRUE" => Ok(DisabledState::Disabled),
        "false" | "False" | "FALSE" | "null" | "Null" | "NULL" | "~" | "" => {
            Ok(DisabledState::Enabled)
        }
        _ => Ok(DisabledState::Dynamic),
    }
}

/// Parse a YAML sequence of patch entries (`cordis.patch.yml`).
fn parse_cordis_patch_yaml(text: &str) -> Result<CordisPatch, &'static str> {
    let lines = yaml_lines(text)?;
    if lines.is_empty() {
        return Err("is empty (use [] for an empty patch list)");
    }
    if lines.len() == 1 && lines[0].text == "[]" {
        return Ok(CordisPatch::default());
    }
    let top_indent = lines[0].indent;
    if !is_seq_marker(lines[0].text) {
        return Err("must be a top-level YAML array of patch entries");
    }
    let mut out = CordisPatch::default();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].indent != top_indent || !is_seq_marker(lines[i].text) {
            return Err("malformed top-level patch sequence");
        }
        let item_start = i;
        i += 1;
        while i < lines.len() && (lines[i].indent > top_indent || !is_seq_marker(lines[i].text)) {
            if lines[i].indent < top_indent {
                return Err("inconsistent YAML indentation");
            }
            if lines[i].indent == top_indent && !is_seq_marker(lines[i].text) {
                return Err("unexpected mapping at top level of patch array");
            }
            i += 1;
        }
        parse_patch_item(&lines[item_start..i], &mut out)?;
    }
    Ok(out)
}

fn is_seq_marker(s: &str) -> bool {
    s == "-" || s.starts_with("- ")
}

fn parse_patch_item(item: &[YamlLine<'_>], out: &mut CordisPatch) -> Result<(), &'static str> {
    let first = item[0].text.strip_prefix('-').unwrap_or("").trim();
    if first.starts_with('{') {
        let v: Value = serde_json::from_str(first).map_err(|_| "invalid flow object")?;
        let mut single = parse_cordis_patch_json(&Value::Array(vec![v]))?;
        out.inserts.append(&mut single.inserts);
        out.overrides.append(&mut single.overrides);
        return Ok(());
    }
    let item_indent = item[0].indent;
    let mut id: Option<String> = None;
    let mut disabled: Option<DisabledState> = None;
    let mut has_insert = false;

    // Collect key-value lines belonging directly to this patch item.
    let mut idx = 0;
    while idx < item.len() {
        let (line_indent, text) = if idx == 0 {
            if first.is_empty() {
                idx += 1;
                continue;
            }
            (item_indent + 2, first)
        } else {
            (item[idx].indent, item[idx].text)
        };
        let Some((key, val)) = split_yaml_kv(text) else {
            // Bare scalar list item like `- just-a-string`.
            if idx == 0 {
                return Err("a patch entry must be an object");
            }
            idx += 1;
            continue;
        };
        if key == "insert" {
            has_insert = true;
            if !val.is_empty() {
                if val.starts_with('[') {
                    let v: Value =
                        serde_json::from_str(val).map_err(|_| "invalid flow insert list")?;
                    let arr = v.as_array().ok_or("insert is not a list")?;
                    collect_json_entries(arr, &[], &mut out.inserts)?;
                } else {
                    return Err("insert must be a list");
                }
                idx += 1;
            } else {
                let child_start = idx + 1;
                let mut child_end = child_start;
                while child_end < item.len()
                    && (item[child_end].indent > line_indent
                        || (item[child_end].indent == line_indent
                            && is_seq_marker(item[child_end].text)))
                {
                    child_end += 1;
                }
                if child_start < child_end {
                    parse_entry_sequence(&item[child_start..child_end], &[], &mut out.inserts)?;
                }
                idx = child_end;
            }
            continue;
        }
        // Only interpret direct fields of this patch object (not nested `config:` keys).
        if idx == 0
            || line_indent == item_indent + 2
            || (first.is_empty() && line_indent > item_indent)
        {
            match key {
                "id" => {
                    let decoded = decode_yaml_scalar(val)?;
                    if !decoded.is_empty() {
                        id = Some(decoded);
                    }
                }
                "disabled" => {
                    disabled = Some(parse_yaml_disabled(val)?);
                }
                _ => {
                    // Validate tag/quote hygiene on scalar values (e.g. reject `!js`).
                    if !val.is_empty() && !is_block_scalar(val) {
                        let _ = decode_yaml_scalar(val)?;
                    }
                }
            }
        }
        // Skip nested children under `config:` or other mappings (including
        // indentless sequences at `line_indent`).
        if val.is_empty() {
            let mut next = idx + 1;
            while next < item.len()
                && (item[next].indent > line_indent
                    || (item[next].indent == line_indent && is_seq_marker(item[next].text)))
            {
                if let Some((_, child_val)) = split_yaml_kv(
                    item[next]
                        .text
                        .strip_prefix("- ")
                        .map_or(item[next].text, str::trim_start),
                ) && !child_val.is_empty()
                    && !is_block_scalar(child_val)
                {
                    let _ = decode_yaml_scalar(child_val)?;
                }
                next += 1;
            }
            idx = next;
        } else {
            idx += 1;
        }
    }
    if !has_insert && let (Some(id), Some(d)) = (id, disabled) {
        out.overrides.push((id, d));
    }
    Ok(())
}

/// Parse an indented YAML sequence of inserted Cordis plugin entries (descending
/// into `group: true` `config:` lists).
fn parse_entry_sequence(
    lines: &[YamlLine<'_>],
    ancestors: &[(Option<String>, DisabledState)],
    out: &mut Vec<CordisEntry>,
) -> Result<(), &'static str> {
    if lines.is_empty() {
        return Ok(());
    }
    let seq_indent = lines[0].indent;
    let mut i = 0;
    while i < lines.len() {
        if lines[i].indent != seq_indent || !is_seq_marker(lines[i].text) {
            return Err("malformed insert entry sequence");
        }
        let start = i;
        i += 1;
        while i < lines.len() && (lines[i].indent > seq_indent || !is_seq_marker(lines[i].text)) {
            if lines[i].indent < seq_indent {
                return Err("inconsistent YAML indentation");
            }
            if lines[i].indent == seq_indent && !is_seq_marker(lines[i].text) {
                return Err("unexpected mapping in insert entry sequence");
            }
            i += 1;
        }
        parse_entry_item(&lines[start..i], ancestors, out)?;
    }
    Ok(())
}

fn parse_entry_item(
    item: &[YamlLine<'_>],
    ancestors: &[(Option<String>, DisabledState)],
    out: &mut Vec<CordisEntry>,
) -> Result<(), &'static str> {
    let first = item[0].text.strip_prefix('-').unwrap_or("").trim();
    if first.starts_with('{') {
        let v: Value = serde_json::from_str(first).map_err(|_| "invalid flow entry object")?;
        return collect_json_entries(&[v], ancestors, out);
    }
    if first.is_empty() && item.len() == 1 {
        return Err("malformed insert entry");
    }
    let item_indent = item[0].indent;
    let mut id: Option<String> = None;
    let mut name: Option<String> = None;
    let mut own_disabled = DisabledState::Enabled;
    let mut is_group = false;
    let mut config_slice: Option<&[YamlLine<'_>]> = None;

    let mut idx = 0;
    while idx < item.len() {
        let (line_indent, text) = if idx == 0 {
            if first.is_empty() {
                idx += 1;
                continue;
            }
            (item_indent + 2, first)
        } else {
            (item[idx].indent, item[idx].text)
        };
        let Some((key, val)) = split_yaml_kv(text) else {
            return Err("malformed insert entry");
        };
        let mut next = idx + 1;
        if val.is_empty() {
            while next < item.len()
                && (item[next].indent > line_indent
                    || (item[next].indent == line_indent && is_seq_marker(item[next].text)))
            {
                next += 1;
            }
        }
        match key {
            "id" => {
                let s = decode_yaml_scalar(val)?;
                if !s.is_empty() {
                    id = Some(s);
                }
            }
            "name" => {
                let s = decode_yaml_scalar(val)?;
                if !s.is_empty() {
                    name = Some(s);
                }
            }
            "disabled" => {
                own_disabled = parse_yaml_disabled(val)?;
            }
            "group" => {
                is_group = matches!(val.trim(), "true" | "True" | "TRUE");
            }
            "config" if val.is_empty() && idx + 1 < next => {
                config_slice = Some(&item[idx + 1..next]);
            }
            _ => {
                if !val.is_empty() && !is_block_scalar(val) {
                    let _ = decode_yaml_scalar(val)?;
                }
            }
        }
        idx = next;
    }
    if let Some(name) = name {
        out.push(CordisEntry {
            id: id.clone(),
            name,
            disabled: own_disabled,
            ancestors: ancestors.to_vec(),
        });
    }
    if is_group
        && let Some(children) = config_slice
        && children.first().is_some_and(|l| is_seq_marker(l.text))
    {
        let mut child_ancestors = ancestors.to_vec();
        child_ancestors.push((id, own_disabled));
        parse_entry_sequence(children, &child_ancestors, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_jsonc_handles_comments_trailing_commas_and_errors() {
        let raw = concat!(
            "\u{FEFF}// header comment\n",
            "{\n",
            "  /* block comment */\n",
            "  \"plugins\": [\n",
            "    \"https://example.com//not-a-comment\", // inline\n",
            "    \"/* also inside string */\",\n",
            "  ], /* trailing */\n",
            "}\n"
        );
        let stripped = strip_jsonc(raw.as_bytes()).expect("valid jsonc");
        let parsed: Value = serde_json::from_slice(&stripped).expect("valid json");
        assert_eq!(
            parsed["plugins"],
            serde_json::json!([
                "https://example.com//not-a-comment",
                "/* also inside string */"
            ])
        );
        assert!(strip_jsonc(b"{\"a\": \"unclosed").is_err());
        assert!(strip_jsonc(b"{\"a\": 1 /* unclosed").is_err());
        // Double trailing comma remains invalid JSON after stripping only the final one.
        let dbl = strip_jsonc(b"[1,,]").expect("strip ok");
        assert!(serde_json::from_slice::<Value>(&dbl).is_err());
    }

    #[test]
    fn opencode_helpers_enforce_bounds_and_safety() {
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("brot", "brot"));
        assert!(wildcard_match("brot-*", "brot-opencode"));
        assert!(!wildcard_match("brot", "brot-opencode"));

        assert_eq!(
            safe_rel_path("./brot.js").as_deref(),
            Some(Path::new("brot.js"))
        );
        assert_eq!(
            safe_rel_path("dist/index.mjs").as_deref(),
            Some(Path::new("dist/index.mjs"))
        );
        for bad in ["", "/abs.js", "../escape.js", "./a/../b.js", "a\\b.js"] {
            assert_eq!(safe_rel_path(bad), None, "{bad}");
        }

        assert_eq!(safe_npm_pkg_name("brot-opencode"), Some("brot-opencode"));
        assert_eq!(
            safe_npm_pkg_name("@smorinlabs/brot-opencode"),
            Some("@smorinlabs/brot-opencode")
        );
        for bad in ["", ".", "..", "@scope", "@scope/..", "a/b", "@a/b/c"] {
            assert_eq!(safe_npm_pkg_name(bad), None, "{bad}");
        }

        assert_eq!(
            parse_file_uri("file:///Users/u/my%20plugin/brot.js").as_deref(),
            Some(Path::new("/Users/u/my plugin/brot.js"))
        );
        assert_eq!(
            parse_file_uri("file://localhost/tmp/brot.js").as_deref(),
            Some(Path::new("/tmp/brot.js"))
        );
        assert_eq!(parse_file_uri("file://relative"), None);

        assert_eq!(split_npm_spec("brot-opencode"), ("brot-opencode", None));
        assert_eq!(
            split_npm_spec("brot-opencode@0.3.0"),
            ("brot-opencode", Some("0.3.0"))
        );
        assert_eq!(
            split_npm_spec("@smorinlabs/brot-opencode@1.2.3"),
            ("@smorinlabs/brot-opencode", Some("1.2.3"))
        );

        for yes in [
            "brot-opencode",
            "@smorinlabs/brot-opencode@0.3.0",
            "github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode",
        ] {
            assert!(opencode_spec_names_brot(yes), "{yes}");
        }
        for no in ["brotli", "notbrot", "lint-plugin@1.0.0"] {
            assert!(!opencode_spec_names_brot(no), "{no}");
        }
    }

    #[test]
    fn pi_helpers_handle_tilde_git_urls_and_segment_globs() {
        // 1. PI_CODING_AGENT_DIR tilde expansion (and unset HOME fail-safe).
        let with_home = HarnessConfigFiles::from_env(|k| match k {
            "HOME" => Some(OsString::from("/Users/alice")),
            "PI_CODING_AGENT_DIR" => Some(OsString::from("~/custom/pi")),
            _ => None,
        });
        assert_eq!(
            with_home.pi.as_deref(),
            Some(Path::new("/Users/alice/custom/pi"))
        );

        let exact_tilde = HarnessConfigFiles::from_env(|k| match k {
            "HOME" => Some(OsString::from("/Users/alice")),
            "PI_CODING_AGENT_DIR" => Some(OsString::from("~")),
            _ => None,
        });
        assert_eq!(exact_tilde.pi.as_deref(), Some(Path::new("/Users/alice")));

        let tilde_without_home = HarnessConfigFiles::from_env(|k| match k {
            "PI_CODING_AGENT_DIR" => Some(OsString::from("~/custom/pi")),
            _ => None,
        });
        assert_eq!(tilde_without_home.pi, None);

        // 2. Git URL package roots with @ref, userinfo, and ports.
        let scope = Path::new("/pi/agent");
        assert_eq!(
            pi_package_root(scope, None, "https://github.com/example/pi-tools@v1"),
            Some(PathBuf::from("/pi/agent/git/github.com/example/pi-tools"))
        );
        assert_eq!(
            pi_package_root(
                scope,
                None,
                "https://user:token@github.com:443/example/pi-tools.git@v1.2.3"
            ),
            Some(PathBuf::from("/pi/agent/git/github.com/example/pi-tools"))
        );
        assert_eq!(
            pi_package_root(
                scope,
                None,
                "ssh://git@github.com:22/smorinlabs/brot-pi@main"
            ),
            Some(PathBuf::from("/pi/agent/git/github.com/smorinlabs/brot-pi"))
        );
        assert_eq!(
            pi_package_root(scope, None, "git:github.com/smorinlabs/brot-pi@v0.10.1"),
            Some(PathBuf::from("/pi/agent/git/github.com/smorinlabs/brot-pi"))
        );
        assert_eq!(
            pi_package_root(scope, None, "git@github.com:smorinlabs/brot-pi.git@v1"),
            Some(PathBuf::from("/pi/agent/git/github.com/smorinlabs/brot-pi"))
        );

        // 3. Segment-aware glob matching without 64-char depth cutoff.
        let long_name = format!("{}_brot.ts", "a".repeat(80));
        assert!(glob_match("*.ts", &long_name));
        assert!(glob_match(
            "**/a*_brot.ts",
            &format!("extensions/{long_name}")
        ));

        assert!(glob_match("**/brot.ts", "brot.ts"));
        assert!(glob_match("**/brot.ts", "extensions/brot.ts"));
        assert!(glob_match("**/brot.ts", "a/b/c/brot.ts"));
        assert!(!glob_match("**/brot.ts", "notbrot.ts"));
        assert!(!glob_match("**/brot.ts", "extensions/notbrot.ts"));
        assert!(glob_match("extensions/**", "extensions/a/b/brot.ts"));
        assert!(glob_match("extensions/**", "extensions"));
        assert!(glob_match("a/**/b/**/c.ts", "a/x/b/y/z/c.ts"));
        assert!(!glob_match(
            "extensions/*/brot.ts",
            "extensions/a/b/brot.ts"
        ));
        assert!(glob_match("extensions/*/brot.ts", "extensions/a/brot.ts"));
    }

    #[test]
    fn cordis_patch_parser_handles_yaml_json_groups_and_errors() {
        assert_eq!(parse_cordis_patch(b"[]\n"), Ok(CordisPatch::default()));
        assert!(parse_cordis_patch(b"# comments only\n").is_err());
        assert!(parse_cordis_patch(b"id: not-a-list\n").is_err());
        assert!(parse_cordis_patch(b"invalid: [unclosed\n").is_err());
        assert!(parse_cordis_patch(b"- just-a-string\n").is_err());
        assert!(parse_cordis_patch(b"- id: x\n  config:\n    a: !js process.env.A\n").is_err());

        let yaml = br#"
# Home patch
- insert:
    - id: brot
      name: '/opt/brot/deepseek-harness/brot.mjs'
    - id: nested
      name: cordis:group
      group: true
      disabled: true
      config:
        - id: child
          name: ./child.mjs
    - id: dyn
      name: './dyn.mjs'
      disabled: !!js process.platform === 'win32'
- id: plan-mode
  config:
    section: |
      # This is a literal block scalar, not a YAML entry
      - id: fake
        disabled: true
- id: brot
  disabled: true
"#;
        let parsed = parse_cordis_patch(yaml).expect("valid yaml patch");
        assert_eq!(
            parsed.inserts,
            vec![
                CordisEntry {
                    id: Some("brot".to_owned()),
                    name: "/opt/brot/deepseek-harness/brot.mjs".to_owned(),
                    disabled: DisabledState::Enabled,
                    ancestors: Vec::new(),
                },
                CordisEntry {
                    id: Some("nested".to_owned()),
                    name: "cordis:group".to_owned(),
                    disabled: DisabledState::Disabled,
                    ancestors: Vec::new(),
                },
                CordisEntry {
                    id: Some("child".to_owned()),
                    name: "./child.mjs".to_owned(),
                    disabled: DisabledState::Enabled,
                    ancestors: vec![(Some("nested".to_owned()), DisabledState::Disabled)],
                },
                CordisEntry {
                    id: Some("dyn".to_owned()),
                    name: "./dyn.mjs".to_owned(),
                    disabled: DisabledState::Dynamic,
                    ancestors: Vec::new(),
                },
            ]
        );
        assert_eq!(
            parsed.overrides,
            vec![("brot".to_owned(), DisabledState::Disabled)]
        );

        // Indentless YAML sequences under `insert:` and nested `config:`.
        let indentless = br#"
- insert:
  - id: brot
    name: ./brot.mjs
  - id: grp
    name: cordis:group
    group: true
    config:
    - id: inner
      name: ./inner.mjs
  otherKey: ignored
- id: brot
  disabled: false
"#;
        let parsed_indentless = parse_cordis_patch(indentless).expect("indentless yaml patch");
        assert_eq!(parsed_indentless.inserts.len(), 3);
        assert_eq!(parsed_indentless.inserts[0].name, "./brot.mjs");
        assert_eq!(parsed_indentless.inserts[2].name, "./inner.mjs");
        assert_eq!(
            parsed_indentless.inserts[2].ancestors,
            vec![(Some("grp".to_owned()), DisabledState::Enabled)]
        );
        assert_eq!(
            parsed_indentless.overrides,
            vec![("brot".to_owned(), DisabledState::Enabled)]
        );

        // Malformed inserted rows must fail parsing instead of being skipped.
        assert!(parse_cordis_patch(b"- insert:\n    - [unclosed\n").is_err());
        assert!(parse_cordis_patch(b"- insert:\n    - bare-scalar\n").is_err());
        assert!(parse_cordis_patch(b"- insert:\n    -\n").is_err());

        // DSH_HOME preserves whitespace in nonblank values while treating
        // whitespace-only values as unset (matching upstream resolveDshHome).
        let spaced = HarnessConfigFiles::from_env(|k| match k {
            "HOME" => Some(OsString::from("/Users/alice")),
            "DSH_HOME" => Some(OsString::from("/tmp/dsh home ")),
            _ => None,
        });
        assert_eq!(
            spaced.deepseek_harness.as_deref(),
            Some(Path::new("/tmp/dsh home "))
        );
        let blank = HarnessConfigFiles::from_env(|k| match k {
            "HOME" => Some(OsString::from("/Users/alice")),
            "DSH_HOME" => Some(OsString::from("   ")),
            _ => None,
        });
        assert_eq!(
            blank.deepseek_harness.as_deref(),
            Some(Path::new("/Users/alice/.dsh"))
        );

        let json =
            br#"[{"insert":[{"id":"brot","name":"/a/brot.mjs"}]},{"id":"brot","disabled":false}]"#;
        let parsed_json = parse_cordis_patch(json).expect("valid json patch");
        assert_eq!(parsed_json.inserts.len(), 1);
        assert_eq!(
            parsed_json.overrides,
            vec![("brot".to_owned(), DisabledState::Enabled)]
        );
    }

    #[test]
    fn file_url_decoding_handles_percent_encoding() {
        assert_eq!(
            decode_file_url("file:///Users/a/my%20plugin/brot%231.mjs"),
            Some(PathBuf::from("/Users/a/my plugin/brot#1.mjs"))
        );
        assert_eq!(
            decode_file_url("file://localhost/tmp/brot.mjs"),
            Some(PathBuf::from("/tmp/brot.mjs"))
        );
        assert_eq!(decode_file_url("file://remote.host/tmp/brot.mjs"), None);
    }
}
