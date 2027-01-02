//! Production adapters for the local ports (design §1.2).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::{
    Clock, DigestPort, FileId, FileKind, ForgeFailure, ForgePort, FsPort, GitEnd, GitOutput,
    GitPort, HarnessRecordsPort, LivenessPort, PrObservation, PrState, ProcessInfo, ProcessPort,
};
use bitrot_sanitation_core::service::HostFacts;

/// The real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFs;

/// Production SHA-256 digest adapter backed by `sha2` (ADR-0001 §3.2 item 4).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDigest;

impl DigestPort for SystemDigest {
    fn sha256(&self, bytes: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes).into()
    }
}

impl FsPort for SystemFs {
    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn lstat(&self, path: &Path) -> io::Result<Option<FileKind>> {
        match std::fs::symlink_metadata(path) {
            Ok(m) => {
                let t = m.file_type();
                Ok(Some(if t.is_symlink() {
                    FileKind::Symlink
                } else if t.is_dir() {
                    FileKind::Dir
                } else if t.is_file() {
                    FileKind::File
                } else {
                    FileKind::Other
                }))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn file_id(&self, path: &Path) -> io::Result<Option<FileId>> {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(m) => Ok(Some(FileId {
                dev: m.dev(),
                ino: m.ino(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<(OsString, u64)>> {
        use std::os::unix::fs::DirEntryExt;
        std::fs::read_dir(dir)?
            .map(|e| e.map(|e| (e.file_name(), e.ino())))
            .collect()
    }

    fn created(&self, path: &Path) -> io::Result<Option<jiff::Timestamp>> {
        match std::fs::symlink_metadata(path) {
            Ok(m) => Ok(m
                .created()
                .ok()
                .and_then(|t| jiff::Timestamp::try_from(t).ok())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn first_line(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        use std::io::{BufRead, Read};
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut line = Vec::new();
        io::BufReader::new(file.take(64 * 1024)).read_until(b'\n', &mut line)?;
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        Ok(Some(line))
    }
}

/// The user's `git`, spawned with `-C <path>` and an argument vector, never
/// a shell, through the bounded runner (`crate::git_run`): the "GitCli
/// rules" of design §6.2 for a read-only call (the six repository-selecting
/// variables removed, so the path alone decides the repository; the fixed
/// `-c` options and variables; its own process group; a 120 s limit).
#[derive(Debug, Default, Clone, Copy)]
pub struct GitCli;

impl GitCli {
    fn run(dir: &Path, args: &[&str]) -> io::Result<GitOutput> {
        let out = crate::git_run::system().run_legacy(dir, args)?;
        if out.end == GitEnd::TimedOut {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "git {} did not finish within {} s",
                    args.first().unwrap_or(&""),
                    crate::git_run::CALL_LIMIT.as_secs()
                ),
            ));
        }
        Ok(out)
    }

    /// The exit status of a finished call.
    fn code(out: &GitOutput) -> Option<i32> {
        match out.end {
            GitEnd::Exit(c) => Some(c),
            GitEnd::TimedOut => None,
        }
    }

    fn stdout_line(dir: &Path, args: &[&str]) -> io::Result<String> {
        let out = Self::run(dir, args)?;
        if !out.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(io::Error::other(
                err.lines().next().unwrap_or("git failed").to_owned(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    }
}

impl GitPort for GitCli {
    fn common_dir(&self, path: &Path) -> io::Result<PathBuf> {
        Self::stdout_line(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .map(PathBuf::from)
    }

    fn toplevel(&self, path: &Path) -> io::Result<PathBuf> {
        Self::stdout_line(path, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
    }

    fn git_dir(&self, path: &Path) -> io::Result<PathBuf> {
        Self::stdout_line(path, &["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)
    }

    fn remote_url(&self, repo: &Path, remote: &str) -> io::Result<String> {
        Self::stdout_line(repo, &["remote", "get-url", "--", remote])
    }

    fn ref_exists(&self, repo: &Path, full_ref: &str) -> io::Result<bool> {
        let out = Self::run(repo, &["show-ref", "--verify", "--quiet", "--", full_ref])?;
        match Self::code(&out) {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
        }
    }

    fn is_ancestor(&self, repo: &Path, ancestor: &str, descendant: &str) -> io::Result<bool> {
        let out = Self::run(
            repo,
            &[
                "merge-base",
                "--is-ancestor",
                "--end-of-options",
                ancestor,
                descendant,
            ],
        )?;
        match Self::code(&out) {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
        }
    }

    fn rev_parse(&self, repo: &Path, full_ref: &str) -> io::Result<Option<String>> {
        if !self.ref_exists(repo, full_ref)? {
            return Ok(None);
        }
        let spec = format!("{full_ref}^{{commit}}");
        Self::stdout_line(repo, &["rev-parse", "--verify", "--end-of-options", &spec]).map(Some)
    }

    fn symbolic_ref(&self, repo: &Path, name: &str) -> io::Result<Option<String>> {
        let out = Self::run(repo, &["symbolic-ref", "-q", "--", name])?;
        match Self::code(&out) {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&out.stdout).trim_end().to_owned(),
            )),
            Some(1) => Ok(None),
            _ => Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
        }
    }

    fn linked_worktrees(&self, repo: &Path) -> io::Result<Vec<PathBuf>> {
        let text = Self::stdout_line(repo, &["worktree", "list", "--porcelain", "-z"])?;
        Ok(linked_worktrees_from_porcelain(&text))
    }

    fn local_branches(&self, repo: &Path) -> io::Result<Vec<String>> {
        let text = Self::stdout_line(
            repo,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
        )?;
        Ok(text
            .lines()
            .filter(|l| l.starts_with("refs/heads/"))
            .map(str::to_owned)
            .collect())
    }

    fn commit_exists(&self, repo: &Path, sha: &str) -> io::Result<bool> {
        let spec = format!("{sha}^{{commit}}");
        let out = Self::run(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &spec,
            ],
        )?;
        match Self::code(&out) {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
        }
    }

    fn patches_in_base(&self, repo: &Path, base: &str, head: &str) -> io::Result<bool> {
        if [base, head].iter().any(|r| r.starts_with('-')) {
            return Err(io::Error::other("a revision may not start with '-'"));
        }
        // `git cherry` skips merge commits, so a range holding one (an
        // evil merge, a hand-made resolution) is never proved (review N1).
        let range = format!("{base}..{head}");
        let merges =
            Self::stdout_line(repo, &["rev-list", "--merges", "--end-of-options", &range])?;
        if !merges.is_empty() {
            return Ok(false);
        }
        let text = Self::stdout_line(repo, &["cherry", base, head])?;
        Ok(text.lines().next().is_some() && !text.lines().any(|l| l.starts_with('+')))
    }

    fn first_parent_commits(
        &self,
        repo: &Path,
        exclude: &str,
        include: &str,
    ) -> io::Result<Vec<String>> {
        let range = format!("{exclude}..{include}");
        let text = Self::stdout_line(
            repo,
            &["rev-list", "--first-parent", "--end-of-options", &range],
        )?;
        Ok(text.lines().map(str::to_owned).collect())
    }
}

/// The linked worktree roots in `git worktree list --porcelain -z` output:
/// every `worktree <path>` record but the first (the primary checkout) and
/// any marked `bare`. Fields end with NUL and records with an empty field.
fn linked_worktrees_from_porcelain(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut record: Vec<&str> = Vec::new();
    let mut first = true;
    for field in text.split('\0').chain(std::iter::once("")) {
        if !field.is_empty() {
            record.push(field);
            continue;
        }
        if record.is_empty() {
            continue;
        }
        let path = record.iter().find_map(|f| f.strip_prefix("worktree "));
        let bare = record.contains(&"bare");
        if let Some(p) = path
            && !first
            && !bare
        {
            out.push(PathBuf::from(p));
        }
        first = false;
        record.clear();
    }
    out
}

/// The user's `gh`, spawned with an argument vector, never a shell, with
/// null stdin and prompts disabled. It makes network calls, so only
/// `evaluate` reaches it (NFR-2a, contract C2).
#[derive(Clone)]
pub struct GhCli {
    program: PathBuf,
    timeout: Duration,
    effects_timeout: Duration,
    cancel: Option<Cancel>,
}

/// Whether a pending signal asks the command to stop.
pub type Cancel = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

impl std::fmt::Debug for GhCli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GhCli")
            .field("program", &self.program)
            .field("timeout", &self.timeout)
            .field("effects_timeout", &self.effects_timeout)
            .field("cancellable", &self.cancel.is_some())
            .finish()
    }
}

/// How long one `gh` call may run before it is killed.
pub const GH_TIMEOUT: Duration = Duration::from_secs(30);

impl Default for GhCli {
    fn default() -> Self {
        Self::with_program("gh")
    }
}

impl GhCli {
    /// Run `program` in place of `gh` from `PATH`.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: GH_TIMEOUT,
            effects_timeout: crate::git_run::CALL_LIMIT,
            cancel: None,
        }
    }

    /// Kill a call that runs longer than `timeout` (default [`GH_TIMEOUT`]).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Kill a clean's `gh` call (`ForgeEffects`) with its process group
    /// after `timeout` (default 120 s, design §6.2).
    #[must_use]
    pub fn with_effects_timeout(mut self, timeout: Duration) -> Self {
        self.effects_timeout = timeout;
        self
    }

    /// Stop waiting for `gh` (and kill it) once `cancel` returns true.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = Some(cancel);
        self
    }
}

/// The clean pipeline's `gh` calls (design §9.1 "Network"): `gh pr view`
/// in stage 5 and `gh pr close` in step 10c. Each runs bounded (design
/// §6.2): its own process group, killed with it and reaped at the limit.
/// A stop at the limit is `BROT102`; `gh` asking for a login (exit 4, or
/// `gh auth login` in its message) is `BROT401`; a connection failure is
/// `BROT102`; anything else is `BROT103`.
impl bitrot_sanitation_core::ports::ForgeEffects for GhCli {
    fn pr_view(&self, url: &str) -> Result<PrState, ForgeFailure> {
        let out = self.effect_read(&["pr", "view", "--json", "state", "--", url])?;
        parse_pr_state(&out.stdout)
            .ok_or_else(|| ForgeFailure::Tool(format!("gh pr view {url} printed no PR state")))
    }

    fn pr_info(&self, url: &str) -> Result<bitrot_sanitation_core::ports::PrInfo, ForgeFailure> {
        let out = self.effect_read(&["pr", "view", "--json", "state,headRefName", "--", url])?;
        parse_pr_info(&out.stdout)
            .ok_or_else(|| ForgeFailure::Tool(format!("gh pr view {url} printed no PR state")))
    }

    fn prs_for_branch(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<Vec<bitrot_sanitation_core::ports::BranchPrInfo>, ForgeFailure> {
        if repo_slug.is_empty() || repo_slug.starts_with('-') {
            return Err(ForgeFailure::Tool(format!(
                "invalid GitHub repository slug '{repo_slug}'"
            )));
        }
        if branch.is_empty() {
            return Err(ForgeFailure::Tool(
                "invalid GitHub branch name ''".to_owned(),
            ));
        }
        const MAX_PRS: usize = 100;
        let head_eq;
        let args: Vec<&str> = if branch.starts_with('-') {
            head_eq = format!("--head={branch}");
            vec![
                "pr",
                "list",
                "--repo",
                repo_slug,
                &head_eq,
                "--state",
                "all",
                "--json",
                "number,url,state,headRefOid,mergedAt,isCrossRepository,headRepositoryOwner",
                "--limit",
                "101",
            ]
        } else {
            vec![
                "pr",
                "list",
                "--repo",
                repo_slug,
                "--head",
                branch,
                "--state",
                "all",
                "--json",
                "number,url,state,headRefOid,mergedAt,isCrossRepository,headRepositoryOwner",
                "--limit",
                "101",
            ]
        };
        let out = self.effect_read(&args)?;
        let prs = parse_branch_prs(&out.stdout, true).ok_or_else(|| {
            ForgeFailure::Tool(format!(
                "gh pr list --repo {repo_slug} --head {branch} printed invalid PR list"
            ))
        })?;
        if prs.len() > MAX_PRS {
            return Err(ForgeFailure::Tool(format!(
                "gh pr list --repo {repo_slug} --head {branch} returned more than {MAX_PRS} PRs \
                 (truncated); refusing to assume complete PR history"
            )));
        }
        Ok(prs)
    }

    fn open_prs_by_base(
        &self,
        repo_slug: &str,
        base_branch: &str,
    ) -> Result<Vec<bitrot_sanitation_core::ports::BranchPrInfo>, ForgeFailure> {
        if repo_slug.is_empty() || repo_slug.starts_with('-') {
            return Err(ForgeFailure::Tool(format!(
                "invalid GitHub repository slug '{repo_slug}'"
            )));
        }
        if base_branch.is_empty() {
            return Err(ForgeFailure::Tool(
                "invalid GitHub base branch name ''".to_owned(),
            ));
        }
        let base_eq;
        let args: Vec<&str> = if base_branch.starts_with('-') {
            base_eq = format!("--base={base_branch}");
            vec![
                "pr",
                "list",
                "--repo",
                repo_slug,
                &base_eq,
                "--state",
                "open",
                "--json",
                "number,url,state,headRefOid,mergedAt",
                "--limit",
                "10",
            ]
        } else {
            vec![
                "pr",
                "list",
                "--repo",
                repo_slug,
                "--base",
                base_branch,
                "--state",
                "open",
                "--json",
                "number,url,state,headRefOid,mergedAt",
                "--limit",
                "10",
            ]
        };
        let out = self.effect_read(&args)?;
        parse_branch_prs(&out.stdout, false).ok_or_else(|| {
            ForgeFailure::Tool(format!(
                "gh pr list --repo {repo_slug} --base {base_branch} printed invalid PR list"
            ))
        })
    }

    fn branch_protection(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<bitrot_sanitation_core::ports::BranchProtection, ForgeFailure> {
        if repo_slug.is_empty() || repo_slug.starts_with('-') {
            return Err(ForgeFailure::Tool(format!(
                "invalid GitHub repository slug '{repo_slug}'"
            )));
        }
        if branch.is_empty() {
            return Err(ForgeFailure::Tool(
                "invalid GitHub branch name ''".to_owned(),
            ));
        }
        let encoded = encode_uri_component(branch);
        let branch_endpoint = format!("repos/{repo_slug}/branches/{encoded}");
        let branch_out = self.effect_read(&["api", &branch_endpoint])?;
        let branch_json: serde_json::Value =
            serde_json::from_slice(&branch_out.stdout).map_err(|_| {
                ForgeFailure::Tool(format!("gh api {branch_endpoint} printed invalid JSON"))
            })?;
        let protected = branch_json
            .get("protected")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                ForgeFailure::Tool(format!(
                    "gh api {branch_endpoint} omitted boolean 'protected' field"
                ))
            })?;

        let rules_endpoint = format!("repos/{repo_slug}/rules/branches/{encoded}");
        let rules_out = self.effect_read(&["api", &rules_endpoint])?;
        let rules_json: serde_json::Value =
            serde_json::from_slice(&rules_out.stdout).map_err(|_| {
                ForgeFailure::Tool(format!("gh api {rules_endpoint} printed invalid JSON"))
            })?;
        let active_rulesets = rules_json
            .as_array()
            .ok_or_else(|| {
                ForgeFailure::Tool(format!(
                    "gh api {rules_endpoint} did not return a rules array"
                ))
            })?
            .len();

        Ok(bitrot_sanitation_core::ports::BranchProtection {
            protected,
            active_rulesets,
        })
    }

    fn repo_prs(
        &self,
        repo_slug: &str,
    ) -> Option<Result<bitrot_sanitation_core::ports::RepoPrBatch, ForgeFailure>> {
        if repo_slug.is_empty() || repo_slug.starts_with('-') {
            return Some(Err(ForgeFailure::Tool(format!(
                "invalid GitHub repository slug '{repo_slug}'"
            ))));
        }
        const MAX_PRS: usize = 100;
        let args = [
            "pr",
            "list",
            "--repo",
            repo_slug,
            "--state",
            "all",
            "--json",
            "number,url,state,headRefOid,headRefName,baseRefName,mergedAt,isCrossRepository,headRepositoryOwner",
            "--limit",
            "101",
        ];
        let out = match self.effect_read(&args) {
            Ok(out) => out,
            Err(e) => return Some(Err(e)),
        };
        let mut prs = parse_repo_prs(&out.stdout)?;
        let complete = prs.len() <= MAX_PRS;
        if !complete {
            prs.truncate(MAX_PRS);
        }
        Some(Ok(bitrot_sanitation_core::ports::RepoPrBatch {
            prs,
            complete,
        }))
    }

    fn pr_close(&self, url: &str) -> Result<(), ForgeFailure> {
        // Explicitly never pass `--delete-branch` / `-d`: PR `close` mode
        // preserves the remote head branch (P23).
        self.effect(&["pr", "close", "--", url]).map(drop)
    }
}

impl GhCli {
    /// One bounded read-only `gh` query capped by `min(effects_timeout, timeout)`
    /// so reporting paths (`brot status`) never hang for 120 s on a single call.
    fn effect_read(&self, args: &[&str]) -> Result<GitOutput, ForgeFailure> {
        self.effect_with_timeout(args, self.effects_timeout.min(self.timeout))
    }

    /// One bounded `gh` call of a clean; `Ok` only on exit 0.
    fn effect(&self, args: &[&str]) -> Result<GitOutput, ForgeFailure> {
        self.effect_with_timeout(args, self.effects_timeout)
    }

    fn effect_with_timeout(
        &self,
        args: &[&str],
        limit: Duration,
    ) -> Result<GitOutput, ForgeFailure> {
        let mut cmd = Command::new(&self.program);
        cmd.args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
        let shown = format!("gh {}", args.get(..2).unwrap_or(args).join(" "));
        let out = crate::git_run::run_bounded(&mut cmd, None, limit)
            .map_err(|e| ForgeFailure::Tool(format!("running {}: {e}", self.program.display())))?;
        match out.end {
            GitEnd::Exit(0) => Ok(out),
            GitEnd::TimedOut => Err(ForgeFailure::Network(format!(
                "{shown} did not finish within {} s and was stopped",
                limit.as_secs()
            ))),
            GitEnd::Exit(code) => Err(gh_failure(&shown, code, &out.stderr)),
        }
    }
}

/// The class of a failed `gh` call, from its exit status and message.
fn gh_failure(shown: &str, code: i32, stderr: &[u8]) -> ForgeFailure {
    let text = String::from_utf8_lossy(stderr);
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no message");
    let message = format!("{shown} exited {code}: {first}");
    let lower = text.to_lowercase();
    if code == 4 || lower.contains("gh auth login") || lower.contains("not logged in") {
        return ForgeFailure::Unauthenticated(message);
    }
    const RATE_LIMIT: [&str; 5] = [
        "rate limit",
        "secondary rate limit",
        "api rate limit exceeded",
        "http 429",
        "abuse detection",
    ];
    if RATE_LIMIT.iter().any(|m| lower.contains(m)) {
        return ForgeFailure::RateLimited(message);
    }
    const NETWORK: [&str; 10] = [
        "error connecting to",
        "could not resolve host",
        "no such host",
        "dial tcp",
        "connection refused",
        "connection reset",
        "network is unreachable",
        "i/o timeout",
        "tls handshake",
        "timeout awaiting",
    ];
    if NETWORK.iter().any(|m| lower.contains(m)) {
        ForgeFailure::Network(message)
    } else {
        ForgeFailure::Tool(message)
    }
}

/// `{"state": "OPEN" | "MERGED" | "CLOSED"}`.
fn parse_pr_state(stdout: &[u8]) -> Option<PrState> {
    parse_pr_info(stdout).map(|i| i.state)
}

/// `{"state": "OPEN" | "MERGED" | "CLOSED", "headRefName": "..."}`.
fn parse_pr_info(stdout: &[u8]) -> Option<bitrot_sanitation_core::ports::PrInfo> {
    let v: serde_json::Value = serde_json::from_slice(stdout).ok()?;
    let state = match v.get("state").and_then(serde_json::Value::as_str)? {
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ => return None,
    };
    let head_ref = v
        .get("headRefName")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(bitrot_sanitation_core::ports::PrInfo { state, head_ref })
}

/// `[{"number": 42, "url": "...", "state": "MERGED", "headRefOid": "...", "mergedAt": "..."}]`.
fn parse_branch_prs(
    stdout: &[u8],
    require_repo_identity: bool,
) -> Option<Vec<bitrot_sanitation_core::ports::BranchPrInfo>> {
    let items = serde_json::from_slice::<serde_json::Value>(stdout)
        .ok()?
        .as_array()?
        .clone();
    let mut out = Vec::with_capacity(items.len());
    for v in items {
        let number = v
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .filter(|n| *n > 0)?;
        let url = v
            .get("url")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let state = match v.get("state").and_then(serde_json::Value::as_str)? {
            "OPEN" => PrState::Open,
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ => return None,
        };
        let head_ref_oid = match v.get("headRefOid") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Null) => String::new(),
            _ => return None,
        };
        let merged_at = match v.get("mergedAt") {
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(serde_json::Value::String(_) | serde_json::Value::Null) | None => None,
            _ => return None,
        };
        let is_cross_repository = match v.get("isCrossRepository") {
            Some(serde_json::Value::Bool(b)) => Some(*b),
            None if !require_repo_identity => None,
            _ => return None,
        };
        let head_repo_owner = v
            .get("headRepositoryOwner")
            .and_then(|o| o.get("login"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.push(bitrot_sanitation_core::ports::BranchPrInfo {
            number,
            url,
            state,
            head_ref_oid,
            merged_at,
            is_cross_repository,
            head_repo_owner,
        });
    }
    Some(out)
}

/// Repository-wide PR list JSON with `headRefName` and `baseRefName`.
fn parse_repo_prs(stdout: &[u8]) -> Option<Vec<bitrot_sanitation_core::ports::RepoPrEntry>> {
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let items = serde_json::from_slice::<serde_json::Value>(stdout)
        .ok()?
        .as_array()?
        .clone();
    let mut out = Vec::with_capacity(items.len());
    for v in items {
        let head_ref_name = v
            .get("headRefName")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let base_ref_name = v
            .get("baseRefName")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let pr = parse_branch_prs(serde_json::to_vec(&[v]).ok()?.as_slice(), true)?
            .into_iter()
            .next()?;
        out.push(bitrot_sanitation_core::ports::RepoPrEntry {
            pr,
            head_ref_name,
            base_ref_name,
        });
    }
    Some(out)
}

/// Percent-encode a single GitHub API URI path component (RFC 3986 unreserved
/// characters stay literal; `/` and everything else are `%XX`-encoded).
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

impl GhCli {
    fn read_pr(&self, url: &str, fields: &str) -> io::Result<Vec<u8>> {
        let mut cmd = Command::new(&self.program);
        cmd.args(["pr", "view", "--json", fields, "--", url])
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
        let out = output_within(&mut cmd, self.timeout, &|| self.cancelled()).map_err(|e| {
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) {
                e
            } else {
                io::Error::new(e.kind(), format!("running {}: {e}", self.program.display()))
            }
        })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(io::Error::other(
                err.lines().next().unwrap_or("gh failed").to_owned(),
            ));
        }
        Ok(out.stdout)
    }
}

impl ForgePort for GhCli {
    fn pr_state(&self, url: &str) -> io::Result<PrState> {
        parse_pr_state(&self.read_pr(url, "state")?)
            .ok_or_else(|| io::Error::other("gh printed no PR state"))
    }

    fn pr_observation(&self, url: &str) -> io::Result<PrObservation> {
        let bytes = self.read_pr(url, "state,url,headRefOid,mergedAt")?;
        let state =
            parse_pr_state(&bytes).ok_or_else(|| io::Error::other("gh printed no PR state"))?;
        let data: serde_json::Value = serde_json::from_slice(&bytes)?;
        let field = |name: &str| data[name].as_str().map(str::to_owned);
        Ok(PrObservation {
            state,
            url: field("url"),
            head: field("headRefOid"),
            merged_at: field("mergedAt"),
        })
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c())
    }
}

/// After the child exits, how long the pipe readers get to finish. A
/// background grandchild can hold the pipes open for much longer; the
/// output read so far is used then (review E3).
const DRAIN_GRACE: Duration = Duration::from_millis(200);

/// Run `cmd` with null stdin and captured output, killing it after
/// `timeout` or once `cancelled` returns true (no async runtime: poll
/// `try_wait` with short sleeps). The pipes are drained on their own
/// threads so a chatty child cannot stall, and are never waited for past
/// [`DRAIN_GRACE`] after the child exits, so the bound holds.
fn output_within(
    cmd: &mut Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    type Sink = Arc<Mutex<Vec<u8>>>;
    fn drain(pipe: Option<impl Read + Send + 'static>) -> (Sink, std::thread::JoinHandle<()>) {
        let sink: Sink = Arc::default();
        let into = Arc::clone(&sink);
        let handle = std::thread::spawn(move || {
            let Some(mut p) = pipe else { return };
            let mut chunk = [0_u8; 8192];
            while let Ok(n) = p.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut buf) = into.lock() {
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
        });
        (sink, handle)
    }
    fn take(sink: &Sink) -> Vec<u8> {
        sink.lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    }

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout, out_thread) = drain(child.stdout.take());
    let (stderr, err_thread) = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let stop = if cancelled() {
            Some(io::Error::new(io::ErrorKind::Interrupted, "interrupted"))
        } else if Instant::now() >= deadline {
            Some(io::Error::new(io::ErrorKind::TimedOut, "gh timed out"))
        } else {
            None
        };
        if let Some(e) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let grace = (Instant::now() + DRAIN_GRACE).min(deadline.max(Instant::now()));
    while !(out_thread.is_finished() && err_thread.is_finished()) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(std::process::Output {
        status,
        stdout: take(&stdout),
        stderr: take(&stderr),
    })
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::now()
    }
}

/// [`GitCli`] for the hook process (design §10.1 budget). `toplevel` and
/// `common_dir` are answered together by one `git rev-parse
/// --path-format=absolute --show-toplevel --git-common-dir`, and both
/// answers are kept for the life of the process under the queried path and
/// under the work tree root: a worktree and the branch `git worktree add -b`
/// made in it share one spawn. When the combined query fails (a bare
/// repository, a path inside `.git`), the single query runs, so no answer
/// differs from [`GitCli`]'s. Every other query is [`GitCli`]'s.
#[derive(Debug, Default)]
pub struct HookGit {
    located: std::sync::Mutex<Vec<(PathBuf, Located)>>,
    ref_tips: std::sync::Mutex<Vec<(PathBuf, String, String)>>,
}

/// One combined `rev-parse` answer.
#[derive(Debug, Clone)]
struct Located {
    top: PathBuf,
    common: PathBuf,
    git_dir: PathBuf,
}

impl HookGit {
    /// The work tree root, common git dir and git dir of `path`, from the
    /// cache or one combined query; `None` when the combined query fails.
    fn locate(&self, path: &Path) -> Option<Located> {
        let mut cache = self.located.lock().ok()?;
        if let Some((_, found)) = cache.iter().find(|(p, _)| p == path) {
            return Some(found.clone());
        }
        let out = GitCli::run(
            path,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
                "--absolute-git-dir",
            ],
        )
        .ok()
        .filter(GitOutput::success)?;
        let text = String::from_utf8(out.stdout).ok()?;
        let [top, common, git_dir] = text.lines().collect::<Vec<_>>()[..] else {
            return None;
        };
        let found = Located {
            top: PathBuf::from(top),
            common: PathBuf::from(common),
            git_dir: PathBuf::from(git_dir),
        };
        cache.push((path.to_path_buf(), found.clone()));
        if found.top != path {
            cache.push((found.top.clone(), found.clone()));
        }
        Some(found)
    }

    fn is_safe_ref_name(name: &str) -> bool {
        !name.is_empty() && !name.contains("..") && !name.starts_with('/') && !name.contains('\\')
    }

    fn is_reftable_repo(common: &Path) -> bool {
        common.join("reftable").is_dir()
    }

    /// Read a regular (non-symlink) loose ref file. Returns `Ok(Some(text))`
    /// when a regular file exists, `Ok(None)` when absent, and `Err(())` when
    /// the path is a symlink or unreadable (caller must fall back to `GitCli`).
    fn read_regular_ref_file(path: &Path) -> Result<Option<String>, ()> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(());
                }
                std::fs::read_to_string(path).map(Some).map_err(|_| ())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(()),
        }
    }

    fn cached_git_dir(&self, path: &Path) -> Option<(PathBuf, PathBuf)> {
        if let Ok(cache) = self.located.lock()
            && let Some((_, l)) = cache.iter().find(|(p, _)| p == path)
        {
            return Some((l.common.clone(), l.git_dir.clone()));
        }
        // Only treat `path` directly as a primary/bare git dir when it is NOT a
        // linked worktree's per-worktree git dir (which carries `commondir`) and
        // actually contains `HEAD` + `objects/`.
        if path.join("HEAD").is_file()
            && !path.join("commondir").is_file()
            && path.join("objects").is_dir()
        {
            return Some((path.to_path_buf(), path.to_path_buf()));
        }
        let dot_git = path.join(".git");
        if std::fs::symlink_metadata(&dot_git)
            .ok()
            .is_some_and(|m| m.file_type().is_dir())
            && dot_git.join("objects").is_dir()
        {
            return Some((dot_git.clone(), dot_git));
        }
        if let Some(l) = self.locate(path) {
            return Some((l.common, l.git_dir));
        }
        None
    }

    fn read_loose_or_packed_ref(common: &Path, git_dir: &Path, full_ref: &str) -> Option<String> {
        if Self::is_reftable_repo(common) {
            return None;
        }
        let mut cur = full_ref.to_owned();
        for _ in 0..5 {
            if !Self::is_safe_ref_name(&cur) {
                return None;
            }
            // Worktree-local pseudo-refs like `HEAD` must NEVER fall back to
            // `common` (which holds the primary checkout's `HEAD`).
            let candidates: Vec<PathBuf> = if cur.starts_with("refs/") {
                vec![git_dir.join(&cur), common.join(&cur)]
            } else {
                vec![git_dir.join(&cur)]
            };
            let mut followed = false;
            for p in candidates {
                match Self::read_regular_ref_file(&p) {
                    Ok(Some(raw)) => {
                        let line = raw.trim();
                        if let Some(target) = line.strip_prefix("ref:") {
                            let target = target.trim();
                            // Reftable stub ref (`ref: refs/heads/.invalid`): fall back to GitCli.
                            if target == "refs/heads/.invalid" {
                                return None;
                            }
                            cur = target.to_owned();
                            followed = true;
                            break;
                        }
                        if line.len() >= 40 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Some(line.to_owned());
                        }
                        return None;
                    }
                    Ok(None) => {}
                    Err(()) => return None,
                }
            }
            if followed {
                continue;
            }
            // Fall back to `packed-refs` in the common git dir (still 0 git spawns),
            // only for `refs/*` entries and only when `packed-refs` is a regular file.
            if cur.starts_with("refs/")
                && let Ok(Some(packed)) = Self::read_regular_ref_file(&common.join("packed-refs"))
            {
                for line in packed.lines() {
                    if line.starts_with('#') || line.starts_with('^') {
                        continue;
                    }
                    if let Some((sha, name)) = line.split_once(' ')
                        && name.trim() == cur
                        && sha.len() >= 40
                        && sha.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Some(sha.to_owned());
                    }
                }
            }
            return None;
        }
        None
    }
}

impl GitPort for HookGit {
    fn common_dir(&self, path: &Path) -> io::Result<PathBuf> {
        match self.locate(path) {
            Some(l) => Ok(l.common),
            None => GitCli.common_dir(path),
        }
    }

    fn toplevel(&self, path: &Path) -> io::Result<PathBuf> {
        match self.locate(path) {
            Some(l) => Ok(l.top),
            None => GitCli.toplevel(path),
        }
    }

    fn git_dir(&self, path: &Path) -> io::Result<PathBuf> {
        match self.locate(path) {
            Some(l) => Ok(l.git_dir),
            None => GitCli.git_dir(path),
        }
    }

    fn remote_url(&self, repo: &Path, remote: &str) -> io::Result<String> {
        GitCli.remote_url(repo, remote)
    }

    fn ref_exists(&self, repo: &Path, full_ref: &str) -> io::Result<bool> {
        // Run `show-ref --verify -- <ref>` (same 1 git spawn as `GitCli::ref_exists`
        // on the hot existing-ref path) and cache its resolved tip SHA so
        // provenance `rev_parse` needs 0 extra spawns. On any non-zero exit,
        // delegate to `GitCli::ref_exists` (`--quiet`) so missing refs return
        // `Ok(false)` while broken refs or non-repo failures propagate `Err`.
        let out = GitCli::run(repo, &["show-ref", "--verify", "--", full_ref])?;
        if out.success() {
            if let Ok(text) = std::str::from_utf8(&out.stdout)
                && let Some(sha) = text.split_whitespace().next()
                && sha.len() >= 40
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
                && let Ok(mut tips) = self.ref_tips.lock()
            {
                tips.push((repo.to_path_buf(), full_ref.to_owned(), sha.to_owned()));
            }
            Ok(true)
        } else {
            GitCli.ref_exists(repo, full_ref)
        }
    }

    fn is_ancestor(&self, repo: &Path, ancestor: &str, descendant: &str) -> io::Result<bool> {
        GitCli.is_ancestor(repo, ancestor, descendant)
    }

    fn symbolic_ref(&self, repo: &Path, name: &str) -> io::Result<Option<String>> {
        if Self::is_safe_ref_name(name)
            && let Some((common, git_dir)) = self.cached_git_dir(repo)
            && !Self::is_reftable_repo(&common)
        {
            let candidates: Vec<PathBuf> = if name.starts_with("refs/") {
                vec![git_dir.join(name), common.join(name)]
            } else {
                vec![git_dir.join(name)]
            };
            for p in candidates {
                match Self::read_regular_ref_file(&p) {
                    Ok(Some(raw)) => {
                        let line = raw.trim();
                        if let Some(target) = line.strip_prefix("ref:") {
                            let target = target.trim();
                            if target == "refs/heads/.invalid" {
                                break;
                            }
                            return Ok(Some(target.to_owned()));
                        }
                        if line.len() >= 40 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Ok(None);
                        }
                        break;
                    }
                    Ok(None) => {}
                    Err(()) => break,
                }
            }
        }
        GitCli.symbolic_ref(repo, name)
    }

    fn rev_parse(&self, repo: &Path, full_ref: &str) -> io::Result<Option<String>> {
        if let Ok(tips) = self.ref_tips.lock()
            && let Some((_, _, sha)) = tips
                .iter()
                .rev()
                .find(|(r, name, _)| r == repo && name == full_ref)
        {
            return Ok(Some(sha.clone()));
        }
        if let Some((common, git_dir)) = self.cached_git_dir(repo)
            && let Some(sha) = Self::read_loose_or_packed_ref(&common, &git_dir, full_ref)
        {
            return Ok(Some(sha));
        }
        GitCli.rev_parse(repo, full_ref)
    }

    fn linked_worktrees(&self, repo: &Path) -> io::Result<Vec<PathBuf>> {
        GitCli.linked_worktrees(repo)
    }

    fn local_branches(&self, repo: &Path) -> io::Result<Vec<String>> {
        GitCli.local_branches(repo)
    }

    fn patches_in_base(&self, repo: &Path, base: &str, head: &str) -> io::Result<bool> {
        GitCli.patches_in_base(repo, base, head)
    }

    fn commit_exists(&self, repo: &Path, sha: &str) -> io::Result<bool> {
        GitCli.commit_exists(repo, sha)
    }

    fn first_parent_commits(
        &self,
        repo: &Path,
        exclude: &str,
        include: &str,
    ) -> io::Result<Vec<String>> {
        GitCli.first_parent_commits(repo, exclude, include)
    }
}

/// The process table through `ps` (design §10.4).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcesses;

impl ProcessPort for SystemProcesses {
    fn parent(&self) -> Option<i64> {
        #[cfg(unix)]
        {
            Some(i64::from(std::os::unix::process::parent_id()))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// `ps -o ppid= -o comm= -p <pid>` in the C locale.
    fn info(&self, pid: i64) -> io::Result<Option<ProcessInfo>> {
        if pid <= 0 {
            return Err(io::Error::other(format!("invalid PID {pid}")));
        }
        let out = Command::new("ps")
            .args(["-o", "ppid=", "-o", "comm=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        match (out.status.success(), text.is_empty()) {
            (true, false) => parse_ps_info(&text).map(Some),
            // `ps` exits 1 with no output when no process matches.
            (false, true) if out.status.code() == Some(1) && out.stderr.is_empty() => Ok(None),
            _ => Err(io::Error::other(format!(
                "ps failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }
}

/// `<ppid> <command>` from `ps -o ppid= -o comm=`.
fn parse_ps_info(line: &str) -> io::Result<ProcessInfo> {
    let (ppid, command) = line
        .trim()
        .split_once(char::is_whitespace)
        .ok_or_else(|| io::Error::other(format!("unexpected ps output: {line}")))?;
    Ok(ProcessInfo {
        ppid: ppid.parse().map_err(io::Error::other)?,
        command: command.trim().to_owned(),
    })
}

/// The harnesses' own session records (FR-HOOK-3). Only OpenCode's is
/// read: its fork parent is `session_v2.fork_session_id` in its SQLite
/// database (captured in P04-TS01, D16; design §10.3).
/// The Claude Code, Codex, and Muse formats are unverified, so they answer
/// `None`.
///
/// The read never creates, removes, or modifies a file in OpenCode's data
/// directory. When this reader was built, a plain read-only open of a WAL
/// database was measured to create `-wal` and `-shm` when they were absent
/// (and it cannot remove them), and a WAL reader writes its read marks
/// into `-shm`. So the database is read only when it has no `-wal`,
/// `-shm`, or `-journal` beside its resolved path (symlinks followed),
/// through an `immutable=1` read-only URI, which takes no lock and opens
/// no side file; with side files present (OpenCode running, or a crash
/// left them) the read is skipped and answers `None`.
/// `tests/opencode_records.rs` does not repeat the plain-open measurement;
/// it asserts that this reader leaves every file in the directory
/// byte-identical, closed, live, stale, and through a symlink.
#[derive(Debug, Default, Clone)]
pub struct HarnessRecords {
    /// OpenCode's database: `OPENCODE_DB`, else
    /// `$XDG_DATA_HOME/opencode/opencode.db`.
    pub opencode_db: Option<PathBuf>,
    /// Muse's session index database: `$XDG_DATA_HOME/muse/session-index.db`.
    pub muse_session_index_db: Option<PathBuf>,
}

/// Resolve OpenCode's database path from the process environment:
/// `OPENCODE_DB`, else `$XDG_DATA_HOME/opencode/opencode.db`.
#[must_use]
pub fn default_opencode_db() -> Option<PathBuf> {
    std::env::var_os("OPENCODE_DB")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            etcetera::base_strategy::choose_base_strategy()
                .ok()
                .map(|s| etcetera::BaseStrategy::data_dir(&s).join("opencode/opencode.db"))
        })
}

/// Outcome of attempting an immutable, zero-mutation open of OpenCode's
/// SQLite database.
enum OpenCodeDb {
    /// Opened read-only with `immutable=1` (no side files present).
    Open(rusqlite::Connection),
    /// The database file does not exist or is not a regular file.
    Missing,
    /// One or more SQLite side files (`-wal`, `-shm`, `-journal`) sit beside
    /// the resolved database path, so opening was skipped to avoid mutating
    /// `-shm` or reading stale uncheckpointed pages.
    SideFilesPresent,
}

/// Open OpenCode's SQLite database read-only without ever creating, removing,
/// or modifying a file in OpenCode's data directory.
fn open_opencode_db_readonly(given: &Path) -> io::Result<OpenCodeDb> {
    // SQLite keeps the side files beside the resolved file, so a symlinked
    // path is resolved before the check and the open (E3).
    let Ok(db) = std::fs::canonicalize(given) else {
        return Ok(OpenCodeDb::Missing);
    };
    if !db.is_file() {
        return Ok(OpenCodeDb::Missing);
    }
    if has_side_files(&db) {
        return Ok(OpenCodeDb::SideFilesPresent);
    }
    let conn = rusqlite::Connection::open_with_flags(
        immutable_uri(&db),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(io::Error::other)?;
    conn.busy_timeout(Duration::from_millis(100))
        .map_err(io::Error::other)?;
    Ok(OpenCodeDb::Open(conn))
}

impl HarnessRecordsPort for HarnessRecords {
    fn forked_from(&self, harness: Harness, id: &str) -> io::Result<Option<String>> {
        let (given, query) = match harness {
            Harness::OpenCode => (
                self.opencode_db.as_deref(),
                "SELECT fork_session_id FROM session_v2 WHERE id = ?1",
            ),
            Harness::Muse => (
                self.muse_session_index_db.as_deref(),
                "SELECT msp_fork_source_session_id FROM sessions WHERE id = ?1",
            ),
            _ => return Ok(None),
        };
        let Some(given) = given else {
            return Ok(None);
        };
        let OpenCodeDb::Open(conn) = open_opencode_db_readonly(given)? else {
            return Ok(None);
        };
        let parent: Option<Option<String>> = conn
            .query_row(query, [id], |r| r.get(0))
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(io::Error::other(e)),
            })?;
        Ok(parent.flatten().filter(|p| !p.is_empty()))
    }
}

/// Whether SQLite side files sit beside `db`: a WAL (`-wal`, `-shm`) or a
/// rollback journal (`-journal`). A missing answer counts as present.
fn has_side_files(db: &Path) -> bool {
    ["-wal", "-shm", "-journal"].iter().any(|suffix| {
        let mut p = db.as_os_str().to_owned();
        p.push(suffix);
        !matches!(std::fs::symlink_metadata(&p), Err(e) if e.kind() == io::ErrorKind::NotFound)
    })
}

/// `file:<path>?mode=ro&immutable=1`, with the characters a URI path
/// reserves (`%`, `?`, `#`) percent-encoded.
fn immutable_uri(db: &Path) -> String {
    let mut path = String::new();
    for c in db.to_string_lossy().chars() {
        match c {
            '%' => path.push_str("%25"),
            '?' => path.push_str("%3f"),
            '#' => path.push_str("%23"),
            c => path.push(c),
        }
    }
    format!("file:{path}?mode=ro&immutable=1")
}

/// Hostname, OS user, and version for the action log (FR-OBJ-11, 5b).
#[must_use]
pub fn host_facts(version: &str) -> HostFacts {
    let user = ["USER", "LOGNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "unknown".to_owned());
    HostFacts {
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
        os_user: user,
        brot_version: version.to_owned(),
    }
}

/// Liveness facts from `ps`, the filesystem, and read-only harness records
/// (design §10.4).
#[derive(Debug, Default, Clone)]
pub struct SystemLiveness {
    /// OpenCode's database (`OPENCODE_DB`, else
    /// `$XDG_DATA_HOME/opencode/opencode.db`), read via `immutable=1` only when
    /// no `-wal`/`-shm`/`-journal` side files exist beside its resolved path.
    pub opencode_db: Option<PathBuf>,
}

impl SystemLiveness {
    /// Resolve OpenCode's database path from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            opencode_db: default_opencode_db(),
        }
    }
}

impl LivenessPort for SystemLiveness {
    /// `ps -o lstart= -p <pid>` with a fixed locale and time zone, so the
    /// text compares equal across runs.
    fn process_started(&self, pid: i64) -> io::Result<Option<String>> {
        if pid <= 0 {
            return Err(io::Error::other(format!("invalid PID {pid}")));
        }
        let out = Command::new("/bin/ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .stdin(std::process::Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        match (out.status.success(), text.is_empty()) {
            (true, false) => Ok(Some(text)),
            // `ps` exits 1 with no output when no process matches.
            (false, true) if out.status.code() == Some(1) && out.stderr.is_empty() => Ok(None),
            _ => Err(io::Error::other(format!(
                "ps failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    fn modified(&self, path: &Path) -> io::Result<Option<jiff::Timestamp>> {
        match std::fs::metadata(path) {
            Ok(m) => jiff::Timestamp::try_from(m.modified()?)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Muse's native list (`muse sessions --json`) is not read in this version
    /// (keeps sessions alive).
    ///
    /// OpenCode's `session_v2` table (verified on v2.5.1) is queried read-only
    /// via `immutable=1` **only** when `opencode.db` exists and has no
    /// `-wal`/`-shm`/`-journal` side files beside its resolved path: an
    /// unarchived row (`time_archived IS NULL`) is listed (`Ok(Some(true))`),
    /// an archived or deleted row is not (`Ok(Some(false))`). When side files
    /// exist or the database is absent/unreadable, an error is returned so the
    /// session stays alive and zero files in OpenCode's data dir are touched.
    fn natively_listed(&self, harness: Harness, id: &str) -> io::Result<Option<bool>> {
        match harness {
            Harness::Muse => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native session list not read in this version",
            )),
            Harness::OpenCode => {
                let Some(given) = &self.opencode_db else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "OpenCode database path is unknown",
                    ));
                };
                let conn = match open_opencode_db_readonly(given)? {
                    OpenCodeDb::Open(conn) => conn,
                    OpenCodeDb::Missing => {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "OpenCode database not found",
                        ));
                    }
                    OpenCodeDb::SideFilesPresent => {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "OpenCode database has active side files; skipped to stay read-only",
                        ));
                    }
                };
                match conn.query_row(
                    "SELECT time_archived FROM session_v2 WHERE id = ?1",
                    [id],
                    |r| r.get::<_, Option<i64>>(0),
                ) {
                    Ok(None) => Ok(Some(true)),
                    Ok(Some(_)) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Some(false)),
                    Err(e) => Err(io::Error::other(e)),
                }
            }
            Harness::ClaudeCode
            | Harness::Codex
            | Harness::Antigravity
            | Harness::Borg1
            | Harness::Pi
            | Harness::DeepSeekHarness
            | Harness::Other => Ok(None),
        }
    }
}

/// The type of the filesystem holding `path`, or of its nearest existing
/// ancestor (design §3.1: `doctor` warns about a network filesystem), from
/// the mount table: `/proc/self/mounts` on Linux, `/sbin/mount` elsewhere.
/// `None` when it cannot be told; that is never an error.
#[must_use]
pub fn filesystem_type(path: &Path) -> Option<String> {
    let mut dir = path;
    let existing = loop {
        if let Ok(real) = std::fs::canonicalize(dir) {
            break real;
        }
        dir = dir.parent()?;
    };
    let mounts = match std::fs::read_to_string("/proc/self/mounts") {
        Ok(text) => parse_proc_mounts(&text),
        Err(_) => {
            let out = Command::new("/sbin/mount")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            parse_bsd_mount(&String::from_utf8_lossy(&out.stdout))
        }
    };
    mounts
        .into_iter()
        .filter(|(mount, _)| existing.starts_with(mount))
        .max_by_key(|(mount, _)| mount.components().count())
        .map(|(_, fstype)| fstype)
}

/// `(mount point, type)` from `/proc/self/mounts` lines
/// (`device mountpoint type options 0 0`, with `\040`-style escapes).
fn parse_proc_mounts(text: &str) -> Vec<(PathBuf, String)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (_, mount, fstype) = (fields.next()?, fields.next()?, fields.next()?);
            Some((PathBuf::from(unescape_octal(mount)), fstype.to_owned()))
        })
        .collect()
}

fn unescape_octal(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let code = rest
            .get(i + 1..i + 4)
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(b) => {
                out.push(char::from(b));
                rest = &rest[i + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `(mount point, type)` from BSD/macOS `mount` lines
/// (`device on /mount/point (type, option, …)`).
fn parse_bsd_mount(text: &str) -> Vec<(PathBuf, String)> {
    text.lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once(" on ")?;
            let open = rest.rfind(" (")?;
            let (mount, opts) = (&rest[..open], &rest[open + 2..]);
            let fstype = opts.split([',', ')']).next()?.trim();
            (!fstype.is_empty()).then(|| (PathBuf::from(mount), fstype.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_lists_linked_worktrees_only() {
        let text = "worktree /r/x\0HEAD abc\0branch refs/heads/main\0\0\
                    worktree /r/x fix\0HEAD def\0branch refs/heads/fix\0\0\
                    worktree /r/bare\0bare\0\0";
        assert_eq!(
            linked_worktrees_from_porcelain(text),
            vec![PathBuf::from("/r/x fix")]
        );
        assert!(linked_worktrees_from_porcelain("").is_empty());
    }

    #[test]
    fn mount_tables_parse() {
        let bsd = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                   //sam@nas/share on /Volumes/My Share (smbfs, nodev, nosuid, mounted by sam)\n\
                   map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)\n";
        assert_eq!(
            parse_bsd_mount(bsd),
            vec![
                (PathBuf::from("/"), "apfs".to_owned()),
                (PathBuf::from("/Volumes/My Share"), "smbfs".to_owned()),
                (
                    PathBuf::from("/System/Volumes/Data/home"),
                    "autofs".to_owned()
                ),
            ]
        );
        let proc = "/dev/sda1 / ext4 rw 0 0\nnas:/x /mnt/my\\040nfs nfs4 rw 0 0\n";
        assert_eq!(
            parse_proc_mounts(proc),
            vec![
                (PathBuf::from("/"), "ext4".to_owned()),
                (PathBuf::from("/mnt/my nfs"), "nfs4".to_owned()),
            ]
        );
    }

    #[test]
    fn a_local_temp_dir_is_on_a_known_local_filesystem() {
        let dir = std::env::temp_dir().join("brot-not-there").join("brot.db");
        let Some(t) = filesystem_type(&dir) else {
            println!("skipped: no readable mount table on this machine");
            return;
        };
        assert!(
            !bitrot_sanitation_core::service::is_network_filesystem(&t),
            "{t}"
        );
    }

    #[test]
    fn parse_branch_prs_fails_closed_when_repo_identity_missing_and_required() {
        let sha = "a".repeat(40);
        let missing_flag = format!(
            r#"[{{"number":1,"url":"https://github.com/o/r/pull/1","state":"MERGED","headRefOid":"{sha}","mergedAt":"2026-12-19T00:00:00Z"}}]"#
        );
        assert!(
            parse_branch_prs(missing_flag.as_bytes(), true).is_none(),
            "missing isCrossRepository must fail closed when repo identity is required"
        );
        let ok_base = parse_branch_prs(missing_flag.as_bytes(), false).unwrap();
        assert_eq!(ok_base.len(), 1);
        assert!(
            !ok_base[0].is_same_repo("o/r"),
            "BranchPrInfo::is_same_repo must fail closed when is_cross_repository is None"
        );
    }

    #[test]
    fn hook_git_rejects_reftable_symlinks_and_common_head_leak() {
        let dir = std::env::temp_dir().join(format!(
            "brot-hook-git-test-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        let common = dir.join("common");
        let wt_git = dir.join("wt_git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        std::fs::create_dir_all(&wt_git).unwrap();
        let sha = "1".repeat(40);
        std::fs::write(common.join("HEAD"), format!("{sha}\n")).unwrap();
        std::fs::write(common.join("refs/heads/main"), format!("{sha}\n")).unwrap();

        // Worktree without its own HEAD must NOT read primary `common/HEAD`.
        assert_eq!(
            HookGit::read_loose_or_packed_ref(&common, &wt_git, "HEAD"),
            None
        );

        // Reftable stub `ref: refs/heads/.invalid` must return None (fall back to GitCli).
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/.invalid\n").unwrap();
        assert_eq!(
            HookGit::read_loose_or_packed_ref(&common, &wt_git, "HEAD"),
            None
        );

        // Reftable directory present in common dir disables pure-Rust ref reads.
        std::fs::create_dir_all(common.join("reftable")).unwrap();
        assert_eq!(
            HookGit::read_loose_or_packed_ref(&common, &common, "refs/heads/main"),
            None
        );
        std::fs::remove_dir(common.join("reftable")).unwrap();

        // OS symlink ref file must return None (fall back to GitCli).
        let outside = dir.join("outside");
        std::fs::write(&outside, format!("{sha}\n")).unwrap();
        std::os::unix::fs::symlink(&outside, common.join("refs/heads/sym")).unwrap();
        assert_eq!(
            HookGit::read_loose_or_packed_ref(&common, &common, "refs/heads/sym"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_digest_and_file_digest_match_nist_sha256_vectors() {
        use bitrot_sanitation_core::ports::{FsAtPort, OpenDir};

        let hex = |bytes: [u8; 32]| -> String {
            let mut s = String::with_capacity(64);
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut s, "{b:02x}");
            }
            s
        };
        assert_eq!(
            hex(SystemDigest.sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(SystemDigest.sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let dir = std::env::temp_dir().join(format!(
            "brot-file-digest-test-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("abc.txt"), b"abc").unwrap();
        let fs = crate::fs::SystemFsAt::new();
        let open = OpenDir::open(&fs, &dir).unwrap();
        let d = fs
            .file_digest(open.id(), std::ffi::OsStr::new("abc.txt"))
            .unwrap();
        assert_eq!(
            hex(d),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        drop(open);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
