//! `worktree` and `branch` (design §2, §6.2). Local `git rev-parse`-style
//! queries only; no fetch.

use std::io;
use std::path::{Path, PathBuf};

use super::path::{absolute, io_error, utf8};
use super::{Existence, Locator, ObjectType, RawLocator, locator, usage};
use crate::error::{BrotError, ErrorCode};
use crate::model::ConditionKind;
use crate::ports::Ports;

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

/// A git worktree: the `realpath` of its root plus its common git dir.
#[derive(Debug, Clone, Copy)]
pub struct WorktreeType;

impl ObjectType for WorktreeType {
    fn key(&self) -> &'static str {
        "worktree"
    }

    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let real = existing_realpath(&absolute(&raw.input, &raw.cwd)?, ports)?;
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
        match ports.fs.lstat(Path::new(path)) {
            Ok(Some(_)) => Ok(Existence::Exists),
            Ok(None) => Ok(Existence::Gone),
            Err(e) => Err(io_error("checking worktree", &e)),
        }
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::PathAbsent]
    }
}

/// A local or remote branch: common git dir plus full ref; a remote branch
/// adds the remote name and URL (FR-OBJ-2).
#[derive(Debug, Clone, Copy)]
pub struct BranchType;

/// A remote URL with any credentials removed, so a token never reaches the
/// key, the stored locator, or any output, and rotating it keeps the key.
///
/// A `scheme://` URL loses its whole userinfo (user and password). The
/// scp-like `user@host:path` form keeps its login name, which is part of
/// the address, and loses only a password. Local paths are unchanged.
pub(super) fn strip_credentials(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        return match rest[..end].rfind('@') {
            Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
            None => url.to_owned(),
        };
    }
    // scp-like `user:password@host:path`: the userinfo holds no '/', and a
    // host and ':' must follow the '@'.
    let Some(at) = url.find('@') else {
        return url.to_owned();
    };
    let (userinfo, after) = (&url[..at], &url[at + 1..]);
    match (userinfo.split_once(':'), after.find(':')) {
        (Some((user, _)), Some(colon))
            if !userinfo.contains('/') && colon > 0 && !after[..colon].contains('/') =>
        {
            format!("{user}@{after}")
        }
        _ => url.to_owned(),
    }
}

fn full_ref(input: &str) -> Result<String, BrotError> {
    let name = input.trim();
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return Err(usage(format!("invalid branch name '{input}'")));
    }
    Ok(if name.starts_with("refs/") {
        name.to_owned()
    } else {
        format!("refs/heads/{name}")
    })
}

impl ObjectType for BranchType {
    fn key(&self) -> &'static str {
        "branch"
    }

    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let reference = full_ref(&raw.input)?;
        let repo_in = match &raw.repo {
            Some(r) if r.is_absolute() => r.clone(),
            Some(r) => raw.cwd.join(r),
            None => raw.cwd.clone(),
        };
        let repo_real = existing_realpath(&repo_in, ports)?;
        let repo = utf8(&common_dir(&repo_real, ports)?)?;
        match raw.remote.as_deref().map(str::trim) {
            None => Ok(locator(
                "branch",
                None,
                &format!("{repo}#{reference}"),
                [("repo", repo), ("ref", reference)],
            )),
            Some("") => Err(usage("the remote name is empty")),
            Some(remote) => {
                if !reference.starts_with("refs/heads/") {
                    return Err(usage(format!(
                        "a remote branch is named by its branch, not '{reference}'"
                    )));
                }
                let url = strip_credentials(
                    &ports
                        .git
                        .remote_url(Path::new(&repo), remote)
                        .map_err(|e| git_error("reading the remote URL", &e))?,
                );
                Ok(locator(
                    "branch",
                    None,
                    &format!("{repo}#{reference}@{remote}={url}"),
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
        // A deleted clone takes every branch recorded in it, local or remote.
        match ports.fs.lstat(repo) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(Existence::Gone),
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
}
