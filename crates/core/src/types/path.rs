//! `file` and `directory` (design §2, §6.2).
//!
//! Canonical form: an absolute path whose parent is `realpath`-resolved and
//! whose final component is not followed, so a symlink is registered as the
//! link, not its target. An existing final component takes the spelling its
//! directory stores (FR-OBJ-8 on case-insensitive volumes, where `realpath`
//! already does this for the parents); a missing one is kept as given. A
//! parent that does not exist yet is resolved up to
//! its deepest existing ancestor and the rest is kept lexically, so a path
//! can be registered before it is created or after it is gone.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};

use super::{Condition, Existence, Locator, ObjectType, RawLocator, Tri, locator, usage};
use crate::error::{BrotError, ErrorCode};
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, FileKind, FsPort, Ports};

/// A filesystem path type: `file` or `directory`.
#[derive(Debug, Clone, Copy)]
pub struct PathType {
    key: &'static str,
}

impl PathType {
    /// `file`.
    pub const FILE: PathType = PathType { key: "file" };
    /// `directory`.
    pub const DIRECTORY: PathType = PathType { key: "directory" };
}

pub(crate) fn io_error(context: &str, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{context}: {e}"))
}

/// The raw input as an absolute path, relative to its `cwd` when needed.
pub(crate) fn absolute(raw: &RawLocator) -> Result<PathBuf, BrotError> {
    if raw.input.is_empty() {
        return Err(usage("the locator is empty"));
    }
    let p = Path::new(&raw.input);
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        raw.require_cwd()?.join(p)
    })
}

pub(crate) fn utf8(p: &Path) -> Result<String, BrotError> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| usage(format!("path is not valid UTF-8: {}", p.display())))
}

/// `realpath` of the deepest existing ancestor of `p`, with the missing
/// remainder appended lexically (`..` pops).
fn resolve_existing(p: &Path, fs: &dyn FsPort) -> io::Result<PathBuf> {
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        match fs.realpath(&cur) {
            Ok(mut out) => {
                for c in tail.iter().rev() {
                    if c == ".." {
                        out.pop();
                    } else {
                        out.push(c);
                    }
                }
                return Ok(out);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => match cur.components().next_back() {
                Some(c @ (Component::Normal(_) | Component::ParentDir)) => {
                    tail.push(c.as_os_str().to_owned());
                    cur.pop();
                }
                _ => return Err(e),
            },
            Err(e) => return Err(e),
        }
    }
}

/// Canonicalize an absolute path (see the module docs).
pub(crate) fn canonical_path(p: &Path, fs: &dyn FsPort) -> io::Result<PathBuf> {
    let cleaned: PathBuf = p
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    match cleaned.components().next_back() {
        Some(Component::Normal(name)) => {
            let parent = resolve_fixpoint(cleaned.parent().unwrap_or(Path::new("/")), fs)?;
            let name = stored_name(&parent, name, fs)?;
            Ok(parent.join(name))
        }
        _ => resolve_fixpoint(&cleaned, fs),
    }
}

/// The spelling `parent` stores for its entry `name`. When `name` exists
/// but is not an exact entry, the volume matched it by its own rules (case
/// folding, Unicode normalization), so the entry is found by identity: the
/// one entry of `parent` whose inode is `name`'s. The typed name is kept
/// when `name` is missing; when no entry, or more than one (hard links),
/// has that inode; when `name` is on another device than `parent` (a mount
/// point, whose directory entry holds the covered inode); and when `parent`
/// cannot be searched or listed for lack of permission.
fn stored_name(parent: &Path, name: &OsStr, fs: &dyn FsPort) -> io::Result<OsString> {
    fn or_typed<T>(r: io::Result<Option<T>>) -> io::Result<Option<T>> {
        match r {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
            r => r,
        }
    }
    let typed = name.to_owned();
    let Some(id) = or_typed(fs.file_id(&parent.join(name)))? else {
        return Ok(typed);
    };
    let Some(entries) = or_typed(fs.dir_entries(parent).map(Some))? else {
        return Ok(typed);
    };
    if entries.iter().any(|(e, _)| e == name) {
        return Ok(typed);
    }
    match or_typed(fs.file_id(parent))? {
        Some(p) if p.dev == id.dev => {}
        _ => return Ok(typed),
    }
    let mut same = entries
        .into_iter()
        .filter(|(_, ino)| *ino == id.ino)
        .map(|(e, _)| e);
    Ok(match (same.next(), same.next()) {
        (Some(stored), None) => stored,
        _ => typed,
    })
}

/// Repeat [`resolve_existing`] until the result stops changing. A lexical
/// `..` after a missing component can land on an existing symlink, which
/// only a further pass resolves; the fixed point is what makes
/// canonicalization idempotent (contract C1).
fn resolve_fixpoint(p: &Path, fs: &dyn FsPort) -> io::Result<PathBuf> {
    let mut cur = resolve_existing(p, fs)?;
    for _ in 0..40 {
        let next = resolve_existing(&cur, fs)?;
        if next == cur {
            return Ok(cur);
        }
        cur = next;
    }
    Err(io::Error::other("path resolution does not settle"))
}

impl ObjectType for PathType {
    fn key(&self) -> &'static str {
        self.key
    }

    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let abs = absolute(raw)?;
        let canon = canonical_path(&abs, ports.fs).map_err(|e| io_error("resolving path", &e))?;
        let s = utf8(&canon)?;
        Ok(locator(self.key, None, &s, [("path", s.clone())]))
    }

    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError> {
        let path = loc.fields.get("path").map_or("", String::as_str);
        locate_path(Path::new(path), ports.fs).map_err(|e| io_error("checking path", &e))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::PathAbsent]
    }

    fn evaluate(&self, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
        match cond.kind {
            ConditionKind::PathAbsent => path_absent(cond.reference, ports),
            other => super::not_declared(self.key, other),
        }
    }

    fn check(
        &self,
        obj: &super::ObjectView<'_>,
        ports: &super::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        crate::clean::path_type::check(obj, ports)
    }

    fn plan_clean(
        &self,
        obj: &super::ObjectView<'_>,
        mode: crate::config::DeleteMode,
        ports: &super::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        crate::clean::path_type::plan_clean(obj, mode, ports)
    }
}

/// Evaluate `path-absent`: nothing, not even a dangling symlink, at the
/// stored absolute path.
pub(crate) fn path_absent(reference: &str, ports: &EvalPorts<'_>) -> Tri {
    let p = Path::new(reference);
    if !p.is_absolute() {
        return Tri::Unknown(format!("'{reference}' is not an absolute path"));
    }
    match locate_path(p, ports.local.fs) {
        Ok(Existence::Gone) => Tri::True,
        Ok(Existence::Exists) => Tri::False,
        Ok(Existence::Unknown(why)) => Tri::Unknown(why),
        Err(e) => Tri::Unknown(format!("checking {reference}: {e}")),
    }
}

/// The reason given when the directory that would hold a path is missing
/// (D1): nothing is proven absent then, because the directory may only be
/// moved aside or unmounted.
#[must_use]
pub fn containing_directory_missing(dir: &Path) -> String {
    format!("the containing directory {} is missing", dir.display())
}

/// Whether an unknown-existence reason says the location itself is
/// missing (a containing directory or a repository), as opposed to a fact
/// that needs the network.
#[must_use]
pub fn is_location_missing(reason: &str) -> bool {
    (reason.starts_with("the containing directory ") || reason.starts_with("the repository "))
        && reason.ends_with(" is missing")
}

/// Whether something is at `path` (not following a final symlink). Absence
/// is proven only inside an existing directory (D1): when the parent is
/// missing too, the result is unknown.
///
/// # Errors
/// An I/O error other than not-found.
pub(crate) fn locate_path(path: &Path, fs: &dyn FsPort) -> io::Result<Existence> {
    if fs.lstat(path)?.is_some() {
        return Ok(Existence::Exists);
    }
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(Existence::Gone);
    };
    Ok(match fs.lstat(parent)? {
        Some(FileKind::Dir) => Existence::Gone,
        Some(FileKind::Symlink) if fs.realpath(parent).is_ok() => Existence::Gone,
        _ => Existence::Unknown(containing_directory_missing(parent)),
    })
}
