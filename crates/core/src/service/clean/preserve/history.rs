//! Publication evidence is separate from disposal authority and merge eligibility.
use super::{Planned, Run, refused};
use crate::BrotError;
use crate::clean::Effect;
use crate::clean::git::{branch, call};
use crate::config::CheckPrMerge;
use crate::ports::{GitClass, GitEnd, GitRunPort, PrState};
use crate::service::watch::{Directory, usage::Footprint};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Evidence {
    pub branch: String,
    upstream_branch: Option<String>,
    pub tip: String,
    pub publication: &'static str,
    pub merged_pr: Option<String>,
    pub compared_head: Option<String>,
    pub reason: &'static str,
    pub steps: Vec<Step>,
    pub protected: bool,
    pub cwd: PathBuf,
    common: Directory,
    primary: Directory,
    pub storage: Directory,
    linked: Option<(Directory, Directory)>,
    pub refs: Vec<(String, String)>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Step {
    original: String,
    published: String,
    tree: String,
}

#[derive(PartialEq, Eq)]
struct Commit {
    tree: String,
    author: String,
    committer: String,
    message: String,
}

struct Repo<'a> {
    git: &'a dyn GitRunPort,
    dir: &'a Path,
}

impl Repo<'_> {
    fn read(&self, args: &[&str]) -> Result<String, BrotError> {
        call::stdout(
            self.git,
            &call::plain(self.dir, GitClass::Completeness, args),
        )
    }

    // Read the remote ref name directly. A deleted tracking ref must not
    // hide an upstream pull request, and multiple merge refs are ambiguous.
    fn upstream_branch(&self, name: &str) -> Result<Option<String>, BrotError> {
        let key = format!("branch.{name}.merge");
        let args = ["config", "--null", "--get-all", &key];
        let cmd = call::plain(self.dir, GitClass::Read, &args);
        let out = call::finished(self.git, &cmd)?;
        match out.end {
            GitEnd::Exit(1) if out.stdout.is_empty() => Ok(None),
            GitEnd::Exit(0) => {
                let upstream = std::str::from_utf8(&out.stdout)
                    .ok()
                    .and_then(|v| v.strip_suffix('\0'))
                    .and_then(|v| v.strip_prefix("refs/heads/"))
                    .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
                    .ok_or_else(|| refused("ambiguous or invalid upstream branch"))?;
                Ok(Some(upstream.to_owned()))
            }
            _ => Err(call::failure(&cmd, &out)),
        }
    }

    // Compare raw commit data. Accept timestamp, parent OID and outer message
    // whitespace differences only. Never infer signature equivalence.
    fn step(&self, oid: &str) -> Option<(String, Commit)> {
        let raw = self.read(&["cat-file", "commit", oid]).ok()?;
        let (headers, message) = raw.split_once("\n\n")?;
        let mut h = headers.lines();
        let tree = h.next()?.strip_prefix("tree ")?;
        let parent = h.next()?.strip_prefix("parent ")?;
        if !call::is_object_name(tree) || !call::is_object_name(parent) {
            return None;
        }
        let identity = |s: &str| s.rsplit_once("> ").map(|(v, _)| v.to_owned());
        let author = identity(h.next()?.strip_prefix("author ")?)?;
        let committer = identity(h.next()?.strip_prefix("committer ")?)?;
        h.next().is_none().then(|| {
            (
                parent.to_owned(),
                Commit {
                    tree: tree.to_owned(),
                    author,
                    committer,
                    message: message.trim().to_owned(),
                },
            )
        })
    }

    fn recreated(&self, local: &str, published: &str) -> Result<Vec<Step>, &'static str> {
        if !call::is_object_name(published) {
            return Err("Missing published head");
        }
        let bases = self
            .read(&["merge-base", "--all", local, published])
            .map_err(|_| "Published history or common base unavailable")?;
        let base = bases.trim();
        if !call::is_object_name(base) {
            return Err("Ambiguous common base");
        }
        let (mut original, mut published) = (local.to_owned(), published.to_owned());
        let mut steps: Vec<Step> = Vec::new();
        // Follow actual parents. A date-sorted walk can hide a missing step.
        while original != base && published != base {
            if steps.len() >= 128 {
                return Err("Comparison limit exceeded");
            }
            let (left, x) = self
                .step(&original)
                .ok_or("Unsupported local metadata, signature or parent chain")?;
            let (right, y) = self
                .step(&published)
                .ok_or("Unsupported published metadata, signature or parent chain")?;
            if x != y {
                return Err("Intermediate trees, identities or messages differ");
            }
            if steps.last().is_some_and(|s| s.tree == x.tree) {
                return Err("Empty commit carries unique history");
            }
            steps.push(Step {
                original,
                published,
                tree: x.tree,
            });
            (original, published) = (left, right);
        }
        if steps.is_empty() || original != base || published != base {
            return Err("Missing corresponding step");
        }
        let base_tree = self
            .read(&["rev-parse", &format!("{base}^{{tree}}")])
            .map_err(|_| "Base tree missing")?;
        if !call::is_object_name(base_tree.trim())
            || steps.last().is_some_and(|s| s.tree == base_tree.trim())
        {
            return Err("Unverified or empty first step");
        }
        steps.reverse();
        Ok(steps)
    }
}

pub(super) fn observe(run: &Run<'_, '_>, p: &Planned) -> Result<Evidence, BrotError> {
    let plan = &p.preview_plan;
    let f = plan
        .git
        .as_ref()
        .ok_or_else(|| refused("missing Git footprint"))?;
    let git = run.ports.git;
    let repo = Repo {
        dir: &f.common_dir,
        git,
    };
    let (cwd, full, tip) = plan
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::GitWorktreeArchive {
                path,
                head: Some(head),
                branch: Some(name),
                ..
            } => Some((path, name, head)),
            Effect::GitBranchDeleteLocal {
                branch_ref,
                sha,
                backup_ref: Some(_),
                ..
            } => Some((&f.common_dir, branch_ref, sha)),
            _ => None,
        })
        .ok_or_else(|| {
            refused("requires an attached live worktree or a local branch with a backup ref")
        })?;
    let name = full
        .strip_prefix("refs/heads/")
        .ok_or_else(|| refused("not a local branch"))?;
    if branch::is_symbolic(&f.common_dir, full, git)?.is_some()
        || branch::tip(&f.common_dir, full, git)?.as_ref() != Some(tip)
        || branch::is_default_branch(&f.common_dir, full, git)?.is_some()
    {
        return Err(refused("default, symbolic or moved branch"));
    }
    let common = Directory::bind(run.svc.ports.fs, &f.common_dir)?;
    let worktrees = crate::clean::git::worktree_checks::list_worktrees(git, &f.common_dir)?;
    let first = worktrees
        .first()
        .ok_or_else(|| refused("primary checkout unavailable"))?;
    let primary = Directory::bind(run.svc.ports.fs, Path::new(&first.path))?;
    let storage = Directory::bind(run.svc.ports.fs, &run.ports.env.db_dir)?;
    let mut linked = None;
    if p.row.type_key == "worktree" {
        let fs = run.svc.ports.fs;
        let directory = Directory::bind(fs, cwd)?;
        let admin = Directory::bind(
            fs,
            f.admin_entry
                .as_deref()
                .ok_or_else(|| refused("missing linked worktree directory"))?,
        )?;
        let usage = Footprint {
            directory: &directory,
            admin: Some(&admin),
            objects: vec![],
            session: None,
        };
        let host = run
            .preserve
            .and_then(|g| g.host)
            .ok_or_else(|| refused("cannot verify active use"))?;
        let (snapshot, users) = usage.check(run.svc, host)?;
        if users.status != "clear" {
            return Err(refused(
                users
                    .reason
                    .unwrap_or_else(|| "worktree use unknown".into()),
            ));
        }
        if let Some(guard) = run.preserve {
            guard
                .users
                .replace(Some((directory.clone(), admin.clone(), snapshot)));
        }
        linked = Some((directory, admin));
        if call::read(git, cwd, &["symbolic-ref", "-q", "HEAD"])?.trim() != full
            || branch::tip(cwd, "HEAD", git)?.as_ref() != Some(tip)
        {
            return Err(refused("worktree HEAD moved"));
        }
    }
    let refs: Vec<_> = plan
        .backup_refs
        .iter()
        .map(|b| {
            (
                b.source_ref.clone().unwrap_or_else(|| full.clone()),
                b.target.clone(),
            )
        })
        .collect();
    if refs.first().map(|r| &r.1) != Some(tip) {
        return Err(refused("no matching original backup"));
    }
    let mut evidence = Evidence {
        branch: full.clone(),
        upstream_branch: repo.upstream_branch(name)?,
        tip: tip.clone(),
        publication: "unpublished-or-unverified",
        merged_pr: None,
        compared_head: None,
        reason: "No verified same-repository merged PR",
        steps: vec![],
        protected: true,
        cwd: cwd.clone(),
        common,
        primary,
        storage,
        linked,
        refs,
    };
    if let Some(slug) = branch::github_slug_for_ref(&f.common_dir, full, git)? {
        if run.req.config.clean.check_pr_merge == CheckPrMerge::Never {
            return Err(refused("cannot check for open PRs with PR checks disabled"));
        }
        let checked_prs = |head: &str| {
            let prs = run.ports.forge.prs_for_branch(&slug, head).map_err(|_| {
                refused("cannot verify open PRs. Retry when the forge is available")
            })?;
            if prs
                .iter()
                .any(|pr| pr.state == PrState::Open && pr.is_cross_repository != Some(true))
            {
                return Err(refused(format!(
                    "BROT504:pr-open merge or close the open PR for {head} first"
                )));
            }
            Ok(prs)
        };
        let prs = checked_prs(name)?;
        if let Some(upstream) = evidence.upstream_branch.as_deref().filter(|u| *u != name) {
            // An upstream can veto cleanup. Only the local branch's own
            // matching PR can establish publication for routine retention.
            checked_prs(upstream)?;
        }
        let merged: Vec<_> = prs
            .iter()
            .filter(|pr| pr.state == PrState::Merged && pr.is_same_repo(&slug))
            .collect();
        if let Some(pr) = merged.iter().find(|pr| pr.head_ref_oid == *tip) {
            evidence.publication = "original";
            evidence.reason = "Original commit matches the merged PR head";
            evidence.compared_head = Some(pr.head_ref_oid.clone());
            evidence.merged_pr = Some(pr.url.clone());
        } else if let [pr] = merged.as_slice() {
            evidence.compared_head = Some(pr.head_ref_oid.clone());
            match repo.recreated(tip, &pr.head_ref_oid) {
                Err(reason) => evidence.reason = reason,
                Ok(steps) => {
                    evidence.publication = "recreated";
                    evidence.reason =
                        "Every tracked tree and corresponding commit matches in order";
                    evidence.steps = steps;
                    evidence.merged_pr = Some(pr.url.clone());
                }
            }
        } else if merged.len() > 1 {
            evidence.reason = "Multiple merged PR heads for this branch";
        }
    }
    // A stale remote-tracking ref is not independent publication evidence.
    // A worktree can also own unpublished private refs unrelated to HEAD.
    evidence.protected =
        evidence.refs.len() > 1 || evidence.publication == "unpublished-or-unverified";
    if evidence.protected {
        let parent = &evidence.storage.path;
        if parent.starts_with(&evidence.common.path)
            || parent.starts_with(&evidence.primary.path)
            || evidence
                .linked
                .as_ref()
                .is_some_and(|(worktree, _)| parent.starts_with(&worktree.path))
        {
            return Err(refused(
                "recovery storage must be outside the primary checkout, target checkout and Git directory",
            ));
        }
    }
    Ok(evidence)
}
