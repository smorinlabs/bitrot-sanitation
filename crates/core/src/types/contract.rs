//! `assert_object_type_contract` (design §6.3): the properties every
//! `ObjectType` must hold, run against the recording fakes. Frozen by the
//! foundation; each type adds one fixtures file under `crates/core/tests/`
//! (`contract_misc.rs` for `custom` and `cloud`, `contract_path.rs` lane B,
//! `contract_branch.rs` lane C1, `contract_worktree.rs` lane C2).
//!
//! C6 runs through the clean service (lane D) and the integration tests;
//! the registry-wide C3 and C8 tests and the C1 proptests stay in
//! `types/tests.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use super::{
    CheckPorts, ClaimedItem, Condition, ExecCx, Existence, ObjectType, ObjectView, PlanPorts,
    RawLocator, Tri,
};
use crate::clean::walk::{MountTable, walk};
use crate::clean::{CleanEnv, CleanPlan, Effect, RefusalKey, WalkManifest};
use crate::config::{CheckPrMerge, DeleteMode};
use crate::fakes::{
    FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLocks,
    FakeSignals, FakeTrash, FixedClock, FixedTokens, FsOp, RecordingHost,
};
use crate::model::{ObjectId, QuarantineItemId, Status};
use crate::ports::{CleanPorts, EvalPorts, GitClass, OpenDir, Ports};

/// Every fake one contract case runs against.
pub struct ContractWorld {
    /// Filesystem (every filesystem port and the mount table). Shared, so
    /// a fixture's hook can change it: `FakeGitRun::then` for what a git
    /// command does to the tree, `FakeTrash::then` for the Trash.
    pub fs: Arc<FakeFs>,
    /// Semantic git. Shared, so a fixture's hook can change it:
    /// `FakeGitRun::then` for a ref that `execute` deleted.
    pub git: Arc<FakeGit>,
    /// Argument-level git.
    pub git_run: FakeGitRun,
    /// The P03 forge (evaluation).
    pub forge: FakeForge,
    /// The P05 forge effects.
    pub forge_effects: FakeForgeEffects,
    /// The Trash.
    pub trash: FakeTrash,
    /// Locks.
    pub locks: FakeLocks,
    /// Signals.
    pub signals: FakeSignals,
    /// Tokens.
    pub tokens: FixedTokens,
    /// Checkpoints.
    pub checkpoints: FakeCheckpoints,
    /// The pipeline's environment.
    pub env: CleanEnv,
    /// Effective `[clean] check-pr-merge` setting for `check_ports` (`P30`).
    pub check_pr_merge: CheckPrMerge,
    /// Optional resolved delete mode for `check_ports` (`P31`).
    pub delete_mode: Option<DeleteMode>,
    /// The clock.
    pub clock: FixedClock,
}

impl Default for ContractWorld {
    fn default() -> Self {
        let fs = Arc::new(FakeFs::new());
        fs.dir("/db/quarantine").dir("/home/u").dir("/w");
        // The Trash takes the entry away, as the real one does.
        let trash = FakeTrash::new();
        let gone = Arc::clone(&fs);
        trash.then(move |path| {
            gone.remove(path);
        });
        Self {
            fs,
            git: Arc::new(FakeGit::new()),
            git_run: FakeGitRun::new(),
            forge: FakeForge::new(),
            forge_effects: FakeForgeEffects::new(),
            trash,
            locks: FakeLocks::new(),
            signals: FakeSignals::new(),
            tokens: FixedTokens::new(),
            checkpoints: FakeCheckpoints::new(),
            env: CleanEnv {
                db_dir: PathBuf::from("/db"),
                db_file: PathBuf::from("/db/brot.db"),
                uid: FakeFs::UID,
                home: PathBuf::from("/home/u"),
                data_dir: PathBuf::from("/home/u/.local/share/brot"),
                config_paths: Vec::new(),
            },
            check_pr_merge: CheckPrMerge::Auto,
            delete_mode: None,
            clock: FixedClock::default_start(),
        }
    }
}

impl ContractWorld {
    /// The `machine_id` every contract case plans with.
    pub const MACHINE_ID: &'static str = "m1";

    /// The step-6a walk manifest of each root of `plan`, as the pipeline
    /// hands them to `execute`.
    ///
    /// # Panics
    /// When a root that must exist cannot be walked.
    #[must_use]
    pub fn manifests(&self, plan: &CleanPlan) -> Vec<(PathBuf, Option<WalkManifest>)> {
        let mounts = MountTable::read(&*self.fs);
        plan.roots
            .iter()
            .map(|r| {
                let manifest = (!r.must_be_absent).then(|| {
                    let parent = r.path.parent().expect("a root has a parent");
                    let dir = OpenDir::open(&*self.fs, parent).expect("open the root's parent");
                    walk(&*self.fs, &dir, &r.path, &mounts).expect("walk the root")
                });
                (r.path.clone(), manifest)
            })
            .collect()
    }

    /// The P02 local ports.
    #[must_use]
    pub fn ports(&self) -> Ports<'_> {
        Ports {
            fs: &*self.fs,
            git: &*self.git,
        }
    }

    /// The evaluation ports.
    #[must_use]
    pub fn eval_ports(&self) -> EvalPorts<'_> {
        EvalPorts {
            local: self.ports(),
            forge: &self.forge,
        }
    }

    /// The `check` ports.
    #[must_use]
    pub fn check_ports(&self) -> CheckPorts<'_> {
        CheckPorts {
            local: self.ports(),
            at: &*self.fs,
            mounts: &*self.fs,
            git: &self.git_run,
            forge: &self.forge_effects,
            check_pr_merge: self.check_pr_merge,
            delete_mode: self.delete_mode,
            env: &self.env,
        }
    }

    /// The `plan_clean` ports.
    #[must_use]
    pub fn plan_ports(&self) -> PlanPorts<'_> {
        PlanPorts {
            check: self.check_ports(),
            forge: &self.forge_effects,
            machine_id: Self::MACHINE_ID,
        }
    }

    /// Every clean port.
    #[must_use]
    pub fn clean_ports(&self) -> CleanPorts<'_> {
        CleanPorts {
            at: &*self.fs,
            fs: &*self.fs,
            mounts: &*self.fs,
            git: &self.git_run,
            forge: &self.forge_effects,
            trash: &self.trash,
            locks: &self.locks,
            signals: &self.signals,
            tokens: &self.tokens,
            checkpoints: &self.checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &self.env,
        }
    }
}

/// What a successful `execute` leaves behind (C7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Post {
    /// `locate` returns `Gone` (`file`, `directory`, `worktree`, local
    /// `branch`).
    Gone,
    /// `locate` reports the same existence as before (`pr`, a remote
    /// `branch`, `cloud`, `custom`).
    Unchanged,
}

/// One clean a fixture runs end to end through `check`, `plan_clean` and
/// `execute`.
pub struct CleanCase {
    /// A name for failure messages.
    pub label: &'static str,
    /// Builds the world the case runs in.
    pub world: fn() -> ContractWorld,
    /// The object's raw locator.
    pub raw: RawLocator,
    /// The mode passed to `plan_clean`.
    pub mode: DeleteMode,
    /// The keys stage 7 clears (each must be overridable).
    pub cleared: Vec<RefusalKey>,
    /// C7.
    pub post: Post,
    /// The object's stored commands (a cloud object's delete command).
    pub commands: crate::model::ObjectCommands,
}

/// A type's fixtures.
pub struct TypeFixtures {
    /// Builds a world for the C1 and C2 cases.
    pub world: fn() -> ContractWorld,
    /// Inputs the type accepts (C1, C2).
    pub raws: Vec<RawLocator>,
    /// A reference for each condition the type declares (C3: evaluated
    /// against failing ports, each must be `Unknown`).
    pub references: Vec<(crate::model::ConditionKind, String)>,
    /// End-to-end cleans (C4, C5, C7, C9).
    pub cleans: Vec<CleanCase>,
}

/// Run every property of design §6.3 but C6 for the type `make` builds.
///
/// # Panics
/// On the first property the type does not hold.
pub fn assert_object_type_contract<T: ObjectType>(
    label: &str,
    make: impl Fn() -> T,
    fixtures: &TypeFixtures,
) {
    for raw in &fixtures.raws {
        canonicalize_is_idempotent_and_local(label, &make(), &(fixtures.world)(), raw);
    }
    for (kind, reference) in &fixtures.references {
        port_failures_are_unknown(label, &make(), *kind, reference);
    }
    only_declared_conditions(label, &make());
    for case in &fixtures.cleans {
        clean_case(label, &make(), case);
    }
}

/// C1 and C2.
fn canonicalize_is_idempotent_and_local(
    label: &str,
    t: &dyn ObjectType,
    w: &ContractWorld,
    raw: &RawLocator,
) {
    let once = t
        .canonicalize(raw, &w.ports())
        .unwrap_or_else(|e| panic!("{label}: C1 canonicalize {raw:?}: {e:?}"));
    let again = t
        .canonicalize(raw, &w.ports())
        .unwrap_or_else(|e| panic!("{label}: C1 canonicalize again: {e:?}"));
    assert_eq!(once, again, "{label}: C1 deterministic");
    let mut re = raw.clone();
    // A branch re-feeds its `ref`: its `url` field is a remote's URL, and
    // its display text is not a branch name.
    let field = if once.type_key == "branch" {
        once.fields.get("ref")
    } else {
        None
    };
    re.input = field
        .or_else(|| once.fields.get("path"))
        .or_else(|| once.fields.get("url"))
        .or_else(|| once.fields.get("value"))
        .cloned()
        .unwrap_or_else(|| once.display().to_owned());
    if let Ok(twice) = t.canonicalize(&re, &w.ports()) {
        assert_eq!(twice, once, "{label}: C1 idempotent");
    }
    let _ = t.locate(&once, &w.ports());
    assert!(w.forge.calls().is_empty(), "{label}: C2 forge called");
    assert!(
        w.forge_effects.calls().is_empty(),
        "{label}: C2 forge effects called"
    );
    assert!(w.git_run.calls().is_empty(), "{label}: C2 git run called");
    assert!(w.fs.mutations().is_empty(), "{label}: C2 a mutation");
}

/// Ports whose every call fails, for C3.
struct Failing;

fn broken() -> std::io::Error {
    std::io::Error::other("port failed")
}

impl crate::ports::FsPort for Failing {
    fn realpath(&self, _: &std::path::Path) -> std::io::Result<PathBuf> {
        Err(broken())
    }
    fn lstat(&self, _: &std::path::Path) -> std::io::Result<Option<crate::ports::FileKind>> {
        Err(broken())
    }
    fn file_id(&self, _: &std::path::Path) -> std::io::Result<Option<crate::ports::FileId>> {
        Err(broken())
    }
    fn dir_entries(&self, _: &std::path::Path) -> std::io::Result<Vec<(std::ffi::OsString, u64)>> {
        Err(broken())
    }
}

impl crate::ports::GitPort for Failing {
    fn common_dir(&self, _: &std::path::Path) -> std::io::Result<PathBuf> {
        Err(broken())
    }
    fn toplevel(&self, _: &std::path::Path) -> std::io::Result<PathBuf> {
        Err(broken())
    }
    fn remote_url(&self, _: &std::path::Path, _: &str) -> std::io::Result<String> {
        Err(broken())
    }
    fn ref_exists(&self, _: &std::path::Path, _: &str) -> std::io::Result<bool> {
        Err(broken())
    }
    fn is_ancestor(&self, _: &std::path::Path, _: &str, _: &str) -> std::io::Result<bool> {
        Err(broken())
    }
    fn symbolic_ref(&self, _: &std::path::Path, _: &str) -> std::io::Result<Option<String>> {
        Err(broken())
    }
    fn rev_parse(&self, _: &std::path::Path, _: &str) -> std::io::Result<Option<String>> {
        Err(broken())
    }
    fn linked_worktrees(&self, _: &std::path::Path) -> std::io::Result<Vec<PathBuf>> {
        Err(broken())
    }
    fn local_branches(&self, _: &std::path::Path) -> std::io::Result<Vec<String>> {
        Err(broken())
    }
    fn patches_in_base(&self, _: &std::path::Path, _: &str, _: &str) -> std::io::Result<bool> {
        Err(broken())
    }
    fn commit_exists(&self, _: &std::path::Path, _: &str) -> std::io::Result<bool> {
        Err(broken())
    }
    fn first_parent_commits(
        &self,
        _: &std::path::Path,
        _: &str,
        _: &str,
    ) -> std::io::Result<Vec<String>> {
        Err(broken())
    }
}

impl crate::ports::ForgePort for Failing {
    fn pr_state(&self, _: &str) -> std::io::Result<crate::ports::PrState> {
        Err(broken())
    }
}

/// C3: `evaluate` never fails, and a port failure is `Unknown`.
fn port_failures_are_unknown(
    label: &str,
    t: &dyn ObjectType,
    kind: crate::model::ConditionKind,
    reference: &str,
) {
    assert!(
        t.conditions().contains(&kind),
        "{label}: C3 fixture names {kind}, which the type does not declare"
    );
    let got = t.evaluate(
        &Condition { kind, reference },
        &EvalPorts {
            local: Ports {
                fs: &Failing,
                git: &Failing,
            },
            forge: &Failing,
        },
    );
    assert!(
        matches!(got, Tri::Unknown(_)),
        "{label}: C3 {kind}: {got:?}"
    );
}

/// C8 for one type.
fn only_declared_conditions(label: &str, t: &dyn ObjectType) {
    let w = ContractWorld::default();
    for &kind in crate::model::ConditionKind::ALL {
        if t.conditions().contains(&kind) {
            continue;
        }
        let got = t.evaluate(
            &Condition {
                kind,
                reference: "x",
            },
            &w.eval_ports(),
        );
        assert!(
            matches!(got, Tri::Unknown(_)),
            "{label}: C8 {kind}: {got:?}"
        );
    }
    assert!(w.forge.calls().is_empty(), "{label}: C8 touched the forge");
}

/// C4, C5, C7 and C9 for one case.
fn clean_case(label: &str, t: &dyn ObjectType, case: &CleanCase) {
    let label = format!("{label}/{}", case.label);
    let w = (case.world)();
    let loc = t
        .canonicalize(&case.raw, &w.ports())
        .unwrap_or_else(|e| panic!("{label}: canonicalize: {e:?}"));
    let before = t.locate(&loc, &w.ports()).ok();
    let obj = ObjectView {
        id: ObjectId(1),
        locator: &loc,
        stored: Status::Active,
        commands: &case.commands,
    };
    let check_ports = CheckPorts {
        delete_mode: Some(case.mode),
        ..w.check_ports()
    };
    let plan_ports = PlanPorts {
        check: check_ports,
        forge: &w.forge_effects,
        machine_id: ContractWorld::MACHINE_ID,
    };
    let check = t
        .check(&obj, &check_ports)
        .unwrap_or_else(|e| panic!("{label}: check: {e:?}"));
    for r in &check.refusals {
        assert!(
            case.cleared.contains(&r.key),
            "{label}: C9 the fixture must clear {} to execute",
            r.key
        );
        assert!(
            !r.key.never_overridable(),
            "{label}: C9 {} cannot be cleared",
            r.key
        );
    }
    let p1 = t
        .plan_clean(&obj, case.mode, &plan_ports)
        .unwrap_or_else(|e| panic!("{label}: plan_clean: {e:?}"));
    let p2 = t
        .plan_clean(&obj, case.mode, &plan_ports)
        .unwrap_or_else(|e| panic!("{label}: plan_clean again: {e:?}"));
    assert_eq!(p1, p2, "{label}: C5 two plans differ");
    assert!(
        w.fs.mutations().is_empty(),
        "{label}: C5 plan_clean mutated"
    );
    assert!(
        w.git_run
            .calls()
            .iter()
            .all(|c| matches!(c.class, GitClass::Read | GitClass::Completeness)),
        "{label}: C5 plan_clean ran a writing git call"
    );
    assert!(
        w.forge_effects
            .calls()
            .iter()
            .all(|(verb, _)| matches!(verb.as_str(), "view" | "list-branch-prs")),
        "{label}: C5 plan_clean mutated on the forge"
    );
    let gate = crate::clean::overrides::gate(&check.refusals, &case.cleared);
    let approved = if p1.claims() {
        crate::clean::policy::approve_claimed(
            p1.clone(),
            &check.refusals,
            &gate,
            check.stale_entry,
            &crate::clean::policy::PolicyDecision::Proceed,
            false,
        )
        .expect("contract test plan passes policy seal")
    } else {
        crate::clean::policy::approve_print_only(p1.clone(), &gate)
            .expect("contract test print plan passes policy seal")
    };
    let host = RecordingHost::new();
    let ports = w.clean_ports();
    let token = "0".repeat(32);
    let quarantines = p1.effects.iter().any(|e| {
        matches!(
            e,
            Effect::Quarantine { .. } | Effect::Unlink { .. } | Effect::GitWorktreeArchive { .. }
        )
    });
    let manifests = w.manifests(&p1);
    let cx = ExecCx {
        ports: &ports,
        host: &host,
        object: obj.id,
        type_key: t.key(),
        item: quarantines.then_some(ClaimedItem {
            id: QuarantineItemId(1),
            attempt_token: &token,
        }),
        clock: &w.clock,
        brot_version: "0.5.0",
        manifests: &manifests,
    };
    let outcome = t
        .execute(&approved, &cx)
        .unwrap_or_else(|e| panic!("{label}: C9 execute failed: {e:?}"));
    footprint(&label, &w, &p1);
    if !p1.claims() {
        assert!(
            outcome.end.is_none(),
            "{label}: a print-only plan finishes nothing"
        );
        assert!(
            w.fs.mutations().is_empty(),
            "{label}: C7 a print-only plan mutated"
        );
    }
    let after = t.locate(&loc, &w.ports()).ok();
    match case.post {
        Post::Gone => assert_eq!(after, Some(Existence::Gone), "{label}: C7"),
        Post::Unchanged => assert_eq!(after, before, "{label}: C7"),
    }
}

/// C4: every filesystem mutation is inside a planned quarantine area,
/// except a rename between a root and its area (a capture or a move back)
/// and the flush of a root's parent; a git write needs a git footprint; a
/// PR is closed only by `GhPrClose`; nothing is fetched or pushed.
fn footprint(label: &str, w: &ContractWorld, plan: &CleanPlan) {
    let in_area = |p: &PathBuf| plan.captures.iter().any(|c| p.starts_with(&c.area_dir));
    let is_root = |p: &PathBuf| plan.roots.iter().any(|r| r.path == *p);
    let is_root_parent = |p: &PathBuf| {
        plan.roots
            .iter()
            .any(|r| r.path.parent() == Some(p.as_path()))
    };
    for call in w.fs.mutations() {
        let ok = match (call.op, &call.to) {
            // A capture (root to item) or a move back (item to root).
            (FsOp::RenameExcl, Some(to)) => {
                (is_root(&call.path) && in_area(to)) || (in_area(&call.path) && is_root(to))
            }
            // Capture step 6 flushes the original's parent and `item/`; a
            // central area created on first use is flushed into `<db-dir>`.
            (FsOp::SyncDir, _) => {
                in_area(&call.path) || is_root_parent(&call.path) || call.path == w.env.db_dir
            }
            _ => in_area(&call.path),
        };
        assert!(ok, "{label}: C4 {call:?} outside the plan");
    }
    let writes = w
        .git_run
        .calls()
        .into_iter()
        .filter(|c| matches!(c.class, GitClass::Write | GitClass::WorktreeRemove))
        .count();
    if plan.git.is_none() {
        assert_eq!(writes, 0, "{label}: C4 a git write without a git footprint");
    }
    let closes = w
        .forge_effects
        .calls()
        .into_iter()
        .filter(|(verb, _)| verb == "close")
        .count();
    let planned = plan
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::GhPrClose { .. }))
        .count();
    assert_eq!(closes, planned, "{label}: C4 PR closes");
    let has_remote_delete = plan
        .effects
        .iter()
        .any(|e| matches!(e, Effect::GitBranchDeleteRemote { .. }));
    if !has_remote_delete {
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| !matches!(c.args.first().map(String::as_str), Some("fetch" | "push"))),
            "{label}: C4 brot fetches and pushes only for GitBranchDeleteRemote"
        );
    }
}
