//! Pre-tool raw-delete guard evaluation and message rendering (P24;
//! FR-HOOK-16, Q-GUARD, DEP-10).
//!
//! Splits work across [`HookDispatcher`](crate::hook::dispatch::HookDispatcher)'s
//! two phases so no filesystem or git query runs inside a SQLite transaction:
//! 1. [`prepare`] (in `gather`): resolves destructive [`DeleteTarget`]s using
//!    local ports only (zero network calls, `NFR-2`) and checks the effective
//!    [`DenyList`]. Never called on the benign fast path.
//! 2. [`match_store`] (in `apply`): matches the prepared targets against
//!    outstanding tracked objects in the store, then [`render_message`] formats
//!    a bounded, sanitized warning or block reason naming the matched object
//!    IDs (`brot object clean <ids>`) and/or protected paths.

use std::path::{Path, PathBuf};

use crate::clean::CleanEnv;
use crate::clean::deny::{self, DenyList};
use crate::config::{Config, GuardMode};
use crate::model::ObjectRow;
use crate::ports::Ports;
use crate::recognize::DeleteTarget;
use crate::store::{StoreRead, StoreResult};
use crate::types::{RawLocator, TypeRegistry, canonical_pr_url, display_locator};

/// Maximum objects listed individually in a guard message.
const MAX_SHOWN_OBJECTS: usize = 5;
/// Maximum protected paths listed individually in a guard message.
const MAX_SHOWN_PROTECTED: usize = 3;
/// Maximum display characters per locator/path in a guard message.
const MAX_LOCATOR_CHARS: usize = 80;
/// Hard byte cap for a single guard warning or block reason.
const MAX_MESSAGE_BYTES: usize = 1024;

/// A resolved filesystem target from `rm` / `rmdir` / `unlink`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPath {
    /// Normalized written and canonicalized forms to compare against stored
    /// `file`, `directory`, and `worktree` locators.
    pub forms: Vec<PathBuf>,
    /// Whether the command passed recursive flags (`-r`, `-R`, `--recursive`).
    pub recursive: bool,
}

/// A resolved worktree target from `git worktree remove`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    /// Normalized written, `realpath`, and (if needed) `toplevel` forms.
    pub forms: Vec<PathBuf>,
}

/// Targets resolved outside the database transaction during `gather`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreparedGuard {
    /// Resolved `rm` / `rmdir` / `unlink` targets.
    pub paths: Vec<PreparedPath>,
    /// Resolved `git worktree remove` targets.
    pub worktrees: Vec<PreparedWorktree>,
    /// Canonical `branch:<common_dir>#<ref>` locator keys to look up.
    pub branches: Vec<String>,
    /// Canonical `pr:<url>` locator keys to look up.
    pub prs: Vec<String>,
    /// Deny-listed / brot-managed paths matched during `gather` (`path`, `why`).
    pub protected: Vec<(PathBuf, String)>,
    /// Code-only warning for `hook.log` if an auxiliary check (such as building
    /// the deny list) failed fail-open.
    pub skipped: Option<String>,
}

/// Matches found against tracked objects and the deny list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuardMatch {
    /// Outstanding tracked objects threatened by the command, sorted by ID.
    pub objects: Vec<ObjectRow>,
    /// Protected / deny-listed paths threatened by the command (`path`, `why`).
    pub protected: Vec<(PathBuf, String)>,
}

impl GuardMatch {
    /// Whether nothing matched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.protected.is_empty()
    }
}

/// Resolve raw [`DeleteTarget`]s outside the database transaction (local ports
/// only; zero network calls).
#[must_use]
pub fn prepare(
    targets: &[DeleteTarget],
    config: &Config,
    clean_env: Option<&CleanEnv>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> PreparedGuard {
    let mut out = PreparedGuard::default();
    if targets.is_empty() {
        return out;
    }

    let needs_deny = targets
        .iter()
        .any(|t| matches!(t, DeleteTarget::Path { .. } | DeleteTarget::Worktree { .. }));
    let resolved_deny = if needs_deny {
        match clean_env {
            Some(env) => match DenyList::build(env, config).and_then(|d| d.resolve(ports.fs)) {
                Ok(r) => Some(r),
                Err(e) => {
                    out.skipped = Some(format!(
                        "{}: the deny list could not be checked, so deny-list protection was skipped",
                        e.code
                    ));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    // Small cache for `dir -> canonical common_dir` so multi-branch commands
    // (`git branch -D a b`) query git at most once per directory.
    let mut common_cache: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut common_for = |dir: &Path| -> Option<PathBuf> {
        if let Some((_, cached)) = common_cache.iter().find(|(k, _)| k == dir) {
            return cached.clone();
        }
        let resolved = ports
            .git
            .common_dir(dir)
            .ok()
            .and_then(|c| ports.fs.realpath(&c).ok().or(Some(c)));
        common_cache.push((dir.to_path_buf(), resolved.clone()));
        resolved
    };

    for target in targets {
        match target {
            DeleteTarget::Path {
                path,
                cwd,
                recursive,
                ..
            } => {
                if !path.is_absolute() {
                    continue;
                }
                let written = deny::normalize(path);
                if let Some(ref deny_list) = resolved_deny {
                    match deny_list.matches_target(&written, *recursive, ports.fs) {
                        Ok(Some(denial)) => out.protected.push((written.clone(), denial.why)),
                        Ok(None) => {}
                        Err(e) if out.skipped.is_none() => {
                            out.skipped = Some(format!(
                                "{}: a path could not be checked against the deny list",
                                e.code
                            ));
                        }
                        Err(_) => {}
                    }
                }
                let forms = path_forms(&written, cwd.as_deref(), types, ports);
                out.paths.push(PreparedPath {
                    forms,
                    recursive: *recursive,
                });
            }
            DeleteTarget::Worktree { path, .. } => {
                if !path.is_absolute() {
                    continue;
                }
                let written = deny::normalize(path);
                if let Some(ref deny_list) = resolved_deny
                    && let Ok(Some(denial)) = deny_list.matches_target(&written, false, ports.fs)
                {
                    out.protected.push((written.clone(), denial.why));
                }
                let mut forms = vec![written.clone()];
                if let Ok(real) = ports.fs.realpath(&written) {
                    push_unique(&mut forms, real.clone());
                    // Only invoke `git rev-parse --show-toplevel` if the target
                    // does not directly hold `.git` (for example a subdirectory
                    // inside a linked worktree).
                    if matches!(ports.fs.lstat(&real.join(".git")), Ok(None))
                        && let Ok(top) = ports.git.toplevel(&real)
                    {
                        let top = ports.fs.realpath(&top).unwrap_or(top);
                        push_unique(&mut forms, top);
                    }
                }
                out.worktrees.push(PreparedWorktree { forms });
            }
            DeleteTarget::Branch {
                ref_name, repo_dir, ..
            } => {
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Some(common_str) = common.to_str()
                {
                    let key = format!("branch:{common_str}#{ref_name}");
                    if !out.branches.contains(&key) {
                        out.branches.push(key);
                    }
                }
            }
            DeleteTarget::Pr {
                url,
                number,
                repo,
                cwd,
            } => {
                let resolved = if let Some(u) = url {
                    Some(u.clone())
                } else if let Some(n) = *number {
                    resolve_pr_number(n, repo.as_deref(), cwd.as_deref(), &mut common_for, ports)
                } else {
                    None
                };
                if let Some(u) = resolved {
                    let key = format!("pr:{u}");
                    if !out.prs.contains(&key) {
                        out.prs.push(key);
                    }
                }
            }
        }
    }

    out
}

/// Match prepared targets against outstanding tracked objects in the store
/// (pure store reads; zero external I/O).
///
/// # Errors
/// Storage read failure.
pub fn match_store(r: &dyn StoreRead, prepared: &PreparedGuard) -> StoreResult<GuardMatch> {
    let mut objects: Vec<ObjectRow> = Vec::new();

    if !prepared.paths.is_empty() || !prepared.worktrees.is_empty() {
        for obj in r.objects(None)? {
            if !obj.status.is_outstanding() {
                continue;
            }
            let Some(obj_path_str) = stored_object_path(&obj) else {
                continue;
            };
            let obj_path = Path::new(obj_path_str);
            let path_hit = prepared.paths.iter().any(|t| {
                t.forms
                    .iter()
                    .any(|f| f == obj_path || (t.recursive && obj_path.starts_with(f)))
            });
            let wt_hit = obj.type_key == "worktree"
                && prepared
                    .worktrees
                    .iter()
                    .any(|w| w.forms.iter().any(|f| f == obj_path));
            if path_hit || wt_hit {
                objects.push(obj);
            }
        }
    }

    for key in &prepared.branches {
        if let Some(obj) = r.object_by_locator("branch", key)?
            && obj.status.is_outstanding()
        {
            objects.push(obj);
        }
    }

    for key in &prepared.prs {
        if let Some(obj) = r.object_by_locator("pr", key)?
            && obj.status.is_outstanding()
        {
            objects.push(obj);
        }
    }

    objects.sort_by_key(|o| o.id);
    objects.dedup_by_key(|o| o.id);

    let mut protected: Vec<(PathBuf, String)> = Vec::new();
    for (p, why) in &prepared.protected {
        if !protected.iter().any(|(existing, _)| existing == p) {
            protected.push((p.clone(), why.clone()));
        }
    }

    Ok(GuardMatch { objects, protected })
}

/// Render a bounded, sanitized warning or block message for `mode` and `found`.
/// Returns `None` when `mode == GuardMode::Off` or nothing matched.
#[must_use]
pub fn render_message(mode: GuardMode, found: &GuardMatch) -> Option<String> {
    if mode == GuardMode::Off || found.is_empty() {
        return None;
    }
    let tag = match mode {
        GuardMode::Warn => "warn",
        GuardMode::Block => "blocked",
        GuardMode::Off => return None,
    };

    let mut clauses: Vec<String> = Vec::new();

    if !found.objects.is_empty() {
        let mut shown: Vec<String> = found
            .objects
            .iter()
            .take(MAX_SHOWN_OBJECTS)
            .map(|o| {
                let loc = cut_middle(
                    &clean_text(display_locator(&o.locator_key)),
                    MAX_LOCATOR_CHARS,
                );
                format!("{} ({} {loc})", o.id, clean_text(&o.type_key))
            })
            .collect();
        let extra = found.objects.len().saturating_sub(MAX_SHOWN_OBJECTS);
        if extra > 0 {
            shown.push(format!("and {extra} more"));
        }
        let ids: Vec<String> = found
            .objects
            .iter()
            .take(MAX_SHOWN_OBJECTS)
            .map(|o| o.id.to_string())
            .collect();
        let noun = if found.objects.len() == 1 {
            "tracked object"
        } else {
            "tracked objects"
        };
        clauses.push(format!(
            "raw delete targets {noun} {}. Use 'brot object clean {}' instead (or '--dry-run' first to inspect blockers and safety checks).",
            shown.join(", "),
            ids.join(" "),
        ));
    }

    if !found.protected.is_empty() {
        let mut shown: Vec<String> = found
            .protected
            .iter()
            .take(MAX_SHOWN_PROTECTED)
            .map(|(p, why)| {
                let path = cut_middle(&clean_text(&p.to_string_lossy()), MAX_LOCATOR_CHARS);
                let why = cut_middle(&clean_text(why), MAX_LOCATOR_CHARS);
                format!("{path} ({why})")
            })
            .collect();
        let extra = found.protected.len().saturating_sub(MAX_SHOWN_PROTECTED);
        if extra > 0 {
            shown.push(format!("and {extra} more"));
        }
        let noun = if found.protected.len() == 1 {
            "protected path"
        } else {
            "protected paths"
        };
        clauses.push(format!(
            "raw delete targets {noun} {}. Protected paths are guarded by brot's deny list (inspect with 'brot config view').",
            shown.join(", "),
        ));
    }

    let raw = format!("brot pre-tool guard ({tag}): {}", clauses.join(" "));
    Some(cap_bytes(&clean_text(&raw), MAX_MESSAGE_BYTES))
}

fn path_forms(
    written: &Path,
    cwd: Option<&Path>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> Vec<PathBuf> {
    let mut forms = vec![written.to_path_buf()];
    if let Some(s) = written.to_str()
        && let Ok(t) = types.get("file")
        && let Ok(loc) = t.canonicalize(&RawLocator::with_cwd(s, cwd.map(Path::to_path_buf)), ports)
        && let Some(canon) = loc.fields.get("path")
    {
        push_unique(&mut forms, PathBuf::from(canon));
    }
    forms
}

fn push_unique(list: &mut Vec<PathBuf>, item: PathBuf) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn stored_object_path(obj: &ObjectRow) -> Option<&str> {
    match obj.type_key.as_str() {
        "file" => obj.locator_key.strip_prefix("file:"),
        "directory" => obj.locator_key.strip_prefix("directory:"),
        "worktree" => obj
            .locator_key
            .strip_prefix("worktree:")
            .and_then(|rest| rest.split_once("?repo=").map(|(p, _)| p)),
        _ => None,
    }
}

fn resolve_pr_number(
    number: u64,
    repo_flag: Option<&str>,
    cwd: Option<&Path>,
    common_for: &mut dyn FnMut(&Path) -> Option<PathBuf>,
    ports: &Ports<'_>,
) -> Option<String> {
    if let Some(spec) = repo_flag {
        let (host, owner, repo) = parse_repo_flag(spec)?;
        return canonical_pr_url(&format!("https://{host}/{owner}/{repo}/pull/{number}")).ok();
    }
    let dir = cwd?;
    let common = common_for(dir)?;
    let remote_url = ports.git.remote_url(&common, "origin").ok()?;
    let (host, owner, repo) = parse_remote_repo_url(&remote_url)?;
    canonical_pr_url(&format!("https://{host}/{owner}/{repo}/pull/{number}")).ok()
}

fn parse_repo_flag(spec: &str) -> Option<(&str, &str, &str)> {
    let parts: Vec<&str> = spec
        .trim()
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [owner, repo] => Some(("github.com", *owner, repo.trim_end_matches(".git"))),
        [host, owner, repo] => Some((*host, *owner, repo.trim_end_matches(".git"))),
        _ => None,
    }
}

fn parse_remote_repo_url(url: &str) -> Option<(String, String, String)> {
    let s = url.trim();
    if let Some((_, rest)) = s.split_once("://") {
        let rest = rest.split(['?', '#']).next().unwrap_or("");
        let (authority, path) = rest.split_once('/')?;
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, h)| h)
            .split(':')
            .next()?;
        let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let [owner, repo] = segs.as_slice() else {
            return None;
        };
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        if host.is_empty() || owner.is_empty() || repo.is_empty() {
            return None;
        }
        return Some((
            host.to_ascii_lowercase(),
            (*owner).to_owned(),
            repo.to_owned(),
        ));
    }
    // SCP-like syntax: `[user@]host:owner/repo[.git]`.
    let (left, path) = s.split_once(':')?;
    let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let [owner, repo] = segs.as_slice() else {
        return None;
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if host.is_empty() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((
        host.to_ascii_lowercase(),
        (*owner).to_owned(),
        repo.to_owned(),
    ))
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect()
}

fn cut_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let keep = max.saturating_sub(1);
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = s.chars().take(head).collect();
    out.push('…');
    out.extend(s.chars().skip(n - tail));
    out
}

fn cap_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    // Reserve 3 bytes for '…'.
    let mut end = max.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_repo_url_parses_https_ssh_and_scp_forms() {
        assert_eq!(
            parse_remote_repo_url("https://github.com/acme/demo.git"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("https://user:token@GitHub.COM/acme/demo"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("ssh://git@github.example.com:22/org/repo.git"),
            Some((
                "github.example.com".to_owned(),
                "org".to_owned(),
                "repo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("git@github.com:acme/demo.git"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(parse_remote_repo_url("/local/path/repo"), None);
    }
}
