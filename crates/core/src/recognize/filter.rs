//! Step 2: candidates through the ports (design §10.3, FR-OBJ-9a).

use std::path::{Component, Path, PathBuf};

use super::{Candidate, Rule, join_logical};
use crate::model::Harness;
use crate::ports::{FileKind, Ports};
use crate::types::{Locator, TypeRegistry};

/// Non-harness cache directories under the home directory that are never
/// auto-registered as files (FR-OBJ-9a). Harness-specific exclusions come
/// from [`Harness::home_exclusions`].
const CACHE_HOME_EXCLUSIONS: &[&str] = &[".cache", "Library/Caches"];

/// The FR-OBJ-9a exclusion list: path prefixes under which a new file is
/// never registered. Besides [`Exclusions::prefixes`], a session
/// scratchpad is always excluded: anything under `/tmp/claude-*` or
/// `/private/tmp/claude-*` (Claude Code's per-user scratch root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusions {
    prefixes: Vec<PathBuf>,
    /// Without a home directory the harness paths are unknown, so no new
    /// file is registered.
    home_known: bool,
}

impl Exclusions {
    /// The built-in list plus `recognize.file-exclude-prefixes`. A
    /// configured `~` or `~/…` is under `home`; without a home it is
    /// dropped, as is a relative entry (it names no fixed place). With no
    /// `home`, file candidates are rejected: the harness paths cannot be
    /// excluded.
    #[must_use]
    pub fn new(home: Option<&Path>, configured: &[String]) -> Self {
        let mut prefixes: Vec<PathBuf> = home
            .into_iter()
            .flat_map(|h| {
                Harness::home_exclusions()
                    .chain(CACHE_HOME_EXCLUSIONS.iter().copied())
                    .map(move |e| h.join(e))
            })
            .collect();
        for entry in configured {
            let p = if entry == "~" {
                home.map(Path::to_path_buf)
            } else if let Some(rest) = entry.strip_prefix("~/") {
                home.map(|h| h.join(rest))
            } else if Path::new(entry).is_absolute() {
                Some(PathBuf::from(entry))
            } else {
                None
            };
            prefixes.extend(p);
        }
        Self {
            prefixes,
            home_known: home.is_some(),
        }
    }

    /// The prefix or rule that excludes either spelling of a path.
    fn excluding(&self, paths: &[&Path], ports: &Ports<'_>) -> Option<String> {
        if let Some(p) = paths.iter().find(|p| is_scratchpad(p)) {
            return Some(format!("{} is in a session scratchpad", p.display()));
        }
        for prefix in &self.prefixes {
            // `/tmp` is `/private/tmp` on macOS: compare the resolved
            // prefix as well.
            let real = ports.fs.realpath(prefix).ok();
            let hit = paths
                .iter()
                .any(|p| p.starts_with(prefix) || real.as_ref().is_some_and(|r| p.starts_with(r)));
            if hit {
                return Some(format!("under {}", prefix.display()));
            }
        }
        None
    }

    /// The absolute prefixes, built-in first.
    #[must_use]
    pub fn prefixes(&self) -> &[PathBuf] {
        &self.prefixes
    }
}

/// A candidate that canonicalized and passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The candidate.
    pub candidate: Candidate,
    /// Its canonical locator.
    pub locator: Locator,
}

/// A candidate that was dropped, with the reason, for the hook log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// The candidate.
    pub candidate: Candidate,
    /// Why it was dropped.
    pub reason: String,
}

/// The result of [`filter_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filtered {
    /// Candidates to register, in input order.
    pub accepted: Vec<Accepted>,
    /// Candidates dropped, in input order.
    pub rejected: Vec<Rejected>,
}

/// Canonicalize each candidate through its type and keep the ones that
/// exist and pass the FR-OBJ-9a file rules. Each candidate is judged on
/// its own: one failure never drops another. No candidates, no port calls.
#[must_use]
pub fn filter_candidates(
    candidates: Vec<Candidate>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
    exclusions: &Exclusions,
) -> Filtered {
    let mut out = Filtered::default();
    for candidate in candidates {
        match judge(&candidate, types, ports, exclusions) {
            Ok(locator) => out.accepted.push(Accepted { candidate, locator }),
            Err(reason) => out.rejected.push(Rejected { candidate, reason }),
        }
    }
    out
}

fn judge(
    c: &Candidate,
    types: &TypeRegistry,
    ports: &Ports<'_>,
    exclusions: &Exclusions,
) -> Result<Locator, String> {
    let t = types.get(c.type_key).map_err(|e| e.message)?;
    let loc = t.canonicalize(&c.raw, ports).map_err(|e| e.message)?;
    let field = |k: &str| loc.fields.get(k).map_or("", String::as_str);
    match c.type_key {
        // The chain's exit status is not each command's: `git branch x;
        // true` exits 0 even when the branch was not made.
        "branch" => {
            let repo_path = Path::new(field("repo"));
            if is_scratchpad(repo_path) {
                return Err(format!(
                    "excluded: repository {} is inside a session scratchpad",
                    repo_path.display()
                ));
            }
            if c.rule == Rule::GitPushRemoteBranch && !c.raw.input.starts_with("refs/heads/") {
                let local_ref = field("ref");
                match ports.git.ref_exists(repo_path, local_ref) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(format!(
                            "local branch {local_ref} does not exist in {} (not a branch push)",
                            field("repo")
                        ));
                    }
                    Err(e) => return Err(format!("checking {local_ref}: {e}")),
                }
            }
            let ref_to_check = match loc.fields.get("remote").map(String::as_str) {
                Some(remote) if !remote.is_empty() => {
                    let short = field("ref")
                        .strip_prefix("refs/heads/")
                        .unwrap_or(field("ref"));
                    format!("refs/remotes/{remote}/{short}")
                }
                _ => field("ref").to_owned(),
            };
            match ports
                .git
                .ref_exists(Path::new(field("repo")), &ref_to_check)
            {
                Ok(true) => {}
                Ok(false) => {
                    return Err(format!(
                        "{ref_to_check} does not exist in {}",
                        field("repo")
                    ));
                }
                Err(e) => return Err(format!("checking {ref_to_check}: {e}")),
            }
        }
        "worktree" => linked_root(c, Path::new(field("path")), ports)?,
        "file" => {
            let p = Path::new(field("path"));
            if c.rule == Rule::ShellFileCreate {
                match ports.fs.lstat(p) {
                    Ok(Some(FileKind::Dir)) => {
                        return Err(format!("{} is a directory, not a file", p.display()));
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => return Err(format!("{} does not exist on disk", p.display())),
                    Err(e) => return Err(format!("checking {}: {e}", p.display())),
                }
            }
            file_rules(c, p, ports, exclusions)?;
        }
        "directory" => {
            let p = Path::new(field("path"));
            match ports.fs.lstat(p) {
                Ok(Some(FileKind::Dir)) => {}
                Ok(_) => return Err(format!("{} is not a directory", p.display())),
                Err(e) => return Err(format!("checking {}: {e}", p.display())),
            }
            file_rules(c, p, ports, exclusions)?;
        }
        _ => {}
    }
    Ok(loc)
}

/// `WorktreeType::canonicalize` resolves any path to the work tree that
/// holds it. `git worktree add` makes a linked worktree at the path it is
/// given, so the path must be that root, and the root must hold a `.git`
/// file (a primary checkout holds a directory).
fn linked_root(c: &Candidate, root: &Path, ports: &Ports<'_>) -> Result<(), String> {
    let typed = Path::new(&c.raw.input);
    let requested = match &c.raw.cwd {
        _ if typed.is_absolute() => typed.to_path_buf(),
        Some(cwd) => cwd.join(typed),
        None => return Err("a relative path with no directory".to_owned()),
    };
    let real = ports
        .fs
        .realpath(&requested)
        .map_err(|e| format!("resolving {}: {e}", requested.display()))?;
    if real != root {
        return Err(format!(
            "{} is inside the work tree {}, not its root",
            real.display(),
            root.display()
        ));
    }
    match ports.fs.lstat(&root.join(".git")) {
        Ok(Some(FileKind::File)) => {}
        Ok(_) => return Err(format!("{} is not a linked worktree", root.display())),
        Err(e) => return Err(format!("checking {}: {e}", root.display())),
    }
    // A submodule checkout and a `--separate-git-dir` primary checkout
    // hold a `.git` file too; only a linked worktree's git dir is under
    // `<common>/worktrees/` (R2).
    let checking = |e: std::io::Error| format!("checking {}: {e}", root.display());
    let git_dir = ports.git.git_dir(root).map_err(checking)?;
    let common = ports.git.common_dir(root).map_err(checking)?;
    if git_dir == common || !git_dir.starts_with(common.join("worktrees")) {
        return Err(format!("{} is not a linked worktree", root.display()));
    }
    if is_scratchpad(&common) {
        return Err(format!(
            "excluded: repository {} is inside a session scratchpad",
            common.display()
        ));
    }
    Ok(())
}

/// FR-OBJ-9a: not under an excluded prefix, and outside any git work tree.
fn file_rules(
    c: &Candidate,
    canonical: &Path,
    ports: &Ports<'_>,
    exclusions: &Exclusions,
) -> Result<(), String> {
    if !exclusions.home_known {
        return Err(
            "the home directory is unknown, so the harness paths cannot be excluded".to_owned(),
        );
    }
    let typed = Path::new(&c.raw.input);
    let lexical = match &c.raw.cwd {
        Some(cwd) => join_logical(cwd, typed),
        None => join_logical(Path::new("/"), typed),
    };
    if let Some(why) = exclusions.excluding(&[&lexical, canonical], ports) {
        return Err(format!("excluded: {why}"));
    }
    // A work tree root holds `.git` (a directory, or a linked worktree's
    // file): the same test the project-config lookup uses (design §13).
    for dir in canonical.ancestors().skip(1) {
        match ports.fs.lstat(&dir.join(".git")) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(format!("inside the git work tree at {}", dir.display()));
            }
            Err(e) => {
                return Err(format!(
                    "cannot tell whether {} is in a work tree: {e}",
                    dir.display()
                ));
            }
        }
    }
    Ok(())
}

/// Under `/tmp/claude-*`, `/private/tmp/claude-*`, `/tmp/opencode`,
/// `/private/tmp/opencode`, or macOS `$TMPDIR/opencode`
/// (`[/private]/var/folders/<x>/<y>/T/opencode`).
fn is_scratchpad(p: &Path) -> bool {
    let mut c = p.components();
    if c.next() != Some(Component::RootDir) {
        return false;
    }
    let mut next = c.next();
    if next == Some(Component::Normal("private".as_ref())) {
        next = c.next();
    }
    if next == Some(Component::Normal("tmp".as_ref())) {
        return c.next().is_some_and(|n| {
            let s = n.as_os_str().to_string_lossy();
            s.starts_with("claude-") || s == "opencode"
        });
    }
    // macOS per-user temp root: `[/private]/var/folders/<a..>/<b..>/T/opencode[/...]`
    if next == Some(Component::Normal("var".as_ref()))
        && c.next() == Some(Component::Normal("folders".as_ref()))
        && c.next().is_some()
        && c.next().is_some()
        && c.next() == Some(Component::Normal("T".as_ref()))
        && c.next() == Some(Component::Normal("opencode".as_ref()))
    {
        return true;
    }
    false
}
