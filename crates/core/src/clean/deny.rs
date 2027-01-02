//! The effective deny list (design §9.1 step 6d, §13). Lane A.
//!
//! Every entry has two forms: the written one (after `~` and `$HOME`
//! expansion) and the fully resolved one (`realpath`, final component
//! followed). A source is matched as walked and as its own `realpath`
//! against both forms of every entry. Comparison ignores ASCII case on
//! every platform: a match the file system would not make only refuses
//! more.
//!
//! Besides the stored entries, three rules are checked on the path itself:
//! a component named `.brot-quarantine-<digits>` (a beside-item
//! quarantine area), a primary repository root (its `.git` is a
//! directory), and any path inside such a `.git` directory. A project
//! `.brot/` directory is protected only when this run loaded its config:
//! it comes from `Config::sources`, a prefix entry (owner decision
//! 2026-11-15, P14; review M1); any other directory named `.brot` is
//! ordinary. `deny.unprotect` lifts an exact entry, and for a
//! primary repository root also the paths inside its git directory; it
//! never lifts `/`, `$HOME` or the database files.

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::env::CleanEnv;
use crate::config::Config;
use crate::error::{BrotError, ErrorCode};
use crate::ports::{FileKind, FsPort, Ports};

/// The built-in list plus every layer's `deny.paths`/`deny.prefixes`,
/// minus the user or system `deny.unprotect` entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DenyList {
    /// Entries matched exactly.
    pub exact: Vec<PathBuf>,
    /// Entries matched as themselves or anything under them.
    pub prefixes: Vec<PathBuf>,
    /// The `deny.unprotect` entries, expanded. [`DenyList::build`] already
    /// removed the configured exact entries they name (written form);
    /// matching uses them only to lift the primary-repository-root rule,
    /// with the paths inside its git directory, for a root they name in
    /// either form.
    pub unprotected: Vec<PathBuf>,
    /// The `.brot/` directory of the project file this run loaded, also
    /// one of `prefixes`: a match on it says so (P14 loose end 1).
    pub project_config: Option<PathBuf>,
    /// How many leading entries of `exact` are built-in fixed paths
    /// (`/`, `$HOME`, DB files) rather than configured `deny.paths`.
    fixed_exact_count: usize,
}

/// The structured reason a path is protected in Stage 6d (design §9.1, P25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenialKind {
    /// Built-in exact path (`/`, `$HOME`, database + `-wal`/`-shm`).
    FixedPath(PathBuf),
    /// Configured exact `deny.paths` entry.
    ConfiguredPath(PathBuf),
    /// Built-in or configured prefix (`deny.prefixes`, `/usr`, `~/.ssh`, brot dirs).
    ProtectedPrefix(PathBuf),
    /// The `.brot/` directory of this run's loaded project config.
    ProjectConfig(PathBuf),
    /// A `.brot-quarantine-<uid>` beside-item quarantine area.
    QuarantineArea,
    /// A primary repository root (directory holding a `.git` directory).
    PrimaryRepository(PathBuf),
    /// A path inside a primary repository's `.git` directory.
    RepositoryMetadata(PathBuf),
    /// A bare repository (`HEAD`, `objects/`, `refs/`, not inside `.git`).
    BareRepository(PathBuf),
    /// A work tree made with `--separate-git-dir`.
    SeparateGitDirectory {
        /// The work tree root.
        root: PathBuf,
        /// The separate git directory it names.
        git_dir: PathBuf,
    },
    /// A linked worktree root (at the root of a non-worktree plan, or nested below any root).
    LinkedWorktree {
        /// Whether this linked worktree is the plan root itself.
        is_root: bool,
        /// The linked worktree root directory.
        worktree: PathBuf,
    },
    /// A `.git` file or symlink whose target could not be confirmed.
    UnconfirmedGitFile {
        /// Whether this directory is the plan root itself.
        is_root: bool,
        /// The directory holding the unconfirmed `.git` entry.
        dir: PathBuf,
    },
    /// A nested repository (or its nested submodule) has a hard safety hazard.
    RepositoryHazard {
        /// The repository root path.
        repo: PathBuf,
        /// What hazard was found.
        hazard: String,
    },
    /// A surviving sibling borrows objects (`objects/info/alternates`) from a
    /// repository inside this deletion root.
    AlternatesBorrower {
        /// The provider repository root inside this deletion root.
        provider: PathBuf,
        /// The surviving borrower path.
        borrower: PathBuf,
        /// The `objects/info/alternates` path (or failure reason).
        detail: String,
    },
    /// Target path equals or contains the caller's current working directory (`P36` Q2).
    CallerCwd {
        /// The deletion target root.
        root: PathBuf,
        /// The caller's current working directory.
        cwd: PathBuf,
    },
}

impl DenialKind {
    /// Machine-readable reason tag for JSON error envelopes (`ErrorDetails.reasons`).
    #[must_use]
    pub const fn reason_tag(&self) -> &'static str {
        match self {
            Self::FixedPath(_) => "fixed-path",
            Self::ConfiguredPath(_) => "configured-path",
            Self::ProtectedPrefix(_) => "protected-prefix",
            Self::ProjectConfig(_) => "project-config",
            Self::QuarantineArea => "quarantine-area",
            Self::PrimaryRepository(_) => "primary-repository",
            Self::RepositoryMetadata(_) => "repository-metadata",
            Self::BareRepository(_) => "bare-repository",
            Self::SeparateGitDirectory { .. } => "separate-git-dir",
            Self::LinkedWorktree { .. } => "linked-worktree",
            Self::UnconfirmedGitFile { .. } => "unconfirmed-git-file",
            Self::RepositoryHazard { .. } => "repository-hazard",
            Self::AlternatesBorrower { .. } => "alternates-borrower",
            Self::CallerCwd { .. } => "caller-cwd",
        }
    }
}

/// Why a path is protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// Structured reason that matched.
    pub kind: DenialKind,
    /// The entry or rule that matched, for a person.
    pub why: String,
    /// Whether it matched the `.brot/` directory of this run's project
    /// config, which a run started elsewhere does not load.
    pub project_config: bool,
}

impl Denial {
    pub(crate) fn new(kind: DenialKind, why: String) -> Self {
        let project_config = matches!(kind, DenialKind::ProjectConfig(_));
        Self {
            kind,
            why,
            project_config,
        }
    }
}

/// The prefixes of FR-DEL-3a under `/`.
const SYSTEM_PREFIXES: &[&str] = &["/System", "/usr", "/bin", "/sbin", "/etc", "/Library"];

/// The prefixes of FR-DEL-3a under `$HOME`.
const HOME_PREFIXES: &[&str] = &[".ssh", ".gnupg"];

fn config_error(entry: &str, why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::ConfigInvalid,
        format!("deny entry '{entry}': {why}"),
    )
    .with_hint("write an absolute path, '~', '~/…', '$HOME' or '$HOME/…'")
}

fn io_error(path: &Path, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display()))
}

/// Remove `.` and resolve `..` lexically.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `~`, `~/…`, `$HOME` and `$HOME/…` expanded; anything else must be
/// absolute.
fn expand(entry: &str, home: &Path) -> Result<PathBuf, BrotError> {
    let rest = |r: &str| -> Result<PathBuf, BrotError> {
        if r.is_empty() {
            Ok(home.to_path_buf())
        } else if let Some(tail) = r.strip_prefix('/') {
            Ok(home.join(tail))
        } else {
            Err(config_error(
                entry,
                "only '~' and '~/…' name the home directory",
            ))
        }
    };
    let path = if let Some(r) = entry.strip_prefix("$HOME") {
        rest(r)?
    } else if let Some(r) = entry.strip_prefix('~') {
        rest(r)?
    } else if entry.starts_with('/') {
        PathBuf::from(entry)
    } else {
        return Err(config_error(entry, "not an absolute path"));
    };
    if !path.is_absolute() {
        return Err(config_error(entry, "the home directory is not absolute"));
    }
    Ok(normalize(&path))
}

/// The comparison key: each normal component, ASCII-lowercased.
pub(crate) type Key = Vec<Vec<u8>>;

/// The comparison key of `path`.
pub(crate) fn key(path: &Path) -> Key {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.as_encoded_bytes().to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

fn is_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The written form's key and, when the path exists, the resolved one's.
fn forms(path: &Path, fs: &dyn FsPort) -> Result<Vec<Key>, BrotError> {
    let written = normalize(path);
    let mut out = vec![key(&written)];
    match fs.realpath(&written) {
        Ok(real) => {
            let k = key(&real);
            if !out.contains(&k) {
                out.push(k);
            }
        }
        Err(e) if is_absent(&e) => {}
        Err(e) => return Err(io_error(path, &e)),
    }
    Ok(out)
}

/// The written form and, when the path exists, the resolved form, as
/// exact paths: for `deny.unprotect`, where "equal" lifts a protection
/// and must therefore not ignore case.
fn exact_forms(path: &Path, fs: &dyn FsPort) -> Result<Vec<PathBuf>, BrotError> {
    let written = normalize(path);
    let mut out = vec![written.clone()];
    match fs.realpath(&written) {
        Ok(real) if real != written => out.push(real),
        Ok(_) => {}
        Err(e) if is_absent(&e) => {}
        Err(e) => return Err(io_error(path, &e)),
    }
    Ok(out)
}

/// Whether `dir` is a git directory by structure: it holds a `HEAD` file
/// and `objects` and `refs` directories (a bare repository, whatever its
/// name).
pub(crate) fn is_git_dir(fs: &dyn FsPort, dir: &Path) -> Result<bool, BrotError> {
    Ok(kind(fs, &dir.join("HEAD"))? == Some(FileKind::File)
        && kind(fs, &dir.join("objects"))? == Some(FileKind::Dir)
        && kind(fs, &dir.join("refs"))? == Some(FileKind::Dir))
}

/// `lstat`, with a missing path or a file in place of a directory read as
/// absent.
fn kind(fs: &dyn FsPort, path: &Path) -> Result<Option<FileKind>, BrotError> {
    match fs.lstat(path) {
        Ok(k) => Ok(k),
        Err(e) if is_absent(&e) => Ok(None),
        Err(e) => Err(io_error(path, &e)),
    }
}

fn is_beside_area(name: &[u8]) -> bool {
    name.strip_prefix(b".brot-quarantine-")
        .is_some_and(|d| !d.is_empty() && d.iter().all(u8::is_ascii_digit))
}

/// What the `.git` file of a directory names (design §9.1 step 6d). One
/// classification serves every rule that reads a `.git` file, so the
/// classes cannot drift apart. For a directory `D` whose `.git` is a file
/// (or a symlink) and the git directory `T` that `git rev-parse
/// --absolute-git-dir` names for `D`:
/// - (a) [`GitFile::LinkedWorktree`]: `T` holds `commondir`.
/// - (b) [`GitFile::Submodule`]: `T` lies, at any depth, under a
///   `modules` directory that belongs to a repository, so nested
///   submodules (`modules/a/modules/b`) count too. A `modules` directory
///   belongs to a repository when its parent is named `.git`, is a git
///   directory by structure (`HEAD`, `objects`, `refs`), or is a linked
///   worktree's administrative entry (it holds `commondir`; a submodule
///   checked out in a linked worktree lives in
///   `<common>/worktrees/<wt>/modules/<name>`).
/// - (c) [`GitFile::OwnRepository`]: `T` is a git directory by structure
///   and neither of the above (`git init --separate-git-dir`). This is the
///   only class denied as a primary repository root.
/// - (d) [`GitFile::Unconfirmed`]: `git` cannot name `T`, or `T` is none
///   of the above. Refused, as a linked worktree is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitFile {
    /// `D/.git` is not a file or a symlink.
    NotAGitFile,
    /// (a) A linked worktree, with its administrative git directory.
    LinkedWorktree(PathBuf),
    /// (b) A submodule checkout, with its git directory.
    Submodule(PathBuf),
    /// (c) The work tree of a repository of its own, with its git
    /// directory.
    OwnRepository(PathBuf),
    /// (d) Unconfirmed.
    Unconfirmed,
}

/// Whether a `modules` directory whose parent is `parent` belongs to a
/// repository (class (b) above).
fn owns_modules(fs: &dyn FsPort, parent: &Path) -> Result<bool, BrotError> {
    Ok(parent.file_name().is_some_and(|n| n == ".git")
        || is_git_dir(fs, parent)?
        || kind(fs, &parent.join("commondir"))? == Some(FileKind::File))
}

/// Classify the `.git` file of the directory `dir` ([`GitFile`]).
///
/// # Errors
/// `BROT101` when a path on the way cannot be read.
pub fn classify_git_file(ports: &Ports<'_>, dir: &Path) -> Result<GitFile, BrotError> {
    if !matches!(
        kind(ports.fs, &dir.join(".git"))?,
        Some(FileKind::File | FileKind::Symlink)
    ) {
        return Ok(GitFile::NotAGitFile);
    }
    let Ok(target) = ports.git.git_dir(dir) else {
        return Ok(GitFile::Unconfirmed);
    };
    match ports.fs.lstat(&target.join("commondir")) {
        Ok(None) => {}
        // Present, or unreadable: not proven otherwise.
        Ok(Some(_)) => return Ok(GitFile::LinkedWorktree(target)),
        Err(_) => return Ok(GitFile::Unconfirmed),
    }
    for a in target.ancestors().skip(1) {
        if a.file_name().is_some_and(|n| n == "modules")
            && let Some(parent) = a.parent()
            && owns_modules(ports.fs, parent)?
        {
            return Ok(GitFile::Submodule(target));
        }
    }
    if is_git_dir(ports.fs, &target)? {
        return Ok(GitFile::OwnRepository(target));
    }
    Ok(GitFile::Unconfirmed)
}

/// Whether the directory `dir` is a linked-worktree root for step 6d:
/// class (a), or class (d), so an unconfirmed `.git` file is never let
/// through. A submodule (b) is not one.
///
/// # Errors
/// `BROT101` when `.git` cannot be read.
pub fn is_linked_worktree(ports: &Ports<'_>, dir: &Path) -> Result<bool, BrotError> {
    Ok(matches!(
        classify_git_file(ports, dir)?,
        GitFile::LinkedWorktree(_) | GitFile::Unconfirmed
    ))
}

/// The git directory of a primary work tree whose `.git` is a file
/// (class (c), `git init --separate-git-dir`; coordinator's decision: a
/// primary repository root for step 6d), or `None`.
///
/// # Errors
/// `BROT101` when a path on the way cannot be read.
pub fn separate_git_dir(ports: &Ports<'_>, dir: &Path) -> Result<Option<PathBuf>, BrotError> {
    Ok(match classify_git_file(ports, dir)? {
        GitFile::OwnRepository(t) => Some(t),
        _ => None,
    })
}

/// What the registration type check found at a locator's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDisk {
    /// A `file` or `directory` path that exists and agrees with its type.
    Present,
    /// A `file` or `directory` path that does not exist yet.
    Missing,
    /// Any other type, or a locator with no path: nothing was checked.
    NotAPath,
}

/// The registration type check (design §9.4, from P05): a directory as
/// `file`, a regular file as `directory`, or a linked worktree as
/// `directory` is `BROT201`. A path that does not exist yet passes and is
/// reported as [`OnDisk::Missing`], so the caller may say so; every other
/// type passes as [`OnDisk::NotAPath`]. It reads the file system, so
/// callers run it before their write transaction.
///
/// # Errors
/// `BROT201` for a contradiction; `BROT101` when the path cannot be read.
pub fn check_registration_type(
    loc: &crate::types::Locator,
    ports: &Ports<'_>,
) -> Result<OnDisk, BrotError> {
    if !matches!(loc.type_key, "file" | "directory") {
        return Ok(OnDisk::NotAPath);
    }
    let Some(path) = loc.fields.get("path").map(PathBuf::from) else {
        return Ok(OnDisk::NotAPath);
    };
    let found = kind(ports.fs, &path)?;
    let why = match (loc.type_key, found) {
        ("file", Some(FileKind::Dir)) => "it is a directory; register it as 'directory'",
        ("directory", Some(FileKind::File)) => "it is a regular file; register it as 'file'",
        ("directory", Some(FileKind::Dir)) if is_linked_worktree(ports, &path)? => {
            "it is a linked worktree; register it as 'worktree'"
        }
        (_, None) => return Ok(OnDisk::Missing),
        _ => return Ok(OnDisk::Present),
    };
    Err(BrotError::new(
        ErrorCode::Usage,
        format!(
            "{} cannot be registered as {}: {why}",
            path.display(),
            loc.type_key
        ),
    ))
}

/// A deny list with every entry's forms resolved once, for matching many
/// sources in one run.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    exact: Vec<(PathBuf, bool, Vec<Key>)>,
    prefixes: Vec<(PathBuf, Vec<Key>)>,
    unprotected: Vec<PathBuf>,
    project_config: Option<PathBuf>,
}

impl DenyList {
    /// Build the effective list for one run.
    ///
    /// # Errors
    /// An entry cannot be expanded (`BROT203`); a path of `env` or of
    /// `config.sources` that is not absolute (`BROT000`), because a
    /// built-in entry would be lost.
    pub fn build(env: &CleanEnv, config: &Config) -> Result<Self, BrotError> {
        let required = [&env.home, &env.data_dir, &env.db_dir, &env.db_file];
        // The files this run's configuration load used (review M1, P14).
        let loaded = config.sources.protected();
        if let Some(p) = required
            .into_iter()
            .chain(&env.config_paths)
            .chain(&loaded)
            .find(|p| !p.is_absolute())
        {
            return Err(BrotError::new(
                ErrorCode::Unexpected,
                format!(
                    "the deny list cannot be built: '{}' is not an absolute path",
                    p.display()
                ),
            ));
        }
        let home = &env.home;
        let unprotected = config
            .deny
            .unprotect
            .iter()
            .map(|e| expand(e, home))
            .collect::<Result<Vec<_>, _>>()?;
        let lifted: Vec<PathBuf> = unprotected.iter().map(|p| normalize(p)).collect();
        let mut exact: Vec<PathBuf> = config
            .deny
            .paths
            .iter()
            .map(|e| expand(e, home))
            .collect::<Result<_, _>>()?;
        exact.retain(|p| !lifted.contains(p));
        // Never lifted by `deny.unprotect`.
        let fixed = Self::fixed_exact(env);
        let fixed_exact_count = fixed.len();
        exact.splice(0..0, fixed);

        let mut prefixes: Vec<PathBuf> = SYSTEM_PREFIXES.iter().map(PathBuf::from).collect();
        prefixes.extend(HOME_PREFIXES.iter().map(|p| home.join(p)));
        prefixes.extend([
            env.data_dir.clone(),
            env.backups_dir(),
            env.locks_dir(),
            env.central_area(),
            env.db_dir.join("preserved"),
        ]);
        prefixes.extend(env.config_paths.iter().cloned());
        prefixes.extend(loaded);
        let project_config = config.sources.project_dir().map(normalize);
        for e in &config.deny.prefixes {
            prefixes.push(expand(e, home)?);
        }
        let prefixes = prefixes.into_iter().map(|p| normalize(&p)).collect();
        Ok(Self {
            exact,
            prefixes,
            unprotected,
            project_config,
            fixed_exact_count,
        })
    }

    /// `/`, `$HOME`, and the database file with its `-wal` and `-shm`.
    fn fixed_exact(env: &CleanEnv) -> Vec<PathBuf> {
        let mut out = vec![PathBuf::from("/"), normalize(&env.home)];
        for suffix in ["", "-wal", "-shm"] {
            let mut name = normalize(&env.db_file).into_os_string();
            name.push(suffix);
            out.push(PathBuf::from(name));
        }
        out
    }

    /// Resolve every entry's forms once.
    pub(crate) fn resolve(&self, fs: &dyn FsPort) -> Result<Resolved, BrotError> {
        let mut exact = Vec::with_capacity(self.exact.len());
        for (i, p) in self.exact.iter().enumerate() {
            exact.push((p.clone(), i < self.fixed_exact_count, forms(p, fs)?));
        }
        let prefixes = self
            .prefixes
            .iter()
            .map(|p| Ok((p.clone(), forms(p, fs)?)))
            .collect::<Result<Vec<_>, BrotError>>()?;
        let mut unprotected = Vec::new();
        for p in &self.unprotected {
            unprotected.extend(exact_forms(p, fs)?);
        }
        Ok(Resolved {
            exact,
            prefixes,
            unprotected,
            project_config: self.project_config.clone(),
        })
    }

    /// The entry `path` matches, as walked and as its `realpath`, against
    /// both forms of every entry; `None` when it matches none.
    ///
    /// # Errors
    /// `BROT101` when `realpath` fails for a reason other than not-found.
    pub fn matches(&self, path: &Path, fs: &dyn FsPort) -> Result<Option<Denial>, BrotError> {
        self.resolve(fs)?.matches(path, fs)
    }

    /// Like [`matches`](Self::matches), and when `recursive` is true (`rm -rf`),
    /// also denies an ancestor directory that contains any exact or prefix
    /// deny-list entry (such as `rm -rf ~/.local` containing `~/.local/share/brot`).
    ///
    /// # Errors
    /// `BROT101` when `realpath` fails for a reason other than not-found.
    pub fn matches_target(
        &self,
        path: &Path,
        recursive: bool,
        fs: &dyn FsPort,
    ) -> Result<Option<Denial>, BrotError> {
        self.resolve(fs)?.matches_target(path, recursive, fs)
    }
}

impl Resolved {
    /// Whether `deny.unprotect` names `path` exactly, in either form.
    pub(crate) fn unprotects(&self, path: &Path, fs: &dyn FsPort) -> Result<bool, BrotError> {
        Ok(self.is_unprotected(&exact_forms(path, fs)?))
    }

    /// Exact comparison: lifting a protection never ignores case.
    fn is_unprotected(&self, forms: &[PathBuf]) -> bool {
        forms.iter().any(|f| self.unprotected.contains(f))
    }

    /// Resolve the written form of `path` and (when its parent exists) its
    /// parent-resolved form, caching parent `realpath` calls across a walk.
    pub(crate) fn source_forms(
        path: &Path,
        fs: &dyn FsPort,
        parent_cache: &mut HashMap<PathBuf, Option<PathBuf>>,
    ) -> Result<Vec<PathBuf>, BrotError> {
        let path = normalize(path);
        let mut sources = vec![path.clone()];
        // The source's own realpath: its directory components resolved,
        // the entry itself not followed (coordinator's reading of 6d; a
        // walked symlink that points elsewhere is step 6b's case).
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let resolved_parent = if let Some(cached) = parent_cache.get(parent) {
                cached.clone()
            } else {
                let res = match fs.realpath(parent) {
                    Ok(real) => Some(real),
                    Err(e) if is_absent(&e) => None,
                    Err(e) => return Err(io_error(parent, &e)),
                };
                parent_cache.insert(parent.to_path_buf(), res.clone());
                res
            };
            if let Some(real) = resolved_parent {
                let real = real.join(name);
                if real != path {
                    sources.push(real);
                }
            }
        }
        Ok(sources)
    }

    /// Non-repository deny rules only: `FixedPath`, `ConfiguredPath`,
    /// `ProtectedPrefix`, `ProjectConfig`, and `QuarantineArea`.
    pub(crate) fn matches_non_repo(
        &self,
        path: &Path,
        fs: &dyn FsPort,
        parent_cache: &mut HashMap<PathBuf, Option<PathBuf>>,
    ) -> Result<Option<Denial>, BrotError> {
        for source in Self::source_forms(path, fs, parent_cache)? {
            let k = key(&source);
            if let Some(d) = self.matches_non_repo_one(&k) {
                return Ok(Some(d));
            }
        }
        Ok(None)
    }

    /// [`DenyList::matches`] against the resolved entries (non-repo and repo rules).
    pub(crate) fn matches(
        &self,
        path: &Path,
        fs: &dyn FsPort,
    ) -> Result<Option<Denial>, BrotError> {
        let mut cache = HashMap::new();
        for source in Self::source_forms(path, fs, &mut cache)? {
            if let Some(why) = self.matches_one(&source, fs)? {
                return Ok(Some(why));
            }
        }
        Ok(None)
    }

    /// [`DenyList::matches_target`] against the resolved entries.
    pub(crate) fn matches_target(
        &self,
        path: &Path,
        recursive: bool,
        fs: &dyn FsPort,
    ) -> Result<Option<Denial>, BrotError> {
        if let Some(d) = self.matches(path, fs)? {
            return Ok(Some(d));
        }
        if !recursive {
            return Ok(None);
        }
        let path = normalize(path);
        let mut sources = vec![path.clone()];
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            match fs.realpath(parent) {
                Ok(real) => {
                    let real = real.join(name);
                    if real != path {
                        sources.push(real);
                    }
                }
                Err(e) if is_absent(&e) => {}
                Err(e) => return Err(io_error(parent, &e)),
            }
        }
        for source in &sources {
            let k = key(source);
            if k.is_empty() {
                continue;
            }
            for (entry, is_fixed, forms) in &self.exact {
                if forms.iter().any(|f| f.starts_with(&k)) {
                    let kind = if *is_fixed {
                        DenialKind::FixedPath(entry.clone())
                    } else {
                        DenialKind::ConfiguredPath(entry.clone())
                    };
                    return Ok(Some(Denial::new(
                        kind,
                        format!("contains the protected path {}", entry.display()),
                    )));
                }
            }
            for (entry, forms) in &self.prefixes {
                if forms.iter().any(|f| f.starts_with(&k)) {
                    let kind = if self.project_config.as_ref() == Some(entry) {
                        DenialKind::ProjectConfig(entry.clone())
                    } else {
                        DenialKind::ProtectedPrefix(entry.clone())
                    };
                    return Ok(Some(Denial::new(
                        kind,
                        format!("contains the protected path {}", entry.display()),
                    )));
                }
            }
        }
        Ok(None)
    }

    fn matches_non_repo_one(&self, k: &Key) -> Option<Denial> {
        for (entry, is_fixed, forms) in &self.exact {
            if forms.contains(k) {
                let kind = if *is_fixed {
                    DenialKind::FixedPath(entry.clone())
                } else {
                    DenialKind::ConfiguredPath(entry.clone())
                };
                return Some(Denial::new(
                    kind,
                    format!("the deny entry {}", entry.display()),
                ));
            }
        }
        for (entry, forms) in &self.prefixes {
            if forms.iter().any(|f| k.starts_with(f)) {
                if self.project_config.as_ref() == Some(entry) {
                    return Some(Denial::new(
                        DenialKind::ProjectConfig(entry.clone()),
                        format!(
                            "{} is the .brot/ directory of this run's project config",
                            entry.display()
                        ),
                    ));
                }
                return Some(Denial::new(
                    DenialKind::ProtectedPrefix(entry.clone()),
                    format!(
                        "the deny prefix {} and everything under it",
                        entry.display()
                    ),
                ));
            }
        }
        if k.iter().any(|c| is_beside_area(c)) {
            return Some(Denial::new(
                DenialKind::QuarantineArea,
                "a .brot-quarantine-<uid> area".to_owned(),
            ));
        }
        None
    }

    fn matches_one(&self, source: &Path, fs: &dyn FsPort) -> Result<Option<Denial>, BrotError> {
        let k = key(source);
        if let Some(d) = self.matches_non_repo_one(&k) {
            return Ok(Some(d));
        }
        self.matches_repo_rule(source, fs)
    }

    /// Repository-root and `.git`-directory rules checked on `source`.
    fn matches_repo_rule(
        &self,
        source: &Path,
        fs: &dyn FsPort,
    ) -> Result<Option<Denial>, BrotError> {
        for ancestor in source.ancestors() {
            let named_git = ancestor
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().eq_ignore_ascii_case(b".git"));
            if !named_git
                || kind(fs, ancestor)? != Some(FileKind::Dir)
                || !is_git_dir(fs, ancestor)?
            {
                continue;
            }
            let repo = ancestor.parent().unwrap_or(ancestor);
            if !self.is_unprotected(&exact_forms(repo, fs)?) {
                return Ok(Some(Denial::new(
                    DenialKind::RepositoryMetadata(repo.to_path_buf()),
                    format!("the git directory of the repository {}", repo.display()),
                )));
            }
        }
        // Only a source that is itself a directory: `lstat(<link>/.git)`
        // would resolve through a symlink source, which is matched where it
        // lies, never where it points.
        if kind(fs, source)? != Some(FileKind::Dir) {
            return Ok(None);
        }
        let dot_git = source.join(".git");
        if kind(fs, &dot_git)? == Some(FileKind::Dir)
            && is_git_dir(fs, &dot_git)?
            && !self.is_unprotected(&exact_forms(source, fs)?)
        {
            return Ok(Some(Denial::new(
                DenialKind::PrimaryRepository(source.to_path_buf()),
                "a primary repository root".to_owned(),
            )));
        }
        // A bare repository (coordinator's decision): a git directory by
        // structure is a repository root too. Inside or at a `.git`
        // directory the rule above governs, with its own unprotect.
        // The skip is taken only where the `.git` rule above ran (same
        // name test, a git directory by structure) and found its repository
        // unprotected.
        let mut in_dot_git = false;
        for a in source.ancestors() {
            if a.file_name()
                .is_some_and(|n| n.as_encoded_bytes().eq_ignore_ascii_case(b".git"))
                && kind(fs, a)? == Some(FileKind::Dir)
                && is_git_dir(fs, a)?
            {
                in_dot_git = true;
            }
        }
        if !in_dot_git && is_git_dir(fs, source)? && !self.is_unprotected(&exact_forms(source, fs)?)
        {
            return Ok(Some(Denial::new(
                DenialKind::BareRepository(source.to_path_buf()),
                "a bare repository".to_owned(),
            )));
        }
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fakes::{FakeFs, FakeGit, FakeRepo};

    const HOME: &str = "/Users/s";

    pub(crate) fn env() -> CleanEnv {
        CleanEnv {
            db_dir: PathBuf::from("/Users/s/.local/share/brot"),
            db_file: PathBuf::from("/Users/s/.local/share/brot/brot.db"),
            uid: 501,
            home: PathBuf::from(HOME),
            data_dir: PathBuf::from("/Users/s/.local/share/brot"),
            config_paths: vec![
                PathBuf::from("/Users/s/.config/brot"),
                PathBuf::from("/etc/xdg/brot/brot_config.toml"),
                PathBuf::from("/Users/s/alt-config.toml"),
                // The project config directory this run loaded.
                PathBuf::from("/Users/s/loaded/.brot"),
            ],
        }
    }

    fn config(paths: &[&str], prefixes: &[&str], unprotect: &[&str]) -> Config {
        let mut c = Config::default();
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        c.deny.paths = v(paths);
        c.deny.prefixes = v(prefixes);
        c.deny.unprotect = v(unprotect);
        c
    }

    fn denied(list: &DenyList, fs: &FakeFs, p: &str) -> bool {
        list.matches(Path::new(p), fs).unwrap().is_some()
    }

    /// P05-TS03: every built-in entry refuses, by exact path or prefix.
    #[test]
    fn ts03_built_in_entries_refuse() {
        let fs = FakeFs::new();
        fs.dir("/Users/s/tmp/job");
        let list = DenyList::build(&env(), &Config::default()).unwrap();
        for p in [
            "/",
            HOME,
            "/Users/s/.local/share/brot",
            "/Users/s/.local/share/brot/brot.db",
            "/Users/s/.local/share/brot/brot.db-wal",
            "/Users/s/.local/share/brot/brot.db-shm",
            "/Users/s/.local/share/brot/quarantine",
            "/Users/s/.local/share/brot/quarantine/m/9/1/item/job",
            "/Users/s/.local/share/brot/locks/obj_1.lock",
            "/Users/s/.local/share/brot/backups/x",
            "/Users/s/.config/brot",
            "/Users/s/.config/brot/brot_config.toml",
            "/etc/xdg/brot/brot_config.toml",
            "/Users/s/alt-config.toml",
            "/Users/s/loaded/.brot",
            "/Users/s/loaded/.brot/brot_config.toml",
            "/Users/s/LOADED/.Brot/x",
            "/Users/s/tmp/.brot-quarantine-501",
            "/Volumes/x/.brot-quarantine-0/m/1/2/item/f",
            "/System",
            "/usr/local/bin/x",
            "/bin",
            "/sbin/mount",
            "/etc/hosts",
            "/Library/Preferences",
            "/Users/s/.ssh",
            "/Users/s/.ssh/id_ed25519",
            "/Users/s/.gnupg/x",
            "/USR/local",
        ] {
            assert!(denied(&list, &fs, p), "{p}");
        }
        for p in [
            "/Users/s/tmp/job",
            "/Users/s/tmp/job/out.csv",
            "/Users/s/.brot-quarantine-x",
            "/Users/s/.brotx",
            // A `.brot` directory this run did not load is an ordinary
            // directory (owner decision 2026-11-15, P14).
            "/Users/s/proj/.brot",
            "/Users/s/proj/.brot/brot_config.toml",
            "/Users/s/.local/share/brot.db",
            "/Users/s/etc",
        ] {
            assert!(!denied(&list, &fs, p), "{p}");
        }
    }

    /// P05-TS03: configured entries from every layer add; a bad entry is
    /// `BROT203`.
    #[test]
    fn ts03_configured_entries_add_and_bad_ones_are_config_errors() {
        let fs = FakeFs::new();
        let list = DenyList::build(
            &env(),
            &config(&["~/keep.txt", "/srv/one"], &["$HOME/archive"], &[]),
        )
        .unwrap();
        assert!(denied(&list, &fs, "/Users/s/keep.txt"));
        assert!(!denied(&list, &fs, "/Users/s/keep.txt/x"));
        assert!(denied(&list, &fs, "/srv/one"));
        assert!(denied(&list, &fs, "/Users/s/archive/2024"));
        for bad in ["relative/x", "~other/x", "$HOMEX"] {
            let e = DenyList::build(&env(), &config(&[bad], &[], &[])).unwrap_err();
            assert_eq!(e.code, ErrorCode::ConfigInvalid, "{bad}");
        }
    }

    /// A `CleanEnv` with a path that is not absolute would lose a
    /// built-in entry, so the list is not built.
    #[test]
    fn ts03_an_incomplete_environment_refuses() {
        for f in [
            |e: &mut CleanEnv| e.home = PathBuf::new(),
            |e: &mut CleanEnv| e.data_dir = PathBuf::from("rel"),
            |e: &mut CleanEnv| e.db_file = PathBuf::new(),
            |e: &mut CleanEnv| e.config_paths.push(PathBuf::from("x")),
        ] {
            let mut e = env();
            f(&mut e);
            assert!(DenyList::build(&e, &Config::default()).is_err());
        }
    }

    /// The repository-root rule never resolves through a symlink source.
    #[test]
    fn ts03_a_symlink_to_a_checkout_is_not_a_repository_root() {
        let fs = FakeFs::new();
        fs.file("/Users/s/c/app/.git/HEAD")
            .dir("/Users/s/c/app/.git/objects")
            .dir("/Users/s/c/app/.git/refs")
            .dir("/Users/s/tmp")
            .symlink("/Users/s/tmp/app-link", "/Users/s/c/app");
        let list = DenyList::build(&env(), &Config::default()).unwrap();
        assert!(!denied(&list, &fs, "/Users/s/tmp/app-link"));
        assert!(denied(&list, &fs, "/Users/s/c/app"));
    }

    /// P05-TS03: both forms of an entry match: a symlinked `/etc`, a
    /// symlinked `~/.ssh`, and a `deny.paths` entry whose final component
    /// is a symlink.
    #[test]
    fn ts03_entries_match_in_written_and_resolved_form() {
        let fs = FakeFs::new();
        fs.dir("/private/etc")
            .symlink("/etc", "/private/etc")
            .dir("/Volumes/keys/ssh")
            .dir(HOME)
            .symlink("/Users/s/.ssh", "/Volumes/keys/ssh")
            .dir("/data/real")
            .symlink("/Users/s/link", "/data/real");
        let list = DenyList::build(&env(), &config(&["~/link"], &[], &[])).unwrap();
        assert!(denied(&list, &fs, "/private/etc/hosts"));
        assert!(denied(&list, &fs, "/Volumes/keys/ssh/id"));
        assert!(denied(&list, &fs, "/data/real"));
        assert!(!denied(&list, &fs, "/data/real/inside"));
        // A source whose directory components resolve under an entry is
        // denied; a symlink source is matched where it lies, not where it
        // points (that is step 6b's escaping-symlink case).
        fs.dir("/Users/s/tmp")
            .symlink("/Users/s/tmp/etclink", "/private/etc")
            .file("/private/etc/hosts")
            .symlink("/Users/s/tmp/hosts", "/etc/hosts");
        assert!(denied(&list, &fs, "/Users/s/tmp/etclink/hosts"));
        assert!(!denied(&list, &fs, "/Users/s/tmp/hosts"));
        assert!(!denied(&list, &fs, "/Users/s/tmp/etclink"));
    }

    /// P05-TS03: a primary repository root and every path in its git
    /// directory, including `<repo>/.git` itself; a linked worktree, whose
    /// `.git` is a file, is not a repository root; an empty or incomplete
    /// `.git` directory without git structure (`HEAD`, `objects/`, `refs/`)
    /// is not a repository root either.
    #[test]
    fn ts03_primary_repositories_and_their_git_directories() {
        let fs = FakeFs::new();
        fs.file("/Users/s/c/app/.git/HEAD")
            .dir("/Users/s/c/app/.git/objects")
            .dir("/Users/s/c/app/.git/refs")
            .file("/Users/s/c/app/README")
            .dir("/Users/s/c/wt")
            .file("/Users/s/c/wt/.git")
            .dir("/Users/s/c/empty-marker/.git")
            .file("/Users/s/c/partial-marker/.git/HEAD")
            .dir("/Users/s/c/partial-marker/.git/objects");
        let list = DenyList::build(&env(), &Config::default()).unwrap();
        for p in [
            "/Users/s/c/app",
            "/Users/s/c/app/.git",
            "/Users/s/c/app/.git/objects",
            "/Users/s/c/app/.git/HEAD",
        ] {
            assert!(denied(&list, &fs, p), "{p}");
        }
        assert!(!denied(&list, &fs, "/Users/s/c/app/README"));
        assert!(!denied(&list, &fs, "/Users/s/c/wt"));
        assert!(!denied(&list, &fs, "/Users/s/c/wt/.git"));
        for p in [
            "/Users/s/c/empty-marker",
            "/Users/s/c/empty-marker/.git",
            "/Users/s/c/partial-marker",
            "/Users/s/c/partial-marker/.git",
            "/Users/s/c/partial-marker/.git/HEAD",
        ] {
            assert!(!denied(&list, &fs, p), "{p}");
        }
    }

    /// P05-TS03: `deny.unprotect` removes one exact entry; unprotecting a
    /// primary repository root also unprotects its git directory; it never
    /// lifts a prefix, `/`, `$HOME` or the database.
    #[test]
    fn ts03_unprotect_lifts_one_exact_entry_and_a_repository() {
        let fs = FakeFs::new();
        fs.file("/Users/s/c/old-clone/.git/HEAD")
            .dir("/Users/s/c/old-clone/.git/objects")
            .dir("/Users/s/c/old-clone/.git/refs")
            .file("/Users/s/c/other/.git/HEAD")
            .dir("/Users/s/c/other/.git/objects")
            .dir("/Users/s/c/other/.git/refs");
        let list = DenyList::build(
            &env(),
            &config(
                &["/srv/a", "/srv/b"],
                &[],
                &[
                    "/srv/a",
                    "/Users/s/c/old-clone",
                    "/",
                    "~",
                    "/usr",
                    "/Users/s/.local/share/brot/brot.db",
                ],
            ),
        )
        .unwrap();
        assert!(!denied(&list, &fs, "/srv/a"));
        assert!(denied(&list, &fs, "/srv/b"));
        assert!(!denied(&list, &fs, "/Users/s/c/old-clone"));
        assert!(!denied(&list, &fs, "/Users/s/c/old-clone/.git/refs"));
        assert!(denied(&list, &fs, "/Users/s/c/other"));
        for p in ["/", HOME, "/usr/bin", "/Users/s/.local/share/brot/brot.db"] {
            assert!(denied(&list, &fs, p), "{p}");
        }
    }

    /// P05-TS03: a linked worktree is a directory whose `.git` file names a
    /// git directory with `commondir`; a submodule's has none.
    #[test]
    fn ts03_linked_worktree_detection() {
        let fs = FakeFs::new();
        let git_dir = |d: &str| {
            fs.file(format!("{d}/HEAD"))
                .dir(format!("{d}/objects"))
                .dir(format!("{d}/refs"));
        };
        git_dir("/r/.git");
        // (a) a linked worktree's administrative entry.
        fs.write("/r/.git/worktrees/wt/HEAD", b"ref")
            .file("/r/.git/worktrees/wt/commondir")
            .dir("/r/.git/worktrees/wt/refs");
        // (b) submodules: of the primary checkout, nested, and checked out
        // in the linked worktree (its entry owns `modules/`), nested too.
        git_dir("/r/.git/modules/sub");
        git_dir("/r/.git/modules/sub/modules/inner");
        git_dir("/r/.git/worktrees/wt/modules/lib");
        git_dir("/r/.git/worktrees/wt/modules/lib/modules/deep");
        // (a) again: a linked worktree of the submodule's repository. Its
        // git directory holds `commondir` and lies under `modules/`; the
        // `commondir` test comes first, so it stays a linked worktree
        // (review pass 4; checked by hand with real git).
        fs.write("/r/.git/modules/sub/worktrees/swt/HEAD", b"ref")
            .file("/r/.git/modules/sub/worktrees/swt/commondir")
            .dir("/r/.git/modules/sub/worktrees/swt/refs");
        // (c) a repository of its own (`--separate-git-dir`).
        git_dir("/data/sep");
        // (d) a target that is none of these.
        fs.dir("/odd/target");
        for d in [
            "/r/sub",
            "/r/sub/inner",
            "/wt",
            "/wt/lib",
            "/wt/lib/deep",
            "/sep",
            "/odd",
            "/broken",
            "/swt",
        ] {
            fs.dir(d).file(format!("{d}/.git"));
        }
        fs.dir("/plain");
        let git = FakeGit::new();
        // The innermost first: FakeGit answers from the first repository
        // whose work tree holds the path.
        for (common, wt) in [
            (
                "/r/.git/worktrees/wt/modules/lib/modules/deep",
                "/wt/lib/deep",
            ),
            ("/r/.git/worktrees/wt/modules/lib", "/wt/lib"),
            ("/r/.git/modules/sub/modules/inner", "/r/sub/inner"),
            ("/data/sep", "/sep"),
            ("/odd/target", "/odd"),
        ] {
            git.repo(FakeRepo {
                common_dir: PathBuf::from(common),
                worktrees: vec![PathBuf::from(wt)],
                ..FakeRepo::default()
            });
        }
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/r/.git/modules/sub"),
            worktrees: vec![PathBuf::from("/r/sub"), PathBuf::from("/swt")],
            ..FakeRepo::default()
        });
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/r/.git"),
            worktrees: vec![PathBuf::from("/r"), PathBuf::from("/wt")],
            ..FakeRepo::default()
        });
        let ports = Ports { fs: &fs, git: &git };
        let class = |d: &str| classify_git_file(&ports, Path::new(d)).unwrap();
        assert_eq!(
            class("/wt"),
            GitFile::LinkedWorktree(PathBuf::from("/r/.git/worktrees/wt"))
        );
        assert_eq!(
            class("/swt"),
            GitFile::LinkedWorktree(PathBuf::from("/r/.git/modules/sub/worktrees/swt"))
        );
        for (d, target) in [
            ("/r/sub", "/r/.git/modules/sub"),
            ("/r/sub/inner", "/r/.git/modules/sub/modules/inner"),
            ("/wt/lib", "/r/.git/worktrees/wt/modules/lib"),
            (
                "/wt/lib/deep",
                "/r/.git/worktrees/wt/modules/lib/modules/deep",
            ),
        ] {
            assert_eq!(class(d), GitFile::Submodule(PathBuf::from(target)), "{d}");
        }
        assert_eq!(
            class("/sep"),
            GitFile::OwnRepository(PathBuf::from("/data/sep"))
        );
        assert_eq!(class("/odd"), GitFile::Unconfirmed);
        assert_eq!(class("/broken"), GitFile::Unconfirmed);
        assert_eq!(class("/plain"), GitFile::NotAGitFile);
        assert_eq!(class("/r"), GitFile::NotAGitFile);
        // The derived answers.
        assert!(is_linked_worktree(&ports, Path::new("/wt")).unwrap());
        assert!(is_linked_worktree(&ports, Path::new("/broken")).unwrap());
        assert!(!is_linked_worktree(&ports, Path::new("/wt/lib")).unwrap());
        assert_eq!(
            separate_git_dir(&ports, Path::new("/wt/lib")).unwrap(),
            None
        );
        assert_eq!(
            separate_git_dir(&ports, Path::new("/sep")).unwrap(),
            Some(PathBuf::from("/data/sep"))
        );
    }
}
