//! The `ObjectType` seam (design §6, D-20).
//!
//! P02 declared the "list/locate" part of the trait: `key`, `canonicalize`,
//! `locate`, and `conditions`; P03 added `evaluate` and `discover`. P05
//! adds `check`, `plan_clean` and `execute`, each with a default body, so
//! the clean code of every type lives under [`crate::clean`].

mod cloud;
pub mod contract;
mod custom;
mod git;
mod path;
mod pr;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::clean::{
    ApprovedPlan, CleanEnv, CleanOutcome, CleanPlan, ExecFailure, TypeCheck, WalkManifest,
};
use crate::config::{CheckPrMerge, DeleteMode};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ConditionKind, ObjectId, QuarantineItemId, Status};
use crate::ports::{
    CleanPorts, Clock, EvalPorts, ForgeEffects, FsAtPort, GitRunPort, MountPort, Ports,
};

pub use cloud::CloudType;
pub use custom::CustomType;
pub(crate) use git::strip_credentials;
pub use git::{
    BranchMergedRef, BranchType, WorktreeType, branch_merged_reference, is_legacy_branch_merged,
    local_branch_locator_key, remote_branch_locator_key,
};
pub use path::{PathType, containing_directory_missing, is_location_missing};
pub use pr::{PrType, canonical_pr_url, canonical_pr_url_or_api, pr_locator_key};

/// Raw user or hook input for one locator.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RawLocator {
    /// The positional locator as given.
    pub input: String,
    /// The caller's working directory, for relative paths; `None` when it
    /// cannot be read (for example, it was deleted).
    pub cwd: Option<PathBuf>,
    /// `--subtype` (custom).
    pub subtype: Option<String>,
    /// `--repo` (branch); defaults to `cwd`.
    pub repo: Option<PathBuf>,
    /// `--remote` (branch).
    pub remote: Option<String>,
}

impl RawLocator {
    /// Raw input with no type-specific options.
    pub fn new(input: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self::with_cwd(input, Some(cwd.into()))
    }

    /// Raw input with no type-specific options and a working directory
    /// that may be unreadable.
    pub fn with_cwd(input: impl Into<String>, cwd: Option<PathBuf>) -> Self {
        Self {
            input: input.into(),
            cwd,
            subtype: None,
            repo: None,
            remote: None,
        }
    }

    /// The working directory, for resolving a relative path.
    ///
    /// # Errors
    /// `BROT101` when it cannot be read.
    pub fn require_cwd(&self) -> Result<&Path, BrotError> {
        self.cwd.as_deref().ok_or_else(no_cwd)
    }
}

/// `BROT101`: a relative path must be resolved, but the working directory
/// cannot be read.
fn no_cwd() -> BrotError {
    BrotError::new(ErrorCode::Io, "the current directory cannot be read")
        .with_hint("it may have been deleted; cd to an existing directory and retry")
}

/// A canonical, exact locator (FR-OBJ-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    /// The type key, also the `locator_key` prefix.
    pub type_key: &'static str,
    /// Subtype (custom).
    pub subtype: Option<String>,
    /// The canonical form as one string, for example `file:/a/b`.
    pub key: String,
    /// The locator's fields.
    pub fields: BTreeMap<String, String>,
}

impl Locator {
    /// The locator without its `<type>:` prefix, for display.
    #[must_use]
    pub fn display(&self) -> &str {
        display_locator(&self.key)
    }

    /// The fields as JSON text (`objects.locator_json`).
    #[must_use]
    pub fn json(&self) -> String {
        let map: serde_json::Map<String, Value> = self
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        Value::Object(map).to_string()
    }
}

impl Locator {
    /// Rebuild a locator from a stored object row's columns.
    ///
    /// # Errors
    /// `BROT000` when `locator_json` is not a JSON object of strings.
    pub fn from_stored(
        type_key: &'static str,
        subtype: Option<String>,
        key: &str,
        json: &str,
    ) -> Result<Self, BrotError> {
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("stored locator_json is malformed: {json}"),
            )
        };
        let map: serde_json::Map<String, Value> = serde_json::from_str(json).map_err(|_| bad())?;
        let fields = map
            .into_iter()
            .map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())).ok_or_else(bad))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            type_key,
            subtype,
            key: key.to_owned(),
            fields,
        })
    }
}

/// A stored `locator_key` without its `<type>:` prefix.
#[must_use]
pub fn display_locator(key: &str) -> &str {
    key.split_once(':').map_or(key, |(_, rest)| rest)
}

/// Whether the thing a locator names exists now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existence {
    /// It exists.
    Exists,
    /// It is gone.
    Gone,
    /// It cannot be checked locally, with the reason.
    Unknown(String),
}

/// The result of evaluating a condition (design §6.1): never an error.
/// A port failure is `Unknown` with its reason (contract C3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tri {
    /// The condition holds.
    True,
    /// The condition does not hold.
    False,
    /// The condition does not hold, with a reason worth showing.
    FalseBecause(String),
    /// It could not be decided, with the reason.
    Unknown(String),
}

impl Tri {
    /// The stored `blockers.last_result` text.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Tri::True => "true",
            Tri::False | Tri::FalseBecause(_) => "false",
            Tri::Unknown(_) => "unknown",
        }
    }
}

/// A checked blocker's condition and its stored exact reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Condition<'a> {
    /// The condition kind.
    pub kind: ConditionKind,
    /// The canonical reference stored with the blocker.
    pub reference: &'a str,
}

/// The built-in type that evaluates `kind` (design §6.2); `None` for
/// `object-cleaned`, which core evaluates from the store.
#[must_use]
pub const fn condition_owner(kind: ConditionKind) -> Option<&'static str> {
    match kind {
        ConditionKind::PathAbsent => Some("file"),
        ConditionKind::BranchMerged => Some("branch"),
        ConditionKind::PrMergedOrClosed => Some("pr"),
        ConditionKind::CloudGone => Some("cloud"),
        ConditionKind::ObjectCleaned => None,
    }
}

/// Evaluate `cond` through `t`, but only when `t` declares it (contract
/// C8): an undeclared condition is `Unknown` and touches no port.
pub fn evaluate_declared(t: &dyn ObjectType, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
    if t.conditions().contains(&cond.kind) {
        t.evaluate(cond, ports)
    } else {
        not_declared(t.key(), cond.kind)
    }
}

pub(crate) fn not_declared(key: &str, kind: ConditionKind) -> Tri {
    Tri::Unknown(format!("type {key} does not evaluate {kind}"))
}

/// The object a clean method works on (design §6.1).
#[derive(Debug, Clone, Copy)]
pub struct ObjectView<'a> {
    /// Its ID.
    pub id: ObjectId,
    /// Its stored locator.
    pub locator: &'a Locator,
    /// Its stored status (stage 1 admitted it).
    pub stored: Status,
    /// Its stored commands (`cloud` only; [`ObjectCommands::NONE`]
    /// elsewhere): the cloud plan prints the delete command (design §11).
    pub commands: &'a crate::model::ObjectCommands,
}

/// The ports `check` may use: local reads plus read-only forge checks for
/// `pr` state (P27) and local-branch PR merge auto-checks when
/// `check_pr_merge == Auto` (P30) (design §6.1, §9.1 "Network"; local git
/// calls set `GIT_NO_LAZY_FETCH=1`).
#[derive(Clone, Copy)]
pub struct CheckPorts<'a> {
    /// The P02 local ports.
    pub local: Ports<'a>,
    /// Handle-relative reads.
    pub at: &'a dyn FsAtPort,
    /// The mount table.
    pub mounts: &'a dyn MountPort,
    /// Argument-level git.
    pub git: &'a dyn GitRunPort,
    /// The forge, for read-only PR state and branch-PR checks during `check`
    /// (design §6.1, P27, P30).
    pub forge: &'a dyn ForgeEffects,
    /// Effective `[clean] check-pr-merge` setting (`auto` or `never`, P30).
    pub check_pr_merge: CheckPrMerge,
    /// Resolved delete mode for this object, when known (`P31` remote branches
    /// stay local-only in `print` mode and probe the remote + GitHub PRs in
    /// `backup-ref` / `hard` modes).
    pub delete_mode: Option<DeleteMode>,
    /// What the facade resolved once.
    pub env: &'a CleanEnv,
}

/// The ports `plan_clean` may use: [`CheckPorts`] plus the forge, for the
/// stage-5 PR state read only.
#[derive(Clone, Copy)]
pub struct PlanPorts<'a> {
    /// The check ports.
    pub check: CheckPorts<'a>,
    /// The forge.
    pub forge: &'a dyn ForgeEffects,
    /// The registry's `machine_id` (`meta.machine_id`): part of a planned
    /// capture's attempt path and of its `record.json`. The pipeline reads
    /// it from the store.
    pub machine_id: &'a str,
}

/// The quarantine row step 10a wrote for this clean (`quarantine`, `hard`).
#[derive(Debug, Clone, Copy)]
pub struct ClaimedItem<'a> {
    /// The row, the `<n>` of the attempt directory.
    pub id: QuarantineItemId,
    /// Its `attempt_token`, also written in `record.json`.
    pub attempt_token: &'a str,
}

/// What `execute` runs with (plan choice O2).
#[derive(Clone, Copy)]
pub struct ExecCx<'a> {
    /// Every clean port.
    pub ports: &'a CleanPorts<'a>,
    /// The pipeline's callbacks: markers, the step-10b repeat, signals.
    pub host: &'a dyn ExecHost,
    /// The object being cleaned.
    pub object: ObjectId,
    /// Its type key (`record.json`'s `object_type`).
    pub type_key: &'a str,
    /// The `pending` row, for `quarantine` and `hard`.
    pub item: Option<ClaimedItem<'a>>,
    /// The clock (`record.json`'s `captured_at`).
    pub clock: &'a dyn Clock,
    /// brot's version (`record.json`'s `brot_version`).
    pub brot_version: &'a str,
    /// Each root with the walk manifest that step 6a recorded and step 10b
    /// confirmed; `None` for a root that must be absent. A capture compares
    /// against it (design §9.5 "Capture, then verify"). An effect that
    /// finds no entry for its root refuses with `BROT509`.
    pub manifests: &'a [(PathBuf, Option<WalkManifest>)],
}

/// The pipeline side of `execute` (plan choice O2): the store writes an
/// effect needs between two of its steps, so `execute` itself never holds a
/// store.
pub trait ExecHost {
    /// Commit a phase marker in its own transaction.
    ///
    /// # Errors
    /// The commit failed: the step it permits must not run.
    fn mark(&self, marker: crate::clean::PhaseMarker) -> Result<(), BrotError>;

    /// Capture step 3: `capture_started_at`, the area ID and the item path,
    /// in one transaction.
    ///
    /// # Errors
    /// The commit failed: the capture rename must not run.
    fn capture_started(&self, area_id: &str, item_path: &Path) -> Result<(), BrotError>;

    /// Record the quarantined item's payload byte size (migration 9, P29)
    /// before committing `PhaseMarker::Verified`.
    ///
    /// # Errors
    /// The commit failed.
    fn set_quarantine_size(&self, _size_bytes: i64) -> Result<(), BrotError> {
        Ok(())
    }

    /// Repeat step 10b in full (design §6.2 "Worktree removal", item 2):
    /// the type check and the walk of every root, compared with step 10b.
    /// `Ok` carries a check whose refusal keys stage 7 all cleared.
    ///
    /// # Errors
    /// `BROT509` when the check raises a refusal key that stage 7 did not
    /// clear, or the walk differs; another code when the check could not
    /// run.
    fn reverify(&self) -> Result<TypeCheck, BrotError>;

    /// The pending signal's code (`BROT901`, `BROT902` or `BROT903`), if
    /// any.
    fn interrupted(&self) -> Option<ErrorCode>;

    /// A test boundary of design §8.3.
    fn checkpoint(&self, at: crate::clean::Checkpoint);
}

/// One object type (design §6.1).
pub trait ObjectType: Send + Sync {
    /// The stable type key stored in `objects.type`.
    fn key(&self) -> &'static str;

    /// Raw input to the canonical, exact locator (FR-OBJ-2). Local,
    /// non-network reads only; idempotent (contract C1).
    ///
    /// # Errors
    /// `BROT201` for input this type cannot accept; `BROT103` when a local
    /// tool (`git`) fails; `BROT101` for other I/O failures.
    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError>;

    /// Whether the located thing exists now. Local reads only.
    ///
    /// # Errors
    /// An I/O or tool failure that is not a plain "absent".
    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError>;

    /// The checked-blocker conditions this type evaluates (FR-OBJ-7).
    fn conditions(&self) -> &'static [ConditionKind] {
        &[]
    }

    /// Evaluate a checked-blocker condition this type declares in
    /// [`ObjectType::conditions`] (FR-OBJ-7). Never fails: a port failure is
    /// [`Tri::Unknown`] (contract C3). A condition the type does not declare
    /// is `Unknown` without any port call (contract C8).
    fn evaluate(&self, cond: &Condition<'_>, _ports: &EvalPorts<'_>) -> Tri {
        not_declared(self.key(), cond.kind)
    }

    /// Unregistered things of this type near the registered locators
    /// `near` (FR-STAT-3), as canonical locators. Local reads only; the
    /// caller drops the ones already registered. One result per item (or
    /// per repository that cannot be listed), so a failure hides nothing
    /// else. Default: none.
    fn discover(&self, _near: &[Locator], _ports: &Ports<'_>) -> Vec<Result<Locator, BrotError>> {
        Vec::new()
    }

    /// The type check (FR-DEL-4; stage 4 via step 2e, and step 10b). Local
    /// reads only, except `pr` (which reads live PR state via
    /// [`CheckPorts::forge`], P27) and local `branch` (optional fallback PR
    /// merge check when [`CheckPorts::check_pr_merge`] is `Auto`, P30; design
    /// §9.1 "Network"). Default: not built.
    ///
    /// # Errors
    /// `BROT101`/`BROT103` when the check cannot run; `BROT102`/`BROT401` from
    /// a forge state read.
    fn check(
        &self,
        _obj: &ObjectView<'_>,
        _ports: &CheckPorts<'_>,
    ) -> Result<TypeCheck, BrotError> {
        Err(crate::clean::not_built(&format!(
            "the {} type check",
            self.key()
        )))
    }

    /// The exact effects a clean would perform and the roots they may
    /// touch (stage 5). Pure with respect to mutation (C5). Default: not
    /// built.
    ///
    /// # Errors
    /// `BROT101` (I/O), `BROT102` (network, PR state only), `BROT103`.
    fn plan_clean(
        &self,
        _obj: &ObjectView<'_>,
        _mode: DeleteMode,
        _ports: &PlanPorts<'_>,
    ) -> Result<CleanPlan, BrotError> {
        Err(crate::clean::not_built(&format!("the {} plan", self.key())))
    }

    /// Execute an approved plan, performing only its effects (C4). Default:
    /// the shared interpreter [`crate::clean::effects::run`].
    ///
    /// # Errors
    /// A failure before a point of no return.
    fn execute(&self, plan: &ApprovedPlan, cx: &ExecCx<'_>) -> Result<CleanOutcome, ExecFailure> {
        crate::clean::effects::run(plan, cx)
    }
}

/// The registration bus (design §6.1): every type is looked up here.
#[derive(Default)]
pub struct TypeRegistry {
    types: BTreeMap<&'static str, Box<dyn ObjectType>>,
}

impl TypeRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a type, replacing any with the same key.
    pub fn register(&mut self, t: Box<dyn ObjectType>) {
        self.types.insert(t.key(), t);
    }

    /// The type with this key.
    ///
    /// # Errors
    /// `BROT201` naming the known types.
    pub fn get(&self, key: &str) -> Result<&dyn ObjectType, BrotError> {
        self.types.get(key).map(AsRef::as_ref).ok_or_else(|| {
            BrotError::new(ErrorCode::Usage, format!("unknown object type '{key}'"))
                .with_hint(format!("known types: {}", self.keys().join(", ")))
        })
    }

    /// Registered keys, sorted.
    #[must_use]
    pub fn keys(&self) -> Vec<&'static str> {
        self.types.keys().copied().collect()
    }
}

/// Register every built-in type. The composition root calls this; nothing
/// else names the concrete types.
pub fn register_builtin_types(registry: &mut TypeRegistry) {
    registry.register(Box::new(PathType::FILE));
    registry.register(Box::new(PathType::DIRECTORY));
    registry.register(Box::new(WorktreeType));
    registry.register(Box::new(BranchType));
    registry.register(Box::new(PrType));
    registry.register(Box::new(CloudType));
    registry.register(Box::new(CustomType));
}

/// A registry holding the built-in types.
#[must_use]
pub fn builtin_registry() -> TypeRegistry {
    let mut r = TypeRegistry::new();
    register_builtin_types(&mut r);
    r
}

pub(crate) fn usage(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

pub(crate) fn locator(
    type_key: &'static str,
    subtype: Option<String>,
    key_body: &str,
    fields: impl IntoIterator<Item = (&'static str, String)>,
) -> Locator {
    Locator {
        type_key,
        subtype,
        key: format!("{type_key}:{key_body}"),
        fields: fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
    }
}

#[cfg(test)]
mod tests;
