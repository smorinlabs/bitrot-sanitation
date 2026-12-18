//! The read-only harness configuration adapter for `doctor` (design §10.5;
//! FR-HOOK-9, 17; V6).
//!
//! It reads only the files design §10.5 names for the installed versions
//! (Claude Code 2.1.325, Codex 0.169.0, Muse 1.4.20, OpenCode 2.5.1,
//! Antigravity 1.5.16, Borg One, Pi 1.10.0), and in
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
    CommandMatch, Declaration, HookConfig, HookSource, SourceMatch, Trust, argv_match,
    command_match, opencode_plugin_id, opencode_plugin_match, pi_extension_match,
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
            pi: get("PI_CODING_AGENT_DIR").or_else(|| under_home(".pi/agent")),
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
            Harness::ClaudeCode => self
                .claude_code
                .as_deref()
                .map_or_else(|| no_dir("CLAUDE_CONFIG_DIR"), claude_code),
            Harness::Codex => self
                .codex
                .as_deref()
                .map_or_else(|| no_dir("CODEX_HOME"), codex),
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
    mut events: Vec<String>,
    trust: Trust,
    why: String,
) -> HookSource {
    events.sort();
    HookSource {
        path: path.display().to_string(),
        plugin: plugin.and_then(token),
        version: version.and_then(token),
        events,
        trust,
        trust_reason: why,
    }
}

/// A settings file's own `hooks` (no consent step for settings hooks).
fn settings_source(scan: &mut Scan, path: &Path, settings: &Map<String, Value>, harness: Harness) {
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
                scan.sources.push(source(
                    path,
                    None,
                    None,
                    c.events,
                    Trust::NotApplicable,
                    "settings hooks run without a consent step".to_owned(),
                ));
            }
        }
    }
}

/// Claude Code: `settings.json` (`hooks`, `enabledPlugins`), the plugin
/// registry `plugins/installed_plugins.json` (`plugins.<name>[] = {scope,
/// installPath, version, …}`), and each installed plugin's
/// `hooks/hooks.json`. A plugin runs when `enabledPlugins.<name>` is true.
fn claude_code(dir: &Path) -> HookConfig {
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
    let enabled = |name: &str| -> (Trust, String) {
        match &settings {
            Err(()) => (Trust::Unknown, format!("{settings_name} could not be read")),
            Ok(None) => (Trust::Unknown, format!("there is no {settings_name}")),
            Ok(Some(s)) => match s
                .get("enabledPlugins")
                .and_then(|m| m.get(name))
                .and_then(Value::as_bool)
            {
                Some(true) => (
                    Trust::Trusted,
                    format!("enabled in {settings_name} enabledPlugins"),
                ),
                Some(false) => (
                    Trust::NotTrusted,
                    format!("disabled in {settings_name} enabledPlugins"),
                ),
                None => (
                    Trust::Unknown,
                    format!("not listed in {settings_name} enabledPlugins"),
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
            let scope = install
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let (trust, why) = if scope == "user" {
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
                )
            };
            let version = install.get("version").and_then(Value::as_str);
            scan.sources
                .push(source(&hooks_path, Some(name), version, events, trust, why));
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
fn codex(dir: &Path) -> HookConfig {
    let mut scan = Scan::default();
    let hooks_path = dir.join("hooks.json");
    let config_path = dir.join("config.toml");
    let mut found: Vec<(PathBuf, Vec<String>)> = Vec::new();
    if let Ok(Some(v)) = scan.object(&fixed(&hooks_path)) {
        match v.get("hooks").map(|h| settings_hooks(h, Harness::Codex)) {
            None => scan.shape(&fixed(&hooks_path), "no hooks object"),
            Some(Err(what)) => scan.shape(&fixed(&hooks_path), what),
            Some(Ok(c)) => {
                if c.unclear {
                    scan.unclear(&fixed(&hooks_path));
                }
                if c.found {
                    found.push((hooks_path.clone(), c.events));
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
                            found.push((config_path.clone(), c.events));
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
    let config_name = config_path.display();
    let (trust, why) = match trusted {
        None => (
            Trust::Unknown,
            format!("{config_name} could not be read, so its hook trust is unknown"),
        ),
        Some(false) => (
            Trust::NotTrusted,
            format!("{config_name} records no hook trust ([hooks.state])"),
        ),
        Some(true) => (
            Trust::Unknown,
            format!(
                "Codex records trust as a hash of each hook definition ({config_name} \
                 [hooks.state]); brot does not compute it"
            ),
        ),
    };
    for (path, events) in found {
        scan.sources
            .push(source(&path, None, None, events, trust, why.clone()));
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
                let (trust, why) = if !enabled {
                    (
                        Trust::NotTrusted,
                        format!("disabled in {config_name} [plugins]"),
                    )
                } else if state.iter().any(|k| k.starts_with(&prefix)) {
                    (
                        Trust::Unknown,
                        format!(
                            "Codex records trust as a hash of each hook definition ({config_name} \
                             [hooks.state]); brot does not compute it"
                        ),
                    )
                } else {
                    (
                        Trust::NotTrusted,
                        format!(
                            "{config_name} records no trust for this plugin's hooks; run /hooks in Codex"
                        ),
                    )
                };
                scan.sources.push(source(
                    &hooks_path,
                    Some(key),
                    version.as_deref(),
                    events,
                    trust,
                    why,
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
            let (trust, why) = if p.get("enabled").and_then(Value::as_bool) == Some(false) {
                (
                    Trust::NotTrusted,
                    format!("the plugin is disabled in {}", registry_path.display()),
                )
            } else if let Some(caps) = caps {
                let approved = ids.iter().filter(|h| muse_approved(caps, id, h)).count();
                (
                    Trust::of(approved, ids.len()),
                    format!(
                        "approval recorded for {approved} of {} brot hooks in {settings_name} \
                         runtime_capabilities (the recorded hash is not checked)",
                        ids.len()
                    ),
                )
            } else {
                (Trust::Unknown, format!("{settings_name} could not be read"))
            };
            let version = p.get("version").and_then(Value::as_str);
            scan.sources.push(source(
                &manifest_path,
                Some(id),
                version,
                events,
                trust,
                why,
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
            let (trust, why) = if let Some((_, cfg, _)) = disabled {
                (Trust::NotTrusted, format!("disabled in {cfg} plugins"))
            } else if let Some((cfg, _)) = self
                .unreadable_configs
                .iter()
                .rev()
                .find(|(_, u_seq)| *u_seq > c.seq)
            {
                (Trust::Unknown, format!("{cfg} could not be read"))
            } else {
                (
                    Trust::NotApplicable,
                    "OpenCode loads plugins without a consent step".to_owned(),
                )
            };
            scan.sources.push(source(
                &c.path,
                c.plugin.as_deref(),
                c.version.as_deref(),
                Vec::new(),
                trust,
                why,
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
    let mut state = OpenCodeScan::default();
    let plugins = dir.join("plugins");
    state.scan_plugins_dir(&mut scan, &plugins);
    if let Some(home_dir) = opencode_home {
        state.scan_plugins_dir(&mut scan, &home_dir.join("plugins"));
    }
    state.scan_config_file(&mut scan, &dir.join("opencode.json"), cache);
    state.scan_config_file(&mut scan, &dir.join("opencode.jsonc"), cache);
    if let Some(ws) = workspace {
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

    fn hook_group_trust(&self, active_reason: &str) -> (Trust, String) {
        if self.total > 0 && self.enabled == self.total {
            (Trust::NotApplicable, active_reason.to_owned())
        } else if self.enabled == 0 {
            (
                Trust::NotTrusted,
                "disabled in hooks.json (enabled: false)".to_owned(),
            )
        } else {
            (
                Trust::PartlyTrusted,
                format!(
                    "{} of {} brot hooks enabled in hooks.json",
                    self.enabled, self.total
                ),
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
fn antigravity_hooks_file(scan: &mut Scan, path: &Path) {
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
                let (trust, why) = c.hook_group_trust(
                    "Antigravity runs enabled hooks.json declarations without a consent step",
                );
                scan.sources
                    .push(source(path, None, None, c.commands.events, trust, why));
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
        let (trust, why) = match cfg.enabled(dir_name) {
            Err(()) => (Trust::Unknown, format!("{config_name} could not be read")),
            Ok(Some(false)) => (
                Trust::NotTrusted,
                format!("disabled in {config_name} plugins"),
            ),
            Ok(Some(true)) => parsed
                .hook_group_trust("Antigravity runs enabled plugin hooks without a consent step"),
            Ok(None) => {
                if manifest_result.is_err() {
                    (
                        Trust::Unknown,
                        "the plugin manifest could not be read".to_owned(),
                    )
                } else if manifest_disabled {
                    (
                        Trust::NotTrusted,
                        "the plugin manifest declares disabled: true".to_owned(),
                    )
                } else {
                    parsed.hook_group_trust(
                        "Antigravity runs enabled plugin hooks without a consent step",
                    )
                }
            }
        };
        scan.sources.push(source(
            &hooks_path,
            Some(plugin_name),
            version,
            parsed.commands.events,
            trust,
            why,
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
    antigravity_hooks_file(&mut scan, &hooks_path);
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
    antigravity_plugins(&mut scan, &plugins_dir, &cfg, &config_name);
    if let Some(ws) = workspace {
        let agents = ws.join(".agents");
        antigravity_hooks_file(&mut scan, &agents.join("hooks.json"));
        antigravity_plugins(&mut scan, &agents.join("plugins"), &cfg, &config_name);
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
        let (trust, why) = match parsed.format_issue() {
            None => (
                Trust::NotApplicable,
                "Borg One runs user hooks in config.toml without a consent step".to_owned(),
            ),
            Some(issue) => (Trust::Unknown, issue),
        };
        scan.sources.push(source(
            &user_config,
            None,
            None,
            parsed.commands.events,
            trust,
            why,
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
        let (trust, why) = match std::fs::canonicalize(repo_root)
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
        {
            None => (
                Trust::Unknown,
                format!(
                    "cannot canonicalize {} to check {trust_name}",
                    repo_root.display()
                ),
            ),
            Some(key) => match store {
                Borg1TrustStore::Unreadable => {
                    (Trust::Unknown, format!("{trust_name} could not be read"))
                }
                Borg1TrustStore::Loaded(map) => match map.get(&key) {
                    Some(true) => match fmt_issue {
                        None => (
                            Trust::Trusted,
                            format!("trusted in {trust_name} [projects]"),
                        ),
                        Some(issue) => (
                            Trust::Unknown,
                            format!("trusted in {trust_name} [projects], but {issue}"),
                        ),
                    },
                    Some(false) => {
                        let mut msg = format!("explicitly untrusted in {trust_name} [projects]");
                        if let Some(issue) = fmt_issue {
                            msg.push_str("; ");
                            msg.push_str(&issue);
                        }
                        (Trust::NotTrusted, msg)
                    }
                    None => {
                        let mut msg =
                            format!("repository is not trusted in {trust_name} [projects]");
                        if let Some(issue) = fmt_issue {
                            msg.push_str("; ");
                            msg.push_str(&issue);
                        }
                        (Trust::NotTrusted, msg)
                    }
                },
            },
        };
        scan.sources.push(source(
            proj_cfg,
            None,
            None,
            parsed.commands.events,
            trust,
            why,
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

/// One candidate Pi extension file found during discovery.
struct PiCandidate {
    path: PathBuf,
    plugin: Option<String>,
    version: Option<String>,
    disabled_by: Option<String>,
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
/// local directory without network access.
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
            let after = after.rsplit_once('@').map_or(after, |(_, r)| r);
            after.split_once('/')?
        } else if let Some(after) = raw.strip_prefix("git@") {
            after.split_once(':')?
        } else {
            raw.split_once('/')?
        };
        let without_ref = rest.split('@').next().unwrap_or(rest);
        let repo = without_ref.trim_end_matches('/').trim_end_matches(".git");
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

/// Simple path glob matching supporting `**`, `*` (single segment), and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    fn rec(p: &[char], t: &[char], depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        if p.is_empty() {
            return t.is_empty();
        }
        if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
            // Skip consecutive `*` and optional following `/`.
            let mut next = 2;
            while next < p.len() && p[next] == '*' {
                next += 1;
            }
            if next < p.len() && p[next] == '/' {
                if rec(&p[next + 1..], t, depth + 1) {
                    return true;
                }
            } else if rec(&p[next..], t, depth + 1) {
                return true;
            }
            return !t.is_empty() && rec(p, &t[1..], depth + 1);
        }
        if p[0] == '*' {
            if rec(&p[1..], t, depth + 1) {
                return true;
            }
            return !t.is_empty() && t[0] != '/' && rec(p, &t[1..], depth + 1);
        }
        if p[0] == '?' {
            return !t.is_empty() && t[0] != '/' && rec(&p[1..], &t[1..], depth + 1);
        }
        !t.is_empty() && p[0] == t[0] && rec(&p[1..], &t[1..], depth + 1)
    }
    rec(&p, &t, 0)
}

/// Whether `path` matches any `-path` or `!glob` exclusion pattern relative to
/// `base`.
fn pi_is_excluded(path: &Path, base: &Path, home: Option<&Path>, patterns: &[String]) -> bool {
    let canon_path = std::fs::canonicalize(path).ok();
    let rel = path
        .strip_prefix(base)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    for pat in patterns {
        if let Some(raw) = pat.strip_prefix('-') {
            if let Some(target) = expand_pi_path(raw, base, home) {
                if target == path {
                    return true;
                }
                if let (Some(cp), Ok(ct)) = (&canon_path, std::fs::canonicalize(&target))
                    && cp == &ct
                {
                    return true;
                }
            }
            if rel.as_deref() == Some(raw) || file_name == raw {
                return true;
            }
        } else if let Some(glob) = pat.strip_prefix('!')
            && (rel.as_deref().is_some_and(|r| glob_match(glob, r)) || glob_match(glob, file_name))
        {
            return true;
        }
    }
    false
}

/// Collect Pi extension files from a `package.json` `pi.extensions` list inside
/// `root`.
fn pi_collect_manifest_entries(
    scan: &mut Scan,
    root: &Path,
    entries: &[Value],
    plugin: Option<&str>,
    version: Option<&str>,
    disabled_by: Option<&str>,
    out: &mut Vec<PiCandidate>,
) {
    for entry in entries {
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
        match std::fs::metadata(&target) {
            Ok(m) if m.is_file() && is_pi_ext_file(&target) => {
                out.push(PiCandidate {
                    plugin: pi_plugin_name(plugin, target.file_stem().and_then(|s| s.to_str())),
                    version: version.map(str::to_owned),
                    path: target,
                    disabled_by: disabled_by.map(str::to_owned),
                });
            }
            Ok(m) if m.is_dir() => {
                pi_collect_extensions_dir(scan, &target, plugin, version, disabled_by, false, out);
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
    plugin_override: Option<&str>,
    version_override: Option<&str>,
    disabled_by: Option<&str>,
    record_fixed: bool,
    out: &mut Vec<PiCandidate>,
) {
    if record_fixed {
        scan.read.push(dir.display().to_string());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            if record_fixed {
                scan.failures.push(format!(
                    "{} could not be read ({})",
                    dir.display(),
                    e.kind()
                ));
            }
            return;
        }
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() && is_pi_ext_file(&path) {
            let stem = path.file_stem().and_then(|s| s.to_str());
            out.push(PiCandidate {
                path: path.clone(),
                plugin: pi_plugin_name(plugin_override, stem),
                version: version_override.map(str::to_owned),
                disabled_by: disabled_by.map(str::to_owned),
            });
        } else if meta.is_dir() {
            let dir_name = path.file_name().and_then(|s| s.to_str());
            let pkg_path = path.join("package.json");
            let label = format!("a Pi package manifest in {}", dir.display());
            if let Ok(Some(pkg)) = scan.object(&plugin_file(&pkg_path, label))
                && let Some(ext_list) = pkg
                    .get("pi")
                    .and_then(|p| p.get("extensions"))
                    .and_then(Value::as_array)
            {
                let name = pkg
                    .get("name")
                    .and_then(Value::as_str)
                    .or(plugin_override)
                    .or(dir_name);
                let version = pkg
                    .get("version")
                    .and_then(Value::as_str)
                    .or(version_override);
                pi_collect_manifest_entries(scan, &path, ext_list, name, version, disabled_by, out);
                continue;
            }
            for idx in ["index.ts", "index.js", "index.mts", "index.mjs"] {
                let idx_path = path.join(idx);
                if std::fs::metadata(&idx_path).is_ok_and(|m| m.is_file()) {
                    out.push(PiCandidate {
                        path: idx_path,
                        plugin: pi_plugin_name(plugin_override, dir_name),
                        version: version_override.map(str::to_owned),
                        disabled_by: disabled_by.map(str::to_owned),
                    });
                    break;
                }
            }
        }
    }
}

/// Collect extension files from a Pi package root (either `package.json`
/// `pi.extensions` or conventional `<root>/extensions/`).
fn pi_collect_package_root(
    scan: &mut Scan,
    root: &Path,
    settings_name: &str,
    filter: Option<&[Value]>,
    out: &mut Vec<PiCandidate>,
) {
    let Ok(meta) = std::fs::metadata(root) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let dir_name = root.file_name().and_then(|s| s.to_str());
    let pkg_path = root.join("package.json");
    let label = format!("a Pi package manifest listed in {settings_name}");
    let manifest = scan.object(&plugin_file(&pkg_path, label)).ok().flatten();
    let pkg_name = manifest
        .as_ref()
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .or(dir_name);
    let version = manifest
        .as_ref()
        .and_then(|m| m.get("version"))
        .and_then(Value::as_str);

    let disabled_all = filter.is_some_and(<[Value]>::is_empty);
    let disabled_reason = format!("disabled in {settings_name} packages");
    let disabled_by = disabled_all.then_some(disabled_reason.as_str());

    let mut found = Vec::new();
    if let Some(ext_list) = manifest
        .as_ref()
        .and_then(|m| m.get("pi"))
        .and_then(|p| p.get("extensions"))
        .and_then(Value::as_array)
    {
        pi_collect_manifest_entries(
            scan,
            root,
            ext_list,
            pkg_name,
            version,
            disabled_by,
            &mut found,
        );
    } else {
        let conv = root.join("extensions");
        pi_collect_extensions_dir(
            scan,
            &conv,
            pkg_name,
            version,
            disabled_by,
            false,
            &mut found,
        );
    }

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
            .filter(|p| !p.starts_with('-') && !p.starts_with('!'))
            .map(|p| p.strip_prefix('+').unwrap_or(p.as_str()))
            .collect();
        for c in &mut found {
            let excluded = pi_is_excluded(&c.path, root, None, &patterns);
            let omitted = !positive.is_empty() && {
                let rel = c
                    .path
                    .strip_prefix(root)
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
            };
            if excluded || omitted {
                c.disabled_by = Some(disabled_reason.clone());
            }
        }
    }
    out.extend(found);
}

/// Collect candidate extension files in one Pi scope (global `~/.pi/agent` or
/// project `<cwd>/.pi`), returning `(candidates, scope_exclusions)`.
fn pi_collect_scope(
    scan: &mut Scan,
    scope_dir: &Path,
    home: Option<&Path>,
    settings: Option<&Map<String, Value>>,
    settings_path: &Path,
) -> (Vec<PiCandidate>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut exclusions = Vec::new();
    let settings_name = settings_path.display().to_string();

    // 1. Auto-discovered extensions under `<scope_dir>/extensions/`.
    pi_collect_extensions_dir(
        scan,
        &scope_dir.join("extensions"),
        None,
        None,
        None,
        true,
        &mut candidates,
    );

    let Some(settings) = settings else {
        return (candidates, exclusions);
    };

    // 2. Explicit `extensions` array in `settings.json`.
    if let Some(list) = settings.get("extensions") {
        if let Some(arr) = list.as_array() {
            for item in arr {
                let Some(raw) = item.as_str() else {
                    continue;
                };
                if raw.starts_with('-') || raw.starts_with('!') {
                    exclusions.push(raw.to_owned());
                    continue;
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
                        let label = format!("a Pi package manifest listed in {settings_name}");
                        if let Ok(Some(pkg)) = scan.object(&plugin_file(&pkg_path, label))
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
                                name,
                                version,
                                None,
                                &mut candidates,
                            );
                        } else {
                            pi_collect_extensions_dir(
                                scan,
                                &path,
                                None,
                                None,
                                None,
                                false,
                                &mut candidates,
                            );
                        }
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
            for item in arr {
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
                    pi_collect_package_root(scan, &root, &settings_name, filter, &mut candidates);
                }
            }
        } else {
            scan.shape(&fixed(settings_path), "packages is not a list");
        }
    }

    (candidates, exclusions)
}

/// Evaluate Pi project trust for `workspace` from `<agent_dir>/trust.json`
/// (nearest ancestor match) and global `settings.json` `defaultProjectTrust`.
fn pi_project_trust(
    scan: &mut Scan,
    agent_dir: &Path,
    global_settings: &Found<Map<String, Value>>,
    global_settings_path: &Path,
    workspace: &Path,
) -> (Trust, String) {
    let trust_path = agent_dir.join("trust.json");
    let trust_name = trust_path.display().to_string();
    let map = match scan.object(&fixed(&trust_path)) {
        Err(()) => return (Trust::Unknown, format!("{trust_name} could not be read")),
        Ok(m) => m,
    };
    if let Some(map) = map {
        let mut entries: Vec<(PathBuf, bool)> = Vec::new();
        for (k, v) in &map {
            if let Some(b) = v.as_bool() {
                let p = PathBuf::from(k);
                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                entries.push((canon, b));
            }
        }
        let target = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        for ancestor in target.ancestors() {
            if let Some((_, decision)) = entries.iter().find(|(k, _)| k == ancestor) {
                return if *decision {
                    (Trust::Trusted, format!("project trusted in {trust_name}"))
                } else {
                    (
                        Trust::NotTrusted,
                        format!("project marked untrusted in {trust_name}"),
                    )
                };
            }
        }
    }
    let settings_name = global_settings_path.display().to_string();
    match global_settings {
        Err(()) => (Trust::Unknown, format!("{settings_name} could not be read")),
        Ok(Some(s)) => match s.get("defaultProjectTrust") {
            None => (
                Trust::NotTrusted,
                format!("no project trust recorded in {trust_name}; trust the project in Pi"),
            ),
            Some(Value::String(v)) if v == "always" => (
                Trust::Trusted,
                format!("defaultProjectTrust is \"always\" in {settings_name}"),
            ),
            Some(Value::String(v)) if v == "never" => (
                Trust::NotTrusted,
                format!("defaultProjectTrust is \"never\" in {settings_name}"),
            ),
            Some(Value::String(v)) if v == "ask" => (
                Trust::NotTrusted,
                format!("no project trust recorded in {trust_name}; trust the project in Pi"),
            ),
            Some(_) => (
                Trust::Unknown,
                format!("{settings_name} has an unexpected defaultProjectTrust value"),
            ),
        },
        Ok(None) => (
            Trust::NotTrusted,
            format!("no project trust recorded in {trust_name}; trust the project in Pi"),
        ),
    }
}

/// Inspect collected Pi candidates with `pi_extension_match`, deduplicating by
/// canonical path and enforcing `MAX_PLUGINS`.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper threading scan state and trust resolver"
)]
fn pi_inspect_candidates<F>(
    scan: &mut Scan,
    candidates: Vec<PiCandidate>,
    exclusions: &[String],
    scope_dir: &Path,
    home: Option<&Path>,
    settings_path: &Path,
    seen: &mut HashSet<PathBuf>,
    remaining: &mut usize,
    mut trust_for: F,
) where
    F: FnMut(&mut Scan, Option<&str>) -> (Trust, String),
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
                let (trust, why) = trust_for(scan, disabled.as_deref());
                scan.sources.push(source(
                    &c.path,
                    c.plugin.as_deref(),
                    c.version.as_deref(),
                    Vec::new(),
                    trust,
                    why,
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
    let mut seen = HashSet::new();
    let mut remaining = MAX_PLUGINS;

    let settings_path = dir.join("settings.json");
    let global_settings = scan.object(&fixed(&settings_path));
    let (global_candidates, global_exclusions) = pi_collect_scope(
        &mut scan,
        dir,
        home,
        global_settings.as_ref().ok().and_then(Option::as_ref),
        &settings_path,
    );
    pi_inspect_candidates(
        &mut scan,
        global_candidates,
        &global_exclusions,
        dir,
        home,
        &settings_path,
        &mut seen,
        &mut remaining,
        |_, disabled| match disabled {
            Some(why) => (Trust::NotTrusted, why.to_owned()),
            None => (
                Trust::NotApplicable,
                "Pi loads global extensions without a consent step".to_owned(),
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
        );
        let mut cached_trust: Option<(Trust, String)> = None;
        pi_inspect_candidates(
            &mut scan,
            project_candidates,
            &project_exclusions,
            &project_dir,
            home,
            &project_settings_path,
            &mut seen,
            &mut remaining,
            |scan, disabled| {
                if let Some(why) = disabled {
                    return (Trust::NotTrusted, why.to_owned());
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
}
