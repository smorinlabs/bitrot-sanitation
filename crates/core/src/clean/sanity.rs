//! Stage 6, the sanity pass (design §9.1 steps 6a–6d). Lane A.
//!
//! For each root of the plan, in order:
//! - 6a: open the parent and walk the root ([`walk`]), or, for a root the
//!   plan requires to be absent, check that nothing is there;
//! - 6c: the walk refuses a mount point, another device or another mount;
//! - 6d: the root and every walked entry against the deny list, and every
//!   linked-worktree root in the tree (the root itself only in a worktree
//!   plan for it);
//! - 6b: every symlink of a recursive root whose target lies outside the
//!   root is collected as one `BROT506:escaping-symlink` refusal.
//!
//! Only the roots are deletion sources. The quarantine destinations and
//! the git footprint are not checked here (design §9.1 stage 6).

use std::path::{Path, PathBuf};

use super::deny::{Denial, DenyList, Resolved, is_linked_worktree, normalize, separate_git_dir};
use super::model::{CleanPlan, Effect, Refusal, RefusalKey, Root, WalkManifest};
use super::walk::{MountTable, walk};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{FileKind, FsAtPort, OpenDir};
use crate::types::CheckPorts;

/// What steps 6a–6d found for one plan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SanityReport {
    /// Each root with its walk manifest; `None` for a root the plan
    /// requires to be absent (step 6a found nothing there).
    pub manifests: Vec<(PathBuf, Option<WalkManifest>)>,
    /// The overridable refusals found (`BROT506:escaping-symlink`),
    /// collected for stage 7.
    pub refusals: Vec<Refusal>,
}

fn io(path: &Path, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display()))
}

fn denied(path: &Path, why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::DenyList,
        format!(
            "{}: protected by the deny list ({why}); no override clears it",
            path.display()
        ),
    )
}

/// [`denied`] for a deny-list match; the loaded project config's `.brot/`
/// also names the way out (P14 loose end 1).
fn denial(path: &Path, d: &Denial) -> BrotError {
    let e = denied(path, &d.why);
    if d.project_config {
        e.with_hint(
            "run it from outside this project directory (its .brot/ is this run's project config)",
        )
    } else {
        e
    }
}

/// Run steps 6a to 6d over every root of `plan`.
///
/// # Errors
/// `BROT505` (deny list, mount point, unreadable mount table, nested
/// linked worktree, brot-owned path); `BROT509` when a root the plan
/// requires to be absent exists; `BROT101` for I/O.
pub fn run(
    plan: &CleanPlan,
    ports: &CheckPorts<'_>,
    deny: &DenyList,
) -> Result<SanityReport, BrotError> {
    let fs = ports.local.fs;
    let resolved = deny.resolve(fs)?;
    let mounts = MountTable::read(ports.mounts);
    let worktree_roots: Vec<&Path> = plan
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::GitWorktreeRemove { path, .. } => Some(path.as_path()),
            _ => None,
        })
        .collect();
    let mut report = SanityReport::default();
    let mut escaping = Vec::new();
    for root in &plan.roots {
        if let Some(d) = resolved.matches(&root.path, fs)? {
            return Err(denial(&root.path, &d));
        }
        let manifest = expand(root, ports, &mounts)?;
        if let Some(m) = &manifest {
            check_entries(root, m, ports, &resolved, &worktree_roots)?;
            escaping.extend(escaping_links(root, m, ports)?);
        }
        report.manifests.push((root.path.clone(), manifest));
    }
    if !escaping.is_empty() {
        let mut r = Refusal::new(
            RefusalKey::EscapingSymlink,
            format!(
                "{} symlink(s) point outside the root; the links are removed, never their targets",
                escaping.len()
            ),
        );
        r.evidence = escaping;
        report.refusals.push(r);
    }
    Ok(report)
}

/// Step 6a for one root.
fn expand(
    root: &Root,
    ports: &CheckPorts<'_>,
    mounts: &MountTable,
) -> Result<Option<WalkManifest>, BrotError> {
    let parent_path = root.path.parent().ok_or_else(|| {
        BrotError::new(
            ErrorCode::DenyList,
            format!("{}: a root without a parent", root.path.display()),
        )
    })?;
    if root.must_be_absent {
        prove_absent(ports.at, &root.path)?;
        return Ok(None);
    }
    let parent = OpenDir::open(ports.at, parent_path).map_err(|e| io(parent_path, &e))?;
    walk(ports.at, &parent, &root.path, mounts).map(Some)
}

/// Prove that nothing is at the absolute path `path` (step 6a for a root
/// the plan requires to be absent, and its step-10b repeat). The deepest
/// existing ancestor is opened, climbing only past ancestors that are
/// `NotFound`, and the next component must then be absent by `fstatat`
/// (no symlink followed). So a missing parent or grandparent proves the
/// root absent, while every other error (permission denied, a file where a
/// directory should be, a symlink loop, a dangling symlink component) is
/// an error: absence is proven, never assumed.
///
/// # Errors
/// `BROT509` when something is at `path`, or at the first missing-looking
/// component; `BROT101` for any other I/O error.
pub fn prove_absent(at: &dyn FsAtPort, path: &Path) -> Result<(), BrotError> {
    let present = |p: &Path| {
        BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "{}: the plan requires {} to be absent, and {} exists",
                path.display(),
                path.display(),
                p.display()
            ),
        )
    };
    let mut child = path;
    loop {
        let Some(dir) = child.parent() else {
            return Err(present(child));
        };
        match OpenDir::open(at, dir) {
            Ok(open) => {
                let name = child.file_name().unwrap_or_default();
                return match at.stat_at(open.id(), name).map_err(|e| io(child, &e))? {
                    None => Ok(()),
                    Some(_) => Err(present(child)),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => child = dir,
            Err(e) => return Err(io(dir, &e)),
        }
    }
}

/// Step 6d for every entry below the root, and the linked-worktree rule.
fn check_entries(
    root: &Root,
    manifest: &WalkManifest,
    ports: &CheckPorts<'_>,
    resolved: &Resolved,
    worktree_roots: &[&Path],
) -> Result<(), BrotError> {
    let fs = ports.local.fs;
    for e in manifest
        .entries
        .iter()
        .filter(|e| !e.rel.as_os_str().is_empty())
    {
        let path = root.path.join(&e.rel);
        if let Some(d) = resolved.matches(&path, fs)? {
            return Err(denial(&path, &d));
        }
    }
    for e in &manifest.entries {
        let is_git_file = e.rel.file_name().is_some_and(|n| n == ".git")
            && matches!(e.stat.kind, FileKind::File | FileKind::Symlink);
        if !is_git_file {
            continue;
        }
        let rel_dir = e.rel.parent().unwrap_or(Path::new(""));
        let dir = root.path.join(rel_dir);
        let is_root = rel_dir.as_os_str().is_empty();
        if is_root && worktree_roots.contains(&root.path.as_path()) {
            continue;
        }
        if is_linked_worktree(&ports.local, &dir)? {
            let what = if is_root {
                "it is a linked worktree; a linked worktree is cleaned only as a worktree object"
            } else {
                "a linked worktree lies inside it; clean that worktree first"
            };
            return Err(BrotError::new(
                ErrorCode::DenyList,
                format!(
                    "{}: {what} ({}); no override clears it",
                    root.path.display(),
                    dir.display()
                ),
            ));
        }
        if let Some(git_dir) = separate_git_dir(&ports.local, &dir)?
            && !resolved.unprotects(&dir, fs)?
        {
            return Err(denied(
                &dir,
                &format!(
                    "a primary repository root, with its git directory at {}",
                    git_dir.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Step 6b: the symlinks of a recursive root whose targets lie outside it.
fn escaping_links(
    root: &Root,
    manifest: &WalkManifest,
    ports: &CheckPorts<'_>,
) -> Result<Vec<String>, BrotError> {
    if manifest.root().map(|r| r.stat.kind) != Some(FileKind::Dir) {
        return Ok(Vec::new());
    }
    let fs = ports.local.fs;
    // "Inside the root's tree" is decided exactly, because "inside" lets
    // a link through: by exact path, or by the resolved target's identity
    // against the walk (a directory, or a file with one link, so the
    // identity names that very entry). Case is never ignored here.
    let mut inside = vec![root.path.clone()];
    if let Ok(real) = fs.realpath(&root.path) {
        inside.push(real);
    }
    let ids: std::collections::BTreeSet<(u64, u64)> = manifest
        .entries
        .iter()
        .filter(|e| e.stat.kind == FileKind::Dir || e.stat.nlink == 1)
        .map(|e| (e.stat.id.dev, e.stat.id.ino))
        .collect();
    let under = |p: &Path| inside.iter().any(|i| p.starts_with(i));
    let mut out = Vec::new();
    for e in &manifest.entries {
        let Some(target) = &e.link_target else {
            continue;
        };
        let link = root.path.join(&e.rel);
        let within = match fs.realpath(&link) {
            Ok(r) => {
                under(&r)
                    || matches!(fs.file_id(&r), Ok(Some(id)) if ids.contains(&(id.dev, id.ino)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => under(&normalize(
                &link.parent().unwrap_or(&root.path).join(target),
            )),
            // A target that cannot be told is treated as escaping.
            Err(_) => false,
        };
        if !within {
            out.push(format!(
                "{} -> {}",
                link.display(),
                Path::new(target).display()
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::CleanEnv;
    use crate::config::Config;
    use crate::fakes::FakeGitRun;
    use crate::fakes::{FakeForgeEffects, FakeFs, FakeGit, FakeRepo};
    use crate::ports::Ports;

    struct World {
        fs: FakeFs,
        git: FakeGit,
        run: FakeGitRun,
        forge: FakeForgeEffects,
        env: CleanEnv,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/Users/s/tmp").dir("/Users/s/.local/share/brot");
            Self {
                fs,
                git: FakeGit::new(),
                run: FakeGitRun::new(),
                forge: FakeForgeEffects::new(),
                env: crate::clean::deny::tests::env(),
            }
        }

        fn ports(&self) -> CheckPorts<'_> {
            CheckPorts {
                local: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                at: &self.fs,
                mounts: &self.fs,
                git: &self.run,
                forge: &self.forge,
                check_pr_merge: crate::config::CheckPrMerge::Auto,
                delete_mode: None,
                env: &self.env,
            }
        }

        fn run_with(&self, plan: &CleanPlan, config: &Config) -> Result<SanityReport, BrotError> {
            let deny = DenyList::build(&self.env, config).unwrap();
            run(plan, &self.ports(), &deny)
        }

        fn fs_realpath_kind(&self, p: &str) -> Option<std::io::ErrorKind> {
            use crate::ports::FsPort;
            self.fs.realpath(Path::new(p)).err().map(|e| e.kind())
        }

        fn run(&self, plan: &CleanPlan) -> Result<SanityReport, BrotError> {
            self.run_with(plan, &Config::default())
        }
    }

    fn plan(roots: &[&str]) -> CleanPlan {
        CleanPlan {
            effects: roots
                .iter()
                .map(|r| Effect::Quarantine {
                    root: PathBuf::from(r),
                })
                .collect(),
            roots: roots
                .iter()
                .map(|r| Root {
                    path: PathBuf::from(r),
                    must_be_absent: false,
                })
                .collect(),
            ..CleanPlan::default()
        }
    }

    fn worktree_plan(path: &str) -> CleanPlan {
        CleanPlan {
            effects: vec![Effect::GitWorktreeRemove {
                common_dir: PathBuf::from("/Users/s/c/app/.git"),
                path: PathBuf::from(path),
                force: false,
                stale_entry: false,
            }],
            roots: vec![Root {
                path: PathBuf::from(path),
                must_be_absent: false,
            }],
            ..CleanPlan::default()
        }
    }

    fn code(r: Result<SanityReport, BrotError>) -> ErrorCode {
        r.unwrap_err().code
    }

    /// P05-TS03 / TS13: step 6a records one manifest per root, in order,
    /// and `None` for a root that must be absent.
    #[test]
    fn ts03_manifests_follow_the_roots() {
        let w = World::new();
        w.fs.write("/Users/s/tmp/a/f", b"x").dir("/Users/s/tmp/b");
        let mut p = plan(&["/Users/s/tmp/a", "/Users/s/tmp/b"]);
        p.roots.push(Root {
            path: PathBuf::from("/Users/s/tmp/gone"),
            must_be_absent: true,
        });
        let r = w.run(&p).unwrap();
        let roots: Vec<_> = r.manifests.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(
            roots,
            ["/Users/s/tmp/a", "/Users/s/tmp/b", "/Users/s/tmp/gone"].map(PathBuf::from)
        );
        assert_eq!(r.manifests[0].1.as_ref().unwrap().entries.len(), 2);
        assert!(r.manifests[2].1.is_none());
        assert!(r.refusals.is_empty());
        // A root that must be absent but exists is a change: BROT509.
        w.fs.dir("/Users/s/tmp/gone");
        assert_eq!(code(w.run(&p)), ErrorCode::TargetChanged);
    }

    fn absent_plan(path: &str) -> CleanPlan {
        CleanPlan {
            roots: vec![Root {
                path: PathBuf::from(path),
                must_be_absent: true,
            }],
            ..CleanPlan::default()
        }
    }

    /// Review finding 1: a root that must be absent is absent when its
    /// parent or grandparent is missing; an unreadable parent, a file in
    /// place of the parent, and a present root still refuse.
    #[test]
    fn a_missing_ancestor_proves_a_root_absent() {
        let w = World::new();
        for p in [
            "/Users/s/tmp/gone",
            "/Users/s/tmp/batch/wt",
            "/Users/s/tmp/a/batch/wt",
        ] {
            let r = w.run(&absent_plan(p)).unwrap();
            assert_eq!(r.manifests, vec![(PathBuf::from(p), None)], "{p}");
        }
        w.fs.dir("/Users/s/tmp/locked")
            .unsearchable("/Users/s/tmp/locked");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/locked/wt"))),
            ErrorCode::Io
        );
        w.fs.file("/Users/s/tmp/plain");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/plain/wt"))),
            ErrorCode::Io
        );
        w.fs.dir("/Users/s/tmp/here/wt");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/here/wt"))),
            ErrorCode::TargetChanged
        );
        // A dangling symlink in place of the parent is not proof.
        w.fs.symlink("/Users/s/tmp/dangling", "/nowhere");
        assert!(w.run(&absent_plan("/Users/s/tmp/dangling/wt")).is_err());
    }

    /// P05-TS03: an escaping symlink is collected as `BROT506`; a link to
    /// a denied area is the same overridable refusal, not `BROT505`.
    #[test]
    fn ts03_escaping_symlinks_are_collected() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job/in")
            .file("/Users/s/tmp/job/in/f")
            .file("/Users/s/tmp/other")
            .dir("/usr/bin")
            .file("/usr/bin/python3")
            .symlink("/Users/s/tmp/job/ok", "in/f")
            .symlink("/Users/s/tmp/job/out", "../other")
            .symlink("/Users/s/tmp/job/py", "/usr/bin/python3")
            .symlink("/Users/s/tmp/job/dangling-in", "in/missing")
            .symlink("/Users/s/tmp/job/dangling-out", "/nowhere");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert_eq!(r.refusals.len(), 1);
        let refusal = &r.refusals[0];
        assert_eq!(refusal.key, RefusalKey::EscapingSymlink);
        let ev = refusal.evidence.join("\n");
        for name in ["out", "py", "dangling-out"] {
            assert!(ev.contains(&format!("/job/{name} ->")), "{name}: {ev}");
        }
        for name in ["/job/ok ", "dangling-in"] {
            assert!(!ev.contains(name), "{name}: {ev}");
        }
        // A symlink root is not recursive: nothing is collected.
        w.fs.symlink("/Users/s/tmp/link", "/usr/bin/python3");
        assert!(
            w.run(&plan(&["/Users/s/tmp/link"]))
                .unwrap()
                .refusals
                .is_empty()
        );
    }

    /// Review N4: "inside the tree" is exact. On a case-sensitive volume a
    /// link to `../JOB/secret` escapes `job/`; on a case-insensitive one
    /// the same spelling resolves into the tree and does not.
    #[test]
    fn n4_escaping_is_decided_exactly() {
        let w = World::new();
        w.fs.write("/Users/s/tmp/job/secret", b"s")
            .write("/Users/s/tmp/JOB/secret", b"other")
            .symlink("/Users/s/tmp/job/l", "../JOB/secret")
            .symlink("/Users/s/tmp/job/gone", "../JOB/missing");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        let ev = r.refusals[0].evidence.join("\n");
        assert!(ev.contains("/job/l ->"), "{ev}");
        assert!(ev.contains("/job/gone ->"), "{ev}");

        let mut w = World::new();
        w.fs = FakeFs::case_insensitive();
        w.fs.dir("/Users/s/.local/share/brot")
            .write("/Users/s/tmp/job/secret", b"s")
            .symlink("/Users/s/tmp/job/l", "../JOB/secret");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert!(r.refusals.is_empty(), "{r:?}");
    }

    /// Review 2, item 2: a link whose target cannot be resolved for a
    /// reason other than "missing" (here a symlink loop inside the tree,
    /// whose lexical targets lie inside it) counts as escaping.
    #[test]
    fn an_unresolvable_link_target_counts_as_escaping() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job")
            .symlink("/Users/s/tmp/job/a", "b")
            .symlink("/Users/s/tmp/job/b", "a");
        let e = std::io::Error::from(std::io::ErrorKind::NotFound).kind();
        let got = w.fs_realpath_kind("/Users/s/tmp/job/a");
        assert_ne!(got, Some(e), "the loop must not read as missing");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert_eq!(r.refusals.len(), 1, "{r:?}");
        assert_eq!(r.refusals[0].evidence.len(), 2, "{r:?}");
    }

    /// Coordinator's decision: the work tree of a `--separate-git-dir`
    /// repository is a primary repository root, as a root and inside a
    /// tree; unprotecting it by exact path lets it through.
    #[test]
    fn a_separate_git_dir_work_tree_is_a_repository_root() {
        let w = World::new();
        w.fs.write("/Users/s/gitdata/HEAD", b"ref: refs/heads/main")
            .dir("/Users/s/gitdata/objects")
            .dir("/Users/s/gitdata/refs")
            .write("/Users/s/tmp/holder/repo/.git", b"gitdir: /Users/s/gitdata")
            .file("/Users/s/tmp/holder/repo/README");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/gitdata"),
            worktrees: vec![PathBuf::from("/Users/s/tmp/holder/repo")],
            ..FakeRepo::default()
        });
        for root in ["/Users/s/tmp/holder", "/Users/s/tmp/holder/repo"] {
            let e = w.run(&plan(&[root])).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList, "{root}");
            assert!(e.message.contains("primary repository root"), "{e:?}");
        }
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/tmp/holder/repo".into()];
        assert!(w.run_with(&plan(&["/Users/s/tmp/holder"]), &c).is_ok());
    }

    /// Coordinator's decision: a bare repository is a repository root. A
    /// directory holding one refuses, and so does the bare repository as
    /// the root; unprotecting it by exact path lets it through.
    #[test]
    fn bare_repositories_refuse() {
        let w = World::new();
        w.fs.write(
            "/Users/s/tmp/holder/project.git/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/holder/project.git/objects/ab")
        .dir("/Users/s/tmp/holder/project.git/refs/heads")
        .write("/Users/s/tmp/notes/HEAD", b"just a file")
        .dir("/Users/s/tmp/notes/refs");
        for root in ["/Users/s/tmp/holder", "/Users/s/tmp/holder/project.git"] {
            let e = w.run(&plan(&[root])).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList, "{root}");
            assert!(e.message.contains("bare repository"), "{e:?}");
        }
        assert!(w.run(&plan(&["/Users/s/tmp/notes"])).is_ok());
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/tmp/holder/project.git".into()];
        assert!(w.run_with(&plan(&["/Users/s/tmp/holder"]), &c).is_ok());
        // Unprotect is exact: another case lifts nothing.
        c.deny.unprotect = vec!["/Users/s/tmp/holder/Project.git".into()];
        assert_eq!(
            code(w.run_with(&plan(&["/Users/s/tmp/holder"]), &c)),
            ErrorCode::DenyList
        );
    }

    /// P05-TS03: deny-list entries refuse at the root and inside the tree.
    #[test]
    fn ts03_deny_entries_refuse_roots_and_entries() {
        let w = World::new();
        w.fs.dir("/Users/s/c/app/.git/objects")
            .dir("/Users/s/tmp/job/.brot")
            .dir("/Users/s/tmp/q/.brot-quarantine-501")
            .dir("/Users/s/tmp/holds/app/.git");
        for root in [
            "/Users/s",
            "/Users/s/c/app",
            "/Users/s/c/app/.git",
            "/Users/s/c/app/.git/objects",
            "/Users/s/.local/share/brot",
            "/Users/s/tmp/q",
            "/Users/s/tmp/holds",
        ] {
            assert_eq!(code(w.run(&plan(&[root]))), ErrorCode::DenyList, "{root}");
        }
        // A `.brot` directory inside the tree is an ordinary directory
        // unless this run loaded its config (owner decision 2026-11-15,
        // P14); the loaded one refuses at any letter case.
        assert!(w.run(&plan(&["/Users/s/tmp/job"])).is_ok());
        let mut w = w;
        w.env
            .config_paths
            .push(PathBuf::from("/Users/s/TMP/job/.BROT"));
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/job"]))),
            ErrorCode::DenyList
        );
    }

    /// P14 loose end 1: a walk that reaches the `.brot/` of the project
    /// config this run loaded refuses saying so, with the hint to run from
    /// elsewhere; any other deny prefix gives no such hint.
    #[test]
    fn the_loaded_project_config_refusal_says_why_and_how_out() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job/.brot")
            .file("/Users/s/tmp/job/.brot/brot_config.toml");
        let mut c = Config::default();
        c.sources.project = Some(PathBuf::from("/Users/s/tmp/job/.brot/brot_config.toml"));
        let e = w.run_with(&plan(&["/Users/s/tmp/job"]), &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.message.contains("this run's project config"),
            "{}",
            e.message
        );
        assert_eq!(
            e.hint.as_deref(),
            Some(
                "run it from outside this project directory (its .brot/ is this run's project config)"
            )
        );
        let mut c = Config::default();
        c.deny.prefixes = vec!["/Users/s/tmp/job/.brot".to_owned()];
        let e = w.run_with(&plan(&["/Users/s/tmp/job"]), &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert_eq!(e.hint, None, "{}", e.message);
    }

    /// P05-TS03: a quarantine destination is not a deletion source, so a
    /// default-mode clean whose capture goes to `<db-dir>/quarantine/`
    /// passes.
    #[test]
    fn ts03_the_quarantine_destination_is_not_checked() {
        let w = World::new();
        w.fs.file("/Users/s/tmp/out.csv");
        let mut p = plan(&["/Users/s/tmp/out.csv"]);
        p.captures.push(crate::clean::PlannedCapture {
            root: PathBuf::from("/Users/s/tmp/out.csv"),
            area: crate::clean::AreaKind::Central,
            area_dir: w.env.central_area(),
            machine_id: "m".into(),
        });
        assert!(w.run(&p).is_ok());
    }

    /// P05-TS03: `deny.unprotect` of a primary repository root lets a clean
    /// of that root through, its git directory included.
    #[test]
    fn ts03_unprotecting_a_repository_root_lets_its_clean_through() {
        let w = World::new();
        w.fs.write("/Users/s/c/old-clone/.git/HEAD", b"ref")
            .file("/Users/s/c/old-clone/README");
        let p = plan(&["/Users/s/c/old-clone"]);
        assert_eq!(code(w.run(&p)), ErrorCode::DenyList);
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/c/old-clone".into()];
        let r = w.run_with(&p, &c).unwrap();
        assert_eq!(r.manifests[0].1.as_ref().unwrap().entries.len(), 4);
    }

    /// P05-TS03: a root that is a mount point, a tree with a mounted
    /// descendant, a same-device bind mount (directory or file, by the
    /// table and by the mount ID), and an unreadable table for a recursive
    /// root each refuse with `BROT505`.
    #[test]
    fn ts03_mounts_refuse() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/vol").volume("/Users/s/tmp/vol", 77);
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/vol"]))),
            ErrorCode::DenyList
        );
        w.fs.dir("/Users/s/tmp/tree/m")
            .volume("/Users/s/tmp/tree/m", 78);
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/tree"]))),
            ErrorCode::DenyList
        );
        w.fs.dir("/Users/s/tmp/bd/d")
            .bind_mount("/Users/s/tmp/bd/d");
        w.fs.write("/Users/s/tmp/bf/f", b"x")
            .bind_mount("/Users/s/tmp/bf/f");
        for root in ["/Users/s/tmp/bd", "/Users/s/tmp/bf", "/Users/s/tmp/bf/f"] {
            assert_eq!(code(w.run(&plan(&[root]))), ErrorCode::DenyList, "{root}");
        }

        let w = World::new();
        w.fs.linux_mount_ids()
            .write("/Users/s/tmp/bf/f", b"x")
            .bind_mount("/Users/s/tmp/bf/f")
            .mount_table_unreadable();
        // A file root needs no table, but its mount ID differs from its
        // parent's, so the bind mount is still caught.
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/bf/f"]))),
            ErrorCode::DenyList
        );
        w.fs.write("/Users/s/tmp/plain", b"x")
            .dir("/Users/s/tmp/dir");
        assert!(w.run(&plan(&["/Users/s/tmp/plain"])).is_ok());
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/dir"]))),
            ErrorCode::DenyList
        );
    }

    fn repo(w: &World) {
        w.fs.dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/c/app/.git/worktrees/nested")
            .file("/Users/s/c/app/.git/worktrees/nested/commondir")
            .dir("/Users/s/c/app/.git/modules/sub")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git")
            .dir("/Users/s/tmp/wt/.claude/worktrees/nested")
            .file("/Users/s/tmp/wt/.claude/worktrees/nested/.git")
            .dir("/Users/s/tmp/holder/sub")
            .file("/Users/s/tmp/holder/sub/.git");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/wt"),
                PathBuf::from("/Users/s/tmp/wt/.claude/worktrees/nested"),
            ],
            ..FakeRepo::default()
        });
        // `holder/sub` is a submodule: git names a git dir without
        // `commondir` for it.
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git/modules/sub"),
            worktrees: vec![PathBuf::from("/Users/s/tmp/holder/sub")],
            ..FakeRepo::default()
        });
    }

    /// P05-TS03: a directory object that is itself a linked worktree, one
    /// contained in a directory plan, and one nested below a worktree
    /// plan's root refuse with `BROT505`; the worktree plan's own root and
    /// a submodule do not.
    #[test]
    fn ts03_linked_worktrees_refuse_outside_their_own_plan() {
        let w = World::new();
        repo(&w);
        // The worktree itself, as a directory object.
        let e = w
            .run(&plan(&["/Users/s/tmp/wt/.claude/worktrees/nested"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("only as a worktree object"), "{e:?}");
        // Inside a directory plan.
        let e = w.run(&plan(&["/Users/s/tmp"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        // Nested below a worktree plan's root.
        let e = w.run(&worktree_plan("/Users/s/tmp/wt")).unwrap_err();
        assert!(e.message.contains("lies inside it"), "{e:?}");
        assert!(e.message.contains("nested"), "{e:?}");
        // Without the nested one, the worktree plan passes.
        w.fs.remove("/Users/s/tmp/wt/.claude");
        assert!(w.run(&worktree_plan("/Users/s/tmp/wt")).is_ok());
        // A submodule below a root is not a linked worktree.
        assert!(w.run(&plan(&["/Users/s/tmp/holder"])).is_ok());
    }
}
