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

use crate::config::{MERGE_FLOW_PREFS, is_forbidden_stateful_name};
use crate::ports::{EntryStat, FileKind, FsAtPort, OpenDir};

/// Maximum recursion depth inside an allow-listed cache directory before
/// failing closed (`Unknown`).
const MAX_CACHE_DEPTH: usize = 64;

/// Why one gitignored entry blocks automatic sweep into `Data at risk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IgnoredBlockReason {
    /// Entry matches a hard-forbidden stateful file pattern (`.env*`, `*.sqlite*`, `*.db`, `*.pem`).
    StatefulFile,
    /// Entry does not match `[sweep] ignored-allowlist`.
    NotAllowlisted,
    /// Hidden nested `.git` repository inside a gitignored directory.
    NestedGitRepo,
}

/// One blocked ignored entry discovered during `B1` verification.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct IgnoredFinding {
    /// Worktree-relative path (POSIX-style `/` separator).
    pub path: String,
    /// Why it blocks sweep.
    pub reason: IgnoredBlockReason,
}

/// Structured `B1` `.env`/ignored-loss report for a live worktree plan
/// (ADR-0001 / L2-CLEAN-PLAN).
///
/// Gitignored entries are never archived into quarantine; this report exposes
/// every permanent-loss gitignored category (`stateful_files`,
/// `not_allowlisted`, `nested_git_repos`, and `allowlisted_entries`) in
/// deterministic sorted JSON for humans, agents, and `plan_fingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IgnoredLossReport {
    /// `"clean"`, `"blocked"`, or `"unknown"` (fail-closed).
    pub status: &'static str,
    /// Number of allow-listed cache entries verified clean.
    pub allowlisted_verified: usize,
    /// Allow-listed ignored entries verified clean (still deleted with the worktree).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowlisted_entries: Vec<String>,
    /// Hard-forbidden stateful paths (`.env*`, `*.pem`, `*.db`, `*.sqlite*`,
    /// excluding compiler `.build/**/build.db`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stateful_files: Vec<String>,
    /// Ignored paths not matching `[sweep] ignored-allowlist`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_allowlisted: Vec<String>,
    /// Hidden nested `.git` repositories inside gitignored directories.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested_git_repos: Vec<String>,
    /// Full sorted list of `B1` blocked findings (`path` + `reason`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<IgnoredFinding>,
    /// Fail-closed diagnostic reason when `status == "unknown"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<String>,
}

impl IgnoredLossReport {
    /// Build a structured `B1` report from raw `git status --ignored` entries,
    /// the [`IgnoredVerdict`] returned by [`verify_worktree_ignored`], and any
    /// additional deep stateful paths discovered during Stage 6 (`P41`).
    #[must_use]
    pub fn from_verdict(
        ignored_entries: &[String],
        verdict: &IgnoredVerdict,
        extra_stateful: &[String],
    ) -> Self {
        use std::collections::BTreeSet;

        match verdict {
            IgnoredVerdict::Unknown { reason } => {
                let mut stateful: BTreeSet<String> = extra_stateful.iter().cloned().collect();
                let mut findings: Vec<IgnoredFinding> = stateful
                    .iter()
                    .map(|p| IgnoredFinding {
                        path: p.clone(),
                        reason: IgnoredBlockReason::StatefulFile,
                    })
                    .collect();
                findings.sort();
                findings.dedup();
                Self {
                    status: "unknown",
                    allowlisted_verified: 0,
                    allowlisted_entries: Vec::new(),
                    stateful_files: std::mem::take(&mut stateful).into_iter().collect(),
                    not_allowlisted: Vec::new(),
                    nested_git_repos: Vec::new(),
                    findings,
                    unknown_reason: Some(reason.clone()),
                }
            }
            IgnoredVerdict::Clean { verified_entries } => {
                let mut allowlisted: Vec<String> = ignored_entries.to_vec();
                allowlisted.sort();
                allowlisted.dedup();
                let mut stateful_set: BTreeSet<String> = extra_stateful.iter().cloned().collect();
                let mut findings: Vec<IgnoredFinding> = stateful_set
                    .iter()
                    .map(|p| IgnoredFinding {
                        path: p.clone(),
                        reason: IgnoredBlockReason::StatefulFile,
                    })
                    .collect();
                findings.sort();
                findings.dedup();
                let status = if findings.is_empty() {
                    "clean"
                } else {
                    "blocked"
                };
                Self {
                    status,
                    allowlisted_verified: *verified_entries,
                    allowlisted_entries: allowlisted,
                    stateful_files: std::mem::take(&mut stateful_set).into_iter().collect(),
                    not_allowlisted: Vec::new(),
                    nested_git_repos: Vec::new(),
                    findings,
                    unknown_reason: None,
                }
            }
            IgnoredVerdict::Blocked { findings: raw } => {
                let mut all_findings = raw.clone();
                for path in extra_stateful {
                    all_findings.push(IgnoredFinding {
                        path: path.clone(),
                        reason: IgnoredBlockReason::StatefulFile,
                    });
                }
                all_findings.sort();
                all_findings.dedup();

                let mut stateful = BTreeSet::new();
                let mut not_allowlisted = BTreeSet::new();
                let mut nested_git_repos = BTreeSet::new();
                let mut blocked_top = BTreeSet::new();
                for f in &all_findings {
                    blocked_top.insert(f.path.as_str());
                    match f.reason {
                        IgnoredBlockReason::StatefulFile => {
                            stateful.insert(f.path.clone());
                        }
                        IgnoredBlockReason::NotAllowlisted => {
                            not_allowlisted.insert(f.path.clone());
                        }
                        IgnoredBlockReason::NestedGitRepo => {
                            nested_git_repos.insert(f.path.clone());
                        }
                    }
                }
                let mut allowlisted: Vec<String> = ignored_entries
                    .iter()
                    .filter(|entry| {
                        let trimmed = entry.trim_end_matches('/');
                        !blocked_top.contains(entry.as_str())
                            && !blocked_top.contains(trimmed)
                            && !all_findings.iter().any(|f| {
                                let fp = f.path.trim_end_matches('/');
                                fp == trimmed || fp.starts_with(&format!("{trimmed}/"))
                            })
                    })
                    .cloned()
                    .collect();
                allowlisted.sort();
                allowlisted.dedup();
                let allowlisted_verified = allowlisted.len();
                Self {
                    status: "blocked",
                    allowlisted_verified,
                    allowlisted_entries: allowlisted,
                    stateful_files: stateful.into_iter().collect(),
                    not_allowlisted: not_allowlisted.into_iter().collect(),
                    nested_git_repos: nested_git_repos.into_iter().collect(),
                    findings: all_findings,
                    unknown_reason: None,
                }
            }
        }
    }

    /// Construct a fail-closed `"unknown"` report when `git status --ignored`
    /// itself could not run.
    #[must_use]
    pub fn unknown(reason: impl Into<String>, extra_stateful: &[String]) -> Self {
        Self::from_verdict(
            &[],
            &IgnoredVerdict::Unknown {
                reason: reason.into(),
            },
            extra_stateful,
        )
    }
}

impl IgnoredFinding {
    /// Short human/LLM-readable line for evidence lists.
    #[must_use]
    pub fn describe(&self) -> String {
        let why = match self.reason {
            IgnoredBlockReason::StatefulFile => "stateful file (never auto-deleted)",
            IgnoredBlockReason::NotAllowlisted if self.path == MERGE_FLOW_PREFS => {
                "not allow-listed or not the generated PROJECTS.md default; preserve local preferences before cleanup"
            }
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
                if (is_dir && trimmed == dir_pat) || trimmed.starts_with(pat.as_str()) {
                    return true;
                }
            } else {
                // Single-segment build-cache dir name (e.g. `target/`, `node_modules/`):
                // exact directory match requires `is_dir`; files inside the cache dir
                // match via `<dir_pat>/...` (recursively verified via O_NOFOLLOW).
                if (is_dir && (trimmed == dir_pat || trimmed.ends_with(&format!("/{dir_pat}"))))
                    || trimmed.starts_with(pat.as_str())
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

/// Whether `rel` (worktree-relative POSIX path) is a compiler-owned SwiftPM or
/// Xcode dependency cache database under `.build/` (`.build/build.db` or
/// `.build/**/XCBuildData/build.db`, plus its SQLite WAL/SHM/journal sidecars).
///
/// Kept deliberately narrow so user databases (`build.db` outside `.build/`,
/// `.build/user.db`, `.build/subdir/build.db`, `target/build.db`, etc.) always
/// stay blocked as [`IgnoredBlockReason::StatefulFile`].
fn is_compiler_build_db(rel: &str) -> bool {
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let Some((&leaf, parents)) = segs.split_last() else {
        return false;
    };
    if !matches!(
        leaf,
        "build.db" | "build.db-wal" | "build.db-shm" | "build.db-journal"
    ) {
        return false;
    }
    if parents.last().copied() == Some(".build") {
        return true;
    }
    if parents.last().copied() == Some("XCBuildData") {
        // Must reside beneath a `.build/` directory ancestor.
        return parents[..parents.len() - 1].contains(&".build");
    }
    false
}

/// Whether any component of `rel` matches a hard-forbidden stateful filename,
/// applying the narrow [`is_compiler_build_db`] exemption only to the leaf.
fn is_stateful_path(rel: &str) -> bool {
    let mut segs = rel.split('/').filter(|s| !s.is_empty()).peekable();
    while let Some(seg) = segs.next() {
        let is_leaf = segs.peek().is_none();
        if is_forbidden_stateful_name(seg) {
            if is_leaf && is_compiler_build_db(rel) {
                continue;
            }
            return true;
        }
    }
    false
}

/// The shortest prefix of `rel` (worktree-relative POSIX path) that ends in a
/// hard-forbidden stateful component, by the same rule as [`is_stateful_path`]
/// (including its leaf-only compiler `build.db` exemption); `None` when `rel`
/// has no such component. `is_stateful_path(rel) == stateful_prefix(rel).is_some()`.
pub(crate) fn stateful_prefix(rel: &str) -> Option<String> {
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        if is_forbidden_stateful_name(seg) {
            if i + 1 == segs.len() && is_compiler_build_db(rel) {
                continue;
            }
            return Some(segs[..=i].join("/"));
        }
    }
    None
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
        // Hard-forbidden stateful patterns ALWAYS block, regardless of allowlist
        // (with a narrow regular-file exemption for SwiftPM/Xcode compiler build.db under `.build/`).
        if is_stateful_path(rel) {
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
        match inspect_rel_entry(at, &root_dir, rel, is_dir, &mut findings) {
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
    expected_dir: bool,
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
    if stat.kind == FileKind::Symlink {
        findings.push(IgnoredFinding {
            path: rel.to_owned(),
            reason: if is_compiler_build_db(rel) {
                IgnoredBlockReason::StatefulFile
            } else {
                IgnoredBlockReason::NotAllowlisted
            },
        });
        return Ok(());
    }
    if rel == MERGE_FLOW_PREFS {
        return check_merge_flow(at, root_dir, parent, OsStr::new(leaf), &stat, findings);
    }
    if is_compiler_build_db(rel) && stat.kind != FileKind::File {
        findings.push(IgnoredFinding {
            path: rel.to_owned(),
            reason: IgnoredBlockReason::StatefulFile,
        });
        return Ok(());
    }
    if expected_dir && stat.kind != FileKind::Dir {
        findings.push(IgnoredFinding {
            path: rel.to_owned(),
            reason: IgnoredBlockReason::NotAllowlisted,
        });
        return Ok(());
    }
    if stat.kind == FileKind::Dir {
        let sub = parent
            .open_at(OsStr::new(leaf))
            .map_err(|e| format!("cannot open ignored directory '{rel}': {e}"))?;
        walk_cache_dir(at, root_dir, &sub, &PathBuf::from(rel), 0, findings)?;
    }
    Ok(())
}

// Git may report the file itself or an ignored .claude/ directory.
// Apply the same check through the directory handle in either case.
fn check_merge_flow(
    at: &dyn FsAtPort,
    root_dir: &OpenDir<'_>,
    parent: &OpenDir<'_>,
    name: &OsStr,
    stat: &EntryStat,
    findings: &mut Vec<IgnoredFinding>,
) -> Result<(), String> {
    const GENERATED: &[u8] = b"---\ndefer-target: PROJECTS.md\n---\n";
    if stat.kind == FileKind::File
        && stat.nlink == 1
        && stat.size == GENERATED.len() as u64
        && at
            .stat_at(root_dir.id(), OsStr::new("PROJECTS.md"))
            .map_err(|e| format!("cannot check PROJECTS.md for '{MERGE_FLOW_PREFS}': {e}"))?
            .is_some_and(|project| project.kind == FileKind::File)
    {
        let (opened, contents) = at
            .read_file_with_stat_at(parent.id(), name, GENERATED.len())
            .map_err(|e| format!("cannot verify '{MERGE_FLOW_PREFS}': {e}"))?;
        // Reject a replacement between the directory lookup and open.
        if &opened == stat && contents == GENERATED {
            return Ok(());
        }
    }
    findings.push(IgnoredFinding {
        path: MERGE_FLOW_PREFS.to_owned(),
        reason: IgnoredBlockReason::NotAllowlisted,
    });
    Ok(())
}

fn walk_cache_dir(
    at: &dyn FsAtPort,
    root_dir: &OpenDir<'_>,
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
        let stat = at
            .stat_at(dir.id(), &name)
            .map_err(|e| format!("unreadable ignored entry '{child_rel}': {e}"))?;
        let Some(stat) = stat else {
            continue;
        };
        if child_rel == MERGE_FLOW_PREFS {
            check_merge_flow(at, root_dir, dir, &name, &stat, findings)?;
            continue;
        }
        if is_forbidden_stateful_name(&name_str) {
            if !(stat.kind == FileKind::File && is_compiler_build_db(&child_rel)) {
                findings.push(IgnoredFinding {
                    path: child_rel,
                    reason: IgnoredBlockReason::StatefulFile,
                });
            }
            continue;
        }
        if stat.kind == FileKind::Dir {
            let sub = dir
                .open_at(&name)
                .map_err(|e| format!("unreadable ignored directory '{child_rel}': {e}"))?;
            walk_cache_dir(
                at,
                root_dir,
                &sub,
                &PathBuf::from(&child_rel),
                depth + 1,
                findings,
            )?;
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
    fn stateful_prefix_stops_at_the_first_stateful_component() {
        for (rel, want) in [
            (".env", Some(".env")),
            ("local/.env.production", Some("local/.env.production")),
            (".env/lib/python3.12/site.py", Some(".env")),
            ("certs/server.pem", Some("certs/server.pem")),
            ("data/app.sqlite3-wal", Some("data/app.sqlite3-wal")),
            (".build/build.db", None),
            (
                ".build/Build/Intermediates.noindex/XCBuildData/build.db",
                None,
            ),
            ("build.db", Some("build.db")),
            ("dist/out.js", None),
            (
                "node_modules/vitest/dist/chunks/startVitestModuleRunner.DB-7oCpn.js",
                None,
            ),
            ("", None),
        ] {
            assert_eq!(stateful_prefix(rel).as_deref(), want, "{rel}");
            assert_eq!(is_stateful_path(rel), want.is_some(), "{rel}");
        }
    }

    #[test]
    fn merge_flow_only_accepts_the_reproducible_default() {
        let fs = FakeFs::new();
        let file = "/wt/.claude/pr-merge-flow.local.md";
        let generated = b"---\ndefer-target: PROJECTS.md\n---\n";
        let cfg = SweepConfig::default();
        let check = |entry: &str, allowlist: &[String]| {
            verify_worktree_ignored(Path::new("/wt"), &[entry.to_owned()], allowlist, &fs)
        };
        let entry = ".claude/pr-merge-flow.local.md";
        fs.write(file, generated);
        // Without PROJECTS.md the skill could not rediscover the same destination.
        assert!(matches!(
            check(entry, &cfg.ignored_allowlist),
            IgnoredVerdict::Blocked { .. }
        ));
        fs.file("/wt/PROJECTS.md");
        assert_eq!(
            check(entry, &cfg.ignored_allowlist),
            IgnoredVerdict::Clean {
                verified_entries: 1
            }
        );
        // An explicitly tightened allow-list must still win.
        assert!(matches!(check(entry, &[]), IgnoredVerdict::Blocked { .. }));
        for other in [
            ".claude/",
            ".claude/settings.local.md",
            "pkg/.claude/pr-merge-flow.local.md",
        ] {
            assert!(matches!(
                check(other, &cfg.ignored_allowlist),
                IgnoredVerdict::Blocked { .. }
            ));
        }
        for edited in [
            b"---\ndefer-target: PERSONAL.md\n---\n".as_slice(),
            b"---\ndefer-target: PROJECTS.md\n---\nnotes\n",
            b"---\nmode: merge\ndefer-target: PROJECTS.md\n---\n",
            b"",
        ] {
            fs.write(file, edited);
            assert!(matches!(
                check(entry, &cfg.ignored_allowlist),
                IgnoredVerdict::Blocked { .. }
            ));
        }
        fs.write(file, generated).set_mode(file, 0o000);
        assert!(matches!(
            check(entry, &cfg.ignored_allowlist),
            IgnoredVerdict::Unknown { .. }
        ));
    }

    #[test]
    fn merge_flow_does_not_follow_links_or_accept_directories() {
        let name = ".claude/pr-merge-flow.local.md";
        let file = Path::new("/wt").join(name);
        let cfg = SweepConfig::default();
        for case in ["symlink", "hard link", "directory", "parent link"] {
            let fs = FakeFs::new();
            fs.file("/wt/PROJECTS.md").write(
                "/external/pr-merge-flow.local.md",
                b"---\ndefer-target: PROJECTS.md\n---\n",
            );
            match case {
                "symlink" => fs.symlink(&file, "/external/pr-merge-flow.local.md"),
                "hard link" => fs.hard_link(&file, "/external/pr-merge-flow.local.md"),
                "directory" => fs.dir(&file),
                _ => fs.symlink("/wt/.claude", "/external"),
            };
            let verdict = verify_worktree_ignored(
                Path::new("/wt"),
                &[name.to_owned()],
                &cfg.ignored_allowlist,
                &fs,
            );
            assert!(!matches!(verdict, IgnoredVerdict::Clean { .. }), "{case}");
        }
    }

    #[test]
    fn merge_flow_inside_an_allowlisted_directory_still_checks_contents() {
        let fs = FakeFs::new();
        let file = "/wt/.claude/pr-merge-flow.local.md";
        let generated = b"---\ndefer-target: PROJECTS.md\n---\n";
        fs.file("/wt/PROJECTS.md").write(file, generated);
        let check = || {
            verify_worktree_ignored(
                Path::new("/wt"),
                &[".claude/".to_owned()],
                &[".claude/".to_owned()],
                &fs,
            )
        };
        assert!(matches!(check(), IgnoredVerdict::Clean { .. }));
        fs.write(file, b"---\ndefer-target: PERSONAL.md\n---\n");
        assert!(matches!(check(), IgnoredVerdict::Blocked { .. }));
        fs.remove(file)
            .write("/elsewhere", generated)
            .symlink(file, "/elsewhere");
        assert!(matches!(check(), IgnoredVerdict::Blocked { .. }));
    }

    #[test]
    fn merge_flow_rejects_a_hard_link_swapped_in_before_open() {
        let fs = FakeFs::new();
        let file = "/wt/.claude/pr-merge-flow.local.md";
        fs.file("/wt/PROJECTS.md")
            .write(file, b"---\ndefer-target: PERSONAL.md\n---\n")
            .write("/replacement", b"---\ndefer-target: PROJECTS.md\n---\n")
            .before(crate::fakes::FsOp::ReadFileAt, file, move |fs| {
                fs.remove(file).hard_link(file, "/replacement");
            });
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &[MERGE_FLOW_PREFS.to_owned()],
            &SweepConfig::default().ignored_allowlist,
            &fs,
        );
        assert!(!matches!(v, IgnoredVerdict::Clean { .. }));
    }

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

    #[test]
    fn dir_allowlist_rejects_regular_file_and_symlink_and_broadened_stateful_names() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .file("/wt/target")
            .symlink("/wt/.DS_Store", "/etc/hosts")
            .dir("/wt/.venv")
            .file("/wt/.venv/pyvenv.cfg")
            .file("/wt/.envrc")
            .file("/wt/.env_local")
            .file("/wt/data.sqlite.bak")
            .file("/wt/data.sqlite2")
            .file("/wt/cache.db-bak");
        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &[
                "target".to_owned(),
                ".DS_Store".to_owned(),
                ".venv/".to_owned(),
                ".envrc".to_owned(),
                ".env_local".to_owned(),
                "data.sqlite.bak".to_owned(),
                "data.sqlite2".to_owned(),
                "cache.db-bak".to_owned(),
            ],
            &cfg.ignored_allowlist,
            &fs,
        );
        let IgnoredVerdict::Blocked { findings } = v else {
            panic!("expected Blocked, got {v:?}");
        };
        assert!(
            findings
                .iter()
                .any(|f| f.path == "target" && f.reason == IgnoredBlockReason::NotAllowlisted),
            "regular file named 'target' must not match 'target/': {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == ".DS_Store" && f.reason == IgnoredBlockReason::NotAllowlisted),
            "top-level symlink matching allowlist must block: {findings:?}"
        );
        for stateful in [
            ".envrc",
            ".env_local",
            "data.sqlite.bak",
            "data.sqlite2",
            "cache.db-bak",
        ] {
            assert!(
                findings
                    .iter()
                    .any(|f| f.path == stateful && f.reason == IgnoredBlockReason::StatefulFile),
                "expected {stateful} to block as StatefulFile: {findings:?}"
            );
        }
        assert!(
            !findings.iter().any(|f| f.path.contains(".venv")),
            ".venv/ cache dir must still pass: {findings:?}"
        );
    }

    #[test]
    fn js_chunk_with_db_hash_and_python_caches_and_swiftpm_build_db_pass() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .dir("/wt/node_modules")
            .dir("/wt/node_modules/.pnpm")
            .dir("/wt/node_modules/.pnpm/vitest@4.1.12")
            .dir("/wt/node_modules/.pnpm/vitest@4.1.12/vitest")
            .dir("/wt/node_modules/.pnpm/vitest@4.1.12/vitest/dist")
            .dir("/wt/node_modules/.pnpm/vitest@4.1.12/vitest/dist/chunks")
            .file("/wt/node_modules/.pnpm/vitest@4.1.12/vitest/dist/chunks/startVitestModuleRunner.DB-7oCpn.js")
            .dir("/wt/.build")
            .file("/wt/.build/build.db")
            .file("/wt/.build/build.db-wal")
            .dir("/wt/.build/Build")
            .dir("/wt/.build/Build/Intermediates.noindex")
            .dir("/wt/.build/Build/Intermediates.noindex/XCBuildData")
            .file("/wt/.build/Build/Intermediates.noindex/XCBuildData/build.db")
            .file("/wt/.build/Build/Intermediates.noindex/XCBuildData/build.db-shm")
            .dir("/wt/.pytest_cache")
            .file("/wt/.pytest_cache/README.md")
            .dir("/wt/.hypothesis")
            .file("/wt/.hypothesis/constants")
            .dir("/wt/.mypy_cache")
            .file("/wt/.mypy_cache/3.12")
            .dir("/wt/.ruff_cache")
            .file("/wt/.ruff_cache/CACHEDIR.TAG")
            .dir("/wt/.import_linter_cache")
            .file("/wt/.import_linter_cache/graph.json");

        let cfg = SweepConfig::default();
        let entries = vec![
            "node_modules/".to_owned(),
            ".build/".to_owned(),
            ".pytest_cache/".to_owned(),
            ".hypothesis/".to_owned(),
            ".mypy_cache/".to_owned(),
            ".ruff_cache/".to_owned(),
            ".import_linter_cache/".to_owned(),
        ];
        let v = verify_worktree_ignored(Path::new("/wt"), &entries, &cfg.ignored_allowlist, &fs);
        assert_eq!(
            v,
            IgnoredVerdict::Clean {
                verified_entries: entries.len()
            }
        );
    }

    #[test]
    fn user_dbs_and_symlinked_or_non_compiler_build_dbs_remain_blocked() {
        let fs = FakeFs::new();
        fs.dir("/wt")
            .file("/wt/build.db")
            .dir("/wt/XCBuildData")
            .file("/wt/XCBuildData/build.db")
            .dir("/wt/target")
            .file("/wt/target/build.db")
            .dir("/wt/.build")
            .file("/wt/.build/user.db")
            .file("/wt/.build/app.sqlite3")
            .dir("/wt/.build/subdir")
            .file("/wt/.build/subdir/build.db")
            .dir("/wt/.build/Build")
            .dir("/wt/.build/Build/Intermediates.noindex")
            .dir("/wt/.build/Build/Intermediates.noindex/XCBuildData")
            .file("/wt/.build/Build/Intermediates.noindex/XCBuildData/user.db")
            .symlink("/wt/.build/build.db", "/tmp/real-user.db")
            .dir("/wt/.pytest_cache")
            .file("/wt/.pytest_cache/.env");

        let cfg = SweepConfig::default();
        let v = verify_worktree_ignored(
            Path::new("/wt"),
            &[
                "build.db".to_owned(),
                "XCBuildData/build.db".to_owned(),
                "target/".to_owned(),
                ".build/".to_owned(),
                ".pytest_cache/".to_owned(),
            ],
            &cfg.ignored_allowlist,
            &fs,
        );
        let IgnoredVerdict::Blocked { findings } = v else {
            panic!("expected Blocked, got {v:?}");
        };
        for expected in [
            "build.db",
            "XCBuildData/build.db",
            "target/build.db",
            ".build/user.db",
            ".build/app.sqlite3",
            ".build/subdir/build.db",
            ".build/Build/Intermediates.noindex/XCBuildData/user.db",
            ".build/build.db",
            ".pytest_cache/.env",
        ] {
            assert!(
                findings
                    .iter()
                    .any(|f| f.path == expected && f.reason == IgnoredBlockReason::StatefulFile),
                "expected {expected} to block as StatefulFile: {findings:?}"
            );
        }
    }
}
