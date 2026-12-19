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

use std::path::{Component, Path, PathBuf};

use super::lex::{self, Op, SimpleCommand, Word};
use super::{MAX_COMMAND_BYTES, MAX_SIMPLE_COMMANDS};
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
    /// `git push <remote> --delete <branch>` or `:<branch>`.
    GitPushDelete,
    /// `gh pr close`.
    GhPrClose,
    /// `gh pr merge ... --delete-branch`.
    GhPrMergeDeleteBranch,
    /// `gh api -X DELETE repos/<o>/<r>/git/refs/heads/<branch>`.
    GhApiDeleteRef,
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
            DeleteRule::GitPushDelete => "git-push-delete",
            DeleteRule::GhPrClose => "gh-pr-close",
            DeleteRule::GhPrMergeDeleteBranch => "gh-pr-merge-delete-branch",
            DeleteRule::GhApiDeleteRef => "gh-api-delete-ref",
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
            DeleteRule::GitPushDelete => "guard.git-push-delete",
            DeleteRule::GhPrClose => "guard.gh-pr-close",
            DeleteRule::GhPrMergeDeleteBranch => "guard.gh-pr-merge-delete-branch",
            DeleteRule::GhApiDeleteRef => "guard.gh-api-delete-ref",
        }
    }
}

/// One destructive target parsed purely from a shell command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteTarget {
    /// A filesystem path targeted by `rm`, `rmdir`, `unlink`, `trash`, `mv ... ~/.Trash`, or `find ... -delete`.
    Path {
        /// Lexically normalized path (absolute when `cwd` was known or the
        /// operand was absolute).
        path: PathBuf,
        /// Effective working directory when the command runs.
        cwd: Option<PathBuf>,
        /// Whether recursive deletion applies (`-r`/`-R`/`--recursive`, `trash`, `find -delete`).
        recursive: bool,
        /// Which rule matched (`Rm`, `Trash`, or `FindDelete`).
        rule: DeleteRule,
    },
    /// A linked worktree targeted by `git worktree remove <path>`.
    Worktree {
        /// Lexically normalized path (absolute when resolvable).
        path: PathBuf,
        /// Effective git working directory (after any `git -C`).
        cwd: Option<PathBuf>,
    },
    /// A `git worktree prune` targeting stale worktree metadata in a repo.
    WorktreePrune {
        /// Effective git repository directory (after any `git -C`).
        repo_dir: Option<PathBuf>,
    },
    /// A local branch targeted by `git branch -d/-D/--delete <name>`.
    Branch {
        /// Full ref (`refs/heads/<name>`).
        ref_name: String,
        /// Branch name as written on the command line.
        short_name: String,
        /// Effective repository directory (after any `git -C`).
        repo_dir: Option<PathBuf>,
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
    /// A pull request targeted by `gh pr close` or `gh pr merge --delete-branch`.
    Pr {
        /// Canonical PR URL when a full URL was given.
        url: Option<String>,
        /// PR number when a full URL or bare integer (`42`, `#42`) was given.
        number: Option<u64>,
        /// Optional `-R`/`--repo` value (`owner/repo` or `host/owner/repo`).
        repo: Option<String>,
        /// Effective working directory when `gh` runs.
        cwd: Option<PathBuf>,
        /// Which PR rule matched (`GhPrClose` or `GhPrMergeDeleteBranch`).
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
}

impl DeleteTarget {
    /// The guard rule that produced this target.
    #[must_use]
    pub const fn rule(&self) -> DeleteRule {
        match self {
            DeleteTarget::Path { rule, .. } | DeleteTarget::Pr { rule, .. } => *rule,
            DeleteTarget::Worktree { .. } => DeleteRule::GitWorktreeRemove,
            DeleteTarget::WorktreePrune { .. } => DeleteRule::GitWorktreePrune,
            DeleteTarget::Branch { .. } => DeleteRule::GitBranchDelete,
            DeleteTarget::RemoteBranch { .. } => DeleteRule::GitPushDelete,
            DeleteTarget::ApiRemoteRef { .. } => DeleteRule::GhApiDeleteRef,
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

/// Recognize raw destructive targets in a shell command line (P24). Pure:
/// does no filesystem, git, or network I/O.
#[must_use]
pub fn recognize_deletes(call: &DeleteCall<'_>) -> Vec<DeleteTarget> {
    let mut out = Vec::new();
    let mut st = DeleteState {
        cwd: call.cwd.filter(|p| p.is_absolute()).map(Path::to_path_buf),
        home: call.home.filter(|p| p.is_absolute()),
        git_env: call.git_env,
        budget: MAX_SIMPLE_COMMANDS,
    };
    st.scan_script(call.command, 0, &mut out);
    out
}

struct DeleteState<'a> {
    cwd: Option<PathBuf>,
    home: Option<&'a Path>,
    git_env: bool,
    budget: usize,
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
        for (cmd, op) in &script.commands {
            if self.budget == 0 {
                break;
            }
            self.budget -= 1;
            self.scan_command(cmd, *op, depth, out);
        }
    }

    fn scan_command(
        &mut self,
        cmd: &SimpleCommand,
        op: Option<Op>,
        depth: usize,
        out: &mut Vec<DeleteTarget>,
    ) {
        if cmd.opaque {
            for sub in &cmd.subshells {
                let mut child = DeleteState {
                    cwd: self.cwd.clone(),
                    home: self.home,
                    git_env: self.git_env,
                    budget: self.budget,
                };
                child.scan_script(sub, depth + 1, out);
                self.budget = child.budget;
            }
            return;
        }
        let mut idx = 0;
        let words = &cmd.words;
        // Strip leading unquoted compound keywords (`if`, `then`, `{`, `!`, `time`, …).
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
        while let Some(w) = words.get(idx) {
            let Some(name) = w.assigns.as_deref() else {
                break;
            };
            assigned_git_env |= GIT_ENV.contains(&name);
            idx += 1;
        }
        if idx >= words.len() {
            // Assignments only: persist across subsequent commands.
            self.git_env |= assigned_git_env;
            return;
        }
        let mut local_cwd = self.cwd.clone();
        let mut local_git_env = self.git_env || assigned_git_env;
        // Strip transparent wrappers (`sudo`, `env`, `command`, `nohup`, `nice`, `exec`, `builtin`, `timeout`).
        loop {
            let Some(w) = words.get(idx) else {
                return;
            };
            let Some(raw_name) = self.resolve(w) else {
                return;
            };
            let base = basename(&raw_name);
            match base {
                "command" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w)) {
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
                    if words.get(idx).and_then(|w| self.resolve(w)).as_deref() == Some("--") {
                        idx += 1;
                    }
                }
                "exec" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w)) {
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
                    while let Some(w) = words.get(idx) {
                        if let Some(name) = w.assigns.as_deref() {
                            local_git_env |= GIT_ENV.contains(&name);
                            idx += 1;
                            continue;
                        }
                        let Some(a) = self.resolve(w) else {
                            return;
                        };
                        match a.as_str() {
                            "-i"
                            | "-"
                            | "--ignore-environment"
                            | "-0"
                            | "--null"
                            | "-v"
                            | "--debug" => idx += 1,
                            "-u" | "--unset" => idx += 2,
                            "-C" | "--chdir" => {
                                let target = words.get(idx + 1).and_then(|w| self.resolve(w));
                                local_cwd = target
                                    .as_deref()
                                    .and_then(|p| resolve_path(local_cwd.as_deref(), p));
                                idx += 2;
                            }
                            "--" => {
                                idx += 1;
                                break;
                            }
                            _ if a.starts_with("--unset=") => idx += 1,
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
                }
                "nice" => {
                    idx += 1;
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w)) {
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
                            idx += 1;
                            continue;
                        }
                        let Some(a) = self.resolve(w) else {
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
                    while let Some(a) = words.get(idx).and_then(|w| self.resolve(w)) {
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
        let Some(cmd_name) = self.resolve(cmd_word) else {
            return;
        };
        let args: Vec<Option<String>> = words[idx + 1..].iter().map(|w| self.resolve(w)).collect();
        let name = basename(&cmd_name);
        match name {
            "cd" | "pushd" => {
                let next = self.apply_cd(local_cwd, name, &args);
                if matches!(op, Some(Op::And | Op::Seq) | None) {
                    self.cwd = next;
                } else {
                    self.cwd = None;
                }
            }
            "export" => {
                self.git_env |= words[idx + 1..]
                    .iter()
                    .filter_map(|w| w.assigns.as_deref())
                    .any(|n| GIT_ENV.contains(&n));
            }
            n if MOVES_CWD.contains(&n) => {
                self.cwd = None;
            }
            "sh" | "bash" | "zsh" | "dash" => {
                if let Some(script_arg) = shell_c_script(&args) {
                    let mut child = DeleteState {
                        cwd: local_cwd,
                        home: self.home,
                        git_env: local_git_env,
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
            "gh" => parse_gh(&args, local_cwd.as_deref(), out),
            _ => {}
        }
    }

    fn resolve(&self, w: &Word) -> Option<String> {
        if w.unresolvable {
            return None;
        }
        if w.tilde {
            let home = self.home?.to_str()?;
            return Some(format!("{home}{}", &w.text[1..]));
        }
        Some(w.text.clone())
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
pub(super) fn shell_c_script(args: &[Option<String>]) -> Option<&str> {
    let mut i = 0;
    let mut saw_c = false;
    while let Some(a) = args.get(i) {
        let a = a.as_deref()?;
        if a == "--" {
            i += 1;
            break;
        }
        if a == "-o" || a == "+o" {
            i += 2;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 && !a.starts_with("--") {
            if a[1..].contains('c') {
                saw_c = true;
            }
            i += 1;
            continue;
        }
        break;
    }
    if saw_c {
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
            let Some(p) = args.get(i + 1).and_then(Option::as_deref) else {
                return;
            };
            if !p.is_empty() {
                dir = resolve_path(dir.as_deref(), p);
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
        });
    }
}

fn parse_gh(args: &[Option<String>], cwd: Option<&Path>, out: &mut Vec<DeleteTarget>) {
    match (
        args.first().and_then(Option::as_deref),
        args.get(1).and_then(Option::as_deref),
    ) {
        (Some("pr"), Some("close")) => {
            parse_gh_pr_target(&args[2..], cwd, DeleteRule::GhPrClose, false, out);
        }
        (Some("pr"), Some("merge")) => {
            parse_gh_pr_target(
                &args[2..],
                cwd,
                DeleteRule::GhPrMergeDeleteBranch,
                true,
                out,
            );
        }
        (Some("api"), _) => parse_gh_api_delete_ref(&args[1..], cwd, out),
        _ => {}
    }
}

fn parse_gh_pr_target(
    rest: &[Option<String>],
    cwd: Option<&Path>,
    rule: DeleteRule,
    require_delete_branch: bool,
    out: &mut Vec<DeleteTarget>,
) {
    let mut repo: Option<String> = None;
    let mut delete_branch = !require_delete_branch;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = rest.get(i) {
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
                "-R" | "--repo" => {
                    repo = rest
                        .get(i + 1)
                        .and_then(Option::as_deref)
                        .map(str::to_owned);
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
                _ if a.starts_with("--repo=") => {
                    repo = Some(a["--repo=".len()..].to_owned());
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    if !delete_branch {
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
    } else if let Ok(number) = target.trim_start_matches('#').parse::<u64>()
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

fn parse_gh_api_delete_ref(
    rest: &[Option<String>],
    cwd: Option<&Path>,
    out: &mut Vec<DeleteTarget>,
) {
    let mut is_delete = false;
    let mut hostname: Option<String> = None;
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(word) = rest.get(i) {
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
                "-X" | "--method" => {
                    if rest
                        .get(i + 1)
                        .and_then(Option::as_deref)
                        .is_some_and(|m| m.eq_ignore_ascii_case("DELETE"))
                    {
                        is_delete = true;
                    }
                    i += 2;
                }
                "--hostname" => {
                    hostname = rest
                        .get(i + 1)
                        .and_then(Option::as_deref)
                        .filter(|h| !h.is_empty())
                        .map(str::to_ascii_lowercase);
                    i += 2;
                }
                "-H" | "--header" | "-f" | "--raw-field" | "-F" | "--field" | "-q" | "--jq"
                | "-t" | "--template" | "--input" => {
                    i += 2;
                }
                _ if a.starts_with("--method=") => {
                    if a["--method=".len()..].eq_ignore_ascii_case("DELETE") {
                        is_delete = true;
                    }
                    i += 1;
                }
                _ if a.starts_with("--hostname=") => {
                    let h = &a["--hostname=".len()..];
                    if !h.is_empty() {
                        hostname = Some(h.to_ascii_lowercase());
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
    if !is_delete {
        return;
    }
    let Some(endpoint) = positional.first().copied() else {
        return;
    };
    let trimmed = endpoint.trim_start_matches('/');
    let Some(after_repos) = trimmed.strip_prefix("repos/") else {
        return;
    };
    let Some((owner_repo, branch)) = after_repos.split_once("/git/refs/heads/") else {
        return;
    };
    if owner_repo.matches('/').count() != 1 || branch.is_empty() {
        return;
    }
    out.push(DeleteTarget::ApiRemoteRef {
        hostname,
        owner_repo: owner_repo.to_ascii_lowercase(),
        ref_name: format!("refs/heads/{branch}"),
        cwd: cwd.map(Path::to_path_buf),
    });
}
