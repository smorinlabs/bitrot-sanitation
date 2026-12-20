//! Recognizers (design §10.3, FR-OBJ-9, 9a): map one tool call to the
//! objects it created.
//!
//! Two steps, kept apart so the first is a pure table:
//! 1. [`recognize_command`] and [`recognize_file_write`] parse a tool call
//!    into [`Candidate`]s. No I/O: no filesystem, no git, no environment.
//! 2. [`filter_candidates`] takes the ports and keeps the candidates that
//!    canonicalize, exist, and pass the FR-OBJ-9a file rules.
//!
//! The registration write itself (`source=hook`, `needs_validation`,
//! `origin=<event>:<rule>`, see [`origin`]) belongs to the hook service.
//!
//! When a command cannot be resolved statically (an expansion, a
//! subshell, an unknown option, an unknown working directory), the
//! recognizer registers nothing rather than guess. Hooks are an aid, not a
//! guarantee (FR-OBJ-5d).

pub mod custom;
mod delete;
mod filter;
mod git;
pub(crate) mod lex;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::{CloudRecognizer, ParseConfig, RecognizeConfig};
use crate::rules::{self, CaptureRuleAction};
use crate::types::RawLocator;
use lex::{MAX_STATIC_VARS, Op};

pub use delete::{
    DeleteCall, DeleteRule, DeleteTarget, recognize_closes_with_config, recognize_deletes,
    recognize_deletes_with_config, recognize_deletes_with_vars,
};
pub use filter::{Accepted, Exclusions, Filtered, Rejected, filter_candidates};

/// The recognizer rule that produced a candidate; the `<rule>` half of a
/// registration's `origin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    /// `git worktree add <path>`: the worktree.
    GitWorktreeAdd,
    /// `git worktree add -b <new> <path>`: the new branch.
    GitWorktreeAddBranch,
    /// `git branch <new> [<start>]`.
    GitBranch,
    /// `git checkout -b <new> [<start>]`.
    GitCheckoutB,
    /// `git switch -c <new> [<start>]`.
    GitSwitchC,
    /// `gh pr create`, with the URL taken from stdout.
    GhPrCreate,
    /// A harness file-write tool that created a file.
    FileWrite,
    /// Opt-in: `git push [-u] <remote> <branch>`.
    GitPushRemoteBranch,
    /// Opt-in: `git clone <url> [<dir>]` outside any git repo.
    GitClone,
    /// Opt-in: shell file/dir creation (`>`, `tee`, `touch`, `mkdir`, `mktemp`) outside repo.
    ShellFileCreate,
    /// A `recognize.cloud` pattern.
    Cloud,
    /// Built-in harness worktree tool (Claude Code `EnterWorktree`).
    HarnessWorktree,
    /// REST PR creation via `gh api repos/<o>/<r>/pulls`.
    GhApiPrCreate,
    /// MCP PR creation (Codex `mcp__codex_apps__github_create_pull_request`).
    McpPrCreate,
    /// User-defined `[[recognize.custom-rules]]` capture rule.
    Custom,
}

impl Rule {
    /// The stable spelling used in `origin` and `[recognize.rules]`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Rule::GitWorktreeAdd => "git-worktree-add",
            Rule::GitWorktreeAddBranch => "git-worktree-add-branch",
            Rule::GitBranch => "git-branch",
            Rule::GitCheckoutB => "git-checkout-b",
            Rule::GitSwitchC => "git-switch-c",
            Rule::GhPrCreate => "gh-pr-create",
            Rule::FileWrite => "file-write",
            Rule::GitPushRemoteBranch => "git-push-remote-branch",
            Rule::GitClone => "git-clone",
            Rule::ShellFileCreate => "shell-file-create",
            Rule::Cloud => "cloud-cli",
            Rule::HarnessWorktree => "harness-worktree",
            Rule::GhApiPrCreate => "gh-api-pr-create",
            Rule::McpPrCreate => "mcp-pr-create",
            Rule::Custom => "custom",
        }
    }

    /// Full registry rule ID (`capture.<config-key>`).
    #[must_use]
    pub const fn rule_id(self) -> &'static str {
        match self {
            Rule::GitWorktreeAdd => "capture.git-worktree-add",
            Rule::GitWorktreeAddBranch => "capture.git-worktree-add-branch",
            Rule::GitBranch => "capture.git-branch",
            Rule::GitCheckoutB => "capture.git-checkout-b",
            Rule::GitSwitchC => "capture.git-switch-c",
            Rule::GhPrCreate => "capture.gh-pr-create",
            Rule::FileWrite => "capture.file-write",
            Rule::GitPushRemoteBranch => "capture.git-push-remote-branch",
            Rule::GitClone => "capture.git-clone",
            Rule::ShellFileCreate => "capture.shell-file-create",
            Rule::Cloud => "capture.cloud-cli",
            Rule::HarnessWorktree => "capture.harness-worktree",
            Rule::GhApiPrCreate => "capture.gh-api-pr-create",
            Rule::McpPrCreate => "capture.mcp-pr-create",
            Rule::Custom => "capture.custom",
        }
    }
}

/// Metadata linking a [`Candidate`] produced by `[[recognize.custom-rules]]`
/// back to its user-defined rule code, ID, and config key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomRuleRef {
    /// Fixed user rule code (e.g. `UC101`).
    pub code: String,
    /// Full rule ID (e.g. `capture.custom.cp-clone-dir`).
    pub id: String,
    /// Kebab-case rule name (e.g. `cp-clone-dir`).
    pub name: String,
    /// Config key inside `[recognize.rules]` (`custom.<name>`).
    pub config_key: String,
}

/// A passive hint emitted by a `[[recognize.custom-rules]]` entry whose
/// effective action is `hint` (never auto-registers into SQLite).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomHintMatch {
    /// Fixed user rule code (`UC001`..`UC999`).
    pub code: String,
    /// Full rule ID (`capture.custom.<name>`).
    pub id: String,
    /// Target `brot` object type (`cloud`, `custom`, `directory`, ...).
    pub object_type: String,
    /// Optional subtype label.
    pub subtype: Option<String>,
    /// Matched command tokens.
    pub argv: Vec<String>,
}

/// A registration's `origin` (design §10.3): `<event>:<rule>`.
#[must_use]
pub fn origin(event: &str, rule: Rule) -> String {
    format!("{event}:{}", rule.as_str())
}

/// One object a tool call appears to have created, as raw input for its
/// type's `canonicalize`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The object type key: `worktree`, `branch`, `pr`, `file`, `directory`, or `custom`.
    pub type_key: &'static str,
    /// The raw locator, with the working directory the command resolved it
    /// against (and, for a branch made by `git worktree add -b`, the new
    /// worktree as its `repo`).
    pub raw: RawLocator,
    /// The rule that matched.
    pub rule: Rule,
    /// Present when `rule == Rule::Custom`.
    pub custom: Option<CustomRuleRef>,
    /// True iff an overall exit status of `0` from the enclosing shell command
    /// (or a confirmed non-error structured tool call) proves that this exact
    /// subcommand ran and exited `0`, rather than having a non-zero exit
    /// potentially masked by compound shell syntax (`;`, newline lists, `||`,
    /// `|`/`|&`, `&`, nested `sh -c`, or an earlier exit-hijacking/noexec
    /// command such as `set -n`/`set -o noexec`, `trap`, `exec`, `source`, `.`,
    /// `eval`, `builtin`, `alias`, or unstripped `command`). Used by the hook
    /// service to gate `creation_proving` (P36-T06).
    pub exit_proved: bool,
}

impl Candidate {
    /// Registration `origin` string (`<event>:<rule>` or `<event>:custom.<name>`).
    #[must_use]
    pub fn origin(&self, event: &str) -> String {
        match &self.custom {
            Some(c) => format!("{event}:custom.{}", c.name),
            None => origin(event, self.rule),
        }
    }
}

/// A `recognize.cloud` pattern match. It is not a [`Candidate`]: a pattern
/// names only an argv prefix and a resource type, and a `cloud` locator
/// also needs the provider, account or project, region, and resource ID,
/// which `brot` will not guess (design §10.3, as built in P04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudMatch {
    /// The matching entry's `pattern`.
    pub pattern: Vec<String>,
    /// The matching entry's `type`.
    pub resource_type: String,
    /// The whole command's words, after any `NAME=value` prefixes.
    pub argv: Vec<String>,
}

/// One shell tool call.
#[derive(Debug, Clone, Copy)]
pub struct CommandCall<'a> {
    /// The command line as the harness passed it to the shell.
    pub command: &'a str,
    /// The directory the shell started in; `None` when unknown.
    pub cwd: Option<&'a Path>,
    /// The command's standard output, when the harness reports it.
    pub stdout: Option<&'a str>,
    /// The harness reported a failure, a non-zero exit, or no exit at all
    /// where one is expected. A failed command registers nothing.
    pub failed: bool,
    /// The user's home directory, for `~` and a bare `cd`; `None` makes
    /// both unresolvable.
    pub home: Option<&'a Path>,
    /// `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR` or `GIT_NAMESPACE` is
    /// set in the environment the command inherited, so git may act on
    /// another repository than the one the directory names: no git object
    /// is registered.
    pub git_env: bool,
}

/// Everything one shell command was recognized as.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Recognized {
    /// Candidate registrations, in command order.
    pub candidates: Vec<Candidate>,
    /// `recognize.cloud` matches, in command order.
    pub cloud: Vec<CloudMatch>,
    /// Passive hints emitted by `[[recognize.custom-rules]]` with `action = "hint"`.
    pub custom_hints: Vec<CustomHintMatch>,
}

/// Recognize the objects a shell command created using strict v0.4 parser
/// defaults (backwards-compatible entry point for pure unit tests).
#[must_use]
pub fn recognize_command(call: &CommandCall<'_>, cloud: &[CloudRecognizer]) -> Recognized {
    let mut cfg = RecognizeConfig {
        cloud: cloud.to_vec(),
        parse: ParseConfig::strict(),
        ..RecognizeConfig::default()
    };
    if !cloud.is_empty() {
        cfg.rules
            .entry("cloud-cli".to_owned())
            .or_insert(CaptureRuleAction::Hint);
    }
    recognize_counted_with(call, &cfg, 0).0
}

/// Recognize the objects a shell command created honoring the full
/// `[recognize]` configuration (master switch, per-rule `on|hint|off`, and
/// `[recognize.parse]` normalizers). Pure.
#[must_use]
pub fn recognize_command_with_config(
    call: &CommandCall<'_>,
    config: &RecognizeConfig,
) -> Recognized {
    recognize_counted_with(call, config, 0).0
}

/// [`recognize_command`], and the number of path components the directory
/// tracking visited (a test of its linear cost).
#[cfg(test)]
pub(crate) fn recognize_counted(
    call: &CommandCall<'_>,
    cloud: &[CloudRecognizer],
) -> (Recognized, usize) {
    let cfg = RecognizeConfig {
        cloud: cloud.to_vec(),
        parse: ParseConfig::strict(),
        ..RecognizeConfig::default()
    };
    recognize_counted_with(call, &cfg, 0)
}

const MAX_WRAPPER_DEPTH: usize = 4;

fn recognize_counted_with(
    call: &CommandCall<'_>,
    config: &RecognizeConfig,
    depth: usize,
) -> (Recognized, usize) {
    let mut out = Recognized::default();
    if !config.enabled
        || depth > MAX_WRAPPER_DEPTH
        || call.failed
        || call.command.len() > MAX_COMMAND_BYTES
    {
        return (out, 0);
    }
    let Some(script) = lex::scan(call.command) else {
        return (out, 0);
    };
    if script.commands.len() > MAX_SIMPLE_COMMANDS {
        return (out, 0);
    }
    let mut st = State {
        // A relative directory names no fixed place (R3): unknown.
        cwd: call.cwd.filter(|p| p.is_absolute()).map(Path::to_path_buf),
        home: call.home.filter(|p| p.is_absolute()),
        git_env: call.git_env,
        errexit: false,
        vars: BTreeMap::new(),
        pr_creates: 0,
        pr_blocked: false,
        pr_at: None,
        pr_rule: Rule::GhPrCreate,
        pr_exit_proved: false,
        stopped: false,
        steps: 0,
        last: false,
        last_for_stdout: false,
        exit_proved: false,
        exit_untrusted: false,
        config,
        stdout: call.stdout,
        depth,
    };
    let cmds = &script.commands;
    let mut start = 0;
    while start < cmds.len() {
        // One and-or list: commands joined by `&&`, `||` and `|`.
        let mut end = start;
        while end + 1 < cmds.len() && matches!(cmds[end].1, Some(Op::And | Op::Or | Op::Pipe)) {
            end += 1;
        }
        st.and_or(&cmds[start..=end], end + 1 == cmds.len(), &mut out);
        start = end + 1;
    }
    if let (1, false, Some((at, cwd)), Some(stdout)) =
        (st.pr_creates, st.pr_blocked, st.pr_at, call.stdout)
        && config.effective_rule(st.pr_rule.as_str()) == CaptureRuleAction::On
    {
        let url = match st.pr_rule {
            Rule::GhApiPrCreate => extract_gh_api_pr_url(stdout, config.parse.pr_trailing_hint),
            _ => single_pr_url(stdout, config.parse.pr_trailing_hint),
        };
        if let Some(url) = url {
            out.candidates.insert(
                at,
                Candidate {
                    type_key: "pr",
                    raw: RawLocator::with_cwd(url, cwd),
                    rule: st.pr_rule,
                    custom: None,
                    exit_proved: st.pr_exit_proved,
                },
            );
        }
    }
    // Enforce per-rule capture enablement for every emitted candidate.
    out.candidates.retain(|c| match &c.custom {
        Some(cr) => config.effective_custom_rule(&cr.config_key) == CaptureRuleAction::On,
        None => config.effective_rule(c.rule.as_str()) == CaptureRuleAction::On,
    });
    if config.effective_rule("cloud-cli") == CaptureRuleAction::Off {
        out.cloud.clear();
    }
    (out, st.steps)
}

/// Read-only output filter commands that may follow `gh pr create` or
/// `gh api .../pulls` in a pipeline without obscuring the PR URL.
const STDOUT_FILTER_CMDS: &[&str] = &[
    "tail", "head", "grep", "egrep", "fgrep", "rg", "cat", "tee", "jq", "tr", "cut", "sed", "awk",
];

fn is_gh_upgrade_banner_line(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("a new release of gh is available")
        || lower.starts_with("to upgrade, run:")
        || lower.starts_with("https://github.com/cli/cli/releases/")
}

/// The PR URL on the last non-empty line of `stdout` (optionally ignoring
/// trailing `hint:` blocks — including multiline indented `gh event listen`
/// continuations — and `gh` upgrade notices when `allow_trailing_hint` is
/// enabled), if no other distinct PR URL is printed and `gh` did not say the
/// PR already exists.
fn single_pr_url(stdout: &str, allow_trailing_hint: bool) -> Option<String> {
    if stdout.to_ascii_lowercase().contains("already exists") {
        return None;
    }
    let effective_lines: Vec<&str> = if allow_trailing_hint {
        let mut kept = Vec::new();
        let mut in_hint_block = false;
        for raw in stdout.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_gh_upgrade_banner_line(trimmed) {
                continue;
            }
            if trimmed.to_ascii_lowercase().starts_with("hint:") {
                in_hint_block = true;
                continue;
            }
            if in_hint_block
                && (raw.starts_with(' ') || raw.starts_with('\t') || trimmed.starts_with("- "))
            {
                continue;
            }
            in_hint_block = false;
            kept.push(trimmed);
        }
        kept
    } else {
        stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect()
    };

    let last = *effective_lines.last()?;
    crate::types::canonical_pr_url(last).ok()?;
    let mut found: Option<(String, String)> = None;
    for line in effective_lines {
        if line.chars().any(char::is_whitespace) {
            continue;
        }
        let Ok(canonical) = crate::types::canonical_pr_url(line) else {
            continue;
        };
        match &found {
            Some((c, _)) if *c != canonical => return None,
            Some(_) => {}
            None => found = Some((canonical, line.to_owned())),
        }
    }
    found.map(|(_, line)| line)
}

/// Extract a canonical PR URL from `gh api repos/<o>/<r>/pulls` stdout:
/// accepts either JSON containing `"html_url"` (or an API `"url"` fallback
/// mapped through [`crate::types::canonical_pr_url_or_api`]) or plain-text
/// web PR URL output (e.g. from `--jq .html_url` or `| jq -r .html_url`).
fn extract_gh_api_pr_url(stdout: &str, allow_trailing_hint: bool) -> Option<String> {
    if stdout.to_ascii_lowercase().contains("already exists") {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) {
        if let Some(url) = v.get("html_url").and_then(serde_json::Value::as_str)
            && let Ok(canon) = crate::types::canonical_pr_url(url)
        {
            return Some(canon);
        }
        if let Some(url) = v.get("url").and_then(serde_json::Value::as_str)
            && let Ok(canon) = crate::types::canonical_pr_url_or_api(url)
        {
            return Some(canon);
        }
    }
    single_pr_url(stdout, allow_trailing_hint)
}

/// Whether `gh api <rest...>` is a REST PR-creation POST against
/// `repos/<owner>/<repo>/pulls`.
fn is_gh_api_pr_create(args: &[Option<String>]) -> bool {
    let mut explicit_method: Option<&str> = None;
    let mut has_post_field = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            // Unresolvable flag/value in `-f title="$T"` is common and fine;
            // skip safely.
            i += 1;
            continue;
        };
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            match a {
                "-X" | "--method" => {
                    explicit_method = args.get(i + 1).and_then(Option::as_deref);
                    i += 2;
                }
                "-f" | "-F" | "--field" | "--raw-field" | "--input" => {
                    has_post_field = true;
                    i += 2;
                }
                "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" => {
                    i += 2;
                }
                _ if a.starts_with("--method=") => {
                    explicit_method = Some(&a["--method=".len()..]);
                    i += 1;
                }
                _ if a.starts_with("--field=")
                    || a.starts_with("--raw-field=")
                    || a.starts_with("--input=")
                    || a.starts_with("-f")
                    || a.starts_with("-F") =>
                {
                    has_post_field = true;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    let is_post = match explicit_method {
        Some(m) => m.eq_ignore_ascii_case("POST"),
        None => has_post_field,
    };
    if !is_post {
        return false;
    }
    let Some(endpoint) = positional.first().copied() else {
        return false;
    };
    let trimmed = endpoint.trim_start_matches('/').trim_end_matches('/');
    let Some(after_repos) = trimmed.strip_prefix("repos/") else {
        return false;
    };
    let Some(owner_repo) = after_repos.strip_suffix("/pulls") else {
        return false;
    };
    owner_repo.matches('/').count() == 1
        && !owner_repo.starts_with('/')
        && !owner_repo.ends_with('/')
}

/// A command line longer than this (bytes) is not scanned: far above any
/// real agent command, and it bounds a hook's work (design §10.1).
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

/// A command line with more simple commands than this is not recognized.
pub const MAX_SIMPLE_COMMANDS: usize = 256;

/// Environment names that move git's repository.
const GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Command names after which the working directory is unknown.
const MOVES_CWD: &[&str] = &["popd", "source", ".", "eval", "exec", "builtin", "command"];

/// Shell keywords: a compound command starts, so later commands on the
/// line may be a body that never ran.
const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "case", "esac",
    "select", "function", "!", "time", "coproc", "[[", "]]",
];

/// Where a `cd` goes. A relative target is applied to the current
/// directory in place, so a chain of `cd`s costs linear work (R9).
enum CdTo {
    /// This absolute, normalized directory.
    Absolute(PathBuf),
    /// This relative target, resolved logically (`..` pops).
    Logical(PathBuf),
    /// This relative target, joined as is (`cd -P`).
    Physical(PathBuf),
    /// Somewhere unknown.
    Unknown,
}

/// What one command does to the working directory.
enum Effect {
    /// Nothing.
    Neutral,
    /// `cd` somewhere.
    Cd(CdTo),
    /// It may move it.
    Unknown,
}

struct State<'a> {
    cwd: Option<PathBuf>,
    home: Option<&'a Path>,
    /// `GIT_DIR` (or a sibling) was assigned or exported earlier.
    git_env: bool,
    /// `set -e` / `set -euo pipefail` / `set -o errexit` is active (`P104`).
    errexit: bool,
    /// Same-command literal `NAME=value` assignments (`P105`).
    vars: BTreeMap<String, String>,
    pr_creates: usize,
    pr_blocked: bool,
    /// Where the PR candidate goes, and the directory `gh` ran in.
    pr_at: Option<(usize, Option<PathBuf>)>,
    /// Which PR-creation rule produced `pr_at` (`GhPrCreate` or `GhApiPrCreate`).
    pr_rule: Rule,
    /// Whether the PR-creation command itself was exit-proved.
    pr_exit_proved: bool,
    /// A compound command started: nothing more registers.
    stopped: bool,
    /// Path components visited by the directory tracking.
    steps: usize,
    /// The command being recognized is literally the line's last.
    last: bool,
    /// The command's stdout reaches the line's final stdout (either `last` or
    /// piped solely through read-only output filters when `P103` is on).
    last_for_stdout: bool,
    /// Overall exit 0 from this script proves the current simple command ran
    /// and exited 0 (P36-T06).
    exit_proved: bool,
    /// An earlier command on this line (`set -n`/`set -o noexec`, `trap`,
    /// `exec`, `source`, `.`, `eval`, `builtin`, `alias`, or unstripped
    /// `command`) could skip execution, hijack exit status, terminate the
    /// shell early with 0, or alias `git`.
    exit_untrusted: bool,
    config: &'a RecognizeConfig,
    stdout: Option<&'a str>,
    depth: usize,
}

impl State<'_> {
    fn is_readonly_filter_cmd(&self, cmd: &lex::SimpleCommand) -> bool {
        if cmd.opaque || cmd.stdout_redirected {
            return false;
        }
        let Some(first) = cmd.words.iter().find(|w| w.assigns.is_none()) else {
            return false;
        };
        let Some(raw) = self.resolve(first, &self.vars) else {
            return false;
        };
        let base = raw.rsplit('/').next().unwrap_or(&raw);
        STDOUT_FILTER_CMDS.contains(&base)
    }

    fn and_or(
        &mut self,
        list: &[(lex::SimpleCommand, Option<Op>)],
        last_list: bool,
        out: &mut Recognized,
    ) {
        let mut local = self.cwd.clone();
        let mut moved = false;
        let mut cd_conditional = false;
        let quiet = list.iter().any(|(_, op)| *op == Some(Op::Or));
        let has_bg = list.iter().any(|(_, op)| *op == Some(Op::Background));
        let mut start = 0;
        while start < list.len() {
            let mut end = start;
            while end + 1 < list.len() && list[end].1 == Some(Op::Pipe) {
                end += 1;
            }
            let pipeline = end > start;
            let ends_line =
                last_list && end + 1 == list.len() && matches!(list[end].1, None | Some(Op::Seq));
            for (k, (cmd, op)) in list.iter().enumerate().take(end + 1).skip(start) {
                // Last on the line: nothing after it, and not backgrounded.
                self.last = last_list && k + 1 == list.len() && matches!(op, None | Some(Op::Seq));
                // P36-T06 fail-closed exit proof: overall exit 0 proves this
                // simple command ran and exited 0 iff it is in the final list
                // (no later `;`/newline command can mask a non-zero exit), the
                // list contains no `||` or `&`, this command is not inside a
                // `|`/`|&` pipeline, and no earlier command could hijack exit
                // status (`trap`, `exec`, `source`, `.`, `eval`, `builtin`,
                // `alias`, or unstripped `command`).
                self.exit_proved =
                    last_list && !quiet && !has_bg && !pipeline && !self.exit_untrusted;
                // For PR stdout capture (`P103`), also allow read-only filter
                // pipes (`gh pr create ... | tail -n 1`, `| grep -m1 https`, `| jq -r .html_url`).
                let filter_pipe_tail = self.config.parse.pr_trailing_hint
                    && ends_line
                    && k < end
                    && list[k + 1..=end]
                        .iter()
                        .all(|(c, _)| self.is_readonly_filter_cmd(c));
                self.last_for_stdout = self.last || filter_pipe_tail;
                let effect = self.command(cmd, local.as_deref(), quiet, out);
                match effect {
                    Effect::Neutral => {}
                    Effect::Cd(_) | Effect::Unknown if pipeline => {
                        // bash runs each part in a subshell, zsh runs the
                        // last part in the current shell.
                        local = None;
                        moved = true;
                    }
                    Effect::Cd(to) => {
                        if start > 0 {
                            // `a && cd /dir` under `set -e` suppresses errexit on `a`,
                            // so `cd` might not have run; do not carry past this list.
                            cd_conditional = true;
                        }
                        local = self.apply_cd(local.take(), to);
                        moved = true;
                    }
                    Effect::Unknown => {
                        local = None;
                        moved = true;
                    }
                }
            }
            start = end + 1;
        }
        if moved {
            // Carry unconditional `cd` across `;`/newlines when `P106` (`seq-cd`) is
            // enabled, OR when `P104` (`multiline-errexit-cd`) is enabled under `set -e`,
            // outside `||`, background `&`, and conditional `&& cd`.
            if !quiet
                && !has_bg
                && !cd_conditional
                && (self.config.parse.seq_cd
                    || (self.config.parse.multiline_errexit_cd && self.errexit))
            {
                self.cwd = local;
            } else {
                // Whether the cd ran is not known past its list.
                self.cwd = None;
            }
        }
    }

    fn record_var(&mut self, w: &lex::Word) {
        let Some(name) = w.assigns.as_deref() else {
            return;
        };
        if !self.config.parse.static_var_assign {
            return;
        }
        if let Some(val) = w.resolve_assignment_value(&self.vars, self.home, true) {
            if self.vars.len() < MAX_STATIC_VARS || self.vars.contains_key(name) {
                self.vars.insert(name.to_owned(), val);
            }
        } else {
            // Reassigned to a dynamic value: drop any stale literal binding.
            self.vars.remove(name);
        }
    }

    /// Recognize one command run in `cwd`, and report its effect on the
    /// working directory. A `quiet` command registers nothing.
    fn command(
        &mut self,
        cmd: &lex::SimpleCommand,
        cwd: Option<&Path>,
        quiet: bool,
        out: &mut Recognized,
    ) -> Effect {
        if self.stopped {
            return Effect::Unknown;
        }
        if cmd.opaque {
            if self.config.parse.cmd_wrappers {
                // A `( ... )` subshell executes in a child process and cannot
                // alter the parent shell's cwd; continue scanning sibling commands.
                return Effect::Neutral;
            }
            self.stopped = true;
            return Effect::Unknown;
        }
        let mut assigned_git_env = false;
        let mut cmd_vars = self.vars.clone();
        let mut idx = 0usize;
        while let Some(w) = cmd.words.get(idx) {
            let Some(name) = w.assigns.as_deref() else {
                break;
            };
            assigned_git_env |= GIT_ENV.contains(&name);
            if self.config.parse.static_var_assign {
                if let Some(val) = w.resolve_assignment_value(&cmd_vars, self.home, true) {
                    if cmd_vars.len() < MAX_STATIC_VARS || cmd_vars.contains_key(name) {
                        cmd_vars.insert(name.to_owned(), val);
                    }
                } else {
                    cmd_vars.remove(name);
                }
            }
            idx += 1;
        }
        // Opt-in `capture.shell-file-create`: redirections `> <path>`.
        if !quiet
            && self.config.effective_rule(Rule::ShellFileCreate.as_str()) == CaptureRuleAction::On
        {
            for w in &cmd.write_redirects {
                if let Some(target) = self.resolve(w, &cmd_vars)
                    && !target.is_empty()
                    && (Path::new(&target).is_absolute() || cwd.is_some())
                {
                    out.candidates.push(Candidate {
                        type_key: "file",
                        raw: RawLocator::with_cwd(target, cwd.map(Path::to_path_buf)),
                        rule: Rule::ShellFileCreate,
                        custom: None,
                        exit_proved: self.exit_proved,
                    });
                }
            }
        }
        if idx == cmd.words.len() {
            // Assignments only: they stay set for later commands.
            self.git_env |= assigned_git_env;
            if self.config.parse.static_var_assign {
                for w in &cmd.words {
                    self.record_var(w);
                }
            }
            return Effect::Neutral;
        }

        // `P107` (`parse.cmd-wrappers`): strip transparent command wrappers
        // (`env`, `command`, `nohup`, `nice`, `time`, `sudo`, `timeout`).
        let mut local_cwd = cwd.map(Path::to_path_buf);
        if self.config.parse.cmd_wrappers {
            while let Some(w) = cmd.words.get(idx) {
                let Some(word) = self.resolve(w, &cmd_vars) else {
                    break;
                };
                let base = word.rsplit('/').next().unwrap_or(&word);
                match base {
                    "nohup" | "time" => idx += 1,
                    "command" => {
                        idx += 1;
                        while let Some(a) =
                            cmd.words.get(idx).and_then(|x| self.resolve(x, &cmd_vars))
                        {
                            match a.as_str() {
                                "-p" => idx += 1,
                                "--" => {
                                    idx += 1;
                                    break;
                                }
                                // `-v`, `-V`, clustered `-pv`/`-pV`, and any
                                // unknown flag do not execute the operand.
                                _ if a.starts_with('-') => return Effect::Neutral,
                                _ => break,
                            }
                        }
                    }
                    "env" => {
                        idx += 1;
                        while let Some(ew) = cmd.words.get(idx) {
                            if let Some(name) = ew.assigns.as_deref() {
                                assigned_git_env |= GIT_ENV.contains(&name);
                                idx += 1;
                                continue;
                            }
                            let Some(a) = self.resolve(ew, &cmd_vars) else {
                                return Effect::Neutral;
                            };
                            match a.as_str() {
                                "--ignore-environment" | "--null" => idx += 1,
                                "--unset" => idx += 2,
                                "--chdir" => {
                                    let next = cmd
                                        .words
                                        .get(idx + 1)
                                        .and_then(|x| self.resolve(x, &cmd_vars));
                                    local_cwd = next.and_then(|p| {
                                        let path = Path::new(&p);
                                        if path.is_absolute() {
                                            Some(join_logical(Path::new("/"), path))
                                        } else {
                                            local_cwd.as_deref().map(|d| join_logical(d, path))
                                        }
                                    });
                                    idx += 2;
                                }
                                "--" => {
                                    idx += 1;
                                    break;
                                }
                                _ if a.starts_with("--unset=") => idx += 1,
                                _ if a.starts_with("--chdir=") => {
                                    let p = Path::new(&a["--chdir=".len()..]);
                                    local_cwd = if p.is_absolute() {
                                        Some(join_logical(Path::new("/"), p))
                                    } else {
                                        local_cwd.as_deref().map(|d| join_logical(d, p))
                                    };
                                    idx += 1;
                                }
                                "--split-string" | "--help" | "--version" => {
                                    return Effect::Neutral;
                                }
                                _ if a.starts_with("--split-string=") => {
                                    return Effect::Neutral;
                                }
                                _ if a.starts_with('-') => {
                                    if let Some(cluster) = a
                                        .strip_prefix('-')
                                        .filter(|s| !s.is_empty() && !s.starts_with('-'))
                                    {
                                        let mut chars = cluster.chars();
                                        let mut consumed_next = false;
                                        while let Some(c) = chars.next() {
                                            match c {
                                                'S' => return Effect::Neutral,
                                                'u' | 'P' => {
                                                    if chars.as_str().is_empty() {
                                                        consumed_next = true;
                                                    }
                                                    break;
                                                }
                                                'C' => {
                                                    let target = if chars.as_str().is_empty() {
                                                        consumed_next = true;
                                                        cmd.words.get(idx + 1).and_then(|x| {
                                                            self.resolve(x, &cmd_vars)
                                                        })
                                                    } else {
                                                        Some(chars.as_str().to_owned())
                                                    };
                                                    local_cwd = target.and_then(|p| {
                                                        let path = Path::new(&p);
                                                        if path.is_absolute() {
                                                            Some(join_logical(Path::new("/"), path))
                                                        } else {
                                                            local_cwd
                                                                .as_deref()
                                                                .map(|d| join_logical(d, path))
                                                        }
                                                    });
                                                    break;
                                                }
                                                _ => {}
                                            }
                                        }
                                        idx += if consumed_next { 2 } else { 1 };
                                    } else {
                                        idx += 1;
                                    }
                                }
                                _ => break,
                            }
                        }
                    }
                    "nice" => {
                        idx += 1;
                        while let Some(a) =
                            cmd.words.get(idx).and_then(|x| self.resolve(x, &cmd_vars))
                        {
                            match a.as_str() {
                                "-n" | "--adjustment" => idx += 2,
                                "--help" | "--version" => return Effect::Neutral,
                                "--" => {
                                    idx += 1;
                                    break;
                                }
                                _ if a.starts_with("--adjustment=")
                                    || (a.starts_with('-')
                                        && a.len() > 1
                                        && a[1..].chars().all(|c| c.is_ascii_digit())) =>
                                {
                                    idx += 1;
                                }
                                _ => break,
                            }
                        }
                    }
                    "sudo" => {
                        idx += 1;
                        while let Some(sw) = cmd.words.get(idx) {
                            if let Some(name) = sw.assigns.as_deref() {
                                assigned_git_env |= GIT_ENV.contains(&name);
                                idx += 1;
                                continue;
                            }
                            let Some(a) = self.resolve(sw, &cmd_vars) else {
                                return Effect::Neutral;
                            };
                            match a.as_str() {
                                "--version" | "--help" | "--list" | "--validate"
                                | "--remove-timestamp" | "--edit" => return Effect::Neutral,
                                "--background" => {
                                    self.exit_proved = false;
                                    idx += 1;
                                }
                                "--user" | "--group" | "--prompt" | "--close-from" | "--host"
                                | "--role" | "--type" | "--chdir" | "--other-user" | "--chroot"
                                | "--command-timeout" => {
                                    idx += 2;
                                }
                                "--" => {
                                    idx += 1;
                                    break;
                                }
                                _ if a.starts_with('-') => {
                                    if let Some(cluster) = a
                                        .strip_prefix('-')
                                        .filter(|s| !s.is_empty() && !s.starts_with('-'))
                                    {
                                        let mut chars = cluster.chars();
                                        let mut consumed_next = false;
                                        while let Some(c) = chars.next() {
                                            match c {
                                                // Non-executing informational / edit / timestamp-removal modes.
                                                // `-k` (`--reset-timestamp`) is an executing modifier when a
                                                // command follows and naturally yields empty argv when standalone.
                                                'V' | 'l' | 'v' | 'K' | 'e' => {
                                                    return Effect::Neutral;
                                                }
                                                'b' => self.exit_proved = false,
                                                // Argument-taking short options: any trailing characters in
                                                // this token are the attached option value (e.g. `-uvagrant`,
                                                // `-gwheel`, `-D/var/lib`), NOT more flags.
                                                'u' | 'g' | 'p' | 'C' | 'h' | 'r' | 't' | 'D'
                                                | 'U' | 'R' | 'T' | 'c' | 'a' => {
                                                    if chars.as_str().is_empty() {
                                                        consumed_next = true;
                                                    }
                                                    break;
                                                }
                                                _ => {}
                                            }
                                        }
                                        idx += if consumed_next { 2 } else { 1 };
                                    } else {
                                        idx += 1;
                                    }
                                }
                                _ => break,
                            }
                        }
                    }
                    "timeout" => {
                        idx += 1;
                        while let Some(a) =
                            cmd.words.get(idx).and_then(|x| self.resolve(x, &cmd_vars))
                        {
                            match a.as_str() {
                                "--help" | "--version" => return Effect::Neutral,
                                "-k" | "--kill-after" | "-s" | "--signal" => idx += 2,
                                "--" => {
                                    idx += 1;
                                    break;
                                }
                                _ if a.starts_with('-') => idx += 1,
                                _ => break,
                            }
                        }
                        idx += 1;
                    }
                    _ => break,
                }
            }
        }

        let eff_cwd = local_cwd.as_deref();
        let argv: Vec<Option<String>> = cmd
            .words
            .get(idx..)
            .unwrap_or_default()
            .iter()
            .map(|w| self.resolve(w, &cmd_vars))
            .collect();
        let Some(first) = argv.first() else {
            return Effect::Neutral;
        };
        let Some(raw_name) = first.as_deref().filter(|n| !KEYWORDS.contains(n)) else {
            // `if`, `{`, `f()`, `$CMD`, …
            self.stopped = true;
            return Effect::Unknown;
        };
        let name = if self.config.parse.abs_bin_path && raw_name.starts_with('/') {
            let base = raw_name.rsplit('/').next().unwrap_or(raw_name);
            if matches!(
                base,
                "git" | "gh" | "sh" | "bash" | "zsh" | "dash" | "mktemp"
            ) {
                base
            } else {
                raw_name
            }
        } else {
            raw_name
        };
        let static_argv: Option<Vec<String>> = argv.iter().cloned().collect();
        if self.config.effective_rule(Rule::Cloud.as_str()) != CaptureRuleAction::Off
            && let Some(argv_s) = static_argv.as_ref().filter(|_| !quiet)
        {
            for r in self
                .config
                .cloud
                .iter()
                .filter(|r| argv_s.starts_with(&r.pattern))
            {
                out.cloud.push(CloudMatch {
                    pattern: r.pattern.clone(),
                    resource_type: r.type_.clone(),
                    argv: argv_s.clone(),
                });
            }
        }
        // User-defined `[[recognize.custom-rules]]` (bounded linear scan).
        if !quiet && !self.config.custom_rules.is_empty() {
            for r in &self.config.custom_rules {
                let eff = self.config.effective_custom_rule(&r.config_key);
                if eff == CaptureRuleAction::Off {
                    continue;
                }
                if !custom::matches_argv(
                    &argv,
                    &r.argv_prefix,
                    &r.require_any_flag,
                    &r.exclude_any_flag,
                    self.config.parse.abs_bin_path,
                ) {
                    continue;
                }
                match eff {
                    CaptureRuleAction::Off => {}
                    CaptureRuleAction::Hint => {
                        let resolved_words: Vec<String> = argv.iter().flatten().cloned().collect();
                        out.custom_hints.push(CustomHintMatch {
                            code: r.code.clone(),
                            id: r.id.clone(),
                            object_type: r.object_type.clone(),
                            subtype: r.subtype.clone(),
                            argv: resolved_words,
                        });
                    }
                    CaptureRuleAction::On => {
                        let Some(loc_src) = r.locator_from.as_ref() else {
                            continue;
                        };
                        let Some(type_key) = rules::static_object_type(&r.object_type) else {
                            continue;
                        };
                        if type_key == "cloud" {
                            continue;
                        }
                        let rest = &argv[r.argv_prefix.len()..];
                        let Some(raw_input) = custom::extract_locator(
                            loc_src,
                            rest,
                            self.stdout,
                            self.last_for_stdout,
                            cmd.stdout_redirected,
                        ) else {
                            continue;
                        };
                        let input = if type_key == "branch" && !raw_input.starts_with("refs/heads/")
                        {
                            format!("refs/heads/{raw_input}")
                        } else {
                            raw_input
                        };
                        let mut raw = RawLocator::with_cwd(input, eff_cwd.map(Path::to_path_buf));
                        raw.subtype.clone_from(&r.subtype);
                        out.candidates.push(Candidate {
                            type_key,
                            raw,
                            rule: Rule::Custom,
                            custom: Some(CustomRuleRef {
                                code: r.code.clone(),
                                id: r.id.clone(),
                                name: r.name.clone(),
                                config_key: r.config_key.clone(),
                            }),
                            exit_proved: self.exit_proved,
                        });
                    }
                }
            }
        }
        match name {
            "set" => {
                let mut i = 1;
                while let Some(word) = argv.get(i) {
                    let Some(a) = word.as_deref() else {
                        i += 1;
                        continue;
                    };
                    if a == "--" || a == "-" {
                        break;
                    }
                    if let Some(flags) = a.strip_prefix('-').filter(|s| !s.starts_with('-')) {
                        let mut chars = flags.chars();
                        while let Some(c) = chars.next() {
                            match c {
                                'e' => self.errexit = true,
                                'n' => self.exit_untrusted = true,
                                'o' => {
                                    let opt = match chars.as_str() {
                                        "" => {
                                            i += 1;
                                            argv.get(i).and_then(Option::as_deref)
                                        }
                                        rest => Some(rest),
                                    };
                                    match opt {
                                        Some("errexit") => self.errexit = true,
                                        Some("noexec") => self.exit_untrusted = true,
                                        _ => {}
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                    } else if let Some(flags) = a.strip_prefix('+').filter(|s| !s.starts_with('+'))
                    {
                        let mut chars = flags.chars();
                        while let Some(c) = chars.next() {
                            match c {
                                'e' => self.errexit = false,
                                'o' => {
                                    let opt = match chars.as_str() {
                                        "" => {
                                            i += 1;
                                            argv.get(i).and_then(Option::as_deref)
                                        }
                                        rest => Some(rest),
                                    };
                                    if opt == Some("errexit") {
                                        self.errexit = false;
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    i += 1;
                }
                Effect::Neutral
            }
            "sh" | "bash" | "zsh" | "dash" if self.config.parse.shell_wrapper && !quiet => {
                if let Some(inner) = delete::shell_c_script(&argv[1..]) {
                    let sub_call = CommandCall {
                        command: inner,
                        cwd: eff_cwd,
                        stdout: if self.last_for_stdout && !cmd.stdout_redirected {
                            self.stdout
                        } else {
                            None
                        },
                        failed: false,
                        home: self.home,
                        git_env: self.git_env || assigned_git_env,
                    };
                    let (mut sub, steps) =
                        recognize_counted_with(&sub_call, self.config, self.depth + 1);
                    self.steps += steps;
                    if !self.exit_proved {
                        for c in &mut sub.candidates {
                            c.exit_proved = false;
                        }
                    }
                    out.candidates.extend(sub.candidates);
                    out.cloud.extend(sub.cloud);
                    out.custom_hints.extend(sub.custom_hints);
                }
                Effect::Neutral
            }
            "git" => {
                if !quiet && !assigned_git_env && !self.git_env {
                    let push_remote = self
                        .config
                        .effective_rule(Rule::GitPushRemoteBranch.as_str())
                        == CaptureRuleAction::On;
                    let clone_on = self.config.effective_rule(Rule::GitClone.as_str())
                        == CaptureRuleAction::On;
                    let exit_proved = self.exit_proved;
                    out.candidates.extend(
                        git::recognize(&argv[1..], eff_cwd, push_remote, clone_on)
                            .into_iter()
                            .map(|mut c| {
                                c.exit_proved = exit_proved;
                                c
                            }),
                    );
                }
                Effect::Neutral
            }
            "gh" => {
                match (
                    argv.get(1).and_then(Option::as_deref),
                    argv.get(2).and_then(Option::as_deref),
                ) {
                    (Some("pr"), Some("create")) => {
                        self.pr_creates += 1;
                        self.pr_blocked |= quiet
                            || !self.last_for_stdout
                            || cmd.stdout_redirected
                            || argv[3..]
                                .iter()
                                .flatten()
                                .any(|a| matches!(a.as_str(), "-w" | "--web" | "--dry-run"));
                        self.pr_at = Some((out.candidates.len(), eff_cwd.map(Path::to_path_buf)));
                        self.pr_rule = Rule::GhPrCreate;
                        self.pr_exit_proved = self.exit_proved;
                    }
                    (Some("api"), _) if is_gh_api_pr_create(&argv[2..]) => {
                        self.pr_creates += 1;
                        self.pr_blocked |= quiet || !self.last_for_stdout || cmd.stdout_redirected;
                        self.pr_at = Some((out.candidates.len(), eff_cwd.map(Path::to_path_buf)));
                        self.pr_rule = Rule::GhApiPrCreate;
                        self.pr_exit_proved = self.exit_proved;
                    }
                    (Some("repo"), Some("clone"))
                        if !quiet
                            && self.config.effective_rule(Rule::GitClone.as_str())
                                == CaptureRuleAction::On =>
                    {
                        let exit_proved = self.exit_proved;
                        out.candidates.extend(
                            git::gh_repo_clone(&argv[3..], eff_cwd)
                                .into_iter()
                                .map(|mut c| {
                                    c.exit_proved = exit_proved;
                                    c
                                }),
                        );
                    }
                    _ => {}
                }
                Effect::Neutral
            }
            "mktemp"
                if !quiet
                    && self.last
                    && !cmd.stdout_redirected
                    && self.config.effective_rule(Rule::ShellFileCreate.as_str())
                        == CaptureRuleAction::On =>
            {
                if let Some(stdout) = self.stdout {
                    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
                    if let (Some(first_line), None) = (lines.next(), lines.next())
                        && Path::new(first_line).is_absolute()
                    {
                        let is_dir = argv[1..].iter().flatten().any(|a| {
                            a == "-d"
                                || a == "--directory"
                                || (a.starts_with('-')
                                    && !a.starts_with("--")
                                    && a[1..].contains('d'))
                        });
                        out.candidates.push(Candidate {
                            type_key: if is_dir { "directory" } else { "file" },
                            raw: RawLocator::with_cwd(
                                first_line.to_owned(),
                                eff_cwd.map(Path::to_path_buf),
                            ),
                            rule: Rule::ShellFileCreate,
                            custom: None,
                            exit_proved: self.exit_proved,
                        });
                    }
                }
                Effect::Neutral
            }
            "touch" | "tee" | "mkdir"
                if !quiet
                    && self.config.effective_rule(Rule::ShellFileCreate.as_str())
                        == CaptureRuleAction::On =>
            {
                let type_key = if name == "mkdir" { "directory" } else { "file" };
                let mut opts = true;
                let mut skip_next = false;
                for arg in &argv[1..] {
                    if skip_next {
                        skip_next = false;
                        continue;
                    }
                    let Some(a) = arg.as_deref() else {
                        continue;
                    };
                    if opts && a == "--" {
                        opts = false;
                        continue;
                    }
                    if opts && a.starts_with('-') && a != "-" {
                        let takes_val = match name {
                            "touch" => {
                                matches!(a, "-d" | "--date" | "-r" | "--reference" | "-t")
                                    || (a.starts_with('-')
                                        && !a.starts_with("--")
                                        && a.len() > 2
                                        && a[1..].chars().all(|c| {
                                            matches!(
                                                c,
                                                'a' | 'c' | 'f' | 'h' | 'm' | 'd' | 'r' | 't'
                                            )
                                        })
                                        && !a[1..a.len() - 1]
                                            .chars()
                                            .any(|c| matches!(c, 'd' | 'r' | 't'))
                                        && a.ends_with(['d', 'r', 't']))
                            }
                            "mkdir" => {
                                matches!(a, "-m" | "--mode" | "-Z" | "--context")
                                    || (a.starts_with('-')
                                        && !a.starts_with("--")
                                        && a.len() > 2
                                        && a[1..].chars().all(|c| matches!(c, 'p' | 'v' | 'm'))
                                        && !a[1..a.len() - 1].contains('m')
                                        && a.ends_with('m'))
                            }
                            "tee" => a == "--output-error",
                            _ => false,
                        };
                        if takes_val {
                            skip_next = true;
                        }
                        continue;
                    }
                    if !a.is_empty() && (Path::new(a).is_absolute() || eff_cwd.is_some()) {
                        out.candidates.push(Candidate {
                            type_key,
                            raw: RawLocator::with_cwd(a.to_owned(), eff_cwd.map(Path::to_path_buf)),
                            rule: Rule::ShellFileCreate,
                            custom: None,
                            exit_proved: self.exit_proved,
                        });
                    }
                }
                Effect::Neutral
            }
            "export" => {
                self.git_env |= cmd
                    .words
                    .iter()
                    .filter_map(|w| w.assigns.as_deref())
                    .any(|n| GIT_ENV.contains(&n));
                if self.config.parse.static_var_assign {
                    for w in cmd.words.get(idx + 1..).unwrap_or_default() {
                        self.record_var(w);
                    }
                }
                Effect::Neutral
            }
            "cd" | "pushd" => Effect::Cd(self.cd(name, &argv[1..])),
            "exit" | "return" | "logout" => {
                // Nothing after it on the line runs. A literal non-zero
                // status would have failed the line, which then registers
                // nothing, so on a recognized line that `exit` did not run
                // (`cmd || exit 1`).
                let status = argv
                    .get(1)
                    .map(|a| a.as_deref().and_then(|a| a.parse::<i64>().ok()));
                if !matches!(status, Some(Some(n)) if n % 256 != 0) {
                    self.stopped = true;
                }
                Effect::Neutral
            }
            "trap" | "exec" | "source" | "." | "eval" | "builtin" | "alias" | "command" => {
                // Any of these can install an EXIT/ERR trap, replace or exit
                // the shell with 0 before later commands run, or alias `git`.
                self.exit_untrusted = true;
                if MOVES_CWD.contains(&name) {
                    Effect::Unknown
                } else {
                    Effect::Neutral
                }
            }
            n if MOVES_CWD.contains(&n) => Effect::Unknown,
            _ => Effect::Neutral,
        }
    }

    /// A word's static value, with leading `~` and optional `P105` local vars expanded.
    fn resolve(&self, w: &lex::Word, vars: &BTreeMap<String, String>) -> Option<String> {
        w.resolve_with(vars, self.home, self.config.parse.static_var_assign)
    }

    /// Where `cd` / `pushd` with `args` goes.
    fn cd(&mut self, name: &str, args: &[Option<String>]) -> CdTo {
        let mut physical = false;
        let mut positional = Vec::new();
        let mut options = true;
        for a in args {
            let Some(a) = a.as_deref() else {
                return CdTo::Unknown;
            };
            match a {
                "--" if options => options = false,
                "-P" if options => physical = true,
                "-L" | "-e" | "-@" if options => {}
                _ if options && a.starts_with('-') => return CdTo::Unknown,
                _ => positional.push(a),
            }
        }
        let target = match positional.as_slice() {
            [] if name == "cd" => {
                return self
                    .home
                    .map_or(CdTo::Unknown, |h| CdTo::Absolute(h.to_path_buf()));
            }
            [t] if !t.starts_with('+') && !t.is_empty() => Path::new(*t),
            _ => return CdTo::Unknown,
        };
        if target.is_absolute() {
            let mut dir = PathBuf::from("/");
            self.walk(&mut dir, target);
            CdTo::Absolute(dir)
        } else if physical {
            CdTo::Physical(target.to_path_buf())
        } else {
            CdTo::Logical(target.to_path_buf())
        }
    }

    /// The directory after `cd` to `to` from `from`.
    fn apply_cd(&mut self, from: Option<PathBuf>, to: CdTo) -> Option<PathBuf> {
        match (to, from) {
            (CdTo::Absolute(dir), _) => Some(dir),
            (CdTo::Logical(rel), Some(mut dir)) => {
                self.walk(&mut dir, &rel);
                Some(dir)
            }
            (CdTo::Physical(rel), Some(mut dir)) => {
                self.steps += rel.components().count();
                dir.push(rel);
                Some(dir)
            }
            _ => None,
        }
    }

    /// Apply `rel` to `dir` in place, with `.` and `..` resolved lexically,
    /// as a shell's logical `cd` does: one step per component of `rel`.
    fn walk(&mut self, dir: &mut PathBuf, rel: &Path) {
        for c in rel.components() {
            self.steps += 1;
            match c {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    dir.pop();
                }
                other => dir.push(other),
            }
        }
    }
}

/// What a file-write tool did to its file, as the harness reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The write created the file.
    Created,
    /// The file already existed.
    Modified,
    /// The harness does not say. Registers nothing (design §10.3).
    Unknown,
}

/// Recognize a harness file write (FR-OBJ-9a). `cwd` is the base for a
/// relative `path`; a relative path without one registers nothing. Pure:
/// the work-tree and exclusion rules are applied by [`filter_candidates`].
#[must_use]
pub fn recognize_file_write(path: &Path, cwd: Option<&Path>, change: Change) -> Option<Candidate> {
    if change != Change::Created || path.as_os_str().is_empty() {
        return None;
    }
    // A relative base names no fixed place (R3).
    let cwd = cwd.filter(|p| p.is_absolute());
    if !path.is_absolute() && cwd.is_none() {
        return None;
    }
    Some(Candidate {
        type_key: "file",
        raw: RawLocator::with_cwd(path.to_str()?, cwd.map(Path::to_path_buf)),
        rule: Rule::FileWrite,
        custom: None,
        exit_proved: true,
    })
}

/// `base` joined with `rel`, with `.` and `..` resolved lexically, as a
/// shell's logical `cd` does.
fn join_logical(base: &Path, rel: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(rel).components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}
