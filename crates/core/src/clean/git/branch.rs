//! `check` and `plan_clean` of a local `branch` (design §6.2). Lane C1.
//!
//! The check, each a refusal key: the repository holds its own complete
//! history (`partial-clone`); `refs/heads/<name>` is not symbolic
//! (`symbolic-ref`); no worktree has it checked out and no worktree's
//! `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START`
//! names it (`checked-out`); its tip is merged into the base or on a remote
//! (`unmerged`). The plan is one `GitBranchDeleteLocal`.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::{call, completeness, parse, refs, worktree_checks};
use crate::clean::model::{
    BackupRef, CleanPlan, Effect, GitFootprint, PlanLists, Refusal, RefusalKey, TypeCheck,
};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{FsAtPort, GitClass, GitEnd, GitRunPort};
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The local branch an object names.
#[derive(Debug, Clone)]
pub(crate) struct LocalBranch {
    /// The common git directory.
    pub common_dir: PathBuf,
    /// `refs/heads/<name>`.
    pub full_ref: String,
    /// `<name>`.
    pub name: String,
}

impl LocalBranch {
    pub(crate) fn of(obj: &ObjectView<'_>) -> Result<Self, BrotError> {
        let field = |k: &str| obj.locator.fields.get(k).cloned();
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("{} is not a local branch locator", obj.locator.display()),
            )
        };
        let repo = field("repo").ok_or_else(bad)?;
        let full_ref = field("ref").ok_or_else(bad)?;
        let name = full_ref
            .strip_prefix("refs/heads/")
            .filter(|n| !n.is_empty())
            .ok_or_else(bad)?
            .to_owned();
        Ok(Self {
            common_dir: PathBuf::from(repo),
            full_ref,
            name,
        })
    }
}

/// The target of the symbolic ref `full_ref` (`git symbolic-ref -q`: exit
/// 0 is symbolic, exit 1 is not, anything else is `BROT103`).
pub(crate) fn is_symbolic(
    dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let args = ["symbolic-ref", "-q", full_ref];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())),
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

/// The commit `full_ref` points at; `None` when the ref is absent.
pub(crate) fn tip(
    dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let spec = format!("{full_ref}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", &spec];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if call::is_object_name(&sha) {
                Ok(Some(sha))
            } else {
                Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git rev-parse {spec} printed {sha:?}, not an object name"),
                ))
            }
        }
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

fn gone(b: &LocalBranch) -> BrotError {
    BrotError::new(
        ErrorCode::TargetChanged,
        format!(
            "{} no longer exists in {}",
            b.full_ref,
            b.common_dir.display()
        ),
    )
}

/// The type check.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read;
/// `BROT509` when the branch no longer exists.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    let b = LocalBranch::of(obj)?;
    let git = ports.git;
    if let Some(target) = is_symbolic(&b.common_dir, &b.full_ref, git)? {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::SymbolicRef,
                message: format!(
                    "{} is a symbolic ref to {target}; brot deletes only a branch itself",
                    b.full_ref
                ),
                evidence: vec![target],
            }],
            stale_entry: false,
        });
    }
    let sha = tip(&b.common_dir, &b.full_ref, git)?.ok_or_else(|| gone(&b))?;
    let mut refusals = Vec::new();
    if let Some(r) = completeness::check(&b.common_dir, &[&sha], ports)? {
        refusals.push(r);
    }
    if let Some(r) = checked_out(&b, ports)? {
        refusals.push(r);
    }
    if let Some(r) = unmerged(&b, &sha, git)? {
        refusals.push(r);
    }
    Ok(TypeCheck {
        refusals,
        stale_entry: false,
    })
}

fn in_use(message: String, evidence: String) -> Option<Refusal> {
    Some(Refusal {
        key: RefusalKey::CheckedOut,
        message,
        evidence: vec![evidence],
    })
}

/// `checked-out`: a worktree has the branch out, or a paused rebase or a
/// bisect in any worktree's git directory names it.
fn checked_out(b: &LocalBranch, ports: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    // Lane C2's listing (an empty answer is `BROT103`) and its identity
    // proof: only a listing that starts with this repository's primary
    // worktree can show that the branch is checked out nowhere.
    let list = worktree_checks::list_worktrees(ports.git, &b.common_dir)?;
    let primary = worktree_checks::primary_first(ports.at, &list, &b.common_dir).map_err(|e| {
        BrotError::new(
            ErrorCode::Io,
            format!("reading the worktrees of {}: {e}", b.common_dir.display()),
        )
    })?;
    if !primary {
        return Err(BrotError::new(
            ErrorCode::ExternalTool,
            format!(
                "git worktree list for {} does not start with this repository's primary \
                 worktree, so brot cannot tell where {} is checked out",
                b.common_dir.display(),
                b.full_ref
            ),
        ));
    }
    for r in &list {
        if r.branch.as_deref() == Some(b.full_ref.as_str()) {
            return Ok(in_use(
                format!("{} is checked out in {}", b.full_ref, r.path),
                r.path.clone(),
            ));
        }
    }
    let mut git_dirs = vec![b.common_dir.clone()];
    git_dirs.extend(linked_git_dirs(ports.at, &b.common_dir)?);
    for dir in git_dirs {
        for (sub, file) in [
            (Some("rebase-merge"), "head-name"),
            (Some("rebase-apply"), "head-name"),
            (None, "BISECT_START"),
        ] {
            let path = sub.map_or_else(|| dir.join(file), |s| dir.join(s).join(file));
            let shown = path.display().to_string();
            match read_small(ports.at, &dir, sub, file) {
                Ok(None) => {}
                Ok(Some(text)) => {
                    let named = text.trim();
                    if named == b.full_ref || named == b.name {
                        return Ok(in_use(
                            format!(
                                "{} is in use: {shown} names it (a paused rebase or a bisect)",
                                b.full_ref
                            ),
                            shown,
                        ));
                    }
                }
                Err(e) => {
                    return Ok(in_use(
                        format!(
                            "brot cannot read {shown}, so it cannot tell whether a rebase or \
                             a bisect uses {}: {e}",
                            b.full_ref
                        ),
                        shown,
                    ));
                }
            }
        }
    }
    Ok(None)
}

/// Every `<common>/worktrees/<entry>` directory.
fn linked_git_dirs(at: &dyn FsAtPort, common: &Path) -> Result<Vec<PathBuf>, BrotError> {
    let worktrees = common.join("worktrees");
    let io_err = |e: &io::Error| {
        BrotError::new(
            ErrorCode::Io,
            format!("reading {}: {e}", worktrees.display()),
        )
    };
    let root = at.open_dir(common).map_err(|e| io_err(&e))?;
    let entries = match at.open_dir_at(root, OsStr::new("worktrees")) {
        Ok(dir) => {
            let names = at.list(dir);
            at.close(dir);
            names
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    };
    at.close(root);
    Ok(entries
        .map_err(|e| io_err(&e))?
        .into_iter()
        .map(|n| worktrees.join(n))
        .collect())
}

/// The small file `dir[/sub]/file`, opened without following links;
/// `Ok(None)` when it, `sub` or `dir` is absent.
fn read_small(
    at: &dyn FsAtPort,
    dir: &Path,
    sub: Option<&str>,
    file: &str,
) -> io::Result<Option<String>> {
    let root = match at.open_dir(dir) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let inner = match sub {
        None => Ok(root),
        Some(s) => at.open_dir_at(root, OsStr::new(s)),
    };
    let result = match inner {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(d) => {
            let read = at.read_file_at(d, OsStr::new(file), 64 * 1024);
            if sub.is_some() {
                at.close(d);
            }
            match read {
                Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }
    };
    at.close(root);
    result
}

/// The base of design §6.2: the target of `refs/remotes/<upstream
/// remote>/HEAD` when the branch has an upstream remote and that ref
/// exists, else the primary worktree's HEAD branch; `None` when neither
/// resolves (or the only candidate is the branch itself).
pub(crate) fn base(b: &LocalBranch, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let key = format!("branch.{}.remote", b.name);
    let args = ["config", "--get", &key];
    let c = call::plain(&b.common_dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    let remote = match out.end {
        GitEnd::Exit(0) => Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        GitEnd::Exit(1) => None,
        _ => return Err(call::failure(&c, &out)),
    };
    if let Some(remote) = remote.filter(|r| !r.is_empty() && r != ".") {
        let head = format!("refs/remotes/{remote}/HEAD");
        if let Some(target) = is_symbolic(&b.common_dir, &head, git)? {
            return Ok(Some(target).filter(|t| *t != b.full_ref));
        }
    }
    Ok(is_symbolic(&b.common_dir, "HEAD", git)?.filter(|t| *t != b.full_ref))
}

/// `unmerged`: the tip is neither merged into the base nor on a
/// remote-tracking ref.
fn unmerged(
    b: &LocalBranch,
    sha: &str,
    git: &dyn GitRunPort,
) -> Result<Option<Refusal>, BrotError> {
    let base = base(b, git)?;
    if let Some(base) = &base {
        let args = ["merge-base", "--is-ancestor", sha, base];
        let c = call::plain(&b.common_dir, GitClass::Read, &args);
        let out = call::finished(git, &c)?;
        match out.end {
            GitEnd::Exit(0) => return Ok(None),
            GitEnd::Exit(1) => {}
            _ => return Err(call::failure(&c, &out)),
        }
    }
    let on_remote = call::read(
        git,
        &b.common_dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            sha,
            "refs/remotes/",
        ],
    )?;
    if !parse::ref_names(&on_remote).is_empty() {
        return Ok(None);
    }
    let into = base.map_or_else(
        || "merged into no base (no upstream remote HEAD and no primary HEAD branch)".to_owned(),
        |b| format!("not merged into {b}"),
    );
    Ok(Some(Refusal {
        key: RefusalKey::Unmerged,
        message: format!(
            "{} at {sha} is {into} and on no remote-tracking branch",
            b.full_ref
        ),
        evidence: vec![sha.to_owned()],
    }))
}

/// The plan for a local branch with the selected delete mode (`backup-ref`
/// by default; `hard` skips the backup ref, P23).
///
/// # Errors
/// `BROT103` when git fails; `BROT509` when the branch no longer exists.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    plan_clean_with_mode(obj, crate::config::DeleteMode::BackupRef, ports)
}

/// [`plan_clean`] for a specific [`DeleteMode`](crate::config::DeleteMode).
///
/// # Errors
/// `BROT103` when git fails; `BROT509` when the branch no longer exists.
pub fn plan_clean_with_mode(
    obj: &ObjectView<'_>,
    mode: crate::config::DeleteMode,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    let b = LocalBranch::of(obj)?;
    let git = ports.check.git;
    let sha = tip(&b.common_dir, &b.full_ref, git)?.ok_or_else(|| gone(&b))?;
    if mode == crate::config::DeleteMode::Hard {
        return Ok(CleanPlan {
            effects: vec![Effect::GitBranchDeleteLocal {
                common_dir: b.common_dir.clone(),
                branch_ref: b.full_ref.clone(),
                sha,
                backup_ref: None,
            }],
            roots: Vec::new(),
            captures: Vec::new(),
            git: Some(GitFootprint {
                common_dir: b.common_dir.clone(),
                refs: vec![b.full_ref],
                worktree_dir: None,
                admin_entry: None,
                config_sections: vec![format!("branch.{}", b.name)],
            }),
            backup_refs: Vec::new(),
            lists: PlanLists::default(),
            mode: Some(crate::config::DeleteMode::Hard),
        });
    }
    let backup = refs::next_backup_ref(&b.common_dir, obj.id, git)?;
    let restore = format!("brot object restore {}", obj.id);
    Ok(CleanPlan {
        effects: vec![Effect::GitBranchDeleteLocal {
            common_dir: b.common_dir.clone(),
            branch_ref: b.full_ref.clone(),
            sha: sha.clone(),
            backup_ref: Some(backup.clone()),
        }],
        roots: Vec::new(),
        captures: Vec::new(),
        git: Some(GitFootprint {
            common_dir: b.common_dir.clone(),
            refs: vec![backup.clone(), b.full_ref.clone()],
            worktree_dir: None,
            admin_entry: None,
            config_sections: vec![format!("branch.{}", b.name)],
        }),
        backup_refs: vec![BackupRef {
            name: backup,
            target: sha,
            source_ref: None,
        }],
        lists: PlanLists {
            restore_command: Some(restore),
            ..PlanLists::default()
        },
        mode: Some(crate::config::DeleteMode::BackupRef),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::clean::model::{End, RefusalKey};
    use crate::fakes::{HostCall, RecordingHost};
    use crate::model::{ObjectId, Status};
    use crate::ports::GitOutput;
    use crate::types::contract::ContractWorld;
    use crate::types::{ExecCx, Locator};

    const COMMON: &str = "/r/.git";
    const REF: &str = "refs/heads/topic";

    /// P23: local branch `hard` mode plans deletion without a backup ref and
    /// without a restore command.
    #[test]
    fn hard_mode_plans_branch_deletion_without_backup_ref() {
        let w = merged_world();
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let plan =
            plan_clean_with_mode(&obj, crate::config::DeleteMode::Hard, &w.plan_ports()).unwrap();
        assert_eq!(plan.mode, Some(crate::config::DeleteMode::Hard));
        assert!(plan.backup_refs.is_empty());
        assert_eq!(plan.lists.restore_command, None);
        assert_eq!(
            plan.effects,
            [Effect::GitBranchDeleteLocal {
                common_dir: COMMON.into(),
                branch_ref: REF.into(),
                sha: sha('a'),
                backup_ref: None,
            }]
        );
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn exit(code: i32) -> GitOutput {
        GitOutput {
            end: GitEnd::Exit(code),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn locator() -> Locator {
        Locator {
            type_key: "branch",
            subtype: None,
            key: format!("branch:{COMMON}#{REF}"),
            fields: BTreeMap::from([
                ("repo".to_owned(), COMMON.to_owned()),
                ("ref".to_owned(), REF.to_owned()),
            ]),
        }
    }

    /// Scripts every call of a passing check up to the base: a complete
    /// repository, `topic` at `a…a`, checked out nowhere, no upstream,
    /// primary HEAD on `main`. The merge test is left to the caller.
    fn base_world() -> ContractWorld {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(format!("{}\n", sha('a'))),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false\n"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main\n"),
        );
        g.on(
            &["for-each-ref", "--format=%(refname)", "refs/brot/backup/1/"],
            GitOutput::ok(""),
        );
        g.repo(COMMON, &[(REF, &sha('a'))]);
        w
    }

    fn merged_world() -> ContractWorld {
        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(0));
        w
    }

    fn run_check(w: &ContractWorld) -> TypeCheck {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        check(&obj, &w.check_ports()).unwrap()
    }

    fn run_plan(w: &ContractWorld) -> CleanPlan {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        plan_clean(&obj, &w.plan_ports()).unwrap()
    }

    fn execute(
        w: &ContractWorld,
        plan: CleanPlan,
        host: &RecordingHost,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let ports = w.clean_ports();
        let cx = ExecCx {
            ports: &ports,
            host,
            object: ObjectId(1),
            type_key: "branch",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&plan.approve(&[]), &cx)
    }

    #[test]
    fn a_merged_branch_passes_and_its_plan_is_exact() {
        let w = merged_world();
        assert!(run_check(&w).passes());
        let plan = run_plan(&w);
        assert_eq!(
            plan.effects,
            [Effect::GitBranchDeleteLocal {
                common_dir: COMMON.into(),
                branch_ref: REF.into(),
                sha: sha('a'),
                backup_ref: Some("refs/brot/backup/1/1".into()),
            }]
        );
        let git = plan.git.as_ref().unwrap();
        assert_eq!(git.refs, ["refs/brot/backup/1/1", REF]);
        assert_eq!(git.config_sections, ["branch.topic"]);
        assert_eq!(plan.backup_refs[0].target, sha('a'));
        assert_eq!(plan.mode, Some(crate::config::DeleteMode::BackupRef));
        assert_eq!(
            plan.lists.restore_command.as_deref(),
            Some("brot object restore obj_1")
        );
        let merge = w
            .git_run
            .calls()
            .into_iter()
            .find(|c| c.args[0] == "merge-base")
            .unwrap();
        assert_eq!(
            merge.args,
            ["merge-base", "--is-ancestor", &sha('a'), "refs/heads/main"]
        );
        for c in w.git_run.calls() {
            assert!(
                matches!(c.class, GitClass::Read | GitClass::Completeness),
                "{c:?}"
            );
            assert!(!["fetch", "push"].contains(&c.args[0].as_str()));
        }
    }

    /// P05-TS17: the transaction creates the backup ref and deletes the
    /// branch; the config section is removed, and a failure to remove it is
    /// recorded, not raised.
    #[test]
    fn ts17_execute_deletes_with_a_backup_ref_and_drops_the_config_section() {
        let w = merged_world();
        w.git_run.on(&["config", "--remove-section"], exit(0));
        let host = RecordingHost::new();
        let out = execute(&w, run_plan(&w), &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        let refs = w.git_run.refs(COMMON);
        assert_eq!(refs.get("refs/brot/backup/1/1"), Some(&sha('a')));
        assert!(!refs.contains_key(REF));
        assert!(host.calls().contains(&HostCall::Checkpoint(
            crate::clean::Checkpoint::AfterRefTransaction
        )));
        let tx = w
            .git_run
            .calls()
            .into_iter()
            .find(|c| c.args[0] == "update-ref")
            .unwrap();
        assert_eq!(tx.class, GitClass::Write);
        let text = String::from_utf8(tx.stdin.unwrap()).unwrap();
        assert!(text.contains(&format!("option no-deref\ndelete {REF} {}\n", sha('a'))));
        let detail = out.detail.to_string();
        assert!(detail.contains("\"config\":\"removed\""), "{detail}");

        let w = merged_world();
        w.git_run.on(
            &["config", "--remove-section"],
            GitOutput {
                end: GitEnd::Exit(5),
                stdout: Vec::new(),
                stderr: b"error: could not lock config file".to_vec(),
            },
        );
        let out = execute(&w, run_plan(&w), &RecordingHost::new()).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert!(
            out.detail
                .to_string()
                .contains("could not lock config file")
        );
    }

    /// P05-TS17: the branch moved after the plan: the transaction fails,
    /// creates no backup ref, deletes nothing, and releases with `BROT509`.
    #[test]
    fn ts17_a_moved_branch_releases_with_brot509() {
        let w = merged_world();
        let plan = run_plan(&w);
        w.git_run.repo(COMMON, &[(REF, &sha('b'))]);
        let e = execute(&w, plan, &RecordingHost::new()).unwrap_err();
        assert_eq!(e.error.code, ErrorCode::TargetChanged);
        assert!(!e.keep_claim);
        assert_eq!(w.git_run.refs(COMMON).len(), 1);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args[0] != "config" || c.args[1] != "--remove-section")
        );
    }

    /// P05-TS17: a symbolic `refs/heads/<name>` refuses with
    /// `symbolic-ref` and nothing else runs.
    #[test]
    fn ts17_a_symbolic_branch_refuses() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["symbolic-ref", "-q", REF],
            GitOutput::ok("refs/heads/valuable\n"),
        );
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::SymbolicRef]);
        assert_eq!(w.git_run.calls().len(), 1);
    }

    /// P05-TS17: checked out in a worktree, or named by a paused rebase or
    /// a bisect in any worktree, refuses with `checked-out`.
    #[test]
    fn ts17_a_branch_in_use_refuses_checked_out() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        for (p, o) in [
            (vec!["symbolic-ref", "-q", REF], exit(1)),
            (
                vec!["rev-parse", "--verify", "--quiet"],
                GitOutput::ok(sha('a')),
            ),
            (vec!["config", "--get", "extensions.partialclone"], exit(1)),
            (vec!["config", "--type=bool"], exit(1)),
            (
                vec!["rev-parse", "--is-shallow-repository"],
                GitOutput::ok("false"),
            ),
            (vec!["rev-list"], GitOutput::ok("")),
            (
                vec!["worktree", "list"],
                GitOutput::ok(format!(
                    "worktree /r\0HEAD x\0branch refs/heads/main\0\0worktree /w\0HEAD y\0branch {REF}\0\0"
                )),
            ),
            (vec!["config", "--get", "branch.topic.remote"], exit(1)),
            (
                vec!["symbolic-ref", "-q", "HEAD"],
                GitOutput::ok("refs/heads/main"),
            ),
            (vec!["merge-base"], exit(0)),
        ] {
            g.on(&p, o);
        }
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::CheckedOut]);
        assert!(c.refusals[0].message.contains("/w"));

        for (file, content) in [
            ("/r/.git/worktrees/w/rebase-merge/head-name", REF),
            ("/r/.git/worktrees/w/rebase-apply/head-name", REF),
            ("/r/.git/BISECT_START", "topic"),
        ] {
            let w = merged_world();
            w.fs.write(file, format!("{content}\n").as_bytes());
            let c = run_check(&w);
            assert_eq!(c.keys(), [RefusalKey::CheckedOut], "{file}");
            assert!(c.refusals[0].message.contains(file), "{file}");
        }
        let w = merged_world();
        w.fs.write(
            "/r/.git/worktrees/w/rebase-merge/head-name",
            b"refs/heads/other\n",
        );
        assert!(run_check(&w).passes());
    }

    /// P05-TS17: not merged and on no remote-tracking ref refuses with
    /// `unmerged`; a branch pushed without an upstream and not merged
    /// passes.
    #[test]
    fn ts17_unmerged_unless_on_a_remote() {
        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(1));
        w.git_run.on(
            &["for-each-ref", "--format=%(refname)", "--contains"],
            GitOutput::ok(""),
        );
        assert_eq!(run_check(&w).keys(), [RefusalKey::Unmerged]);

        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(1));
        w.git_run.on(
            &["for-each-ref", "--format=%(refname)", "--contains"],
            GitOutput::ok("refs/remotes/origin/topic\n"),
        );
        assert!(run_check(&w).passes());
    }

    /// P05-TS17: the base is the upstream remote's `HEAD` target when
    /// present, else the primary worktree's HEAD; with neither, only the
    /// "on a remote" test runs.
    #[test]
    fn ts17_the_base() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["config", "--get", "branch.topic.remote"],
            GitOutput::ok("up\n"),
        );
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/up/HEAD"],
            GitOutput::ok("refs/remotes/up/trunk\n"),
        );
        let b = LocalBranch::of(&ObjectView {
            id: ObjectId(1),
            locator: &locator(),
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        })
        .unwrap();
        assert_eq!(
            base(&b, &w.git_run).unwrap().as_deref(),
            Some("refs/remotes/up/trunk")
        );

        let w = ContractWorld::default();
        w.git_run.on(
            &["config", "--get", "branch.topic.remote"],
            GitOutput::ok("up\n"),
        );
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/up/HEAD"], exit(1));
        w.git_run.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main\n"),
        );
        assert_eq!(
            base(&b, &w.git_run).unwrap().as_deref(),
            Some("refs/heads/main")
        );

        let w = ContractWorld::default();
        w.git_run
            .on(&["config", "--get", "branch.topic.remote"], exit(1));
        w.git_run.on(&["symbolic-ref", "-q", "HEAD"], exit(1));
        assert_eq!(base(&b, &w.git_run).unwrap(), None);

        // With no base, a branch on no remote is unmerged without any
        // merge-base call.
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(&["symbolic-ref", "-q", "HEAD"], exit(1));
        g.on(&["for-each-ref"], GitOutput::ok(""));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(g.calls().iter().all(|c| c.args[0] != "merge-base"));
    }

    /// P05-TS17: the completeness rule applies to a local branch: a
    /// shallow repository refuses, and no ref changes.
    #[test]
    fn ts17_completeness_applies() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("true"),
        );
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main"),
        );
        g.on(&["merge-base"], exit(0));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::PartialClone]);
        assert!(c.refusals[0].message.contains("shallow"));
    }

    #[test]
    fn a_branch_that_is_gone_is_brot509() {
        let w = ContractWorld::default();
        w.git_run.on(&["symbolic-ref", "-q", REF], exit(1));
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit(1));
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
    }

    /// A git whose `update-ref --stdin` answers in a way that does not
    /// show whether it committed: it applies the transaction to the inner
    /// fake first (or not), then answers `answer` (`None`: a read error).
    struct Uncertain<'a> {
        inner: &'a crate::fakes::FakeGitRun,
        applies: bool,
        answer: Option<GitOutput>,
    }

    impl<'a> Uncertain<'a> {
        fn read_error(inner: &'a crate::fakes::FakeGitRun, applies: bool) -> Self {
            Self {
                inner,
                applies,
                answer: None,
            }
        }
    }

    impl crate::ports::GitRunPort for Uncertain<'_> {
        fn run(&self, call: &crate::ports::GitCall<'_>) -> std::io::Result<GitOutput> {
            if call.args.first() == Some(&"update-ref") {
                if self.applies {
                    self.inner.run(call)?;
                }
                return self
                    .answer
                    .clone()
                    .ok_or_else(|| std::io::Error::other("reading the child's stdout failed"));
            }
            self.inner.run(call)
        }

        fn alternates_env_set(&self) -> bool {
            false
        }
    }

    const BACKUP_READ: [&str; 2] = ["for-each-ref", "--format=%(refname) %(objectname)"];

    fn execute_with(
        w: &ContractWorld,
        plan: CleanPlan,
        git: &dyn crate::ports::GitRunPort,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let mut ports = w.clean_ports();
        ports.git = git;
        let host = RecordingHost::new();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: ObjectId(1),
            type_key: "branch",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&plan.approve(&[]), &cx)
    }

    /// An uncertain transaction whose backup ref exists at the planned
    /// commit committed: the clean finishes as cleaned, records the backup
    /// ref, and exits with the original error.
    #[test]
    fn an_uncertain_transaction_that_committed_finishes() {
        let w = merged_world();
        w.git_run.on(&["config", "--remove-section"], exit(0));
        w.git_run.on(
            &BACKUP_READ,
            GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('a'))),
        );
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, true);
        let out = execute_with(&w, plan, &git).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(out.exit.unwrap().code, ErrorCode::ExternalTool);
        assert!(out.detail.to_string().contains("refs/brot/backup/1/1"));
        assert!(!w.git_run.refs(COMMON).contains_key(REF));
    }

    /// An uncertain transaction whose backup ref is proven absent did not
    /// commit: release.
    #[test]
    fn an_uncertain_transaction_with_no_backup_ref_releases() {
        let w = merged_world();
        w.git_run.on(&BACKUP_READ, GitOutput::ok(""));
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, false);
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(!e.keep_claim);
        assert!(w.git_run.refs(COMMON).contains_key(REF));
        // A backup ref at another commit is not this attempt's either.
        let w = merged_world();
        w.git_run.on(
            &BACKUP_READ,
            GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('f'))),
        );
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, false);
        assert!(!execute_with(&w, plan, &git).unwrap_err().keep_claim);
    }

    /// An uncertain transaction whose backup ref cannot be read keeps the
    /// claim, with `BROT103`, for `brot doctor --fix --object <id>`.
    #[test]
    fn an_uncertain_transaction_with_an_unreadable_repository_keeps_the_claim() {
        let w = merged_world();
        w.git_run.on(&BACKUP_READ, exit(128));
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, true);
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(e.keep_claim);
        assert_eq!(e.error.code, ErrorCode::ExternalTool);
        assert!(
            e.error
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("brot doctor --fix --object obj_1")),
            "{:?}",
            e.error.hint
        );
    }

    /// A plain non-zero exit proves nothing committed: release, and the
    /// backup ref is not read.
    #[test]
    fn a_non_zero_transaction_releases_without_a_read() {
        let w = merged_world();
        let plan = run_plan(&w);
        w.git_run.repo(COMMON, &[(REF, &sha('b'))]);
        let e = execute(&w, plan, &RecordingHost::new()).unwrap_err();
        assert!(!e.keep_claim);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args.get(..2) != Some(&BACKUP_READ.map(str::to_owned)[..]))
        );
    }

    /// git always lists the primary worktree: an empty `worktree list`
    /// answer is `BROT103`, never "checked out nowhere", and no ref
    /// transaction runs.
    #[test]
    fn an_empty_worktree_listing_is_an_error_not_a_pass() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(&["worktree", "list"], GitOutput::ok(""));
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main"),
        );
        g.on(&["merge-base"], exit(0));
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("printed no worktree"), "{}", e.message);
        assert!(g.calls().iter().all(|c| c.args[0] != "update-ref"));
    }

    /// A listing whose first record is not this repository's primary
    /// worktree (lane C2's identity proof) is `BROT103`, not "checked out
    /// nowhere", and no ref transaction runs.
    #[test]
    fn a_listing_that_starts_elsewhere_is_an_error() {
        let w2 = ContractWorld::default();
        w2.fs.dir("/r/.git/objects").dir("/elsewhere");
        let g = &w2.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /elsewhere\0HEAD x\0branch refs/heads/main\0\0"),
        );
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w2.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("primary worktree"), "{}", e.message);
        assert!(g.calls().iter().all(|c| c.args[0] != "update-ref"));
    }

    fn timed_out() -> GitOutput {
        GitOutput {
            end: GitEnd::TimedOut,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// Each answer that does not prove an abort (a stop at the time limit,
    /// exit 0 without the three reports, a death by signal 9) is settled by
    /// the backup ref: present at the planned commit finishes as cleaned,
    /// proven absent releases, unreadable keeps the claim.
    #[test]
    fn uncertain_answers_are_settled_by_the_backup_ref() {
        let answers = [
            ("timed out", timed_out()),
            ("exit 0, no reports", GitOutput::ok("start: ok\n")),
            ("killed by signal 9", exit(128 + 9)),
        ];
        for (label, answer) in answers {
            // Present: the transaction committed.
            let w = merged_world();
            w.git_run.on(&["config", "--remove-section"], exit(0));
            w.git_run.on(
                &BACKUP_READ,
                GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('a'))),
            );
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: true,
                answer: Some(answer.clone()),
            };
            let out = execute_with(&w, plan, &git).unwrap();
            assert_eq!(out.end, Some(End::Cleaned), "{label}");
            assert!(out.exit.is_some(), "{label}");

            // Absent: it did not.
            let w = merged_world();
            w.git_run.on(&BACKUP_READ, GitOutput::ok(""));
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: false,
                answer: Some(answer.clone()),
            };
            let e = execute_with(&w, plan, &git).unwrap_err();
            assert!(!e.keep_claim, "{label}");

            // Unreadable: keep the claim.
            let w = merged_world();
            w.git_run.on(&BACKUP_READ, exit(128));
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: true,
                answer: Some(answer),
            };
            let e = execute_with(&w, plan, &git).unwrap_err();
            assert!(e.keep_claim, "{label}");
            assert_eq!(e.error.code, ErrorCode::ExternalTool, "{label}");
        }
    }

    /// git's own refusal (exit 128, as `die` gives) proves the abort: release
    /// without reading the backup ref.
    #[test]
    fn git_own_refusal_releases_without_a_read() {
        let w = merged_world();
        let plan = run_plan(&w);
        let git = Uncertain {
            inner: &w.git_run,
            applies: false,
            answer: Some(GitOutput {
                end: GitEnd::Exit(128),
                stdout: b"start: ok\n".to_vec(),
                stderr: b"fatal: unable to write new index".to_vec(),
            }),
        };
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(!e.keep_claim);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args.get(..2) != Some(&BACKUP_READ.map(str::to_owned)[..]))
        );
    }
}
