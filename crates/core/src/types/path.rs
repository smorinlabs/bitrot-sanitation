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
use crate::ports::{EvalPorts, FsPort, Ports};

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

/// The input as an absolute path, relative to `cwd` when needed.
pub(crate) fn absolute(input: &str, cwd: &Path) -> Result<PathBuf, BrotError> {
    if input.is_empty() {
        return Err(usage("the locator is empty"));
    }
    let p = Path::new(input);
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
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
/// but is not an exact entry, the volume matched it case-insensitively, and
/// the one entry equal to it ignoring case is the stored spelling. With no
/// such single entry, when `name` is missing, or when `parent` cannot be
/// listed for lack of permission, `name` is kept as given.
fn stored_name(parent: &Path, name: &OsStr, fs: &dyn FsPort) -> io::Result<OsString> {
    if fs.lstat(&parent.join(name))?.is_none() {
        return Ok(name.to_owned());
    }
    // A `--x` parent can be traversed but not listed; keep the typed name
    // so the path still registers.
    let entries = match fs.dir_entries(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(name.to_owned()),
        Err(e) => return Err(e),
    };
    if entries.iter().any(|e| e == name) {
        return Ok(name.to_owned());
    }
    let Some(lower) = name.to_str().map(str::to_lowercase) else {
        return Ok(name.to_owned());
    };
    let mut matches = entries
        .into_iter()
        .filter(|e| e.to_str().is_some_and(|e| e.to_lowercase() == lower));
    Ok(match (matches.next(), matches.next()) {
        (Some(stored), None) => stored,
        _ => name.to_owned(),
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
        let abs = absolute(&raw.input, &raw.cwd)?;
        let canon = canonical_path(&abs, ports.fs).map_err(|e| io_error("resolving path", &e))?;
        let s = utf8(&canon)?;
        Ok(locator(self.key, None, &s, [("path", s.clone())]))
    }

    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError> {
        let path = loc.fields.get("path").map_or("", String::as_str);
        match ports.fs.lstat(Path::new(path)) {
            Ok(Some(_)) => Ok(Existence::Exists),
            Ok(None) => Ok(Existence::Gone),
            Err(e) => Err(io_error("checking path", &e)),
        }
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
}

/// Evaluate `path-absent`: nothing, not even a dangling symlink, at the
/// stored absolute path.
pub(crate) fn path_absent(reference: &str, ports: &EvalPorts<'_>) -> Tri {
    let p = Path::new(reference);
    if !p.is_absolute() {
        return Tri::Unknown(format!("'{reference}' is not an absolute path"));
    }
    match ports.local.fs.lstat(p) {
        Ok(None) => Tri::True,
        Ok(Some(_)) => Tri::False,
        Err(e) => Tri::Unknown(format!("checking {reference}: {e}")),
    }
}
