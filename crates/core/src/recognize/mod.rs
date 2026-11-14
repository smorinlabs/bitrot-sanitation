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

mod filter;
mod git;
mod lex;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::config::CloudRecognizer;
use crate::types::RawLocator;
use lex::Op;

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
    /// A `recognize.cloud` pattern.
    Cloud,
}

impl Rule {
    /// The stable spelling used in `origin`.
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
            Rule::Cloud => "cloud",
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
}

/// Everything one shell command was recognized as.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Recognized {
    /// Candidate registrations, in command order.
    pub candidates: Vec<Candidate>,
    /// `recognize.cloud` matches, in command order.
    pub cloud: Vec<CloudMatch>,
}

/// Recognize the objects a shell command created (FR-OBJ-9). Pure.
///
/// A list holding `||` registers nothing: its exit status does not prove
/// that any one command in it ran and succeeded. A shell keyword, `{`, a
/// subshell, a function definition or an expanded command name stops
/// recognition for the rest of the line, because later lines may be a
/// body that never ran.
///
/// The working directory is followed through the chain: `cd` (or
/// `pushd`) moves it for the rest of its `&&` list. After `;`, a newline
/// or `&`, inside a pipeline, or after a command that could move it
/// (`popd`, `source`, `eval`), it is unknown. Then only absolute paths
/// still resolve.
#[must_use]
pub fn recognize_command(call: &CommandCall<'_>, cloud: &[CloudRecognizer]) -> Recognized {
    let mut out = Recognized::default();
    if call.failed {
        return out;
    }
    let Some(script) = lex::scan(call.command) else {
        return out;
    };
    let mut st = State {
        cwd: call.cwd.map(Path::to_path_buf),
        home: call.home,
        git_env: false,
        pr_creates: 0,
        pr_blocked: false,
        pr_at: None,
        stopped: false,
    };
    let cmds = &script.commands;
    let mut start = 0;
    while start < cmds.len() {
        // One and-or list: commands joined by `&&`, `||` and `|`.
        let mut end = start;
        while end + 1 < cmds.len() && matches!(cmds[end].1, Some(Op::And | Op::Or | Op::Pipe)) {
            end += 1;
        }
        st.and_or(&cmds[start..=end], cloud, &mut out);
        start = end + 1;
    }
    if let (1, false, Some((at, cwd)), Some(stdout)) =
        (st.pr_creates, st.pr_blocked, st.pr_at, call.stdout)
        && let Some(url) = single_pr_url(stdout)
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
    out
}

/// The one PR URL `stdout` prints on a line of its own, if exactly one
/// distinct URL is printed.
fn single_pr_url(stdout: &str) -> Option<String> {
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

/// What one command does to the working directory.
enum Effect {
    /// Nothing.
    Neutral,
    /// `cd` to this directory, or to an unknown one.
    Cd(Option<PathBuf>),
    /// It may move it.
    Unknown,
}

struct State<'a> {
    cwd: Option<PathBuf>,
    home: Option<&'a Path>,
    /// `GIT_DIR` (or a sibling) was assigned or exported earlier.
    git_env: bool,
    pr_creates: usize,
    pr_blocked: bool,
    /// Where the PR candidate goes, and the directory `gh` ran in.
    pr_at: Option<(usize, Option<PathBuf>)>,
    /// A compound command started: nothing more registers.
    stopped: bool,
}

impl State<'_> {
    fn and_or(
        &mut self,
        list: &[(lex::SimpleCommand, Option<Op>)],
        cloud: &[CloudRecognizer],
        out: &mut Recognized,
    ) {
        let mut local = self.cwd.clone();
        let mut moved = false;
        let quiet = list.iter().any(|(_, op)| *op == Some(Op::Or));
        let mut start = 0;
        while start < list.len() {
            let mut end = start;
            while end + 1 < list.len() && list[end].1 == Some(Op::Pipe) {
                end += 1;
            }
            let pipeline = end > start;
            for (cmd, _) in &list[start..=end] {
                let effect = self.command(cmd, local.as_deref(), quiet, cloud, out);
                match effect {
                    Effect::Neutral => {}
                    Effect::Cd(_) | Effect::Unknown if pipeline => {
                        // bash runs each part in a subshell, zsh runs the
                        // last part in the current shell.
                        local = None;
                        moved = true;
                    }
                    Effect::Cd(dir) => {
                        local = dir;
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
            // Whether the cd ran is not known past its list.
            self.cwd = None;
        }
    }

    /// Recognize one command run in `cwd`, and report its effect on the
    /// working directory. A `quiet` command registers nothing.
    fn command(
        &mut self,
        cmd: &lex::SimpleCommand,
        cwd: Option<&Path>,
        quiet: bool,
        cloud: &[CloudRecognizer],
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
        let Some(first) = argv.first() else {
            // Assignments only: they stay set for later commands.
            self.git_env |= assigned_git_env;
            return Effect::Neutral;
        };
        let Some(name) = first.as_deref().filter(|n| !KEYWORDS.contains(n)) else {
            // `if`, `{`, `f()`, `$CMD`, …
            self.stopped = true;
            return Effect::Unknown;
        };
        let static_argv: Option<Vec<String>> = argv.iter().cloned().collect();
        if let Some(argv) = static_argv.as_ref().filter(|_| !quiet) {
            for r in cloud.iter().filter(|r| argv.starts_with(&r.pattern)) {
                out.cloud.push(CloudMatch {
                    pattern: r.pattern.clone(),
                    resource_type: r.type_.clone(),
                    argv: argv.clone(),
                });
            }
        }
        match name {
            "git" => {
                if let Some(argv) = &static_argv
                    && !quiet
                    && !assigned_git_env
                    && !self.git_env
                {
                    out.candidates.extend(git::recognize(&argv[1..], cwd));
                }
                Effect::Neutral
            }
            "gh" => {
                if argv.get(1).cloned().flatten().as_deref() == Some("pr")
                    && argv.get(2).cloned().flatten().as_deref() == Some("create")
                {
                    self.pr_creates += 1;
                    self.pr_blocked |= quiet
                        || argv[3..]
                            .iter()
                            .flatten()
                            .any(|a| matches!(a.as_str(), "-w" | "--web" | "--dry-run"));
                    self.pr_at = Some((out.candidates.len(), cwd.map(Path::to_path_buf)));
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
            "cd" | "pushd" => Effect::Cd(self.cd(name, &argv[1..], cwd)),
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

    /// Where `cd` / `pushd` with `args` goes from `cwd`.
    fn cd(&self, name: &str, args: &[Option<String>], cwd: Option<&Path>) -> Option<PathBuf> {
        let mut physical = false;
        let mut positional = Vec::new();
        let mut options = true;
        for a in args {
            let a = a.as_deref()?;
            match a {
                "--" if options => options = false,
                "-P" if options => physical = true,
                "-L" | "-e" | "-@" if options => {}
                _ if options && a.starts_with('-') => return None,
                _ => positional.push(a),
            }
        }
        let target = match positional.as_slice() {
            [] if name == "cd" => return self.home.map(Path::to_path_buf),
            [t] if !t.starts_with('+') && !t.is_empty() => Path::new(*t),
            _ => return None,
        };
        if target.is_absolute() {
            return Some(join_logical(Path::new("/"), target));
        }
        let base = cwd?;
        Some(if physical {
            base.join(target)
        } else {
            join_logical(base, target)
        })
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
