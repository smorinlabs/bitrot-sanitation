//! Parsers for git's porcelain output (design §6.2). Lane C1.

use std::path::PathBuf;

/// One record of `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeRecord {
    /// `worktree <path>`.
    pub path: PathBuf,
    /// `HEAD <sha>`.
    pub head: Option<String>,
    /// `branch <full ref>`.
    pub branch: Option<String>,
    /// `bare`.
    pub bare: bool,
    /// `detached`.
    pub detached: bool,
    /// `locked [<reason>]`: `Some("")` for a lock without a reason.
    pub locked: Option<String>,
    /// `prunable [<reason>]`.
    pub prunable: Option<String>,
}

/// The records of `git worktree list --porcelain -z`: fields end with NUL,
/// records with an empty field. The first record is the primary checkout.
/// A field this parser does not know is ignored.
#[must_use]
pub fn worktree_records(text: &str) -> Vec<WorktreeRecord> {
    let mut out = Vec::new();
    let mut cur: Option<WorktreeRecord> = None;
    for field in text.split('\0') {
        if field.is_empty() {
            if let Some(r) = cur.take() {
                out.push(r);
            }
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            if let Some(r) = cur.take() {
                out.push(r);
            }
            cur = Some(WorktreeRecord {
                path: PathBuf::from(value),
                ..WorktreeRecord::default()
            });
            continue;
        }
        let Some(r) = cur.as_mut() else { continue };
        match key {
            "HEAD" => r.head = Some(value.to_owned()),
            "branch" => r.branch = Some(value.to_owned()),
            "bare" => r.bare = true,
            "detached" => r.detached = true,
            "locked" => r.locked = Some(value.to_owned()),
            "prunable" => r.prunable = Some(value.to_owned()),
            _ => {}
        }
    }
    if let Some(r) = cur {
        out.push(r);
    }
    out
}

/// The non-empty lines of `for-each-ref --format=%(refname)` output.
#[must_use]
pub fn ref_names(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_records_parse() {
        let text = "worktree /r\0HEAD aaa\0branch refs/heads/main\0\0\
                    worktree /d\0HEAD aaa\0detached\0locked why\0\0\
                    worktree /w\0HEAD bbb\0branch refs/heads/side\0locked\0\0\
                    worktree /b.git\0bare\0\0";
        let r = worktree_records(text);
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].branch.as_deref(), Some("refs/heads/main"));
        assert_eq!(r[1].path, PathBuf::from("/d"));
        assert!(r[1].detached);
        assert_eq!(r[1].locked.as_deref(), Some("why"));
        assert_eq!(r[2].locked.as_deref(), Some(""));
        assert_eq!(r[2].head.as_deref(), Some("bbb"));
        assert!(r[3].bare);
        assert!(worktree_records("").is_empty());
    }

    #[test]
    fn ref_names_skip_blank_lines() {
        assert_eq!(ref_names("refs/a\n\n refs/b \n"), ["refs/a", "refs/b"]);
    }
}
