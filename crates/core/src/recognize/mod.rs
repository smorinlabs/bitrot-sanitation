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

mod delete;
mod filter;
mod git;
pub(crate) mod lex;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::config::{CloudRecognizer, ParseConfig, RecognizeConfig};
use crate::rules::CaptureRuleAction;
use crate::types::RawLocator;
use lex::Op;

pub use delete::{DeleteCall, DeleteRule, DeleteTarget, recognize_deletes};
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
    /// Opt-in: shell file/dir creation (`>`, `tee`, `touch`, `mkdir`) outside repo.
    ShellFileCreate,
    /// A `recognize.cloud` pattern.
    Cloud,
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
        }
    }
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
    /// The object type key: `worktree`, `branch`, `pr`, or `file`.
    pub type_key: &'static str,
    /// The raw locator, with the working directory the command resolved it
    /// against (and, for a branch made by `git worktree add -b`, the new
    /// worktree as its `repo`).
    pub raw: RawLocator,
    /// The rule that matched.
    pub rule: Rule,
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
        pr_creates: 0,
        pr_blocked: false,
        pr_at: None,
        stopped: false,
        steps: 0,
        last: false,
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
        && config.effective_rule(Rule::GhPrCreate.as_str()) == CaptureRuleAction::On
        && let Some(url) = single_pr_url(stdout, config.parse.pr_trailing_hint)
    {
        out.candidates.insert(
            at,
            Candidate {
                type_key: "pr",
                raw: RawLocator::with_cwd(url, cwd),
                rule: Rule::GhPrCreate,
            },
        );
    }
    // Enforce per-rule capture enablement for every emitted candidate.
    out.candidates
        .retain(|c| config.effective_rule(c.rule.as_str()) == CaptureRuleAction::On);
    if config.effective_rule("cloud-cli") == CaptureRuleAction::Off {
        out.cloud.clear();
    }
    (out, st.steps)
}

/// The PR URL on the last non-empty line of `stdout` (optionally ignoring
/// trailing `hint:` lines when `allow_trailing_hint` is enabled), if no other
/// distinct PR URL is printed and `gh` did not say the PR already exists.
fn single_pr_url(stdout: &str, allow_trailing_hint: bool) -> Option<String> {
    if stdout.to_ascii_lowercase().contains("already exists") {
        return None;
    }
    let last = stdout.lines().map(str::trim).rfind(|l| {
        !l.is_empty() && !(allow_trailing_hint && l.to_ascii_lowercase().starts_with("hint:"))
    })?;
    crate::types::canonical_pr_url(last).ok()?;
    let mut found: Option<(String, String)> = None;
    for line in stdout.lines().map(str::trim) {
        if line.is_empty() || line.chars().any(char::is_whitespace) {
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
    /// `set -e` / `set -euo pipefail` is active (for `parse.multiline-errexit-cd`).
    errexit: bool,
    pr_creates: usize,
    pr_blocked: bool,
    /// Where the PR candidate goes, and the directory `gh` ran in.
    pr_at: Option<(usize, Option<PathBuf>)>,
    /// A compound command started: nothing more registers.
    stopped: bool,
    /// Path components visited by the directory tracking.
    steps: usize,
    /// The command being recognized is the line's last.
    last: bool,
    config: &'a RecognizeConfig,
    stdout: Option<&'a str>,
    depth: usize,
}

impl State<'_> {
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
            for (k, (cmd, op)) in list.iter().enumerate().take(end + 1).skip(start) {
                // Last on the line: nothing after it, and not backgrounded.
                self.last = last_list && k + 1 == list.len() && matches!(op, None | Some(Op::Seq));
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
            // Under `set -e` (when `parse.multiline-errexit-cd` is on), an
            // unconditional `cd` outside `||`/background aborts the script on
            // failure, so later lines only run in `local`.
            if self.config.parse.multiline_errexit_cd
                && self.errexit
                && !quiet
                && !has_bg
                && !cd_conditional
            {
                self.cwd = local;
            } else {
                // Whether the cd ran is not known past its list.
                self.cwd = None;
            }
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
        if self.stopped || cmd.opaque {
            self.stopped = true;
            return Effect::Unknown;
        }
        let mut assigned_git_env = false;
        let mut words = cmd.words.iter().peekable();
        while let Some(name) = words.peek().and_then(|w| w.assigns.as_deref()) {
            assigned_git_env |= GIT_ENV.contains(&name);
            words.next();
        }
        let argv: Vec<Option<String>> = words.map(|w| self.resolve(w)).collect();
        // Opt-in `capture.shell-file-create`: redirections `> <path>`.
        if !quiet
            && self.config.effective_rule(Rule::ShellFileCreate.as_str()) == CaptureRuleAction::On
        {
            for w in &cmd.write_redirects {
                if let Some(target) = self.resolve(w)
                    && !target.is_empty()
                    && (Path::new(&target).is_absolute() || cwd.is_some())
                {
                    out.candidates.push(Candidate {
                        type_key: "file",
                        raw: RawLocator::with_cwd(target, cwd.map(Path::to_path_buf)),
                        rule: Rule::ShellFileCreate,
                    });
                }
            }
        }
        let Some(first) = argv.first() else {
            // Assignments only: they stay set for later commands.
            self.git_env |= assigned_git_env;
            return Effect::Neutral;
        };
        let Some(raw_name) = first.as_deref().filter(|n| !KEYWORDS.contains(n)) else {
            // `if`, `{`, `f()`, `$CMD`, …
            self.stopped = true;
            return Effect::Unknown;
        };
        let name = if self.config.parse.abs_bin_path && raw_name.starts_with('/') {
            let base = raw_name.rsplit('/').next().unwrap_or(raw_name);
            if matches!(base, "git" | "gh" | "sh" | "bash" | "zsh" | "dash") {
                base
            } else {
                raw_name
            }
        } else {
            raw_name
        };
        let static_argv: Option<Vec<String>> = argv.iter().cloned().collect();
        if self.config.effective_rule(Rule::Cloud.as_str()) != CaptureRuleAction::Off
            && let Some(argv) = static_argv.as_ref().filter(|_| !quiet)
        {
            for r in self
                .config
                .cloud
                .iter()
                .filter(|r| argv.starts_with(&r.pattern))
            {
                out.cloud.push(CloudMatch {
                    pattern: r.pattern.clone(),
                    resource_type: r.type_.clone(),
                    argv: argv.clone(),
                });
            }
        }
        match name {
            "set" => {
                for a in argv[1..].iter().flatten() {
                    if a == "+e" {
                        self.errexit = false;
                    } else if a == "-o" {
                        // handled below via windows/peek if needed; `-euo` already has 'e'
                    } else if a.starts_with('-') && !a.starts_with("--") && a[1..].contains('e') {
                        self.errexit = true;
                    }
                }
                Effect::Neutral
            }
            "sh" | "bash" | "zsh" | "dash" if self.config.parse.shell_wrapper && !quiet => {
                if let Some(inner) = delete::shell_c_script(&argv[1..]) {
                    let sub_call = CommandCall {
                        command: inner,
                        cwd,
                        stdout: if self.last && !cmd.stdout_redirected {
                            self.stdout
                        } else {
                            None
                        },
                        failed: false,
                        home: self.home,
                        git_env: self.git_env || assigned_git_env,
                    };
                    let (sub, steps) =
                        recognize_counted_with(&sub_call, self.config, self.depth + 1);
                    self.steps += steps;
                    out.candidates.extend(sub.candidates);
                    out.cloud.extend(sub.cloud);
                }
                Effect::Neutral
            }
            "git" => {
                if let Some(argv) = &static_argv
                    && !quiet
                    && !assigned_git_env
                    && !self.git_env
                {
                    let push_remote = self
                        .config
                        .effective_rule(Rule::GitPushRemoteBranch.as_str())
                        == CaptureRuleAction::On;
                    let clone_on = self.config.effective_rule(Rule::GitClone.as_str())
                        == CaptureRuleAction::On;
                    out.candidates
                        .extend(git::recognize(&argv[1..], cwd, push_remote, clone_on));
                }
                Effect::Neutral
            }
            "gh" => {
                if argv.get(1).cloned().flatten().as_deref() == Some("pr")
                    && argv.get(2).cloned().flatten().as_deref() == Some("create")
                {
                    self.pr_creates += 1;
                    self.pr_blocked |= quiet
                        || !self.last
                        || cmd.stdout_redirected
                        || argv[3..]
                            .iter()
                            .flatten()
                            .any(|a| matches!(a.as_str(), "-w" | "--web" | "--dry-run"));
                    self.pr_at = Some((out.candidates.len(), cwd.map(Path::to_path_buf)));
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
                    if !a.is_empty() && (Path::new(a).is_absolute() || cwd.is_some()) {
                        out.candidates.push(Candidate {
                            type_key,
                            raw: RawLocator::with_cwd(a.to_owned(), cwd.map(Path::to_path_buf)),
                            rule: Rule::ShellFileCreate,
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
            n if MOVES_CWD.contains(&n) => Effect::Unknown,
            _ => Effect::Neutral,
        }
    }

    /// A word's static value, with a leading `~` expanded.
    fn resolve(&self, w: &lex::Word) -> Option<String> {
        if w.unresolvable {
            return None;
        }
        if w.tilde {
            let home = self.home?.to_str()?;
            return Some(format!("{home}{}", &w.text[1..]));
        }
        Some(w.text.clone())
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
