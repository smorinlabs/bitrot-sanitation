//! Pure raw-delete shell command recognizer (P24; FR-HOOK-16, Q-GUARD).
//!
//! Parses a shell command line before execution (`PreToolUse` /
//! `tool.execute.before`) and extracts destructive targets without performing
//! any I/O, process spawns, or network calls.
//!
//! Recognized raw-delete forms:
//! - `rm` / `rmdir` / `unlink` (including recursive `-r`/`-R`/`--recursive`)
//! - `git worktree remove`
//! - `git branch -d` / `-D` / `--delete` (local branches; ignores `-r`/`--remotes`)
//! - `gh pr close <url-or-number>` (with optional `-R`/`--repo`)
//!
//! Safe commands (`ls`, `git status`, `brot object clean`, `echo "rm -rf …"`,
//! comments, heredoc bodies, `command -v rm`, etc.) produce no targets so the
//! pre-tool hook takes the zero-spawn fast path.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use super::custom;
use super::lex::{self, MAX_STATIC_VARS, Op, SimpleCommand, Word};
use super::{MAX_COMMAND_BYTES, MAX_SIMPLE_COMMANDS};
use crate::config::Config;
use crate::rules::{CustomCloseRule, CustomGuardRule, CustomGuardTarget};
use crate::types::canonical_pr_url;

/// Maximum nesting depth when descending into subshells `( … )` or `sh -c '…'`.
const MAX_DEPTH: usize = 4;

/// Global git options that take the next word as their value.
const GIT_GLOBAL_WITH_VALUE: &[&str] = &[
    "-c",
    "--config-env",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--exec-path",
];

/// Global git options that take no value.
const GIT_GLOBAL_FLAGS: &[&str] = &[
    "--no-pager",
    "-p",
    "--paginate",
    "-P",
    "--no-replace-objects",
    "--no-lazy-fetch",
    "--no-optional-locks",
    "--no-advice",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--bare",
];

/// Environment variables that redirect git's repository.
const GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Shell keywords that can precede a command inside compound statements.
const PREFIX_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "while", "until", "do", "{", "!", "time", "coproc",
];

/// Shell keywords that close a compound statement and carry no command.
const CLOSING_KEYWORDS: &[&str] = &["fi", "done", "esac", "}", "]]", "in"];

/// Commands that can move the working directory in ways we do not track.
const MOVES_CWD: &[&str] = &["popd", "source", ".", "eval"];

/// The raw-delete rule that matched a shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeleteRule {
    /// `rm`, `rmdir`, or `unlink`.
    Rm,
    /// macOS `trash <path>` or `mv <path> ~/.Trash`.
    Trash,
    /// `find <path> ... -delete`.
    FindDelete,
    /// `git worktree remove`.
    GitWorktreeRemove,
    /// `git worktree prune`.
    GitWorktreePrune,
    /// `git branch -d` / `-D` / `--delete`.
    GitBranchDelete,
    /// `git update-ref -d refs/heads/<branch>`.
    GitUpdateRefDelete,
    /// `git push <remote> --delete <branch>` or `:<branch>`.
    GitPushDelete,
    /// Claude Code built-in `ExitWorktree` (`action: "remove"`).
    HarnessWorktreeRemove,
    /// `gh pr close`.
    GhPrClose,
    /// `gh pr merge ... --delete-branch` (pre-tool guard).
    GhPrMergeDeleteBranch,
    /// `gh pr merge` (with or without `--delete-branch`, post-tool auto-close).
    GhPrMerge,
    /// `gh api -X DELETE repos/<o>/<r>/git/refs/heads/<branch>`.
    GhApiDeleteRef,
    /// `gh api -X PATCH repos/<o>/<r>/pulls/<n> -f state=closed`.
    GhApiPrClose,
    /// Codex `mcp__codex_apps__github_update_pull_request` (`state: "closed"`).
    McpPrClose,
    /// Inline Python/Node script deleting literal paths (`shutil.rmtree`, `Path.unlink`, `fs.rmSync`).
    ScriptDelete,
    /// Codex `apply_patch` deleting files (`*** Delete File:`).
    PatchDelete,
    /// User-defined `[[guard.custom-rules]]` match.
    Custom,
}

impl DeleteRule {
    /// Stable rule config key (`[guard.rules]`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DeleteRule::Rm => "rm",
            DeleteRule::Trash => "trash",
            DeleteRule::FindDelete => "find-delete",
            DeleteRule::GitWorktreeRemove => "git-worktree-remove",
            DeleteRule::GitWorktreePrune => "git-worktree-prune",
            DeleteRule::GitBranchDelete => "git-branch-delete",
            DeleteRule::GitUpdateRefDelete => "git-update-ref-delete",
            DeleteRule::GitPushDelete => "git-push-delete",
            DeleteRule::HarnessWorktreeRemove => "harness-worktree-remove",
            DeleteRule::GhPrClose => "gh-pr-close",
            DeleteRule::GhPrMergeDeleteBranch => "gh-pr-merge-delete-branch",
            DeleteRule::GhPrMerge => "gh-pr-merge",
            DeleteRule::GhApiDeleteRef => "gh-api-delete-ref",
            DeleteRule::GhApiPrClose => "gh-api-pr-close",
            DeleteRule::McpPrClose => "mcp-pr-close",
            DeleteRule::ScriptDelete => "script-delete",
            DeleteRule::PatchDelete => "patch-delete",
            DeleteRule::Custom => "custom",
        }
    }

    /// Full central registry ID (`guard.<config-key>`).
    #[must_use]
    pub const fn rule_id(self) -> &'static str {
        match self {
            DeleteRule::Rm => "guard.rm",
            DeleteRule::Trash => "guard.trash",
            DeleteRule::FindDelete => "guard.find-delete",
            DeleteRule::GitWorktreeRemove => "guard.git-worktree-remove",
            DeleteRule::GitWorktreePrune => "guard.git-worktree-prune",
            DeleteRule::GitBranchDelete => "guard.git-branch-delete",
            DeleteRule::GitUpdateRefDelete => "guard.git-update-ref-delete",
            DeleteRule::GitPushDelete => "guard.git-push-delete",
            DeleteRule::HarnessWorktreeRemove => "guard.harness-worktree-remove",
            DeleteRule::GhPrClose => "guard.gh-pr-close",
            DeleteRule::GhPrMergeDeleteBranch => "guard.gh-pr-merge-delete-branch",
            DeleteRule::GhPrMerge => "close.gh-pr-merge",
            DeleteRule::GhApiDeleteRef => "guard.gh-api-delete-ref",
            DeleteRule::GhApiPrClose => "guard.gh-api-pr-close",
            DeleteRule::McpPrClose => "guard.mcp-pr-close",
            DeleteRule::ScriptDelete => "guard.script-delete",
            DeleteRule::PatchDelete => "guard.patch-delete",
            DeleteRule::Custom => "guard.custom",
        }
    }

    /// Stable rule config key inside `[close.rules]`.
    #[must_use]
    pub const fn close_config_key(self) -> &'static str {
        match self {
            DeleteRule::GhPrMergeDeleteBranch | DeleteRule::GhPrMerge => "gh-pr-merge",
            other => other.as_str(),
        }
    }

    /// Full central registry ID inside the `close` family (`close.<config-key>`).
    #[must_use]
    pub const fn close_rule_id(self) -> &'static str {
        match self {
            DeleteRule::Rm => "close.rm",
            DeleteRule::Trash => "close.trash",
            DeleteRule::FindDelete => "close.find-delete",
            DeleteRule::GitWorktreeRemove => "close.git-worktree-remove",
            DeleteRule::GitWorktreePrune => "close.git-worktree-prune",
            DeleteRule::GitBranchDelete => "close.git-branch-delete",
            DeleteRule::GitUpdateRefDelete => "close.git-update-ref-delete",
            DeleteRule::GitPushDelete => "close.git-push-delete",
            DeleteRule::HarnessWorktreeRemove => "close.harness-worktree-remove",
            DeleteRule::GhPrClose => "close.gh-pr-close",
            DeleteRule::GhPrMergeDeleteBranch | DeleteRule::GhPrMerge => "close.gh-pr-merge",
            DeleteRule::GhApiDeleteRef => "close.gh-api-delete-ref",
            DeleteRule::GhApiPrClose => "close.gh-api-pr-close",
            DeleteRule::McpPrClose => "close.mcp-pr-close",
            DeleteRule::ScriptDelete => "close.script-delete",
            DeleteRule::PatchDelete => "close.patch-delete",
            DeleteRule::Custom => "close.custom",
        }
    }

    /// Permanent fixed Ruff-style code inside the `close` family (`X101`..`X305`).
    #[must_use]
    pub const fn close_code(self) -> &'static str {
        match self {
            DeleteRule::GitWorktreeRemove => "X101",
            DeleteRule::GitBranchDelete => "X102",
            DeleteRule::GitWorktreePrune => "X103",
            DeleteRule::GitPushDelete => "X104",
            DeleteRule::GitUpdateRefDelete => "X105",
            DeleteRule::HarnessWorktreeRemove => "X106",
            DeleteRule::GhPrClose => "X201",
            DeleteRule::GhPrMergeDeleteBranch | DeleteRule::GhPrMerge => "X202",
            DeleteRule::GhApiDeleteRef => "X203",
            DeleteRule::GhApiPrClose => "X204",
            DeleteRule::McpPrClose => "X205",
            DeleteRule::Rm => "X301",
            DeleteRule::Trash => "X302",
            DeleteRule::FindDelete => "X303",
            DeleteRule::ScriptDelete => "X304",
            DeleteRule::PatchDelete => "X305",
            DeleteRule::Custom => "UX000",
        }
    }
}

/// One destructive target parsed purely from a shell command line or tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteTarget {
    /// A filesystem path targeted by `rm`, `rmdir`, `unlink`, `trash`, `mv ... ~/.Trash`, `find ... -delete/-exec rm`, inline scripts, or `apply_patch`.
    Path {
        /// Lexically normalized path (absolute when `cwd` was known or the
        /// operand was absolute).
        path: PathBuf,
        /// Effective working directory when the command runs.
        cwd: Option<PathBuf>,
        /// Whether recursive deletion applies (`-r`/`-R`/`--recursive`, `trash`, `find -delete`, `shutil.rmtree`).
        recursive: bool,
        /// Which rule matched (`Rm`, `Trash`, `FindDelete`, `ScriptDelete`, or `PatchDelete`).
        rule: DeleteRule,
    },
    /// A linked worktree targeted by `git worktree remove <path>` or `ExitWorktree(remove)`.
    Worktree {
        /// Lexically normalized path (absolute when resolvable).
        path: PathBuf,
        /// Effective git working directory (after any `git -C`).
        cwd: Option<PathBuf>,
        /// Which worktree rule matched (`GitWorktreeRemove` or `HarnessWorktreeRemove`).
        rule: DeleteRule,
    },
    /// A `git worktree prune` targeting stale worktree metadata in a repo.
    WorktreePrune {
        /// Effective git repository directory (after any `git -C`).
        repo_dir: Option<PathBuf>,
    },
    /// A local branch targeted by `git branch -d/-D/--delete` or `git update-ref -d`.
    Branch {
        /// Full ref (`refs/heads/<name>`).
        ref_name: String,
        /// Branch name as written on the command line.
        short_name: String,
        /// Effective repository directory (after any `git -C`).
        repo_dir: Option<PathBuf>,
        /// Which branch rule matched (`GitBranchDelete` or `GitUpdateRefDelete`).
        rule: DeleteRule,
    },
    /// A remote branch targeted by `git push <remote> --delete <name>` or `:<name>`.
    RemoteBranch {
        /// Remote name (e.g. `origin`).
        remote: String,
        /// Full ref (`refs/heads/<name>`).
        ref_name: String,
        /// Short branch name as written on the command line.
        short_name: String,
        /// Effective repository directory (after any `git -C`).
        repo_dir: Option<PathBuf>,
    },
    /// A pull request targeted by `gh pr close`, `gh pr merge --delete-branch`, `gh api PATCH`, or MCP close.
    Pr {
        /// Canonical PR URL when a full URL was given.
        url: Option<String>,
        /// PR number when a full URL or bare integer (`42`, `#42`) was given.
        number: Option<u64>,
        /// Optional `-R`/`--repo` value (`owner/repo` or `host/owner/repo`).
        repo: Option<String>,
        /// Effective working directory when `gh` runs.
        cwd: Option<PathBuf>,
        /// Which PR rule matched (`GhPrClose`, `GhPrMergeDeleteBranch`, `GhApiPrClose`, or `McpPrClose`).
        rule: DeleteRule,
    },
    /// A remote branch ref targeted by `gh api -X DELETE repos/<owner>/<repo>/git/refs/heads/<branch>`.
    ApiRemoteRef {
        /// Optional `--hostname` value (defaults to `github.com` when `None`).
        hostname: Option<String>,
        /// Canonical lowercase `owner/repo` pair.
        owner_repo: String,
        /// Full ref (`refs/heads/<branch>`).
        ref_name: String,
        /// Effective working directory when `gh` runs.
        cwd: Option<PathBuf>,
    },
    /// A tracked/denied filesystem path matched by `[[guard.custom-rules]]` (`target = "tracked-path"`).
    CustomPath {
        /// Lexically normalized path.
        path: PathBuf,
        /// Effective working directory when the command runs.
        cwd: Option<PathBuf>,
        /// Whether recursive descendant matching applies.
        recursive: bool,
        /// User rule fixed code (`UG001`..`UG999`).
        rule_code: String,
        /// Full custom rule ID (`guard.custom.<name>`).
        rule_id: String,
        /// Config key inside `[guard.rules]` (`custom.<name>`).
        config_key: String,
    },
    /// A command matched unconditionally by `[[guard.custom-rules]]` (`target = "command"`).
    CustomCommand {
        /// User rule fixed code (`UG001`..`UG999`).
        rule_code: String,
        /// Full custom rule ID (`guard.custom.<name>`).
        rule_id: String,
        /// Config key inside `[guard.rules]` (`custom.<name>`).
        config_key: String,
        /// User-supplied reason text.
        reason: String,
        /// Matched static command tokens.
        argv: Vec<String>,
    },
    /// A tracked object target matched by `[[close.custom-rules]]`.
    CustomClose {
        /// Target `brot` object type (`file`, `directory`, `worktree`, `branch`, `pr`, `cloud`, `custom`).
        object_type: String,
        /// Optional subtype (for `custom`).
        subtype: Option<String>,
        /// Extracted raw locator string.
        locator: String,
        /// Effective working directory when the command ran.
        cwd: Option<PathBuf>,
        /// Whether recursive descendant matching applies (for `file`/`directory`).
        recursive: bool,
        /// User rule fixed code (`UX001`..`UX999`).
        rule_code: String,
        /// Full custom rule ID (`close.custom.<name>`).
        rule_id: String,
        /// Config key inside `[close.rules]` (`custom.<name>`).
        config_key: String,
    },
}

impl DeleteTarget {
    /// The guard or close rule that produced this target.
    #[must_use]
    pub const fn rule(&self) -> DeleteRule {
        match self {
            DeleteTarget::Path { rule, .. }
            | DeleteTarget::Worktree { rule, .. }
            | DeleteTarget::Branch { rule, .. }
            | DeleteTarget::Pr { rule, .. } => *rule,
            DeleteTarget::WorktreePrune { .. } => DeleteRule::GitWorktreePrune,
            DeleteTarget::RemoteBranch { .. } => DeleteRule::GitPushDelete,
            DeleteTarget::ApiRemoteRef { .. } => DeleteRule::GhApiDeleteRef,
            DeleteTarget::CustomPath { .. }
            | DeleteTarget::CustomCommand { .. }
            | DeleteTarget::CustomClose { .. } => DeleteRule::Custom,
        }
    }
}

/// Inputs for [`recognize_deletes`].
#[derive(Debug, Clone, Copy)]
pub struct DeleteCall<'a> {
    /// The shell command line about to run.
    pub command: &'a str,
    /// The starting working directory, if known and absolute.
    pub cwd: Option<&'a Path>,
    /// The user's home directory, for `~` expansion and bare `cd`.
    pub home: Option<&'a Path>,
    /// Whether `GIT_DIR` or a sibling git-redirecting variable is inherited.
    pub git_env: bool,
}

/// Maximum literal items unrolled in a static `for var in ...; do ...; done` loop.
const MAX_FOR_LOOP_ITEMS: usize = 32;

/// Recognize raw destructive targets in a shell command line (P24). Pure:
/// does no filesystem, git, or network I/O.
#[must_use]
pub fn recognize_deletes(call: &DeleteCall<'_>) -> Vec<DeleteTarget> {
    recognize_deletes_with_vars(call, true)
}

/// Recognize raw destructive targets with explicit control over `P105`
/// (`parse.static-var-assign`) literal variable & static `for`-loop propagation.
#[must_use]
pub fn recognize_deletes_with_vars(call: &DeleteCall<'_>, enable_vars: bool) -> Vec<DeleteTarget> {
    recognize_deletes_internal(call, enable_vars, &[], &[], false)
}

/// Recognize raw destructive targets honoring `[recognize.parse].static-var-assign`
/// and user-defined `[[guard.custom-rules]]`.
#[must_use]
pub fn recognize_deletes_with_config(call: &DeleteCall<'_>, config: &Config) -> Vec<DeleteTarget> {
    recognize_deletes_internal(
        call,
        config.recognize.parse.static_var_assign,
        &config.guard.custom_rules,
        &[],
        false,
    )
}

/// Recognize post-tool close/delete/merge targets honoring `[recognize.parse].static-var-assign`
/// and user-defined `[[close.custom-rules]]` (including plain `gh pr merge` without
/// `--delete-branch`). Pure: zero I/O or network calls.
#[must_use]
pub fn recognize_closes_with_config(call: &DeleteCall<'_>, config: &Config) -> Vec<DeleteTarget> {
    recognize_deletes_internal(
        call,
        config.recognize.parse.static_var_assign,
        &[],
        &config.close.custom_rules,
        true,
    )
}

fn recognize_deletes_internal(
    call: &DeleteCall<'_>,
    enable_vars: bool,
    custom_rules: &[CustomGuardRule],
    custom_close_rules: &[CustomCloseRule],
    include_plain_pr_merge: bool,
) -> Vec<DeleteTarget> {
    let mut out = Vec::new();
    let mut st = DeleteState {
        cwd: call.cwd.filter(|p| p.is_absolute()).map(Path::to_path_buf),
        home: call.home.filter(|p| p.is_absolute()),
        git_env: call.git_env,
        gh_env: GhEnv::default(),
        vars: BTreeMap::new(),
        enable_vars,
        custom_rules,
        custom_close_rules,
        include_plain_pr_merge,
        parent_certain: true,
        budget: MAX_SIMPLE_COMMANDS,
    };
    st.scan_script(call.command, 0, &mut out);
    out
}

/// Static tracking of `GH_REPO` and `GH_HOST` environment overrides.
///
/// `None` = unset, `Some(Some(val))` = literal non-empty value,
/// `Some(None)` = dynamic/unresolvable override (forbids guessing `origin` / `github.com`).
/// `*_exported` records when an unconditional `export` in this script is known
/// to have marked the variable exported, so subsequent bare assignments
/// (`GH_REPO=team/other`) update the exported value instead of losing certainty.
#[derive(Debug, Clone, Default)]
struct GhEnv {
    repo: Option<Option<String>>,
    host: Option<Option<String>>,
    repo_exported: bool,
    host_exported: bool,
}

impl GhEnv {
    fn apply_assignment(
        &mut self,
        w: &Word,
        vars: &BTreeMap<String, String>,
        home: Option<&Path>,
        enable_vars: bool,
    ) {
        match w.assigns.as_deref() {
            Some("GH_REPO") => {
                self.repo = match w.resolve_assignment_value(vars, home, enable_vars) {
                    Some(v) if v.is_empty() => None,
                    Some(v) => Some(Some(v)),
                    None => Some(None),
                };
            }
            Some("GH_HOST") => {
                self.host = match w.resolve_assignment_value(vars, home, enable_vars) {
                    Some(v) if v.is_empty() => None,
                    Some(v) => Some(Some(v.to_ascii_lowercase())),
                    None => Some(None),
                };
            }
            _ => {}
        }
    }
}

struct DeleteState<'a> {
    cwd: Option<PathBuf>,
    home: Option<&'a Path>,
    git_env: bool,
    gh_env: GhEnv,
    vars: BTreeMap<String, String>,
    enable_vars: bool,
    custom_rules: &'a [CustomGuardRule],
    custom_close_rules: &'a [CustomCloseRule],
    include_plain_pr_merge: bool,
    /// False inside subshells, loops, conditionals, or masked shell control flow
    /// where overall exit 0 does not prove an unverified remote/custom close ran.
    parent_certain: bool,
    budget: usize,
}

/// Whether `target` requires shell-exit certainty because Phase 1 cannot verify
/// its removal locally on disk/git without network calls.
fn target_is_unverified_remote(target: &DeleteTarget) -> bool {
    match target {
        DeleteTarget::RemoteBranch { .. }
        | DeleteTarget::Pr { .. }
        | DeleteTarget::ApiRemoteRef { .. } => true,
        DeleteTarget::CustomClose { object_type, .. } => !matches!(
            object_type.as_str(),
            "file" | "directory" | "worktree" | "branch"
        ),
        DeleteTarget::Path { .. }
        | DeleteTarget::Worktree { .. }
        | DeleteTarget::WorktreePrune { .. }
        | DeleteTarget::Branch { .. }
        | DeleteTarget::CustomPath { .. }
        | DeleteTarget::CustomCommand { .. } => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListStatus {
    Fresh,
    KnownTrue,
    KnownFalse,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecStatus {
    Always,
    Never,
    Maybe,
}

/// Static exit outcome of a simple command (`true`/`:` vs `false`), returning
/// `None` for commands whose exit code depends on runtime state or prefix
/// negation/conditionals.
fn static_simple_outcome(cmd: &SimpleCommand) -> Option<bool> {
    if cmd.opaque {
        return None;
    }
    let first = cmd.words.first()?;
    if first.quoted {
        return None;
    }
    match first.text.as_str() {
        "true" | ":" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// True when `cmd` is a top-level unquoted `exit` or `return` that terminates
/// the current shell when executed (not running in a pipeline or background).
fn is_shell_terminator(cmd: &SimpleCommand, op: Option<Op>) -> bool {
    if cmd.opaque || matches!(op, Some(Op::Pipe | Op::Background)) {
        return false;
    }
    cmd.words
        .first()
        .is_some_and(|w| !w.quoted && matches!(w.text.as_str(), "exit" | "return"))
}

/// True when overall shell exit code 0 guarantees `commands[idx]` executed and
/// exited 0 (neither skipped by `||`/conditionals/`false &&`/`exit` nor masked by
/// trailing `||`, non-final `;`, `|`, `&`, or leading `!`).
fn command_certain_on_zero_exit(
    commands: &[(SimpleCommand, Option<Op>)],
    idx: usize,
    in_conditional: bool,
    exec_status: ExecStatus,
) -> bool {
    if in_conditional || exec_status == ExecStatus::Never {
        return false;
    }
    let (cmd, _) = &commands[idx];
    if cmd.opaque {
        return false;
    }
    // Leading `!` negates exit code; conditional prefixes mean execution isn't unconditional.
    for w in &cmd.words {
        if w.quoted {
            break;
        }
        if matches!(
            w.text.as_str(),
            "!" | "if" | "elif" | "then" | "else" | "while" | "until" | "case"
        ) {
            return false;
        }
        if !PREFIX_KEYWORDS.contains(&w.text.as_str()) {
            break;
        }
    }
    // Preceded by `||` means this segment was skipped if the LHS succeeded,
    // unless static AND/OR tracking already proved `exec_status == Always`.
    if exec_status != ExecStatus::Always && idx > 0 && commands[idx - 1].1 == Some(Op::Or) {
        return false;
    }
    // Any earlier `exit` or `return` command is a reachability boundary.
    for (prev, _) in &commands[..idx] {
        if let Some(first) = prev.words.first()
            && !first.quoted
            && matches!(first.text.as_str(), "exit" | "return")
        {
            return false;
        }
    }
    // Any trailing `||`, `|`, `&`, or non-final `;` at or after `idx` means
    // overall exit 0 does not prove `commands[idx]` ran and exited 0. A terminal
    // `;` or newline on the final command (`pos + 1 == commands.len()`) has no
    // subsequent command to mask its exit status.
    for (offset, (_, trailing)) in commands[idx..].iter().enumerate() {
        let pos = idx + offset;
        match trailing {
            Some(Op::Or | Op::Pipe | Op::Background) => return false,
            Some(Op::Seq) if pos + 1 < commands.len() => return false,
            _ => {}
        }
    }
    true
}

impl DeleteState<'_> {
    fn scan_script(&mut self, input: &str, depth: usize, out: &mut Vec<DeleteTarget>) {
        if depth > MAX_DEPTH || input.len() > MAX_COMMAND_BYTES || self.budget == 0 {
            return;
        }
        let Some(script) = lex::scan(input) else {
            return;
        };
        if script.commands.len() > MAX_SIMPLE_COMMANDS {
            return;
        }
        self.scan_commands(&script.commands, depth, out);
    }

    fn scan_commands(
        &mut self,
        commands: &[(SimpleCommand, Option<Op>)],
        depth: usize,
        out: &mut Vec<DeleteTarget>,
    ) {
        let mut i = 0;
        let mut cond_depth = 0usize;
        let mut list_status = ListStatus::Fresh;
        let mut terminated = false;
        while i < commands.len() {
            if self.budget == 0 {
                break;
            }
            // Bounded static `for <var> in <lit1> <lit2> ...; do <body>; done` unrolling.
            if !terminated
                && self.enable_vars
                && depth < MAX_DEPTH
                && let Some((var_name, items, body_end)) = self.match_static_for_loop(commands, i)
            {
                let saved = self.vars.get(&var_name).cloned();
                let saved_certain = self.parent_certain;
                self.parent_certain = false;
                for item in items {
                    if self.budget == 0 {
                        break;
                    }
                    if self.vars.len() < MAX_STATIC_VARS || self.vars.contains_key(&var_name) {
                        self.vars.insert(var_name.clone(), item);
                    }
                    self.scan_commands(&commands[i + 1..body_end], depth + 1, out);
                }
                self.parent_certain = saved_certain;
                match saved {
                    Some(v) => {
                        self.vars.insert(var_name, v);
                    }
                    None => {
                        self.vars.remove(&var_name);
                    }
                }
                list_status = ListStatus::Fresh;
                i = body_end + 1;
                continue;
            }
            self.budget -= 1;
            let (cmd, op) = &commands[i];
            let prev_cond_depth = cond_depth;
            if !cmd.opaque
                && let Some(first) = cmd.words.first()
                && !first.quoted
            {
                match first.text.as_str() {
                    "if" | "while" | "until" | "case" => cond_depth += 1,
                    "fi" | "done" | "esac" => cond_depth = cond_depth.saturating_sub(1),
                    _ => {}
                }
            }
            let prev_op = if i == 0 { None } else { commands[i - 1].1 };
            let exec_status = if cond_depth > 0 || prev_cond_depth > 0 {
                ExecStatus::Maybe
            } else if terminated {
                ExecStatus::Never
            } else {
                match prev_op {
                    None | Some(Op::Seq | Op::Background) => ExecStatus::Always,
                    Some(Op::Pipe) => ExecStatus::Maybe,
                    Some(Op::And) => match list_status {
                        ListStatus::KnownTrue => ExecStatus::Always,
                        ListStatus::KnownFalse => ExecStatus::Never,
                        ListStatus::Fresh | ListStatus::Unknown => ExecStatus::Maybe,
                    },
                    Some(Op::Or) => match list_status {
                        ListStatus::KnownFalse => ExecStatus::Always,
                        ListStatus::KnownTrue => ExecStatus::Never,
                        ListStatus::Fresh | ListStatus::Unknown => ExecStatus::Maybe,
                    },
                }
            };
            // Advance AND/OR list status for the next command in POSIX left-to-right order.
            if cond_depth > 0 || prev_cond_depth > 0 {
                list_status = ListStatus::Unknown;
            } else {
                if exec_status == ExecStatus::Always && is_shell_terminator(cmd, *op) {
                    terminated = true;
                }
                match op {
                    None | Some(Op::Seq | Op::Background) => {
                        list_status = ListStatus::Fresh;
                    }
                    Some(Op::Pipe) => {
                        list_status = ListStatus::Unknown;
                    }
                    Some(Op::And | Op::Or) => {
                        if exec_status != ExecStatus::Never {
                            let outcome = if is_shell_terminator(cmd, *op) {
                                Some(false)
                            } else {
                                static_simple_outcome(cmd)
                            };
                            list_status = match (exec_status, prev_op, outcome) {
                                (ExecStatus::Always, _, Some(true)) => ListStatus::KnownTrue,
                                (ExecStatus::Always, _, Some(false)) => ListStatus::KnownFalse,
                                (ExecStatus::Maybe, Some(Op::And), Some(false)) => {
                                    ListStatus::KnownFalse
                                }
                                (ExecStatus::Maybe, Some(Op::Or), Some(true)) => {
                                    ListStatus::KnownTrue
                                }
                                _ => ListStatus::Unknown,
                            };
                        }
                    }
                }
            }
            let certain = self.parent_certain
                && command_certain_on_zero_exit(commands, i, cond_depth > 0, exec_status);
            let statically_skipped = cond_depth == 0 && exec_status == ExecStatus::Never;
            if statically_skipped {
                if self.include_plain_pr_merge {
                    // Command is statically unreachable (`true ||`, `false &&`,
                    // or after an unconditional `exit`/`return`): skip BEFORE
                    // `scan_command` so its `export`/`cd`/assignments never leak
                    // into subsequent commands (MA04).
                    i += 1;
                    continue;
                }
                // In guard mode (`PreToolUse`), scan into an isolated child
                // state so destructive targets inside the skipped branch can
                // still be inspected without leaking `export`/`cd`/assignments
                // into subsequent commands (MA04).
                let mut child = DeleteState {
                    cwd: self.cwd.clone(),
                    home: self.home,
                    git_env: self.git_env,
                    gh_env: self.gh_env.clone(),
                    vars: self.vars.clone(),
                    enable_vars: self.enable_vars,
                    custom_rules: self.custom_rules,
                    custom_close_rules: self.custom_close_rules,
                    include_plain_pr_merge: self.include_plain_pr_merge,
                    parent_certain: false,
                    budget: self.budget,
                };
                child.scan_command(cmd, *op, false, depth, out);
                self.budget = child.budget;
                i += 1;
                continue;
            }
            let state_certain = self.parent_certain
                && cond_depth == 0
                && !matches!(op, Some(Op::Pipe | Op::Background))
                && !cmd
                    .words
                    .iter()
                    .take_while(|w| !w.quoted && PREFIX_KEYWORDS.contains(&w.text.as_str()))
                    .any(|w| {
                        matches!(
                            w.text.as_str(),
                            "if" | "elif" | "then" | "else" | "while" | "until" | "case"
                        )
                    })
                && (exec_status == ExecStatus::Always
                    || (prev_op == Some(Op::And)
                        && command_certain_on_zero_exit(commands, i, false, exec_status)));
            let before = out.len();
            self.scan_command(cmd, *op, state_certain, depth, out);
            if self.include_plain_pr_merge && !certain {
                // Keep only local targets (Phase 1 verifies them absent on disk/git);
                // drop unverified remote/custom targets whose execution wasn't guaranteed.
                let mut keep = out.split_off(before);
                keep.retain(|t| !target_is_unverified_remote(t));
                out.extend(keep);
            }
            i += 1;
        }
    }

    fn match_static_for_loop(
        &self,
        commands: &[(SimpleCommand, Option<Op>)],
        start: usize,
    ) -> Option<(String, Vec<String>, usize)> {
        let (hdr, _) = commands.get(start)?;
        if hdr.opaque || hdr.words.len() < 4 {
            return None;
        }
        let w0 = &hdr.words[0];
        if w0.quoted || w0.text != "for" {
            return None;
        }
        let var_word = &hdr.words[1];
        if var_word.quoted
            || var_word.unresolvable
            || !is_ident(&var_word.text)
            || hdr.words[2].quoted
            || hdr.words[2].text != "in"
        {
            return None;
        }
        let mut items = Vec::new();
        for w in &hdr.words[3..] {
            if items.len() >= MAX_FOR_LOOP_ITEMS {
                return None;
            }
            items.push(self.resolve(w, &self.vars)?);
        }
        if items.is_empty() {
            return None;
        }
        // Find matching `done`.
        let mut nesting = 1usize;
        let mut j = start + 1;
        while j < commands.len() {
            let (c, _) = &commands[j];
            if !c.opaque
                && let Some(first) = c.words.first()
                && !first.quoted
            {
                match first.text.as_str() {
                    "for" | "while" | "until" => nesting += 1,
                    "done" => {
                        nesting -= 1;
                        if nesting == 0 {
                            return Some((var_word.text.clone(), items, j));
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        None
    }

    fn record_var(&mut self, w: &Word) {
        let Some(name) = w.assigns.as_deref() else {
            return;
        };
        if !self.enable_vars {
            return;
        }
        if let Some(val) = w.resolve_assignment_value(&self.vars, self.home, true) {
            if self.vars.len() < MAX_STATIC_VARS || self.vars.contains_key(name) {
                self.vars.insert(name.to_owned(), val);
            }
        } else {
            self.vars.remove(name);
        }
    }

    fn scan_command(
        &mut self,
        cmd: &SimpleCommand,
        op: Option<Op>,
        state_certain: bool,
        depth: usize,
        out: &mut Vec<DeleteTarget>,
    ) {
        if cmd.opaque {
            for sub in &cmd.subshells {
                let mut child = DeleteState {
                    cwd: self.cwd.clone(),
                    home: self.home,
                    git_env: self.git_env,
                    gh_env: self.gh_env.clone(),
                    vars: self.vars.clone(),
                    enable_vars: self.enable_vars,
                    custom_rules: self.custom_rules,
                    custom_close_rules: self.custom_close_rules,
                    include_plain_pr_merge: self.include_plain_pr_merge,
                    parent_certain: false,
                    budget: self.budget,
                };
                child.scan_script(sub, depth + 1, out);
                self.budget = child.budget;
            }
            return;
        }
        let mut idx = 0;
        let words = &cmd.words;
        // Strip leading unquoted compound keywords (`if`, `then`, `{`, `!`, `time`, `do`, …).
        while let Some(w) = words.get(idx) {
            if !w.quoted && PREFIX_KEYWORDS.contains(&w.text.as_str()) {
                let is_time = w.text == "time";
                idx += 1;
                if is_time && words.get(idx).is_some_and(|n| !n.quoted && n.text == "-p") {
                    idx += 1;
                }
                continue;
            }
            break;
        }
        if let Some(w) = words.get(idx)
            && !w.quoted
            && CLOSING_KEYWORDS.contains(&w.text.as_str())
        {
            return;
        }
        // Strip leading `NAME=value` assignments.
        let mut assigned_git_env = false;
        let mut local_gh_env = self.gh_env.clone();
        let mut cmd_vars = self.vars.clone();
        let assign_start = idx;
        while let Some(w) = words.get(idx) {
            let Some(name) = w.assigns.as_deref() else {
                break;
            };
            assigned_git_env |= GIT_ENV.contains(&name);
            local_gh_env.apply_assignment(w, &cmd_vars, self.home, self.enable_vars);
            if self.enable_vars {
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
        if idx >= words.len() {
            // Assignments only: persist across subsequent commands.
            // A bare `GH_REPO=x;` (without `export`) updates the exported value
            // when an earlier unconditional `export` marked it exported; when
            // export status is unknown (or this assignment is conditional),
            // mark it `Some(None)` conservatively rather than assuming either
            // `x` or `origin` (MA04, m1).
            if !matches!(op, Some(Op::Pipe | Op::Background)) {
                self.git_env |= assigned_git_env;
                for w in &words[assign_start..] {
                    match w.assigns.as_deref() {
                        Some("GH_REPO") => {
                            if state_certain && self.gh_env.repo_exported {
                                self.gh_env.apply_assignment(
                                    w,
                                    &self.vars,
                                    self.home,
                                    self.enable_vars,
                                );
                            } else {
                                self.gh_env.repo = Some(None);
                            }
                        }
                        Some("GH_HOST") => {
                            if state_certain && self.gh_env.host_exported {
                                self.gh_env.apply_assignment(
                                    w,
                                    &self.vars,
                                    self.home,
                                    self.enable_vars,
                                );
                            } else {
                                self.gh_env.host = Some(None);
                            }
                        }
                        _ => {}
                    }
                    if self.enable_vars {
                        if state_certain {
                            self.record_var(w);
                        } else if let Some(name) = w.assigns.as_deref() {
                            self.vars.remove(name);
                        }
                    }
                }
            }
            return;
        }
        let mut local_cwd = self.cwd.clone();
        let mut local_git_env = self.git_env || assigned_git_env;
        // Strip transparent wrappers (`sudo`, `env`, `command`, `nohup`, `nice`, `exec`, `builtin`, `timeout`).
        loop {
            let Some(w) = words.get(idx) else {
                return;
            };
            let Some(raw_name) = self.resolve(w, &cmd_vars) else {
                return;
            };
            let base = basename(&raw_name);
            match base {
                "command" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w, &cmd_vars)) {
                        match a.as_str() {
                            "-v" | "-V" => return, // query only, does not execute
                            "-p" => idx += 1,
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ if a.starts_with('-') => idx += 1,
                            _ => break,
                        }
                    }
                }
                "builtin" | "nohup" => {
                    idx += 1;
                    if words
                        .get(idx)
                        .and_then(|w| self.resolve(w, &cmd_vars))
                        .as_deref()
                        == Some("--")
                    {
                        idx += 1;
                    }
                }
                "exec" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w, &cmd_vars)) {
                        match a.as_str() {
                            "-c" | "-l" | "-cl" | "-lc" => idx += 1,
                            "-a" => idx += 2,
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                "env" => {
                    idx += 1;
                    // Phase 1: parse `env` options up to `--` or the first
                    // non-option (including `NAME=VALUE` assignments).
                    while let Some(w) = words.get(idx) {
                        if w.assigns.is_some() {
                            break;
                        }
                        let Some(a) = self.resolve(w, &cmd_vars) else {
                            return;
                        };
                        match a.as_str() {
                            "-i" | "-" | "--ignore-environment" => {
                                local_gh_env = GhEnv::default();
                                idx += 1;
                            }
                            "-0" | "--null" | "-v" | "--debug" => idx += 1,
                            "-u" | "--unset" => {
                                if let Some(var) =
                                    words.get(idx + 1).and_then(|w| self.resolve(w, &cmd_vars))
                                {
                                    match var.as_str() {
                                        "GH_REPO" => {
                                            local_gh_env.repo = None;
                                            local_gh_env.repo_exported = false;
                                        }
                                        "GH_HOST" => {
                                            local_gh_env.host = None;
                                            local_gh_env.host_exported = false;
                                        }
                                        _ => {}
                                    }
                                }
                                idx += 2;
                            }
                            "-C" | "--chdir" => {
                                let target =
                                    words.get(idx + 1).and_then(|w| self.resolve(w, &cmd_vars));
                                local_cwd = target
                                    .as_deref()
                                    .and_then(|p| resolve_path(local_cwd.as_deref(), p));
                                idx += 2;
                            }
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ if a.starts_with("--unset=") => {
                                match &a["--unset=".len()..] {
                                    "GH_REPO" => {
                                        local_gh_env.repo = None;
                                        local_gh_env.repo_exported = false;
                                    }
                                    "GH_HOST" => {
                                        local_gh_env.host = None;
                                        local_gh_env.host_exported = false;
                                    }
                                    _ => {}
                                }
                                idx += 1;
                            }
                            _ if a.starts_with("--chdir=") => {
                                let p = &a["--chdir=".len()..];
                                local_cwd = resolve_path(local_cwd.as_deref(), p);
                                idx += 1;
                            }
                            "-S" | "--split-string" => return,
                            _ if a.starts_with('-') => idx += 1,
                            _ => break,
                        }
                    }
                    // Phase 2: consume `NAME=VALUE` assignments (valid both
                    // directly after options and after `--`).
                    while let Some(w) = words.get(idx) {
                        let Some(name) = w.assigns.as_deref() else {
                            break;
                        };
                        local_git_env |= GIT_ENV.contains(&name);
                        local_gh_env.apply_assignment(w, &cmd_vars, self.home, self.enable_vars);
                        idx += 1;
                    }
                }
                "nice" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w, &cmd_vars)) {
                        match a.as_str() {
                            "-n" | "--adjustment" => idx += 2,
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
                    while let Some(w) = words.get(idx) {
                        if let Some(name) = w.assigns.as_deref() {
                            local_git_env |= GIT_ENV.contains(&name);
                            local_gh_env.apply_assignment(
                                w,
                                &cmd_vars,
                                self.home,
                                self.enable_vars,
                            );
                            idx += 1;
                            continue;
                        }
                        let Some(a) = self.resolve(w, &cmd_vars) else {
                            return;
                        };
                        match a.as_str() {
                            "-u" | "-g" | "-p" | "-C" | "-h" | "-r" | "-t" | "-D" | "-U" => {
                                idx += 2;
                            }
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ if a.starts_with('-') => idx += 1,
                            _ => break,
                        }
                    }
                }
                "timeout" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w, &cmd_vars)) {
                        match a.as_str() {
                            "-k" | "--kill-after" | "-s" | "--signal" => idx += 2,
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ if a.starts_with('-') => idx += 1,
                            _ => break,
                        }
                    }
                    // Skip the duration positional argument.
                    idx += 1;
                }
                _ => break,
            }
        }

        let Some(cmd_word) = words.get(idx) else {
            return;
        };
        let Some(cmd_name) = self.resolve(cmd_word, &cmd_vars) else {
            return;
        };
        let args: Vec<Option<String>> = words[idx + 1..]
            .iter()
            .map(|w| self.resolve(w, &cmd_vars))
            .collect();
        let name = basename(&cmd_name);
        match name {
            "cd" | "pushd" => {
                let next = self.apply_cd(local_cwd.clone(), name, &args);
                if matches!(op, Some(Op::And | Op::Seq) | None) {
                    self.cwd = next;
                } else {
                    self.cwd = None;
                }
            }
            "export" => {
                if !matches!(op, Some(Op::Pipe | Op::Background)) {
                    self.git_env |= words[idx + 1..]
                        .iter()
                        .filter_map(|w| w.assigns.as_deref())
                        .any(|n| GIT_ENV.contains(&n));
                    for w in &words[idx + 1..] {
                        if let Some(name) = w.assigns.as_deref() {
                            if state_certain {
                                self.gh_env.apply_assignment(
                                    w,
                                    &self.vars,
                                    self.home,
                                    self.enable_vars,
                                );
                                match name {
                                    "GH_REPO" => self.gh_env.repo_exported = true,
                                    "GH_HOST" => self.gh_env.host_exported = true,
                                    _ => {}
                                }
                                if self.enable_vars {
                                    self.record_var(w);
                                }
                            } else {
                                match name {
                                    "GH_REPO" => {
                                        self.gh_env.repo = Some(None);
                                        self.gh_env.repo_exported = false;
                                    }
                                    "GH_HOST" => {
                                        self.gh_env.host = Some(None);
                                        self.gh_env.host_exported = false;
                                    }
                                    _ => {}
                                }
                                if self.enable_vars {
                                    self.vars.remove(name);
                                }
                            }
                        } else {
                            match self.resolve(w, &cmd_vars).as_deref() {
                                Some("GH_REPO") => {
                                    if state_certain {
                                        self.gh_env.repo_exported = true;
                                        if let Some(val) = self.vars.get("GH_REPO") {
                                            self.gh_env.repo = if val.is_empty() {
                                                None
                                            } else {
                                                Some(Some(val.clone()))
                                            };
                                        } else {
                                            self.gh_env.repo = Some(None);
                                        }
                                    } else {
                                        self.gh_env.repo = Some(None);
                                        self.gh_env.repo_exported = false;
                                    }
                                }
                                Some("GH_HOST") => {
                                    if state_certain {
                                        self.gh_env.host_exported = true;
                                        if let Some(val) = self.vars.get("GH_HOST") {
                                            self.gh_env.host = if val.is_empty() {
                                                None
                                            } else {
                                                Some(Some(val.to_ascii_lowercase()))
                                            };
                                        } else {
                                            self.gh_env.host = Some(None);
                                        }
                                    } else {
                                        self.gh_env.host = Some(None);
                                        self.gh_env.host_exported = false;
                                    }
                                }
                                Some(_) => {}
                                None => {
                                    self.gh_env.repo = Some(None);
                                    self.gh_env.host = Some(None);
                                    self.gh_env.repo_exported = false;
                                    self.gh_env.host_exported = false;
                                }
                            }
                        }
                    }
                }
            }
            "unset" => {
                if !matches!(op, Some(Op::Pipe | Op::Background)) {
                    let mut unset_funcs = false;
                    let mut unset_vars = false;
                    let mut invalid_option = false;
                    let mut operand_start = 0usize;
                    let mut has_dynamic = false;
                    while let Some(arg) = args.get(operand_start) {
                        match arg.as_deref() {
                            Some("--") => {
                                operand_start += 1;
                                break;
                            }
                            Some(flag) if flag.starts_with('-') && flag.len() > 1 => {
                                for ch in flag[1..].chars() {
                                    match ch {
                                        'f' => unset_funcs = true,
                                        'v' | 'n' => unset_vars = true,
                                        _ => invalid_option = true,
                                    }
                                }
                                operand_start += 1;
                            }
                            Some(_) => break,
                            None => {
                                has_dynamic = true;
                                operand_start += 1;
                                break;
                            }
                        }
                    }
                    // Function-only `unset -f` (or conflicting `-f -v` / unknown
                    // option error) never unsets exported environment variables.
                    if !invalid_option && !(unset_funcs && unset_vars) && !unset_funcs {
                        for arg in &args[operand_start..] {
                            match arg.as_deref() {
                                Some("GH_REPO") => {
                                    self.gh_env.repo = if state_certain && !has_dynamic {
                                        None
                                    } else {
                                        Some(None)
                                    };
                                    self.gh_env.repo_exported = false;
                                    self.vars.remove("GH_REPO");
                                }
                                Some("GH_HOST") => {
                                    self.gh_env.host = if state_certain && !has_dynamic {
                                        None
                                    } else {
                                        Some(None)
                                    };
                                    self.gh_env.host_exported = false;
                                    self.vars.remove("GH_HOST");
                                }
                                Some(other) => {
                                    self.vars.remove(other);
                                }
                                None => {
                                    has_dynamic = true;
                                }
                            }
                        }
                        if has_dynamic {
                            if self.gh_env.repo.is_some() || self.gh_env.repo_exported {
                                self.gh_env.repo = Some(None);
                                self.gh_env.repo_exported = false;
                            }
                            if self.gh_env.host.is_some() || self.gh_env.host_exported {
                                self.gh_env.host = Some(None);
                                self.gh_env.host_exported = false;
                            }
                            self.vars.clear();
                        }
                    }
                }
            }
            n if MOVES_CWD.contains(&n) => {
                self.cwd = None;
            }
            "sh" | "bash" | "zsh" | "dash" => {
                if let Some(script_arg) = shell_c_script(&args) {
                    let mut child = DeleteState {
                        cwd: local_cwd.clone(),
                        home: self.home,
                        git_env: local_git_env,
                        gh_env: local_gh_env.clone(),
                        vars: cmd_vars,
                        enable_vars: self.enable_vars,
                        custom_rules: self.custom_rules,
                        custom_close_rules: self.custom_close_rules,
                        include_plain_pr_merge: self.include_plain_pr_merge,
                        parent_certain: self.parent_certain,
                        budget: self.budget,
                    };
                    child.scan_script(script_arg, depth + 1, out);
                    self.budget = child.budget;
                }
            }
            "rm" => parse_rm(&args, local_cwd.as_deref(), true, out),
            "rmdir" | "unlink" => parse_rm(&args, local_cwd.as_deref(), false, out),
            "trash" => parse_trash(&args, local_cwd.as_deref(), out),
            "mv" => parse_mv_to_trash(&args, local_cwd.as_deref(), self.home, out),
            "find" => parse_find_delete(&args, local_cwd.as_deref(), out),
            "git" => parse_git(&args, local_cwd.as_deref(), local_git_env, out),
            "gh" => parse_gh(
                &args,
                &words[idx + 1..],
                &local_gh_env,
                local_cwd.as_deref(),
                self.include_plain_pr_merge,
                out,
            ),
            n if is_python_bin(n) => {
                parse_python_delete(&args, &cmd.heredoc_bodies, local_cwd.as_deref(), out);
            }
            "node" | "nodejs" => {
                parse_node_delete(&args, &cmd.heredoc_bodies, local_cwd.as_deref(), out);
            }
            _ => {}
        }

        // Evaluate user-defined `[[guard.custom-rules]]` or `[[close.custom-rules]]`
        // after stripping wrappers and expanding `P105` static variables.
        if !self.custom_rules.is_empty() || !self.custom_close_rules.is_empty() {
            let mut full_argv: Vec<Option<String>> = Vec::with_capacity(args.len() + 1);
            full_argv.push(Some(cmd_name));
            full_argv.extend(args);
            for rule in self.custom_rules {
                if !custom::matches_argv(
                    &full_argv,
                    &rule.argv_prefix,
                    &rule.require_any_flag,
                    &rule.exclude_any_flag,
                    true,
                ) {
                    continue;
                }
                match rule.target {
                    CustomGuardTarget::Command => {
                        let resolved: Vec<String> = full_argv.iter().flatten().cloned().collect();
                        out.push(DeleteTarget::CustomCommand {
                            rule_code: rule.code.clone(),
                            rule_id: rule.id.clone(),
                            config_key: rule.config_key.clone(),
                            reason: rule.reason.clone(),
                            argv: resolved,
                        });
                    }
                    CustomGuardTarget::TrackedPath => {
                        let rest = &full_argv[rule.argv_prefix.len()..];
                        for raw in custom::extract_operands(rest) {
                            if let Some(path) = resolve_path(local_cwd.as_deref(), &raw) {
                                out.push(DeleteTarget::CustomPath {
                                    path,
                                    cwd: local_cwd.clone(),
                                    recursive: rule.recursive,
                                    rule_code: rule.code.clone(),
                                    rule_id: rule.id.clone(),
                                    config_key: rule.config_key.clone(),
                                });
                            }
                        }
                    }
                }
            }
            for rule in self.custom_close_rules {
                if !custom::matches_argv(
                    &full_argv,
                    &rule.argv_prefix,
                    &rule.require_any_flag,
                    &rule.exclude_any_flag,
                    true,
                ) {
                    continue;
                }
                let rest = &full_argv[rule.argv_prefix.len()..];
                if let Some(locator) =
                    custom::extract_locator(&rule.locator_from, rest, None, false, false)
                {
                    out.push(DeleteTarget::CustomClose {
                        object_type: rule.object_type.clone(),
                        subtype: rule.subtype.clone(),
                        locator,
                        cwd: local_cwd.clone(),
                        recursive: rule.recursive,
                        rule_code: rule.code.clone(),
                        rule_id: rule.id.clone(),
                        config_key: rule.config_key.clone(),
                    });
                }
            }
        }
    }

    fn resolve(&self, w: &Word, vars: &BTreeMap<String, String>) -> Option<String> {
        w.resolve_with(vars, self.home, self.enable_vars)
    }

    fn apply_cd(
        &self,
        from: Option<PathBuf>,
        name: &str,
        args: &[Option<String>],
    ) -> Option<PathBuf> {
        let mut positional = Vec::new();
        let mut options = true;
        for a in args {
            let a = a.as_deref()?;
            match a {
                "--" if options => options = false,
                "-P" | "-L" | "-e" | "-@" if options => {}
                _ if options && a.starts_with('-') => return None,
                _ => positional.push(a),
            }
        }
        let target = match positional.as_slice() {
            [] if name == "cd" => return self.home.map(Path::to_path_buf),
            [t] if !t.starts_with('+') && !t.is_empty() => *t,
            _ => return None,
        };
        resolve_path(from.as_deref(), target)
    }
}

fn basename(cmd: &str) -> &str {
    cmd.rsplit('/').next().unwrap_or(cmd)
}

/// Normalize `.` and `..` lexically without filesystem I/O.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve `operand` against `cwd` (returning `None` if relative with unknown `cwd`).
fn resolve_path(cwd: Option<&Path>, operand: &str) -> Option<PathBuf> {
    if operand.is_empty() {
        return None;
    }
    let p = Path::new(operand);
    if p.is_absolute() {
        Some(normalize(p))
    } else {
        cwd.map(|d| normalize(&d.join(p)))
    }
}

/// Extract the `<script>` argument from `sh -c <script>` / `bash -lc <script>`.
/// Returns `None` for syntax-check-only invocations (`-n`, `-nc`, `-o noexec`).
pub(super) fn shell_c_script(args: &[Option<String>]) -> Option<&str> {
    let mut i = 0;
    let mut saw_c = false;
    let mut saw_noexec = false;
    while let Some(a) = args.get(i) {
        let a = a.as_deref()?;
        if a == "--" {
            i += 1;
            break;
        }
        if a == "-o" || a == "+o" {
            if a == "-o" && args.get(i + 1).and_then(Option::as_deref) == Some("noexec") {
                saw_noexec = true;
            }
            i += 2;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 && !a.starts_with("--") {
            if a[1..].contains('c') {
                saw_c = true;
            }
            if a[1..].contains('n') {
                saw_noexec = true;
            }
            i += 1;
            continue;
        }
        break;
    }
    if saw_c && !saw_noexec {
        args.get(i).and_then(Option::as_deref)
    } else {
        None
    }
}

fn parse_rm(
    args: &[Option<String>],
    cwd: Option<&Path>,
    allow_recursive_flags: bool,
    out: &mut Vec<DeleteTarget>,
) {
    let mut recursive = false;
    let mut options = true;
    let mut operands: Vec<&str> = Vec::new();
    for a in args {
        let Some(a) = a.as_deref() else {
            // Skip unresolvable words (e.g., `$VAR` or globs) without aborting
            // static operands later on the same command line.
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            if allow_recursive_flags
                && (a == "--recursive"
                    || (!a.starts_with("--") && a[1..].chars().any(|c| matches!(c, 'r' | 'R'))))
            {
                recursive = true;
            }
            continue;
        }
        operands.push(a);
    }
    for operand in operands {
        let path = resolve_path(cwd, operand).unwrap_or_else(|| PathBuf::from(operand));
        out.push(DeleteTarget::Path {
            path,
            cwd: cwd.map(Path::to_path_buf),
            recursive,
            rule: DeleteRule::Rm,
        });
    }
}

fn parse_trash(args: &[Option<String>], cwd: Option<&Path>, out: &mut Vec<DeleteTarget>) {
    let mut options = true;
    for a in args {
        let Some(a) = a.as_deref() else {
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            continue;
        }
        let path = resolve_path(cwd, a).unwrap_or_else(|| PathBuf::from(a));
        out.push(DeleteTarget::Path {
            path,
            cwd: cwd.map(Path::to_path_buf),
            recursive: true,
            rule: DeleteRule::Trash,
        });
    }
}

fn parse_mv_to_trash(
    args: &[Option<String>],
    cwd: Option<&Path>,
    home: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut options = true;
    let mut positional: Vec<&str> = Vec::new();
    for a in args {
        let Some(a) = a.as_deref() else {
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            continue;
        }
        positional.push(a);
    }
    if positional.len() < 2 {
        return;
    }
    let dest = positional[positional.len() - 1];
    let dest_path = resolve_path(cwd, dest).unwrap_or_else(|| PathBuf::from(dest));
    let is_trash_dest = home.is_some_and(|h| dest_path.starts_with(h.join(".Trash")))
        || dest_path
            .components()
            .any(|c| c.as_os_str() == ".Trash" || c.as_os_str() == "Trash");
    if !is_trash_dest {
        return;
    }
    for src in &positional[..positional.len() - 1] {
        let path = resolve_path(cwd, src).unwrap_or_else(|| PathBuf::from(src));
        out.push(DeleteTarget::Path {
            path,
            cwd: cwd.map(Path::to_path_buf),
            recursive: true,
            rule: DeleteRule::Trash,
        });
    }
}

fn parse_find_delete(args: &[Option<String>], cwd: Option<&Path>, out: &mut Vec<DeleteTarget>) {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    // Skip leading find flags (`-H`, `-L`, `-P`, `-E`, `-O...`, `-f <path>`).
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            break;
        };
        if matches!(a, "-H" | "-L" | "-P" | "-E" | "-X" | "-d" | "-s" | "-x") || a.starts_with("-O")
        {
            i += 1;
        } else if a == "-f" {
            if let Some(p) = args.get(i + 1).and_then(Option::as_deref) {
                paths.push(resolve_path(cwd, p).unwrap_or_else(|| PathBuf::from(p)));
            }
            i += 2;
        } else {
            break;
        }
    }
    // Collect starting path operands before the first expression (`-...`, `!`, `(`, `,`).
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if a.starts_with('-') || matches!(a, "!" | "(" | ")") {
            break;
        }
        paths.push(resolve_path(cwd, a).unwrap_or_else(|| PathBuf::from(a)));
        i += 1;
    }
    // Walk expressions and recognize `-delete` ONLY in action position (not as
    // a predicate value such as `-name -delete` or inside `-exec ... \;`).
    let mut has_delete = false;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if a == "-delete" {
            has_delete = true;
            i += 1;
        } else if matches!(a, "-exec" | "-execdir" | "-ok" | "-okdir") {
            if matches!(a, "-exec" | "-execdir")
                && args
                    .get(i + 1)
                    .and_then(Option::as_deref)
                    .is_some_and(|cmd| matches!(basename(cmd), "rm" | "rmdir" | "unlink"))
            {
                has_delete = true;
            }
            i += 1;
            while let Some(w) = args.get(i) {
                i += 1;
                if matches!(w.as_deref(), Some(";" | "+")) {
                    break;
                }
            }
        } else if matches!(a, "-fprintf") {
            // `-fprintf file format` takes 2 arguments.
            i += 3;
        } else if matches!(
            a,
            "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-wholename"
                | "-iwholename"
                | "-regex"
                | "-iregex"
                | "-lname"
                | "-ilname"
                | "-type"
                | "-xtype"
                | "-perm"
                | "-user"
                | "-group"
                | "-uid"
                | "-gid"
                | "-size"
                | "-mtime"
                | "-atime"
                | "-ctime"
                | "-Btime"
                | "-mmin"
                | "-amin"
                | "-cmin"
                | "-Bmin"
                | "-maxdepth"
                | "-mindepth"
                | "-newer"
                | "-anewer"
                | "-cnewer"
                | "-Bnewer"
                | "-samefile"
                | "-inum"
                | "-links"
                | "-printf"
                | "-fls"
                | "-fprint"
                | "-fprint0"
                | "-fstype"
                | "-context"
                | "-regextype"
                | "-used"
                | "-files0-from"
        ) || a.starts_with("-newer")
        {
            i += 2;
        } else {
            i += 1;
        }
    }
    if !has_delete {
        return;
    }
    for path in paths {
        out.push(DeleteTarget::Path {
            path,
            cwd: cwd.map(Path::to_path_buf),
            recursive: true,
            rule: DeleteRule::FindDelete,
        });
    }
}

fn parse_git(
    args: &[Option<String>],
    cwd: Option<&Path>,
    mut git_env: bool,
    out: &mut Vec<DeleteTarget>,
) {
    let mut dir = cwd.map(Path::to_path_buf);
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            return;
        };
        if a == "-C" {
            if let Some(p) = args.get(i + 1).and_then(Option::as_deref) {
                if !p.is_empty() {
                    dir = resolve_path(dir.as_deref(), p);
                }
            } else {
                // Unresolvable `-C $P`: keep scanning so an absolute worktree
                // target (`git -C $P worktree remove /abs/wt`) is still guarded.
                dir = None;
            }
            i += 2;
        } else if matches!(a, "--git-dir" | "--work-tree" | "--namespace") {
            git_env = true;
            i += 2;
        } else if a.starts_with("--git-dir=")
            || a.starts_with("--work-tree=")
            || a.starts_with("--namespace=")
        {
            git_env = true;
            i += 1;
        } else if GIT_GLOBAL_WITH_VALUE.contains(&a) {
            if args.get(i + 1).is_none() {
                return;
            }
            i += 2;
        } else if GIT_GLOBAL_FLAGS.contains(&a)
            || a.starts_with("--config-env=")
            || a.starts_with("--exec-path=")
            || a.starts_with("--super-prefix=")
        {
            i += 1;
        } else if a.starts_with('-') {
            return;
        } else {
            break;
        }
    }
    let sub = args.get(i).and_then(Option::as_deref);
    let rest = args.get(i + 1..).unwrap_or_default();
    match sub {
        Some("worktree") => match rest.first().and_then(Option::as_deref) {
            Some("remove") => parse_git_worktree_remove(&rest[1..], dir.as_deref(), out),
            Some("prune") if !git_env => parse_git_worktree_prune(&rest[1..], dir.as_deref(), out),
            _ => {}
        },
        Some("branch") if !git_env => parse_git_branch_delete(rest, dir.as_deref(), out),
        Some("update-ref") if !git_env => parse_git_update_ref_delete(rest, dir.as_deref(), out),
        Some("push") if !git_env => parse_git_push_delete(rest, dir.as_deref(), out),
        _ => {}
    }
}

fn parse_git_worktree_prune(
    args: &[Option<String>],
    dir: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let dry_run = args
        .iter()
        .flatten()
        .any(|a| matches!(a.as_str(), "-n" | "--dry-run"));
    if dry_run {
        return;
    }
    out.push(DeleteTarget::WorktreePrune {
        repo_dir: dir.map(Path::to_path_buf),
    });
}

fn parse_git_push_delete(args: &[Option<String>], dir: Option<&Path>, out: &mut Vec<DeleteTarget>) {
    let mut delete_flag = false;
    let mut options = true;
    let mut positional: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            if matches!(a, "-n" | "--dry-run") {
                return;
            }
            if matches!(a, "-d" | "--delete") {
                delete_flag = true;
                i += 1;
            } else if matches!(a, "-o" | "--push-option" | "--repo") {
                i += 2;
            } else if !a.starts_with("--") && !a.starts_with("-o") {
                let flags = &a[1..];
                if flags.contains('n') {
                    return;
                }
                if flags.contains('d') {
                    delete_flag = true;
                }
                i += 1;
            } else {
                i += 1;
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    if positional.len() < 2 {
        return;
    }
    let remote = positional[0];
    if remote.is_empty() {
        return;
    }
    for spec in &positional[1..] {
        let branch = if delete_flag {
            *spec
        } else if let Some(rest) = spec.strip_prefix(':') {
            rest
        } else {
            continue;
        };
        let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        if short.is_empty() || short.starts_with("refs/") {
            continue;
        }
        out.push(DeleteTarget::RemoteBranch {
            remote: remote.to_owned(),
            ref_name: format!("refs/heads/{short}"),
            short_name: short.to_owned(),
            repo_dir: dir.map(Path::to_path_buf),
        });
    }
}

fn parse_git_worktree_remove(
    args: &[Option<String>],
    dir: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut options = true;
    for a in args {
        let Some(a) = a.as_deref() else {
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            continue;
        }
        let path = resolve_path(dir, a).unwrap_or_else(|| PathBuf::from(a));
        out.push(DeleteTarget::Worktree {
            path,
            cwd: dir.map(Path::to_path_buf),
            rule: DeleteRule::GitWorktreeRemove,
        });
    }
}

fn parse_git_branch_delete(
    args: &[Option<String>],
    dir: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut delete = false;
    let mut remotes = false;
    let mut options = true;
    let mut names: Vec<&str> = Vec::new();
    for a in args {
        let Some(a) = a.as_deref() else {
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            if a == "--delete" {
                delete = true;
            } else if a == "--remotes" || a == "--all" {
                remotes = true;
            } else if !a.starts_with("--") {
                let flags = &a[1..];
                if flags.chars().any(|c| matches!(c, 'd' | 'D')) {
                    delete = true;
                }
                if flags.chars().any(|c| matches!(c, 'r' | 'a')) {
                    remotes = true;
                }
            }
            continue;
        }
        names.push(a);
    }
    if !delete || remotes {
        return;
    }
    for name in names {
        if name.is_empty() {
            continue;
        }
        let ref_name = if name.starts_with("refs/heads/") {
            name.to_owned()
        } else {
            format!("refs/heads/{name}")
        };
        out.push(DeleteTarget::Branch {
            ref_name,
            short_name: name.to_owned(),
            repo_dir: dir.map(Path::to_path_buf),
            rule: DeleteRule::GitBranchDelete,
        });
    }
}

fn parse_git_update_ref_delete(
    args: &[Option<String>],
    dir: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut delete = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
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
                "-d" => {
                    delete = true;
                    i += 1;
                }
                "-m" => i += 2,
                _ => i += 1,
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    if !delete {
        return;
    }
    let Some(target) = positional.first().copied() else {
        return;
    };
    let Some(short) = target.strip_prefix("refs/heads/") else {
        return;
    };
    if short.is_empty() {
        return;
    }
    out.push(DeleteTarget::Branch {
        ref_name: target.to_owned(),
        short_name: short.to_owned(),
        repo_dir: dir.map(Path::to_path_buf),
        rule: DeleteRule::GitUpdateRefDelete,
    });
}

fn parse_gh(
    args: &[Option<String>],
    raw_words: &[Word],
    gh_env: &GhEnv,
    cwd: Option<&Path>,
    include_plain_pr_merge: bool,
    out: &mut Vec<DeleteTarget>,
) {
    match (
        args.first().and_then(Option::as_deref),
        args.get(1).and_then(Option::as_deref),
    ) {
        (Some("pr"), Some("close")) => {
            parse_gh_pr_target(
                &args[2..],
                raw_words.get(2..).unwrap_or_default(),
                gh_env,
                cwd,
                DeleteRule::GhPrClose,
                false,
                false,
                out,
            );
        }
        (Some("pr"), Some("merge")) => {
            if include_plain_pr_merge {
                parse_gh_pr_target(
                    &args[2..],
                    raw_words.get(2..).unwrap_or_default(),
                    gh_env,
                    cwd,
                    DeleteRule::GhPrMerge,
                    false,
                    true,
                    out,
                );
            } else {
                parse_gh_pr_target(
                    &args[2..],
                    raw_words.get(2..).unwrap_or_default(),
                    gh_env,
                    cwd,
                    DeleteRule::GhPrMergeDeleteBranch,
                    true,
                    false,
                    out,
                );
            }
        }
        (Some("api"), _) => parse_gh_api_delete_ref(
            &args[1..],
            raw_words.get(1..).unwrap_or_default(),
            gh_env,
            cwd,
            out,
        ),
        _ => {}
    }
}

/// Known `gh pr close|merge` flags whose attached dynamic value cannot set `--repo`/`-R`.
fn is_known_safe_gh_pr_unresolvable_flag(raw: &str) -> bool {
    [
        "--comment=",
        "--subject=",
        "--body=",
        "--body-file=",
        "--match-head-commit=",
        "--author-email=",
        "--delete-branch=",
        "--auto=",
        "--disable-auto=",
    ]
    .iter()
    .any(|p| raw.starts_with(p))
        || (raw.len() > 2
            && (raw.starts_with("-c")
                || raw.starts_with("-b")
                || raw.starts_with("-t")
                || raw.starts_with("-F")))
}

/// Combine an explicit hostless `owner/repo` spec with `GH_HOST` when set.
/// Returns `None` when `GH_HOST` is dynamic/unresolvable for a hostless spec.
fn apply_gh_host_to_repo(repo: String, gh_host: &Option<Option<String>>) -> Option<String> {
    if repo.contains("://") || repo.contains(':') {
        return Some(repo);
    }
    let slash_count = repo.trim_matches('/').matches('/').count();
    if slash_count >= 2 {
        // Already includes an explicit host segment (`host/owner/repo`).
        return Some(repo);
    }
    match gh_host {
        None => Some(repo),
        Some(Some(h)) => Some(format!("{h}/{}", repo.trim_start_matches('/'))),
        Some(None) => None,
    }
}

#[expect(clippy::too_many_arguments, reason = "gh pr close|merge parser state")]
fn parse_gh_pr_target(
    rest: &[Option<String>],
    raw_words: &[Word],
    gh_env: &GhEnv,
    cwd: Option<&Path>,
    rule: DeleteRule,
    require_delete_branch: bool,
    skip_auto_queue: bool,
    out: &mut Vec<DeleteTarget>,
) {
    let mut repo: Option<String> = None;
    let mut cli_repo_set = false;
    let mut cli_repo_unresolvable = false;
    let mut unrelated_dynamic_word = false;
    let mut delete_branch = !require_delete_branch;
    let mut auto_queue_only = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = rest.get(i) {
        let Some(a) = word.as_deref() else {
            // Unresolvable word (e.g. `--repo="$X"`, `-R"$X"`, `--$FLAG`, `$ARGS`).
            // Keep unrelated dynamic words separate from explicit CLI `-R`/`--repo`
            // so a later literal `-R` cannot clear an earlier unrelated dynamic token (n6).
            if options {
                let raw_text = raw_words.get(i).map_or("", |w| w.text.as_str());
                if raw_text.starts_with("--repo=") || raw_text.starts_with("-R") {
                    repo = None;
                    cli_repo_set = true;
                    cli_repo_unresolvable = true;
                } else if !is_known_safe_gh_pr_unresolvable_flag(raw_text) {
                    unrelated_dynamic_word = true;
                }
            }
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
                "-R" | "--repo" => {
                    cli_repo_set = true;
                    match rest.get(i + 1).and_then(Option::as_deref) {
                        Some(val) if !val.is_empty() => {
                            repo = Some(val.to_owned());
                            cli_repo_unresolvable = false;
                        }
                        _ => {
                            repo = None;
                            cli_repo_unresolvable = true;
                        }
                    }
                    i += 2;
                }
                "-c"
                | "--comment"
                | "-t"
                | "--subject"
                | "-b"
                | "--body"
                | "-F"
                | "--body-file"
                | "--match-head-commit"
                | "--author-email" => {
                    i += 2;
                }
                "-d" | "--delete-branch" | "--delete-branch=true" => {
                    delete_branch = true;
                    i += 1;
                }
                "--delete-branch=false" => {
                    delete_branch = false;
                    i += 1;
                }
                "--auto"
                | "--auto=true"
                | "--disable-auto"
                | "--disable-auto=true"
                | "--merge-queue" => {
                    auto_queue_only = true;
                    i += 1;
                }
                _ if a.starts_with("--repo=") => {
                    cli_repo_set = true;
                    let val = &a["--repo=".len()..];
                    if val.is_empty() {
                        repo = None;
                        cli_repo_unresolvable = true;
                    } else {
                        repo = Some(val.to_owned());
                        cli_repo_unresolvable = false;
                    }
                    i += 1;
                }
                _ if a.starts_with("-R") && a.len() > 2 => {
                    cli_repo_set = true;
                    repo = Some(a[2..].to_owned());
                    cli_repo_unresolvable = false;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    let mut repo_unresolvable = cli_repo_unresolvable || unrelated_dynamic_word;
    if !cli_repo_set && !repo_unresolvable {
        match &gh_env.repo {
            Some(Some(val)) => repo = Some(val.clone()),
            Some(None) => repo_unresolvable = true,
            None => {}
        }
    }
    if let Some(r) = repo.take() {
        match apply_gh_host_to_repo(r, &gh_env.host) {
            Some(combined) => repo = Some(combined),
            None => repo_unresolvable = true,
        }
    } else if gh_env.host.is_some() {
        // Standalone `GH_HOST` (literal or dynamic) filters which git remote
        // `gh` selects; without an explicit `-R`/`GH_REPO` we must never
        // assume `origin` (MA04, MJ2).
        repo_unresolvable = true;
    }
    if (require_delete_branch && !delete_branch) || (skip_auto_queue && auto_queue_only) {
        return;
    }
    let Some(target) = positional.first().copied() else {
        return;
    };
    if let Ok(url) = canonical_pr_url(target) {
        let number = url.rsplit('/').next().and_then(|n| n.parse::<u64>().ok());
        out.push(DeleteTarget::Pr {
            url: Some(url),
            number,
            repo,
            cwd: cwd.map(Path::to_path_buf),
            rule,
        });
    } else if !repo_unresolvable {
        let digits = target.trim_start_matches('#');
        if !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(number) = digits.parse::<u64>()
            && number > 0
        {
            out.push(DeleteTarget::Pr {
                url: None,
                number: Some(number),
                repo,
                cwd: cwd.map(Path::to_path_buf),
                rule,
            });
        }
    }
}

/// Known `gh api` flags whose attached dynamic value cannot set `--hostname`.
fn is_known_safe_gh_api_unresolvable_flag(raw: &str) -> bool {
    [
        "--header=",
        "--jq=",
        "--template=",
        "--input=",
        "--field=",
        "--raw-field=",
        "--method=",
    ]
    .iter()
    .any(|p| raw.starts_with(p))
        || (raw.len() > 2
            && (raw.starts_with("-H")
                || raw.starts_with("-q")
                || raw.starts_with("-t")
                || raw.starts_with("-f")
                || raw.starts_with("-F")
                || raw.starts_with("-X")))
}

fn parse_gh_api_delete_ref(
    rest: &[Option<String>],
    raw_words: &[Word],
    gh_env: &GhEnv,
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut method: Option<&str> = None;
    let mut state_closed = false;
    let mut hostname: Option<String> = None;
    let mut cli_host_set = false;
    let mut host_unresolvable = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = rest.get(i) {
        let Some(a) = word.as_deref() else {
            if options {
                let raw_text = raw_words.get(i).map_or("", |w| w.text.as_str());
                if raw_text.starts_with("--hostname=") {
                    hostname = None;
                    cli_host_set = true;
                    host_unresolvable = true;
                } else if !is_known_safe_gh_api_unresolvable_flag(raw_text) {
                    host_unresolvable = true;
                }
            }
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
                    method = rest.get(i + 1).and_then(Option::as_deref);
                    i += 2;
                }
                "-f" | "--raw-field" | "-F" | "--field" => {
                    if rest
                        .get(i + 1)
                        .and_then(Option::as_deref)
                        .is_some_and(|v| v.eq_ignore_ascii_case("state=closed"))
                    {
                        state_closed = true;
                    }
                    i += 2;
                }
                "--hostname" => {
                    cli_host_set = true;
                    match rest.get(i + 1).and_then(Option::as_deref) {
                        Some(h) if !h.is_empty() => {
                            hostname = Some(h.to_ascii_lowercase());
                            host_unresolvable = false;
                        }
                        _ => {
                            hostname = None;
                            host_unresolvable = true;
                        }
                    }
                    i += 2;
                }
                "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--input" => {
                    i += 2;
                }
                _ if a.starts_with("--method=") => {
                    method = Some(&a["--method=".len()..]);
                    i += 1;
                }
                _ if a
                    .strip_prefix("--field=")
                    .or_else(|| a.strip_prefix("--raw-field="))
                    .or_else(|| a.strip_prefix("-f"))
                    .or_else(|| a.strip_prefix("-F"))
                    .is_some_and(|v| v.eq_ignore_ascii_case("state=closed")) =>
                {
                    state_closed = true;
                    i += 1;
                }
                _ if a.starts_with("--hostname=") => {
                    cli_host_set = true;
                    let h = &a["--hostname=".len()..];
                    if h.is_empty() {
                        hostname = None;
                        host_unresolvable = true;
                    } else {
                        hostname = Some(h.to_ascii_lowercase());
                        host_unresolvable = false;
                    }
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    if !cli_host_set && !host_unresolvable {
        match &gh_env.host {
            Some(Some(h)) => hostname = Some(h.clone()),
            Some(None) => host_unresolvable = true,
            None => {}
        }
    }
    if host_unresolvable {
        return;
    }
    let Some(endpoint) = positional.first().copied() else {
        return;
    };
    let trimmed = endpoint.trim_start_matches('/').trim_end_matches('/');
    let Some(after_repos) = trimmed.strip_prefix("repos/") else {
        return;
    };
    if method.is_some_and(|m| m.eq_ignore_ascii_case("DELETE"))
        && let Some((owner_repo, branch)) = after_repos.split_once("/git/refs/heads/")
        && owner_repo.matches('/').count() == 1
        && !branch.is_empty()
    {
        out.push(DeleteTarget::ApiRemoteRef {
            hostname,
            owner_repo: owner_repo.to_ascii_lowercase(),
            ref_name: format!("refs/heads/{branch}"),
            cwd: cwd.map(Path::to_path_buf),
        });
        return;
    }
    // `G204` (`guard.gh-api-pr-close`): `gh api -X PATCH repos/<o>/<r>/pulls/<n> -f state=closed`.
    if method.is_some_and(|m| m.eq_ignore_ascii_case("PATCH"))
        && state_closed
        && let Some((owner_repo, num_str)) = after_repos.split_once("/pulls/")
        && owner_repo.matches('/').count() == 1
        && !owner_repo.starts_with('/')
        && !owner_repo.ends_with('/')
        && !num_str.is_empty()
        && num_str.bytes().all(|b| b.is_ascii_digit())
        && let Ok(number) = num_str.parse::<u64>()
        && number > 0
    {
        let repo_lc = owner_repo.to_ascii_lowercase();
        let host = hostname.as_deref().unwrap_or("github.com");
        if let Ok(url) = canonical_pr_url(&format!("https://{host}/{repo_lc}/pull/{number}")) {
            out.push(DeleteTarget::Pr {
                url: Some(url),
                number: Some(number),
                repo: Some(repo_lc),
                cwd: cwd.map(Path::to_path_buf),
                rule: DeleteRule::GhApiPrClose,
            });
        }
    }
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn is_python_bin(name: &str) -> bool {
    name == "python"
        || name == "python3"
        || name
            .strip_prefix("python3.")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

fn parse_python_delete(
    args: &[Option<String>],
    heredocs: &[String],
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut snippets: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if a == "-c" {
            if let Some(code) = args.get(i + 1).and_then(Option::as_deref) {
                snippets.push(code);
            }
            break;
        }
        if let Some(code) = a.strip_prefix("-c")
            && !code.is_empty()
        {
            snippets.push(code);
            break;
        }
        if a == "-" || !a.starts_with('-') {
            break;
        }
        i += 1;
    }
    for body in heredocs {
        snippets.push(body.as_str());
    }
    for code in snippets {
        extract_script_deletes(code, true, cwd, out);
    }
}

fn parse_node_delete(
    args: &[Option<String>],
    heredocs: &[String],
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut snippets: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if matches!(a, "-e" | "--eval") {
            if let Some(code) = args.get(i + 1).and_then(Option::as_deref) {
                snippets.push(code);
            }
            break;
        }
        if let Some(code) = a.strip_prefix("--eval=") {
            snippets.push(code);
            break;
        }
        if !a.starts_with('-') {
            break;
        }
        i += 1;
    }
    for body in heredocs {
        snippets.push(body.as_str());
    }
    for code in snippets {
        extract_script_deletes(code, false, cwd, out);
    }
}

/// Extract concrete literal path arguments from inline Python/Node deletion calls
/// (`G305` `guard.script-delete`). Supports simple same-snippet literal string
/// and `Path("...")` variable assignments.
fn extract_script_deletes(
    code: &str,
    is_python: bool,
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    // 1. Collect simple local literal assignments (max 16) in the snippet.
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    for line in code.split(['\n', ';']) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let body = trimmed
            .strip_prefix("const ")
            .or_else(|| trimmed.strip_prefix("let "))
            .or_else(|| trimmed.strip_prefix("var "))
            .unwrap_or(trimmed);
        if let Some((lhs, rhs)) = body.split_once('=') {
            let lhs = lhs.trim();
            let rhs = rhs.trim().trim_end_matches(';').trim();
            if is_ident(lhs) && !rhs.starts_with('=') {
                let val = extract_leading_string_literal(rhs).or_else(|| {
                    let inner = rhs
                        .strip_prefix("Path(")
                        .or_else(|| rhs.strip_prefix("pathlib.Path("))?;
                    extract_leading_string_literal(inner.trim())
                });
                if let Some(v) = val {
                    if vars.len() < 16 || vars.contains_key(lhs) {
                        vars.insert(lhs.to_owned(), v);
                    }
                } else {
                    vars.remove(lhs);
                }
            }
        }
    }

    // 2. Scan explicit destructive calls (deduping overlapping suffixes such as
    // `shutil.rmtree(` vs `rmtree(` and ignoring call text inside string literals).
    let mut seen_arg_starts = std::collections::BTreeSet::new();
    let patterns: &[(&str, bool)] = if is_python {
        &[
            ("shutil.rmtree(", true),
            ("rmtree(", true),
            ("os.remove(", false),
            ("os.unlink(", false),
            ("os.rmdir(", false),
        ]
    } else {
        &[
            ("fs.rmSync(", true),
            ("rmSync(", true),
            ("fs.unlinkSync(", false),
            ("unlinkSync(", false),
            ("fs.rmdirSync(", false),
            ("rmdirSync(", false),
        ]
    };

    for &(pat, recursive) in patterns {
        let mut pos = 0;
        while let Some(found) = code[pos..].find(pat) {
            let abs = pos + found;
            // Ensure pattern is not preceded by an identifier char (avoid `my_rmtree(`).
            let prev_ok = abs == 0
                || (!code.as_bytes()[abs - 1].is_ascii_alphanumeric()
                    && code.as_bytes()[abs - 1] != b'_');
            let arg_start = abs + pat.len();
            if prev_ok
                && !inside_string_literal(code, abs)
                && seen_arg_starts.insert(arg_start)
                && let Some(target) = resolve_script_arg(&code[arg_start..], &vars)
            {
                push_script_target(target, recursive, cwd, out);
            }
            pos = arg_start;
        }
    }

    if is_python {
        // `Path("/abs/path").unlink(...)` / `Path("/abs/path").rmdir(...)`
        for pat in ["Path(", "pathlib.Path("] {
            let mut pos = 0;
            while let Some(found) = code[pos..].find(pat) {
                let abs = pos + found;
                let prev_ok = abs == 0
                    || (!code.as_bytes()[abs - 1].is_ascii_alphanumeric()
                        && code.as_bytes()[abs - 1] != b'_');
                let arg_start = abs + pat.len();
                let rest = &code[arg_start..];
                if prev_ok
                    && !inside_string_literal(code, abs)
                    && seen_arg_starts.insert(arg_start)
                    && let Some((lit, after_lit)) =
                        extract_leading_string_literal_rest(rest.trim_start())
                {
                    let after_paren = after_lit
                        .trim_start()
                        .strip_prefix(')')
                        .map(str::trim_start);
                    if let Some(chain) = after_paren
                        && (chain.starts_with(".unlink(") || chain.starts_with(".rmdir("))
                    {
                        push_script_target(lit, false, cwd, out);
                    }
                }
                pos = arg_start;
            }
        }
        // `<var>.unlink(...)` / `<var>.rmdir(...)` where `<var>` was assigned a literal/Path.
        for (name, val) in &vars {
            for method in [".unlink(", ".rmdir("] {
                let needle = format!("{name}{method}");
                let mut pos = 0;
                while let Some(found) = code[pos..].find(&needle) {
                    let abs = pos + found;
                    let prev_ok = abs == 0
                        || (!code.as_bytes()[abs - 1].is_ascii_alphanumeric()
                            && code.as_bytes()[abs - 1] != b'_'
                            && code.as_bytes()[abs - 1] != b'.');
                    let arg_start = abs + needle.len();
                    if prev_ok
                        && !inside_string_literal(code, abs)
                        && seen_arg_starts.insert(arg_start)
                    {
                        push_script_target(val.clone(), false, cwd, out);
                    }
                    pos = arg_start;
                }
            }
        }
    }
}

/// Whether byte offset `target_idx` in `code` sits inside a single- or
/// double-quoted string literal (ignoring comments after `#` / `//`).
fn inside_string_literal(code: &str, target_idx: usize) -> bool {
    let bytes = code.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < target_idx && i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                }
            }
        }
        i += 1;
    }
    quote.is_some()
}

fn push_script_target(
    raw: String,
    recursive: bool,
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    if raw.is_empty() {
        return;
    }
    let path = resolve_path(cwd, &raw).unwrap_or_else(|| PathBuf::from(&raw));
    out.push(DeleteTarget::Path {
        path,
        cwd: cwd.map(Path::to_path_buf),
        recursive,
        rule: DeleteRule::ScriptDelete,
    });
}

fn resolve_script_arg(after_paren: &str, vars: &BTreeMap<String, String>) -> Option<String> {
    let trimmed = after_paren.trim_start();
    if let Some(lit) = extract_leading_string_literal(trimmed) {
        return Some(lit);
    }
    if let Some(inner) = trimmed
        .strip_prefix("Path(")
        .or_else(|| trimmed.strip_prefix("pathlib.Path("))
        .or_else(|| trimmed.strip_prefix("str("))
    {
        return resolve_script_arg(inner, vars);
    }
    let end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(trimmed.len());
    let ident = &trimmed[..end];
    if is_ident(ident) {
        let rest = trimmed[end..].trim_start();
        if rest.starts_with(')') || rest.starts_with(',') {
            return vars.get(ident).cloned();
        }
    }
    None
}

fn extract_leading_string_literal(s: &str) -> Option<String> {
    extract_leading_string_literal_rest(s).map(|(lit, _)| lit)
}

fn extract_leading_string_literal_rest(s: &str) -> Option<(String, &str)> {
    let s = s
        .strip_prefix('r')
        .or_else(|| s.strip_prefix('R'))
        .unwrap_or(s);
    let quote = s.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    // Reject triple-quoted or f-strings cleanly.
    if s[1..].starts_with(quote) && s[2..].starts_with(quote) {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((idx, c)) = chars.next() {
        if c == '\\' {
            let (_, next) = chars.next()?;
            out.push(next);
        } else if c == quote {
            return Some((out, &s[1 + idx + 1..]));
        } else {
            out.push(c);
        }
    }
    None
}

#[cfg(test)]
mod close_certainty_tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn remote_closes_reject_skipped_or_masked_control_flow_and_auto_queue_flags() {
        let cfg = Config::default();
        let run = |command: &str| {
            recognize_closes_with_config(
                &DeleteCall {
                    command,
                    cwd: Some(Path::new("/Users/dev/repo")),
                    home: Some(Path::new("/Users/dev")),
                    git_env: false,
                },
                &cfg,
            )
        };

        // Unconditional / proven-on-exit-0 remote closes still match (including
        // terminal `;`/newline and `gh pr merge --delete-branch=false`).
        assert_eq!(run("gh pr close 71 -R acme/app").len(), 1);
        assert_eq!(run("gh pr close 71 -R acme/app;\n").len(), 1);
        assert_eq!(
            run("cd /Users/dev/repo && gh pr merge 72 --squash -R acme/app").len(),
            1
        );
        assert_eq!(
            run("gh pr merge 72 --squash --delete-branch=false -R acme/app").len(),
            1
        );
        assert_eq!(run("git status; gh pr close 71 -R acme/app").len(), 1);
        assert_eq!(run("gh pr merge 72 -R acme/app && echo done").len(), 1);
        assert_eq!(run("git push -q origin :feat/a").len(), 1);
        assert_eq!(run("git push -dq origin feat/a").len(), 1);

        // Skipped, conditional, negated, syntax-only, dry-run, or failure-masked
        // remote closes must NOT fire.
        for skipped in [
            "true || gh pr close 71 -R acme/app",
            "gh pr close 71 -R acme/app || true",
            "false && gh pr close 71 -R acme/app",
            "false && gh pr close 71 -R acme/app; true",
            "exit 0; gh pr close 71 -R acme/app",
            "gh pr close 71 -R acme/app; echo done",
            "if false; then gh pr close 71 -R acme/app; fi",
            "! gh pr close 71 -R acme/app",
            "gh pr close 71 -R acme/app | cat",
            "gh pr merge 72 --auto -R acme/app",
            "gh pr merge 72 --auto=true -R acme/app",
            "gh pr merge 72 --disable-auto=true -R acme/app",
            "gh pr merge 72 --merge-queue -R acme/app",
            "bash -lc 'true || gh pr close 71 -R acme/app'",
            "bash -nc 'gh pr close 71 -R acme/app'",
            "bash -o noexec -c 'gh pr close 71 -R acme/app'",
            "git push -nq origin :feat/a",
            "git push -dn origin feat/a",
        ] {
            assert!(
                run(skipped).is_empty(),
                "must not emit unverified remote close for `{skipped}`"
            );
        }

        // Statically skipped local commands must NOT emit candidates (even if
        // the path was already missing), while executed local commands still do.
        for skipped_local in [
            "true || rm /Users/dev/tmp/x.txt",
            "false && rm /Users/dev/tmp/x.txt",
            "exit 0; rm /Users/dev/tmp/x.txt",
        ] {
            assert!(
                run(skipped_local).is_empty(),
                "statically skipped local command must not emit candidate: `{skipped_local}`"
            );
        }
        assert_eq!(run("rm /Users/dev/tmp/x.txt; echo done").len(), 1);

        // Custom `arg:0` must not shift a later literal past an unresolved `$VAR`.
        let custom_cfg = crate::rules::resolve_config(&[crate::config::LayerTable {
            layer: crate::config::Layer::User,
            origin: "/u/brot_config.toml".to_owned(),
            table: serde_json::json!({
                "close": {
                    "custom-rules": [{
                        "name": "sandbox-del",
                        "code": "UX101",
                        "argv-prefix": ["sandboxctl", "delete"],
                        "object-type": "custom",
                        "subtype": "vm",
                        "locator-from": "arg:0"
                    }]
                }
            }),
        }])
        .unwrap();
        let run_custom = |cmd: &str| {
            recognize_closes_with_config(
                &DeleteCall {
                    command: cmd,
                    cwd: Some(Path::new("/Users/dev/repo")),
                    home: Some(Path::new("/Users/dev")),
                    git_env: false,
                },
                &custom_cfg,
            )
        };
        assert!(
            run_custom(r#"sandboxctl delete "$VM" dev"#).is_empty(),
            "unresolved arg:0 must not shift `dev` into index 0"
        );
        assert_eq!(run_custom("sandboxctl delete vm-01 dev").len(), 1);
    }

    #[test]
    fn gh_three_state_repo_and_host_context_never_guesses_on_dynamic_overrides() {
        let cfg = crate::config::Config::default();
        let run = |cmd: &str| {
            recognize_closes_with_config(
                &DeleteCall {
                    command: cmd,
                    cwd: Some(Path::new("/Users/dev/repo")),
                    home: Some(Path::new("/Users/dev")),
                    git_env: false,
                },
                &cfg,
            )
        };

        // Dynamic --repo / -R / GH_REPO / GH_HOST / dynamic flags must emit NOTHING
        // for bare numeric PRs instead of silently falling back to `origin` (F07, M4).
        for unsafe_cmd in [
            r#"gh pr close --repo="$X" 42"#,
            r#"gh pr close -R"$X" 42"#,
            r#"gh pr close --repo "$X" 42"#,
            r#"gh pr close -R "$X" 42"#,
            r#"gh pr close 42 --repo="$X""#,
            r#"gh pr close --repo= 42"#,
            r#"gh pr close --"$FLAG" 42"#,
            r#"gh pr close "$ARGS" 42"#,
            r#"GH_REPO="$X" gh pr close 42"#,
            r#"env GH_REPO="$X" gh pr close 42"#,
            r#"GH_HOST="$H" GH_REPO=acme/demo gh pr close 42"#,
            r#"GH_HOST="$H" gh pr close 42"#,
            r#"GH_HOST=ghe.corp gh pr close 42"#,
            r#"GH_REPO=other/repo; gh pr close 42"#,
            r#"maybe && export GH_REPO=other/repo; gh pr close 42"#,
            r#"export GH_REPO=other/repo; unset "$V"; gh pr close 42"#,
            r#"gh pr close "$EXTRA" -R acme/demo 42"#,
            r#"gh api -X PATCH repos/acme/demo/pulls/42 -f state=closed --hostname="$H""#,
            r#"gh api -X PATCH repos/acme/demo/pulls/42 -f state=closed --hostname "$H""#,
            r#"GH_HOST="$H" gh api -X PATCH repos/acme/demo/pulls/42 -f state=closed"#,
            r#"gh pr close +42"#,
            r#"gh api -X PATCH repos/acme/demo/pulls/+42 -f state=closed"#,
        ] {
            assert!(
                run(unsafe_cmd).is_empty(),
                "must emit no target for dynamic/invalid `{unsafe_cmd}`: {:?}",
                run(unsafe_cmd)
            );
        }

        // MA04: Statically unreachable `export` (`true || export ...; gh pr close 42`)
        // MUST NOT leak into the following command in either close OR guard mode.
        let unreachable_export = "true || export GH_REPO=other/repo; gh pr close 42";
        assert_eq!(
            run(unreachable_export),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }],
            "close mode must ignore unreachable export"
        );
        let guard_targets = recognize_deletes(&DeleteCall {
            command: unreachable_export,
            cwd: Some(Path::new("/Users/dev/repo")),
            home: None,
            git_env: false,
        });
        assert_eq!(
            guard_targets,
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }],
            "guard mode must ignore unreachable export"
        );

        // MA04: `unset GH_REPO` clears both `gh_env` and static `vars`.
        assert_eq!(
            run("export GH_REPO=other/repo; unset GH_REPO; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        // After `unset GH_REPO`, `$GH_REPO` is no longer resolved from stale `vars`.
        assert!(
            run(r#"export GH_REPO=other/repo; unset GH_REPO; gh pr close -R "$GH_REPO" 42"#)
                .is_empty(),
            "unset GH_REPO must also clear static vars"
        );

        // Literal full PR URL still resolves even alongside dynamic --repo="$X".
        assert_eq!(
            run(r#"gh pr close --repo="$X" https://github.com/Acme/Demo/pull/42"#),
            vec![DeleteTarget::Pr {
                url: Some("https://github.com/acme/demo/pull/42".to_owned()),
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );

        // Known non-repo flags with dynamic values (`--comment="$MSG"`, `-b "$B"`) stay resolvable.
        for safe_cmd in [
            r#"gh pr close --comment="$MSG" 42"#,
            r#"gh pr close --comment "$MSG" 42"#,
            r#"gh pr close -b "$BODY" 42"#,
        ] {
            assert_eq!(
                run(safe_cmd),
                vec![DeleteTarget::Pr {
                    url: None,
                    number: Some(42),
                    repo: None,
                    cwd: Some(PathBuf::from("/Users/dev/repo")),
                    rule: DeleteRule::GhPrClose,
                }],
                "cmd={safe_cmd}"
            );
        }

        // Literal `GH_REPO` / `GH_HOST` prefixes resolve cleanly, and CLI `-R` wins over `GH_REPO`.
        assert_eq!(
            run("GH_REPO=other/repo gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("other/repo".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run(r#"GH_REPO="$X" gh pr close -R acme/demo 42"#),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("acme/demo".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run("GH_HOST=ghe.corp GH_REPO=acme/demo gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("ghe.corp/acme/demo".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run("GH_HOST=ghe.corp gh api -X PATCH repos/Acme/Demo/pulls/42 -f state=closed"),
            vec![DeleteTarget::Pr {
                url: Some("https://ghe.corp/acme/demo/pull/42".to_owned()),
                number: Some(42),
                repo: Some("acme/demo".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhApiPrClose,
            }]
        );

        // T04: `false && true || export ...` skips `true` and DOES execute the export;
        // `true || export ...` still skips the export.
        assert_eq!(
            run("false && true || export GH_REPO=team/other; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("team/other".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run("true || export GH_REPO=team/other; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );

        // T05: an `&&`-guarded export before `;` is conditional (may be skipped), so
        // it must not be treated as unconditional for the command after `;`, while
        // `test -f marker && export ... && gh pr close 42` still binds the same chain.
        assert!(
            run("test -f marker && export GH_REPO=team/other && :; gh pr close 42").is_empty(),
            "conditional export inside `&&` chain before `;` must stay unknown"
        );
        assert_eq!(
            run("test -f marker && export GH_REPO=team/other && gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("team/other".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run("false && export GH_REPO=team/other && :; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );

        // T06: bare assignment after an unconditional `export` updates the exported
        // value for both `GH_REPO` and `GH_HOST`, while a bare assignment with
        // unknown export status stays conservative.
        assert_eq!(
            run("export GH_REPO=team/original; GH_REPO=team/other; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("team/other".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run(
                "export GH_HOST=ghe1.corp; GH_HOST=ghe2.corp; gh api -X PATCH repos/acme/demo/pulls/42 -f state=closed"
            ),
            vec![DeleteTarget::Pr {
                url: Some("https://ghe2.corp/acme/demo/pull/42".to_owned()),
                number: Some(42),
                repo: Some("acme/demo".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhApiPrClose,
            }]
        );
        assert!(
            run("GH_REPO=team/other; gh pr close 42").is_empty(),
            "bare assignment with unknown export status stays conservative"
        );

        // T07: `env -- NAME=VALUE cmd` consumes assignments after `--`.
        assert_eq!(
            run("env -- GH_REPO=team/other gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("team/other".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );

        // T08: `unset -f` unsets functions only and preserves exported `GH_REPO`/`GH_HOST`;
        // `unset -v` clears them.
        assert_eq!(
            run("export GH_REPO=team/other; unset -f GH_REPO; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: Some("team/other".to_owned()),
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
        assert_eq!(
            run("export GH_REPO=team/other; unset -v GH_REPO; gh pr close 42"),
            vec![DeleteTarget::Pr {
                url: None,
                number: Some(42),
                repo: None,
                cwd: Some(PathBuf::from("/Users/dev/repo")),
                rule: DeleteRule::GhPrClose,
            }]
        );
    }
}
