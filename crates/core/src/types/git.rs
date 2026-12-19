//! `worktree` and `branch` (design §2, §6.2). Local `git rev-parse`-style
//! queries only; no fetch.

use std::io;
use std::path::{Path, PathBuf};

use super::path::{absolute, io_error, utf8};
use super::{Condition, Tri};
use super::{Existence, Locator, ObjectType, RawLocator, locator, usage};
use crate::error::{BrotError, ErrorCode};
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports};

fn git_error(context: &str, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::ExternalTool, format!("{context}: {e}"))
}

fn existing_realpath(p: &Path, ports: &Ports<'_>) -> Result<PathBuf, BrotError> {
    ports.fs.realpath(p).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            usage(format!("{} does not exist", p.display()))
        } else {
            io_error("resolving path", &e)
        }
    })
}

fn common_dir(repo: &Path, ports: &Ports<'_>) -> Result<PathBuf, BrotError> {
    let dir = ports
        .git
        .common_dir(repo)
        .map_err(|e| git_error("finding the repository", &e))?;
    existing_realpath(&dir, ports)
}

/// The distinct `repo` fields of `near` whose repository still exists, in
/// order (FR-STAT-3: repositories where `brot` has registered objects).
/// A repository that cannot be checked is reported in `errors`.
fn repos_of(
    near: &[Locator],
    ports: &Ports<'_>,
    errors: &mut Vec<Result<Locator, BrotError>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for repo in near.iter().filter_map(|l| l.fields.get("repo")) {
        if out.contains(repo) {
            continue;
        }
        match ports.fs.lstat(Path::new(repo)) {
            Ok(Some(_)) => out.push(repo.clone()),
            Ok(None) => {}
            Err(e) => errors.push(Err(io_error(
                &format!("checking the repository {repo}"),
                &e,
            ))),
        }
    }
    out
}

/// A git worktree: the `realpath` of its root plus its common git dir.
#[derive(Debug, Clone, Copy)]
pub struct WorktreeType;

impl ObjectType for WorktreeType {
    fn key(&self) -> &'static str {
        "worktree"
    }

    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let real = existing_realpath(&absolute(raw)?, ports)?;
        let top = ports
            .git
            .toplevel(&real)
            .map_err(|e| git_error("finding the work tree root", &e))?;
        let root = existing_realpath(&top, ports)?;
        let repo = common_dir(&root, ports)?;
        let (root, repo) = (utf8(&root)?, utf8(&repo)?);
        Ok(locator(
            "worktree",
            None,
            &format!("{root}?repo={repo}"),
            [("path", root), ("repo", repo)],
        ))
    }

    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError> {
        let path = loc.fields.get("path").map_or("", String::as_str);
        super::path::locate_path(Path::new(path), ports.fs)
            .map_err(|e| io_error("checking worktree", &e))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::PathAbsent]
    }

    /// The linked worktrees of every existing repository named by a
    /// locator in `near` (the primary checkout is never a candidate).
    fn discover(&self, near: &[Locator], ports: &Ports<'_>) -> Vec<Result<Locator, BrotError>> {
        let mut out = Vec::new();
        for repo in repos_of(near, ports, &mut out) {
            let roots = match ports.git.linked_worktrees(Path::new(&repo)) {
                Ok(r) => r,
                Err(e) => {
                    out.push(Err(git_error(
                        &format!("listing the worktrees of {repo}"),
                        &e,
                    )));
                    continue;
                }
            };
            for root in roots {
                // git still lists a worktree deleted without `git worktree
                // remove`; there is nothing there to register.
                if ports.fs.lstat(&root).ok().flatten().is_none() {
                    continue;
                }
                out.push(
                    utf8(&root)
                        .and_then(|r| self.canonicalize(&RawLocator::new(r, root.clone()), ports))
                        .map_err(|e| {
                            BrotError::new(
                                e.code,
                                format!("worktree {}: {}", root.display(), e.message),
                            )
                        }),
                );
            }
        }
        out
    }

    fn evaluate(&self, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
        match cond.kind {
            ConditionKind::PathAbsent => super::path::path_absent(cond.reference, ports),
            other => super::not_declared(self.key(), other),
        }
    }

    fn check(
        &self,
        obj: &super::ObjectView<'_>,
        ports: &super::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        crate::clean::git::worktree_checks::check(obj, ports)
    }

    fn plan_clean(
        &self,
        obj: &super::ObjectView<'_>,
        mode: crate::config::DeleteMode,
        ports: &super::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        let wt_mode = match mode {
            crate::config::DeleteMode::Archive
            | crate::config::DeleteMode::BackupRef
            | crate::config::DeleteMode::Hard => Some(mode),
            _ => Some(crate::config::DeleteMode::Archive),
        };
        crate::clean::git::removal::plan_clean_with_mode(obj, wt_mode, ports)
    }
}

/// A local or remote branch: common git dir plus full ref; a remote branch
/// adds the remote name and URL (FR-OBJ-2).
#[derive(Debug, Clone, Copy)]
pub struct BranchType;

fn local_branch_key_body(common_dir: &str, full_ref: &str) -> String {
    format!("{common_dir}#{full_ref}")
}

fn remote_branch_key_body(common_dir: &str, full_ref: &str, remote: &str, url: &str) -> String {
    format!("{common_dir}#{full_ref}@{remote}={url}")
}

/// Canonical `objects.locator_key` for a local branch (`branch:<common>#<ref>`).
#[must_use]
pub fn local_branch_locator_key(common_dir: &str, full_ref: &str) -> String {
    format!("branch:{}", local_branch_key_body(common_dir, full_ref))
}

/// Canonical `objects.locator_key` for a remote branch
/// (`branch:<common>#<ref>@<remote>=<credential-stripped-url>`).
#[must_use]
pub fn remote_branch_locator_key(
    common_dir: &str,
    full_ref: &str,
    remote: &str,
    raw_url: &str,
) -> String {
    let url = strip_credentials(raw_url);
    format!(
        "branch:{}",
        remote_branch_key_body(common_dir, full_ref, remote, &url)
    )
}

/// A remote URL with any credentials removed, so a token never reaches the
/// key, the stored locator, or any output, and rotating it keeps the key.
///
/// A `scheme://` URL loses its whole userinfo (user and password). Other
/// forms (scp-like `[user@]host:path`, which has no password field, and
/// local paths) are returned exactly as git reported them.
pub(crate) fn strip_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

fn full_ref(input: &str) -> Result<String, BrotError> {
    let name = input.trim();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(usage(format!("invalid branch name '{input}'")));
    }
    let full = if name.starts_with("refs/") {
        name.to_owned()
    } else {
        format!("refs/heads/{name}")
    };
    if let Some(why) = ref_format_fault(&full) {
        return Err(usage(format!(
            "'{input}' is not a valid git ref name: {why}"
        )));
    }
    Ok(full)
}

/// Why `full` breaks a rule of `git check-ref-format` (P14-T05), or `None`.
/// `full` starts with `refs/`, so it always has a `/` and is never `@`.
fn ref_format_fault(full: &str) -> Option<&'static str> {
    if full.ends_with('/') || full.contains("//") {
        return Some("it has an empty component");
    }
    if full.ends_with('.') {
        return Some("it ends with '.'");
    }
    if full.contains("..") {
        return Some("it holds '..'");
    }
    if full.contains("@{") {
        return Some("it holds '@{'");
    }
    if full
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b" ~^:?*[\\".contains(&b))
    {
        return Some("it holds a control character or one of ' ~^:?*[\\'");
    }
    for component in full.split('/') {
        if component.starts_with('.') {
            return Some("a component starts with '.'");
        }
        if component.ends_with(".lock") {
            return Some("a component ends with '.lock'");
        }
    }
    None
}

impl ObjectType for BranchType {
    fn key(&self) -> &'static str {
        "branch"
    }

    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let reference = full_ref(&raw.input)?;
        let repo_in = match &raw.repo {
            Some(r) if r.is_absolute() => r.clone(),
            Some(r) => raw.require_cwd()?.join(r),
            None => raw.require_cwd()?.to_path_buf(),
        };
        let repo_real = existing_realpath(&repo_in, ports)?;
        let repo = utf8(&common_dir(&repo_real, ports)?)?;
        match raw.remote.as_deref().map(str::trim) {
            None => {
                let body = local_branch_key_body(&repo, &reference);
                Ok(locator(
                    "branch",
                    None,
                    &body,
                    [("repo", repo), ("ref", reference)],
                ))
            }
            Some("") => Err(usage("the remote name is empty")),
            Some(remote) => {
                if !reference.starts_with("refs/heads/") {
                    return Err(usage(format!(
                        "a remote branch is named by its branch, not '{reference}'"
                    )));
                }
                let raw_url = ports
                    .git
                    .remote_url(Path::new(&repo), remote)
                    .map_err(|e| git_error("reading the remote URL", &e))?;
                let url = strip_credentials(&raw_url);
                let body = remote_branch_key_body(&repo, &reference, remote, &url);
                Ok(locator(
                    "branch",
                    None,
                    &body,
                    [
                        ("repo", repo),
                        ("ref", reference),
                        ("remote", remote.to_owned()),
                        ("url", url),
                    ],
                ))
            }
        }
    }

    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError> {
        let field = |k: &str| loc.fields.get(k).map_or("", String::as_str);
        let repo = Path::new(field("repo"));
        // A missing repository proves nothing (D1): it may be moved aside
        // or on an unmounted volume, and a remote branch may still exist on
        // the server.
        match ports.fs.lstat(repo) {
            Ok(Some(_)) => {}
            Ok(None) if loc.fields.contains_key("remote") => {
                return Ok(Existence::Unknown(
                    "the local clone is gone; checking the remote needs the network".to_owned(),
                ));
            }
            Ok(None) => {
                return Ok(Existence::Unknown(format!(
                    "the repository {} is missing",
                    repo.display()
                )));
            }
            Err(e) => return Err(io_error("checking the repository", &e)),
        }
        let (check, remote) = match loc.fields.get("remote") {
            None => (field("ref").to_owned(), false),
            Some(remote) => {
                let name = field("ref").trim_start_matches("refs/heads/");
                (format!("refs/remotes/{remote}/{name}"), true)
            }
        };
        match ports.git.ref_exists(repo, &check) {
            Ok(true) => Ok(Existence::Exists),
            Ok(false) if remote => Ok(Existence::Unknown(
                "no remote-tracking ref; checking the remote needs the network".to_owned(),
            )),
            Ok(false) => Ok(Existence::Gone),
            Err(e) => Err(git_error("checking the branch", &e)),
        }
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::BranchMerged]
    }

    /// The local branches of every existing repository named by a locator
    /// in `near`, except the branch the primary checkout has out and the
    /// local twin of the remote default branch (`refs/remotes/origin/HEAD`).
    ///
    /// The repository field is already canonical, so each branch's locator
    /// is built from it and the listed full ref without spawning git per
    /// branch; the ref goes through the same check as `canonicalize`.
    fn discover(&self, near: &[Locator], ports: &Ports<'_>) -> Vec<Result<Locator, BrotError>> {
        let mut out = Vec::new();
        for repo in repos_of(near, ports, &mut out) {
            let dir = Path::new(&repo);
            let listing = |e: &io::Error| git_error(&format!("listing the branches of {repo}"), e);
            let mut skip = Vec::new();
            for name in ["HEAD", "refs/remotes/origin/HEAD"] {
                match ports.git.symbolic_ref(dir, name) {
                    Ok(Some(target)) => {
                        skip.push(match target.strip_prefix("refs/remotes/origin/") {
                            Some(b) => format!("refs/heads/{b}"),
                            None => target,
                        })
                    }
                    Ok(None) => {}
                    Err(e) => out.push(Err(listing(&e))),
                }
            }
            let branches = match ports.git.local_branches(dir) {
                Ok(b) => b,
                Err(e) => {
                    out.push(Err(listing(&e)));
                    continue;
                }
            };
            for listed in branches {
                if skip.contains(&listed) {
                    continue;
                }
                out.push(
                    full_ref(&listed)
                        .map(|reference| {
                            let body = local_branch_key_body(&repo, &reference);
                            locator(
                                "branch",
                                None,
                                &body,
                                [("repo", repo.clone()), ("ref", reference)],
                            )
                        })
                        .map_err(|e| {
                            BrotError::new(e.code, format!("branch {listed}: {}", e.message))
                        }),
                );
            }
        }
        out
    }

    fn evaluate(&self, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
        match cond.kind {
            ConditionKind::BranchMerged => branch_merged(cond.reference, ports),
            other => super::not_declared(self.key(), other),
        }
    }

    fn check(
        &self,
        obj: &super::ObjectView<'_>,
        ports: &super::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        if obj.locator.fields.contains_key("remote") {
            crate::clean::git::remote::check(obj, ports)
        } else {
            crate::clean::git::branch::check(obj, ports)
        }
    }

    fn plan_clean(
        &self,
        obj: &super::ObjectView<'_>,
        mode: crate::config::DeleteMode,
        ports: &super::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        if obj.locator.fields.contains_key("remote") {
            crate::clean::git::remote::plan_clean_with_mode(obj, mode, ports)
        } else {
            let br_mode = match mode {
                crate::config::DeleteMode::Hard => crate::config::DeleteMode::Hard,
                _ => crate::config::DeleteMode::BackupRef,
            };
            crate::clean::git::branch::plan_clean_with_mode(obj, br_mode, ports)
        }
    }
}

/// The stored reference of a `branch-merged` blocker (P03-T07): the
/// repository's common git dir, the branch's full ref, and the full ref of
/// the base it must be merged into.
///
/// Text form: `<ref> into <base> in <repo>`. Git forbids spaces in ref
/// names, so the first ` into ` ends the ref and the next ` in ` ends the
/// base; the repository path comes last and may hold any character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMergedRef {
    /// Absolute common git dir.
    pub repo: String,
    /// The branch, as a full ref.
    pub reference: String,
    /// The base, as a full ref.
    pub base: String,
    /// The branch's tip commit when the blocker was added; `None` in
    /// references written before P03 recorded it.
    pub tip: Option<String>,
    /// Whether that tip was already contained in the base then.
    pub contained_at_add: bool,
}

impl BranchMergedRef {
    /// The stored text form.
    #[must_use]
    pub fn to_text(&self) -> String {
        let head = match (&self.tip, self.contained_at_add) {
            (None, _) => self.reference.clone(),
            (Some(tip), false) => format!("{} at {tip}", self.reference),
            (Some(tip), true) => format!("{} at {tip} (already merged)", self.reference),
        };
        format!("{head} into {} in {}", self.base, self.repo)
    }

    /// Parse the stored text form, with or without a recorded tip.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (head, rest) = text.split_once(" into ")?;
        let (base, repo) = rest.split_once(" in ")?;
        let (reference, tip, contained_at_add) = match head.split(' ').collect::<Vec<_>>()[..] {
            [r] => (r, None, false),
            [r, "at", tip] => (r, Some(tip), false),
            [r, "at", tip, "(already", "merged)"] => (r, Some(tip), true),
            _ => return None,
        };
        let is_ref = |r: &str| r.starts_with("refs/") && !r.contains(char::is_whitespace);
        let tip_ok = tip.is_none_or(|t| !t.is_empty() && !t.starts_with('('));
        (is_ref(reference) && is_ref(base) && tip_ok && repo.starts_with('/')).then(|| Self {
            repo: repo.to_owned(),
            reference: reference.to_owned(),
            base: base.to_owned(),
            tip: tip.map(str::to_owned),
            contained_at_add,
        })
    }
}

/// The full ref of an existing base branch: a full ref as given, else
/// `refs/heads/<name>`, else `refs/remotes/<name>`.
fn canonical_base(repo: &Path, input: &str, ports: &Ports<'_>) -> Result<String, BrotError> {
    let name = input.trim();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(usage(format!("invalid base branch '{input}'")));
    }
    let candidates = if name.starts_with("refs/") {
        vec![name.to_owned()]
    } else {
        vec![format!("refs/heads/{name}"), format!("refs/remotes/{name}")]
    };
    for c in candidates {
        if ports
            .git
            .ref_exists(repo, &c)
            .map_err(|e| git_error("checking the base branch", &e))?
        {
            return Ok(c);
        }
    }
    Err(usage(format!(
        "base '{input}' is not a branch in {}",
        repo.display()
    )))
}

/// Canonicalize a `branch-merged` blocker reference from the canonical
/// local `branch` locator and an optional base (P03-T07).
///
/// The base is resolved once, here, with local git only: the `--base`
/// branch when given, else the remote default branch git recorded at
/// clone time (`refs/remotes/origin/HEAD`). Nothing is guessed: with
/// neither, the call fails.
///
/// # Errors
/// `BROT201` for a remote branch, a base that does not resolve, or a base
/// equal to the branch; `BROT103` when `git` fails.
pub fn branch_merged_reference(
    branch: &Locator,
    base: Option<&str>,
    ports: &Ports<'_>,
) -> Result<String, BrotError> {
    if branch.fields.contains_key("remote") {
        return Err(usage(
            "branch-merged takes a local branch; name the branch without a remote",
        ));
    }
    let field = |k: &str| branch.fields.get(k).cloned().unwrap_or_default();
    let (repo, reference) = (field("repo"), field("ref"));
    let repo_path = Path::new(&repo);
    let base = match base {
        Some(b) => canonical_base(repo_path, b, ports)?,
        None => ports
            .git
            .symbolic_ref(repo_path, "refs/remotes/origin/HEAD")
            .map_err(|e| git_error("reading the default branch", &e))?
            .ok_or_else(|| {
                usage(format!(
                    "no base branch: give --base, or record the remote default \
                     branch with 'git -C {repo} remote set-head origin --auto'"
                ))
            })?,
    };
    if base == reference {
        return Err(usage(format!("{reference} cannot be merged into itself")));
    }
    let tip = ports
        .git
        .rev_parse(repo_path, &reference)
        .map_err(|e| git_error("reading the branch tip", &e))?
        .ok_or_else(|| usage(format!("branch {reference} does not exist in {repo}")))?;
    let contained_at_add = ports
        .git
        .is_ancestor(repo_path, &reference, &base)
        .map_err(|e| git_error("checking the branch against its base", &e))?;
    Ok(BranchMergedRef {
        repo,
        reference,
        base,
        tip: Some(tip),
        contained_at_add,
    }
    .to_text())
}

/// Whether a stored `branch-merged` reference is the raw `--ref` text
/// v0.2.1 wrote (review E5): no ` into <base> in <repo>` structure, so it
/// names no repository or base and can never be evaluated.
#[must_use]
pub fn is_legacy_branch_merged(reference: &str) -> bool {
    !reference.trim().is_empty()
        && !reference.contains(" into ")
        && BranchMergedRef::parse(reference).is_none()
}

/// What to do when merged work cannot be recognized. `<blocker>` is
/// replaced with the blocker's ID by the evaluating service.
const RESOLVE_ADVICE: &str = "if the work was merged in another form, resolve this blocker by \
     hand (`brot blocker resolve <blocker>`) or replace it with a pr-merged-or-closed blocker";

/// Evaluate `branch-merged` with local git only (design §6.2).
fn branch_merged(reference: &str, ports: &EvalPorts<'_>) -> Tri {
    let Some(r) = BranchMergedRef::parse(reference) else {
        if is_legacy_branch_merged(reference) {
            return Tri::Unknown(format!(
                "written by an older brot; add it again with `brot blocker add <object> \
                 --condition branch-merged --ref {reference} --base <base>` and resolve this one"
            ));
        }
        return Tri::Unknown(format!("malformed branch-merged reference '{reference}'"));
    };
    let (git, repo) = (ports.local.git, Path::new(&r.repo));
    match ports.local.fs.lstat(repo) {
        Ok(Some(_)) => {}
        Ok(None) => return Tri::Unknown(format!("repository {} is gone", r.repo)),
        Err(e) => return Tri::Unknown(format!("checking {}: {e}", r.repo)),
    }
    let mut tips = Vec::new();
    for full in [&r.reference, &r.base] {
        match git.rev_parse(repo, full) {
            Ok(Some(sha)) => tips.push(sha),
            Ok(None) => {
                return Tri::Unknown(format!(
                    "{full} no longer exists in {}; cannot tell whether it was merged",
                    r.repo
                ));
            }
            Err(e) => return Tri::Unknown(format!("checking {full}: {e}")),
        }
    }
    let (current, base) = (&tips[0], &tips[1]);
    let Some(recorded) = r.tip.as_deref() else {
        // A reference written before tips were recorded: ancestry alone.
        return match git.is_ancestor(repo, &r.reference, &r.base) {
            Ok(true) => Tri::True,
            Ok(false) => Tri::False,
            Err(e) => Tri::Unknown(format!("git merge-base: {e}")),
        };
    };
    let unknown = |e: io::Error| Tri::Unknown(format!("git: {e}"));
    // Review N4: the recorded commit was rewritten away and pruned. Never
    // fall back to anything that could read as merged.
    match git.commit_exists(repo, recorded) {
        Ok(true) => {}
        Ok(false) => {
            return Tri::Unknown(format!(
                "the commit recorded when the blocker was added ({}) no longer exists in {} \
                 (rewritten, then garbage-collected); {RESOLVE_ADVICE}",
                recorded.get(..12).unwrap_or(recorded),
                r.repo
            ));
        }
        Err(e) => return unknown(e),
    }
    match git.is_ancestor(repo, current, base) {
        Ok(true) => {}
        Ok(false) => return Tri::False,
        Err(e) => return unknown(e),
    }
    if r.contained_at_add {
        own_commits_merged(git, repo, &r, recorded, current, base)
    } else {
        recorded_work_merged(git, repo, &r, recorded)
    }
}

/// The branch already sat in its base when the blocker was added (review
/// E1): only its own later commits, brought into the base by a merge
/// commit, satisfy it. An unmoved tip, or one moved behind the recorded
/// tip, is false. A tip that moved onto the base tip or the base's own
/// first-parent commits since the recorded tip is unknown (review N2):
/// work fast-forwarded into the base and a branch synced to its base look
/// the same.
fn own_commits_merged(
    git: &dyn crate::ports::GitPort,
    repo: &Path,
    r: &BranchMergedRef,
    recorded: &str,
    current: &str,
    base: &str,
) -> Tri {
    let not_yet = || {
        Tri::FalseBecause(format!(
            "{}: no commits of its own were merged into {}",
            r.reference, r.base
        ))
    };
    // Not moved, or moved back to (or under) the recorded tip.
    if current == recorded {
        return not_yet();
    }
    match git.is_ancestor(repo, current, recorded) {
        Ok(true) => return not_yet(),
        Ok(false) => {}
        Err(e) => return Tri::Unknown(format!("git merge-base: {e}")),
    }
    // Moved into the base's own history (synced, pulled, fast-forwarded):
    // merged work and a moved ref look the same, so it cannot be judged.
    // Unknown keeps an open blocker open and a satisfied one satisfied
    // (review N2).
    let into_base = || {
        Tri::Unknown(format!(
            "{} now points into {}'s own history; whether its commits were merged \
             cannot be told",
            r.reference, r.base
        ))
    };
    if current == base {
        return into_base();
    }
    match git.first_parent_commits(repo, recorded, base) {
        Ok(chain) if chain.iter().any(|c| c == current) => into_base(),
        Ok(_) => Tri::True,
        Err(e) => Tri::Unknown(format!("git rev-list: {e}")),
    }
}

/// The branch had commits of its own when the blocker was added (review
/// E1): the recorded tip, or a patch-equivalent copy of each of its
/// commits (a rebase), must be in the base.
fn recorded_work_merged(
    git: &dyn crate::ports::GitPort,
    repo: &Path,
    r: &BranchMergedRef,
    recorded: &str,
) -> Tri {
    let in_base = match git.is_ancestor(repo, recorded, &r.base) {
        Ok(true) => Ok(true),
        Ok(false) => git.patches_in_base(repo, &r.base, recorded),
        Err(e) => Err(e),
    };
    match in_base {
        Ok(true) => Tri::True,
        // Accepted limit (review N3): rewritten work stays false; the
        // current tip is never accepted instead, since a reset onto another
        // merged branch would then satisfy the blocker.
        Ok(false) => Tri::FalseBecause(format!(
            "the commits recorded when the blocker was added ({}) are not in {}: they were \
             rewritten (amend, squash, rebase with edits) or never merged; {RESOLVE_ADVICE}",
            recorded.get(..12).unwrap_or(recorded),
            r.base
        )),
        Err(e) => Tri::Unknown(format!("git: {e}")),
    }
}
