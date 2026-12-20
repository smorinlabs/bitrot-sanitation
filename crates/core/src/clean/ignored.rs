//! Fail-closed recursive verification of gitignored worktree entries (`B1`; P36).
//!
//! `brot status` and `brot sweep` never silently delete unknown or stateful
//! gitignored files (`.env*`, `*.sqlite*`, `*.db`, `*.pem`) and never copy
//! ignored files into quarantine. Every ignored entry reported by Git for a
//! live worktree must match `[sweep] ignored-allowlist`, AND every matched
//! directory is recursively walked via `FsAtPort` (`O_NOFOLLOW`, bounded depth)
//! to verify there are no hidden nested `.git` repositories (`P25`), no
//! unreadable entries, and no unexpected stateful files inside cache trees.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::config::is_forbidden_stateful_name;
use crate::ports::{FileKind, FsAtPort, OpenDir};

/// Maximum recursion depth inside an allow-listed cache directory before
/// failing closed (`Unknown`).
const MAX_CACHE_DEPTH: usize = 64;

/// Why one gitignored entry blocks automatic sweep into `Data at risk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoredBlockReason {
    /// Entry matches a hard-forbidden stateful file pattern (`.env*`, `*.sqlite*`, `*.db`, `*.pem`).
    StatefulFile,
    /// Entry does not match `[sweep] ignored-allowlist`.
    NotAllowlisted,
    /// Hidden nested `.git` repository inside a gitignored directory.
    NestedGitRepo,
}

/// One blocked ignored entry discovered during `B1` verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredFinding {
    /// Worktree-relative path (POSIX-style `/` separator).
    pub path: String,
    /// Why it blocks sweep.
    pub reason: IgnoredBlockReason,
}

impl IgnoredFinding {
    /// Short human/LLM-readable line for evidence lists.
    #[must_use]
    pub fn describe(&self) -> String {
        let why = match self.reason {
            IgnoredBlockReason::StatefulFile => "stateful file (never auto-deleted)",
            IgnoredBlockReason::NotAllowlisted => "not in [sweep] ignored-allowlist",
            IgnoredBlockReason::NestedGitRepo => "nested git repository inside ignored directory",
        };
        format!("{}: {why}", self.path)
    }
}

/// Overall `B1` verdict for a live worktree's gitignored files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoredVerdict {
    /// Zero ignored entries, or every entry is allow-listed and recursively clean.
    Clean {
        /// Number of allow-listed ignored entries verified.
        verified_entries: usize,
    },
    /// At least one stateful, non-allowlisted, or nested-repo entry found (`Data at risk`).
    Blocked {
        /// Sorted list of findings.
        findings: Vec<IgnoredFinding>,
    },
    /// Recursive inspection hit an unreadable entry, I/O error, or depth limit; fails closed.
    Unknown {
        /// Diagnostic reason.
        reason: String,
    },
}

/// Whether `rel` (worktree-relative path, without trailing `/`) matches one
/// validated entry in `[sweep] ignored-allowlist`.
#[must_use]
pub fn matches_allowlist(rel: &str, is_dir: bool, allowlist: &[String]) -> bool {
    let trimmed = rel.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    for pat in allowlist {
        if let Some(dir_pat) = pat.strip_suffix('/') {
            if dir_pat.contains('/') {
                if trimmed == dir_pat || trimmed.starts_with(pat.as_str()) {
                    return true;
                }
            } else {
                // Single-segment build-cache dir name (e.g. `target/`, `node_modules/`):
                // matches top-level or nested cache dir or files inside it (all
                // recursively verified for stateful files and nested `.git` repos).
                if trimmed == dir_pat
                    || trimmed.starts_with(pat.as_str())
                    || trimmed.ends_with(&format!("/{dir_pat}"))
                    || trimmed.contains(&format!("/{dir_pat}/"))
                {
                    return true;
                }
            }
        } else if !is_dir {
            if pat.contains('/') {
                if trimmed == pat {
                    return true;
                }
            } else if trimmed.rsplit('/').next() == Some(pat.as_str()) {
                return true;
            }
        }
    }
    false
}

/// Fail-closed `B1` verification of every gitignored entry in a live worktree.
///
/// `ignored_entries` are worktree-relative paths as reported by
/// `git status --porcelain=v1 -z --ignored=matching` (directories end with `/`).
#[must_use]
pub fn verify_worktree_ignored(
    root: &Path,
    ignored_entries: &[String],
    allowlist: &[String],
    at: &dyn FsAtPort,
) -> IgnoredVerdict {
    if ignored_entries.is_empty() {
        return IgnoredVerdict::Clean {
            verified_entries: 0,
        };
    }
    let mut findings: Vec<IgnoredFinding> = Vec::new();
    let mut verified = 0usize;

    let root_dir = match OpenDir::open(at, root) {
        Ok(d) => d,
        Err(e) => {
            return IgnoredVerdict::Unknown {
                reason: format!(
                    "cannot open worktree {} to verify ignored files: {e}",
                    root.display()
                ),
            };
        }
    };

    for raw in ignored_entries {
        let is_dir = raw.ends_with('/');
        let rel = raw.trim_end_matches('/');
        if rel.is_empty() {
            continue;
        }
        // Any component named `.git` is always a nested repo finding.
        if rel.split('/').any(|seg| seg.eq_ignore_ascii_case(".git")) {
            findings.push(IgnoredFinding {
                path: raw.clone(),
                reason: IgnoredBlockReason::NestedGitRepo,
            });
            continue;
        }
        // Hard-forbidden stateful patterns ALWAYS block, regardless of allowlist.
        if rel.split('/').any(is_forbidden_stateful_name) {
            findings.push(IgnoredFinding {
                path: raw.clone(),
                reason: IgnoredBlockReason::StatefulFile,
            });
            continue;
        }
        if !matches_allowlist(rel, is_dir, allowlist) {
            findings.push(IgnoredFinding {
                path: raw.clone(),
                reason: IgnoredBlockReason::NotAllowlisted,
            });
            continue;
        }
        // Entry matched the allow-list: inspect on disk without following symlinks.
        match inspect_rel_entry(at, &root_dir, rel, &mut findings) {
            Ok(()) => verified += 1,
            Err(reason) => return IgnoredVerdict::Unknown { reason },
        }
    }

    if findings.is_empty() {
        IgnoredVerdict::Clean {
            verified_entries: verified,
        }
    } else {
        findings.sort_by(|a, b| a.path.cmp(&b.path));
        findings.dedup();
        IgnoredVerdict::Blocked { findings }
    }
}

fn inspect_rel_entry(
    at: &dyn FsAtPort,
    root_dir: &OpenDir<'_>,
    rel: &str,
    findings: &mut Vec<IgnoredFinding>,
) -> Result<(), String> {
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return Ok(());
    }
    let mut stack: Vec<OpenDir<'_>> = Vec::new();
    for seg in &segs[..segs.len() - 1] {
        let parent = stack.last().unwrap_or(root_dir);
        let next = parent
            .open_at(OsStr::new(seg))
            .map_err(|e| format!("cannot open ignored parent '{rel}': {e}"))?;
        stack.push(next);
    }
    let parent = stack.last().unwrap_or(root_dir);
    let leaf = segs[segs.len() - 1];
    let stat = at
        .stat_at(parent.id(), OsStr::new(leaf))
        .map_err(|e| format!("cannot stat ignored entry '{rel}': {e}"))?;
    let Some(stat) = stat else {
        // Entry vanished between git status and check; treat as unknown/changed so
        // callers fail closed rather than silently trusting a shifting tree.
        return Err(format!(
            "ignored entry '{rel}' disappeared during inspection"
        ));
    };
    if stat.kind == FileKind::Dir {
        let sub = parent
            .open_at(OsStr::new(leaf))
            .map_err(|e| format!("cannot open ignored directory '{rel}': {e}"))?;
        walk_cache_dir(at, &sub, &PathBuf::from(rel), 0, findings)?;
    }
    Ok(())
}

fn walk_cache_dir(
    at: &dyn FsAtPort,
    dir: &OpenDir<'_>,
    rel_prefix: &Path,
    depth: usize,
    findings: &mut Vec<IgnoredFinding>,
) -> Result<(), String> {
    if depth >= MAX_CACHE_DEPTH {
        return Err(format!(
            "ignored directory '{}' exceeded max inspection depth ({MAX_CACHE_DEPTH})",
            rel_prefix.display()
        ));
    }
    let names = at.list(dir.id()).map_err(|e| {
        format!(
            "unreadable ignored directory '{}': {e}",
            rel_prefix.display()
        )
    })?;
    for name in names {
        let name_str = name.to_string_lossy();
        let child_rel = format!("{}/{}", rel_prefix.display(), name_str);
        if name_str.eq_ignore_ascii_case(".git") {
            findings.push(IgnoredFinding {
                path: child_rel,
                reason: IgnoredBlockReason::NestedGitRepo,
            });
            continue;
        }
        if is_forbidden_stateful_name(&name_str) {
            findings.push(IgnoredFinding {
                path: child_rel,
                reason: IgnoredBlockReason::StatefulFile,
            });
            continue;
        }
        let stat = at
            .stat_at(dir.id(), &name)
            .map_err(|e| format!("unreadable ignored entry '{child_rel}': {e}"))?;
        let Some(stat) = stat else {
            continue;
        };
        if stat.kind == FileKind::Dir {
            let sub = dir
                .open_at(&name)
                .map_err(|e| format!("unreadable ignored directory '{child_rel}': {e}"))?;
            walk_cache_dir(at, &sub, &PathBuf::from(&child_rel), depth + 1, findings)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SweepConfig;
    use crate::fakes::FakeFs;

    #[test]
    fn allowlisted_clean_cache_dir_passes() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .dir("/wt/target")
            .dir("/wt/target/debug")
            .file("/wt/target/debug/app")
            .file("/wt/.DS_Store");
        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &["target/".to_owned(), ".DS_Store".to_owned()],
            &cfg.ignored_allowlist,
            &fs,
        );
        assert_eq!(
            v,
            IgnoredVerdict::Clean {
                verified_entries: 2
            }
        );
    }

    #[test]
    fn stateful_and_unknown_ignored_files_always_block() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .file("/wt/.env")
            .file("/wt/.env.local")
            .file("/wt/dev.sqlite3")
            .file("/wt/local.db")
            .file("/wt/cert.pem")
            .file("/wt/scratch.log");
        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &[
                ".env".to_owned(),
                ".env.local".to_owned(),
                "dev.sqlite3".to_owned(),
                "local.db".to_owned(),
                "cert.pem".to_owned(),
                "scratch.log".to_owned(),
            ],
            &cfg.ignored_allowlist,
            &fs,
        );
        let IgnoredVerdict::Blocked { findings } = v else {
            panic!("expected Blocked, got {v:?}");
        };
        assert_eq!(findings.len(), 6);
        assert!(
            findings
                .iter()
                .any(|f| f.path == ".env" && f.reason == IgnoredBlockReason::StatefulFile)
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == "dev.sqlite3" && f.reason == IgnoredBlockReason::StatefulFile)
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == "local.db" && f.reason == IgnoredBlockReason::StatefulFile)
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == "cert.pem" && f.reason == IgnoredBlockReason::StatefulFile)
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == "scratch.log" && f.reason == IgnoredBlockReason::NotAllowlisted)
        );
    }

    #[test]
    fn hidden_stateful_file_or_nested_git_inside_allowlisted_cache_blocks() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .dir("/wt/target")
            .dir("/wt/target/tmp")
            .file("/wt/target/tmp/.env.test")
            .dir("/wt/node_modules")
            .dir("/wt/node_modules/vendor")
            .dir("/wt/node_modules/vendor/.git");
        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &["target/".to_owned(), "node_modules/".to_owned()],
            &cfg.ignored_allowlist,
            &fs,
        );
        let IgnoredVerdict::Blocked { findings } = v else {
            panic!("expected Blocked, got {v:?}");
        };
        assert!(findings.iter().any(|f| {
            f.path == "target/tmp/.env.test" && f.reason == IgnoredBlockReason::StatefulFile
        }));
        assert!(findings.iter().any(|f| {
            f.path == "node_modules/vendor/.git" && f.reason == IgnoredBlockReason::NestedGitRepo
        }));
    }

    #[test]
    fn unreadable_cache_dir_fails_closed_as_unknown() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .dir("/wt/target")
            .set_mode("/wt/target", 0o000);
        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &["target/".to_owned()],
            &cfg.ignored_allowlist,
            &fs,
        );
        assert!(matches!(v, IgnoredVerdict::Unknown { .. }), "{v:?}");
    }
}
