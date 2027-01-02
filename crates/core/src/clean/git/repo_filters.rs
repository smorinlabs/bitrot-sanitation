//! Filter commands that a repository's own settings name, and how a
//! read-only report compares files without running them (FR-STAT-1).
//!
//! `git status` runs `filter.<name>.clean` or `filter.<name>.process` on a
//! file whose timestamp changed. Those keys can come from the repository's
//! own config, so a report would run a command that the repository chose.
//! Filters from the user's global or system config are the user's choice
//! and keep working.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use super::call;
use crate::ports::{FsPort, GitCall, GitClass, GitEnd, GitRunPort};

/// The names of the filters with a command in the config of the repository
/// at `worktree`, or of a submodule that `git status` enters from there.
///
/// # Errors
/// A git call failed, or a name holds `=`, which `git -c` cannot express.
pub(crate) fn names(
    git: &dyn GitRunPort,
    fs: &dyn FsPort,
    worktree: &Path,
) -> io::Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    let mut todo: Vec<PathBuf> = vec![worktree.to_path_buf()];
    while let Some(dir) = todo.pop() {
        own_names(git, &dir, &mut found)?;
        let out = call::finished(
            git,
            &call::plain(&dir, GitClass::Read, &["ls-files", "--stage", "-z"]),
        )
        .map_err(io::Error::other)?;
        if !out.success() {
            return Err(io::Error::other("could not list the submodules"));
        }
        for rec in out.stdout.split(|&b| b == 0) {
            let Some(rec) = rec.strip_prefix(b"160000 ") else {
                continue;
            };
            let path = text(rec)?.split_once('\t').map_or("", |(_, path)| path);
            let sub = dir.join(path);
            if !path.is_empty() && fs.lstat(&sub.join(".git"))?.is_some() {
                todo.push(sub);
            }
        }
    }
    Ok(found)
}

/// Add the filters of the one repository at `dir`.
fn own_names(git: &dyn GitRunPort, dir: &Path, found: &mut BTreeSet<String>) -> io::Result<()> {
    let args = [
        "config",
        "-z",
        "--show-scope",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.(clean|process)$",
    ];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c).map_err(io::Error::other)?;
    match out.end {
        GitEnd::Exit(0) => {}
        // No key matches.
        GitEnd::Exit(1) => return Ok(()),
        _ => return Err(io::Error::other(call::failure(&c, &out))),
    }
    let out = text(&out.stdout)?;
    let mut fields = out.split_terminator('\0');
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        if matches!(scope, "system" | "global" | "command") {
            continue;
        }
        let Some(name) = key
            .strip_prefix("filter.")
            .and_then(|k| k.rsplit_once('.'))
            .map(|(name, _)| name)
        else {
            return Err(io::Error::other(format!("git config printed '{key}'")));
        };
        if name.contains('=') {
            return Err(io::Error::other(format!(
                "the repository's own Git settings name the filter '{name}', which cannot be \
                 turned off for one command"
            )));
        }
        found.insert(name.to_owned());
    }
    Ok(())
}

/// The `-c` options that turn `names` off for one call.
pub(crate) fn off(names: &BTreeSet<String>) -> Vec<(String, &'static str)> {
    names
        .iter()
        .flat_map(|name| {
            [
                (format!("filter.{name}.clean"), ""),
                (format!("filter.{name}.process"), ""),
                (format!("filter.{name}.required"), "false"),
            ]
        })
        .collect()
}

/// The filters in `names` that `git status` needed to tell whether anything
/// changed: `Some` only when every path in `status` (the output of `git
/// status --porcelain=v2 -z`) is a file with unstaged changes that uses one
/// of them. Anything else is a change whatever the filter would print.
///
/// # Errors
/// A git call failed.
pub(crate) fn needed(
    git: &dyn GitRunPort,
    worktree: &Path,
    names: &BTreeSet<String>,
    status: &[u8],
) -> io::Result<Option<BTreeSet<String>>> {
    let mut paths = Vec::new();
    for rec in status.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let Some(rest) = rec.strip_prefix(b"1 .M N... ") else {
            return Ok(None);
        };
        // `<mH> <mI> <mW> <hH> <hI> <path>`: a changed mode is a change.
        let fields: Vec<&[u8]> = rest.splitn(6, |&b| b == b' ').collect();
        let [_, index, tree, _, _, path] = fields[..] else {
            return Ok(None);
        };
        if index != tree {
            return Ok(None);
        }
        paths.extend_from_slice(path);
        paths.push(0);
    }
    if names.is_empty() || paths.is_empty() {
        return Ok(None);
    }
    let out = call::finished(
        git,
        &GitCall {
            stdin: Some(&paths),
            ..call::plain(
                worktree,
                GitClass::Read,
                &["check-attr", "-z", "--stdin", "filter"],
            )
        },
    )
    .map_err(io::Error::other)?;
    if !out.success() {
        return Err(io::Error::other("could not read the filter attributes"));
    }
    let mut used = BTreeSet::new();
    // `<path> NUL filter NUL <value> NUL` for each path.
    for value in out.stdout.split(|&b| b == 0).skip(2).step_by(3) {
        match std::str::from_utf8(value) {
            Ok(name) if names.contains(name) => used.insert(name.to_owned()),
            _ => return Ok(None),
        };
    }
    Ok((!used.is_empty()).then_some(used))
}

fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| io::Error::other("git printed a name that is not UTF-8"))
}
