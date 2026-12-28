//! Stored cleanup policy enforcement (`Q3.B` / `Q4.A`), risk classification,
//! sealed [`ApprovedPlan`], canonical `plan_fingerprint` hashing, and
//! [`verify_expected_plan`] (ADR-0001 §3.2 item 4, §5; design §9, §13).
//!
//! Shared identically by `brot object clean` and `brot sweep`. Keeps
//! `bitrot-sanitation-core` `sha2`-free by delegating SHA-256 hashing to
//! [`DigestPort`] and [`FsAtPort::file_digest`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::ignored::IgnoredLossReport;
use super::model::{
    CleanPlan, Effect, PreGateRefusal, Refusal, RefusalKey, RiskClass, WalkManifest,
};
use super::overrides::Gate;
use crate::config::{CleanPolicy, DeleteMode};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, Source};
use crate::ports::{DigestPort, FileKind, FsAtPort, OpenDir};

/// Current canonical `plan_fingerprint` payload schema version.
pub const PLAN_FINGERPRINT_SCHEMA: u32 = 1;

/// A plan approved by the policy pipeline: the only input `ObjectType::execute`
/// accepts.
///
/// Both its fields and its constructors are sealed private to the policy
/// pipeline so callers outside `bitrot-sanitation-core` cannot fabricate or
/// mutate an `ApprovedPlan` to bypass Stage 7 overrides, Stage 9 policy
/// enforcement, or `--expect-plan` verification.
///
/// Direct struct construction fails to compile:
///
/// ```compile_fail
/// use bitrot_sanitation_core::clean::{ApprovedPlan, CleanPlan};
/// let _ = ApprovedPlan {
///     plan: CleanPlan::default(),
///     cleared: Vec::new(),
/// };
/// ```
///
/// Mutating the inner plan fails to compile:
///
/// ```compile_fail
/// use bitrot_sanitation_core::clean::ApprovedPlan;
/// fn tamper(a: &mut ApprovedPlan) {
///     a.plan.effects.clear();
/// }
/// ```
///
/// Calling `CleanPlan::approve` outside the crate fails to compile:
///
/// ```compile_fail
/// use bitrot_sanitation_core::clean::CleanPlan;
/// let _ = CleanPlan::default().approve(&[]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedPlan {
    plan: CleanPlan,
    cleared: Vec<RefusalKey>,
}

impl ApprovedPlan {
    /// The approved clean plan, with effect variants resolved for any cleared
    /// refusal keys (read-only).
    #[must_use]
    pub const fn plan(&self) -> &CleanPlan {
        &self.plan
    }

    /// The refusal keys cleared by Stage 7 (read-only).
    #[must_use]
    pub fn cleared(&self) -> &[RefusalKey] {
        &self.cleared
    }
}

/// Seal a non-claiming print-only plan (`Effect::PrintCommand`).
///
/// # Errors
/// `BROT503`/`BROT504`/`BROT506` when `gate` has uncleared refusals;
/// `BROT000` if `plan` takes a claim.
pub(crate) fn approve_print_only(plan: CleanPlan, gate: &Gate) -> Result<ApprovedPlan, BrotError> {
    if let Some(err) = gate.error() {
        return Err(err);
    }
    if plan.claims() {
        return Err(BrotError::new(
            ErrorCode::Unexpected,
            "approve_print_only called on a claiming plan",
        ));
    }
    Ok(ApprovedPlan {
        plan: plan.with_cleared_variants(&gate.cleared),
        cleared: gate.cleared.clone(),
    })
}

/// Seal a claiming plan ONLY after Stage 7 cleared every refusal, risk is not
/// `hard-stop`, and Stage 9 policy evaluation authorized execution (either
/// directly via [`PolicyDecision::Proceed`] or via an affirmative interactive
/// prompt).
///
/// # Errors
/// Returns the gate error, hard-stop `BROT505`, or policy refusal error if
/// any precondition is not satisfied.
pub(crate) fn approve_claimed(
    plan: CleanPlan,
    collected: &[Refusal],
    gate: &Gate,
    stale_entry: bool,
    decision: &PolicyDecision,
    interactive_confirmed: bool,
) -> Result<ApprovedPlan, BrotError> {
    if let Some(err) = gate.error() {
        return Err(err);
    }
    if classify_plan(&plan, collected, stale_entry) == RiskClass::HardStop {
        return Err(BrotError::new(
            ErrorCode::DenyList,
            "hard-stop refusal cannot be sealed into an ApprovedPlan",
        ));
    }
    match decision {
        PolicyDecision::Proceed => {}
        PolicyDecision::PromptObject | PolicyDecision::PromptBatch if interactive_confirmed => {}
        PolicyDecision::PromptObject | PolicyDecision::PromptBatch => {
            return Err(BrotError::new(
                ErrorCode::ConsentUnavailable,
                "interactive confirmation was not granted",
            ));
        }
        PolicyDecision::Refuse(err) => return Err(err.clone()),
    }
    Ok(ApprovedPlan {
        plan: plan.with_cleared_variants(&gate.cleared),
        cleared: gate.cleared.clone(),
    })
}

/// Seal a plan in tests (`crates/core` unit tests and `test-util` downstream
/// integration tests for individual `ObjectType::execute` adapters).
#[cfg(any(test, feature = "test-util"))]
#[must_use]
pub(crate) fn approve_for_test(plan: CleanPlan, cleared: &[RefusalKey]) -> ApprovedPlan {
    ApprovedPlan {
        plan: plan.with_cleared_variants(cleared),
        cleared: cleared.to_vec(),
    }
}

/// Seal a pre-mutated `CleanPlan` without running `with_cleared_variants`
/// (unit tests verifying defense-in-depth inside effects).
#[cfg(test)]
#[must_use]
pub(crate) fn approve_raw_for_test(plan: CleanPlan, cleared: &[RefusalKey]) -> ApprovedPlan {
    ApprovedPlan {
        plan,
        cleared: cleared.to_vec(),
    }
}

/// Classify a clean plan into `low`, `soft-risk`, or `hard-stop` (DEP-15).
///
/// - Any non-overridable refusal (`RefusalKey::never_overridable`, or
///   `BROT504:submodules` on a stale worktree entry) is `hard-stop`.
/// - Any overridable refusal (whether uncleared or cleared by `--override`)
///   or irreversible hard deletion (`DeleteMode::Hard` / `Effect::Unlink`)
///   is `soft-risk`.
/// - Otherwise (all checks passed, zero refusals, reversible/print-only
///   effect) is `low`.
#[must_use]
pub fn classify_plan(plan: &CleanPlan, collected: &[Refusal], stale_entry: bool) -> RiskClass {
    if collected
        .iter()
        .any(|r| r.key.risk_class(stale_entry) == RiskClass::HardStop)
    {
        return RiskClass::HardStop;
    }
    if !collected.is_empty() {
        return RiskClass::SoftRisk;
    }
    if plan.mode == Some(DeleteMode::Hard)
        || plan
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Unlink { .. }))
    {
        return RiskClass::SoftRisk;
    }
    RiskClass::Low
}

/// Canonical caller label logged in `action_log.detail["caller"]` (`Q3.B`).
///
/// `--on-behalf-of user` (`Source::AgentRequested`) is demoted to a logged
/// audit hint and reports `"caller": "agent"`.
#[must_use]
pub const fn audit_caller_label(source: Source) -> &'static str {
    match source {
        Source::Human => "human",
        Source::Agent | Source::AgentRequested => "agent",
        Source::Hook => "hook",
        Source::Unattributed => "unattributed",
    }
}

/// Optional logged audit hint for `--on-behalf-of user` (`Q3.B`). Never
/// weakens policy.
#[must_use]
pub const fn on_behalf_of_hint(source: Source) -> Option<&'static str> {
    match source {
        Source::AgentRequested => Some("user"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Shared canonical plan_fingerprint serializer + verify_expected_plan
// (ADR-0001 §3.2 item 4, §5 Q3.B)
// ---------------------------------------------------------------------------

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn encode_rel_path(rel: &Path) -> String {
    match rel.to_str() {
        Some(s) => format!("u:{s}"),
        None => format!("b:{}", hex_lower(rel.as_os_str().as_encoded_bytes())),
    }
}

const fn file_kind_label(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "file",
        FileKind::Dir => "dir",
        FileKind::Symlink => "symlink",
        FileKind::Other => "other",
    }
}

/// One canonically serialized walked entry with streaming SHA-256 content
/// digest for regular files.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CanonicalWalkEntry {
    /// Collision-free relative path encoding (`u:<utf8>` or `b:<hex>`).
    pub rel: String,
    /// `"file"`, `"dir"`, `"symlink"`, or `"other"`.
    pub kind: &'static str,
    /// File/symlink byte size (`0` for directories so filesystem-specific
    /// directory block sizes never cause spurious fingerprint drift).
    pub size: u64,
    /// Lowercase hex of symlink target bytes (`None` for non-symlinks).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_target_hex: Option<String>,
    /// Lowercase hex SHA-256 content digest from [`FsAtPort::file_digest`]
    /// (`Some` for regular files).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
}

/// Content-hashed filesystem manifest for one root of a plan.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CanonicalRootManifest {
    /// Canonical root path.
    pub root: String,
    /// Whether the plan requires the root to be absent (stale worktree).
    pub must_be_absent: bool,
    /// Sorted entries under `root` (including the root itself).
    pub entries: Vec<CanonicalWalkEntry>,
}

/// One live Git SHA or forge state bound into `plan_fingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CanonicalGitSha {
    /// Role (`head`, `branch`, `remote`, `tracking`, `backup-ref`, `pr-state`).
    pub kind: String,
    /// Ref/target identifier.
    pub name: String,
    /// Live SHA or terminal state value.
    pub value: String,
}

/// One collected refusal bound into `plan_fingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CanonicalRefusal {
    /// Refusal key (`BROT504:dirty-tree`, ...).
    pub key: RefusalKey,
    /// Risk class.
    pub risk_class: RiskClass,
    /// Whether cleared by `--override`.
    pub cleared: bool,
    /// Human message.
    pub message: String,
    /// Evidence lines.
    pub evidence: Vec<String>,
}

/// One ordered planned effect serialized deterministically without timestamps
/// or ephemeral temp paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanonicalEffect {
    /// Effect variant name (`Quarantine`, `GitWorktreeArchive`, ...).
    pub name: String,
    /// Canonical effect payload (deterministic `BTreeMap`-backed JSON).
    pub fields: serde_json::Value,
}

/// Canonical per-target inputs for `plan_fingerprint` (shared between
/// `brot object clean` and `brot sweep`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CanonicalTarget {
    /// Exact worker, receipt and object generation on a delegated preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<crate::service::handoff::Binding>,
    /// Target object ID.
    pub id: ObjectId,
    /// Object type key (`file`, `directory`, `worktree`, `branch`, `remote-branch`, `pr`, `cloud`, `custom`).
    pub type_key: String,
    /// Canonical stored locator key (`objects.locator_key`).
    pub canonical_locator: String,
    /// Target outcome kind (`clean`, `already-gone`, `print`, `reconcile`, `refused`).
    pub outcome_kind: String,
    /// Resolved delete mode, if applicable.
    pub delete_mode: Option<DeleteMode>,
    /// Effective `[clean] policy`.
    pub effective_policy: CleanPolicy,
    /// Risk class (`low`, `soft-risk`, `hard-stop`).
    pub risk_class: RiskClass,
    /// Ordered planned effects.
    pub effects: Vec<CanonicalEffect>,
    /// Content-hashed filesystem manifests for all roots (sorted by `root`).
    pub manifests: Vec<CanonicalRootManifest>,
    /// Live Git SHAs (`HEAD`, branch tip, remote SHA, backup refs) / PR state.
    pub git_shas: Vec<CanonicalGitSha>,
    /// Lossless hex-encoded `ignored_exact` entries from Git (sorted).
    pub ignored_exact_hex: Vec<String>,
    /// Structured `B1` `.env`/ignored-loss report, when present.
    pub ignored_loss: Option<IgnoredLossReport>,
    /// Collected Stage 4 / Stage 6 / Stage 7 refusals (sorted).
    pub refusals: Vec<CanonicalRefusal>,
    /// Collected pre-gate refusals (sorted).
    pub pre_gate_refusals: Vec<PreGateRefusal>,
}

impl CanonicalTarget {
    /// Whether `actual` (re-planned by `object_clean` during `brot sweep`
    /// execution) still matches the immutable content footprint approved when
    /// the sweep plan was verified (`Q3.B` per-target TOCTOU binding).
    #[must_use]
    pub fn matches_sweep_approved(&self, actual: &Self) -> bool {
        if self.id != actual.id
            || self.handoff != actual.handoff
            || self.type_key != actual.type_key
            || self.canonical_locator != actual.canonical_locator
            || self.ignored_loss != actual.ignored_loss
        {
            return false;
        }
        if self.outcome_kind != "reconcile"
            && (self.delete_mode != actual.delete_mode || self.effects != actual.effects)
        {
            return false;
        }
        let mut a_manifests = self.manifests.clone();
        let mut b_manifests = actual.manifests.clone();
        a_manifests.sort();
        b_manifests.sort();
        if a_manifests != b_manifests {
            return false;
        }
        let mut a_shas = self.git_shas.clone();
        let mut b_shas = actual.git_shas.clone();
        a_shas.sort();
        a_shas.dedup();
        b_shas.sort();
        b_shas.dedup();
        if a_shas != b_shas {
            return false;
        }
        let mut a_ign = self.ignored_exact_hex.clone();
        let mut b_ign = actual.ignored_exact_hex.clone();
        a_ign.sort();
        a_ign.dedup();
        b_ign.sort();
        b_ign.dedup();
        a_ign == b_ign
    }
}

/// Inputs to [`compute_plan_fingerprint`].
#[derive(Debug, Clone)]
pub struct PlanFingerprintInput<'a> {
    /// Command domain (`"object-clean"` or `"sweep"`).
    pub command: &'static str,
    /// Effective `[clean] policy`.
    pub effective_policy: CleanPolicy,
    /// Explicit `--override` keys (empty for `sweep`).
    pub overrides: &'a [RefusalKey],
    /// Target entries (sorted canonically before hashing).
    pub targets: Vec<CanonicalTarget>,
}

/// Stream-hash every regular file in a Step 6a [`WalkManifest`] via
/// [`FsAtPort::file_digest`] without following any symlink, failing closed on
/// unreadable or vanished entries (ADR-0001 §3.2 item 4).
///
/// # Errors
/// `BROT101` on I/O/permission failure or `BROT509` when an entry vanished or
/// changed kind while hashing.
pub fn hash_walk_manifest(
    at: &dyn FsAtPort,
    root: &Path,
    manifest: Option<&WalkManifest>,
) -> Result<CanonicalRootManifest, BrotError> {
    let root_str = root.display().to_string();
    let Some(m) = manifest else {
        return Ok(CanonicalRootManifest {
            root: root_str,
            must_be_absent: true,
            entries: Vec::new(),
        });
    };
    let io_err = |path: &Path, e: &std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{}: vanished while hashing plan fingerprint: {e}",
                    path.display()
                ),
            )
        } else {
            BrotError::new(
                ErrorCode::Io,
                format!(
                    "{}: cannot read entry for plan fingerprint: {e}",
                    path.display()
                ),
            )
        }
    };
    let Some(root_entry) = m.entries.first() else {
        return Ok(CanonicalRootManifest {
            root: root_str,
            must_be_absent: false,
            entries: Vec::new(),
        });
    };

    let parent_path = root.parent().ok_or_else(|| {
        BrotError::new(
            ErrorCode::DenyList,
            format!("{}: root has no parent directory", root.display()),
        )
    })?;
    let root_name = root.file_name().ok_or_else(|| {
        BrotError::new(
            ErrorCode::Usage,
            format!("{}: root has no final component", root.display()),
        )
    })?;

    let mut out = Vec::with_capacity(m.entries.len());
    if root_entry.stat.kind != FileKind::Dir {
        let content_sha256 = if root_entry.stat.kind == FileKind::File {
            let parent = OpenDir::open(at, parent_path).map_err(|e| io_err(parent_path, &e))?;
            let digest = at
                .file_digest(parent.id(), root_name)
                .map_err(|e| io_err(root, &e))?;
            Some(hex_lower(&digest))
        } else {
            None
        };
        out.push(CanonicalWalkEntry {
            rel: encode_rel_path(&root_entry.rel),
            kind: file_kind_label(root_entry.stat.kind),
            size: root_entry.stat.size,
            link_target_hex: root_entry
                .link_target
                .as_ref()
                .map(|t| hex_lower(t.as_encoded_bytes())),
            content_sha256,
        });
        return Ok(CanonicalRootManifest {
            root: root_str,
            must_be_absent: false,
            entries: out,
        });
    }

    // Directory root: open handle-relatively with O_NOFOLLOW and maintain an
    // O(depth) directory stack across sorted manifest entries.
    let parent = OpenDir::open(at, parent_path).map_err(|e| io_err(parent_path, &e))?;
    let root_dir = parent.open_at(root_name).map_err(|e| io_err(root, &e))?;
    drop(parent);

    out.push(CanonicalWalkEntry {
        rel: encode_rel_path(&root_entry.rel),
        kind: "dir",
        size: 0,
        link_target_hex: None,
        content_sha256: None,
    });

    let mut stack: Vec<(PathBuf, OpenDir<'_>)> = Vec::new();
    for entry in &m.entries[1..] {
        match entry.stat.kind {
            FileKind::File => {
                let dir_rel = entry.rel.parent().unwrap_or_else(|| Path::new(""));
                let leaf = entry.rel.file_name().ok_or_else(|| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!(
                            "{}: walked file entry has no filename",
                            root.join(&entry.rel).display()
                        ),
                    )
                })?;
                while stack
                    .last()
                    .is_some_and(|(open_rel, _)| !dir_rel.starts_with(open_rel))
                {
                    stack.pop();
                }
                let base_rel = stack
                    .last()
                    .map_or_else(PathBuf::new, |(open_rel, _)| open_rel.clone());
                let suffix = dir_rel.strip_prefix(&base_rel).unwrap_or(dir_rel);
                let mut cur_rel = base_rel;
                for comp in suffix.components() {
                    cur_rel.push(comp.as_os_str());
                    let cur_dir = stack.last().map_or(&root_dir, |(_, d)| d);
                    let next = cur_dir
                        .open_at(comp.as_os_str())
                        .map_err(|e| io_err(&root.join(&cur_rel), &e))?;
                    stack.push((cur_rel.clone(), next));
                }
                let cur_dir = stack.last().map_or(&root_dir, |(_, d)| d);
                let digest = at
                    .file_digest(cur_dir.id(), leaf)
                    .map_err(|e| io_err(&root.join(&entry.rel), &e))?;
                out.push(CanonicalWalkEntry {
                    rel: encode_rel_path(&entry.rel),
                    kind: "file",
                    size: entry.stat.size,
                    link_target_hex: None,
                    content_sha256: Some(hex_lower(&digest)),
                });
            }
            FileKind::Dir => {
                out.push(CanonicalWalkEntry {
                    rel: encode_rel_path(&entry.rel),
                    kind: "dir",
                    size: 0,
                    link_target_hex: None,
                    content_sha256: None,
                });
            }
            FileKind::Symlink => {
                out.push(CanonicalWalkEntry {
                    rel: encode_rel_path(&entry.rel),
                    kind: "symlink",
                    size: entry.stat.size,
                    link_target_hex: entry
                        .link_target
                        .as_ref()
                        .map(|t| hex_lower(t.as_encoded_bytes())),
                    content_sha256: None,
                });
            }
            FileKind::Other => {
                out.push(CanonicalWalkEntry {
                    rel: encode_rel_path(&entry.rel),
                    kind: "other",
                    size: entry.stat.size,
                    link_target_hex: None,
                    content_sha256: None,
                });
            }
        }
    }
    out.sort();
    Ok(CanonicalRootManifest {
        root: root_str,
        must_be_absent: false,
        entries: out,
    })
}

/// Convert an [`Effect`] into its deterministic canonical representation
/// (excluding wall-clock timestamps and temp paths).
#[must_use]
pub fn canonical_effect(effect: &Effect) -> CanonicalEffect {
    CanonicalEffect {
        name: effect.name().to_owned(),
        fields: super::plan_view::effect_view(effect),
    }
}

/// Extract live Git SHAs (`HEAD`, branch tip, remote SHA, tracking SHA, backup
/// refs) from a [`CleanPlan`].
#[must_use]
pub fn extract_plan_git_shas(plan: &CleanPlan) -> Vec<CanonicalGitSha> {
    let mut out = Vec::new();
    for r in &plan.backup_refs {
        out.push(CanonicalGitSha {
            kind: "backup-ref".to_owned(),
            name: r.source_ref.clone().unwrap_or_else(|| r.name.clone()),
            value: r.target.clone(),
        });
    }
    for e in &plan.effects {
        match e {
            Effect::GitWorktreeArchive {
                head: Some(h),
                branch,
                ..
            } => {
                out.push(CanonicalGitSha {
                    kind: "head".to_owned(),
                    name: branch.clone().unwrap_or_else(|| "HEAD".to_owned()),
                    value: h.clone(),
                });
            }
            Effect::GitBranchDeleteLocal {
                branch_ref, sha, ..
            } => {
                out.push(CanonicalGitSha {
                    kind: "branch".to_owned(),
                    name: branch_ref.clone(),
                    value: sha.clone(),
                });
            }
            Effect::GitBranchDeleteRemote {
                remote,
                branch_ref,
                sha,
                ..
            } => {
                out.push(CanonicalGitSha {
                    kind: "remote".to_owned(),
                    name: format!("{remote}:{branch_ref}"),
                    value: sha.clone(),
                });
            }
            Effect::GitTrackingRefPrune {
                tracking_ref, sha, ..
            } => {
                out.push(CanonicalGitSha {
                    kind: "tracking".to_owned(),
                    name: tracking_ref.clone(),
                    value: sha.clone(),
                });
            }
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Extract deterministic Git/PR proof anchors from an [`EndOfLifeProof`]
/// (shared between `object clean` and `brot sweep` so both bind the exact
/// terminal PR state (`Merged` vs `Closed`), merged-PR head OID, or local
/// ancestor tip SHA).
#[must_use]
pub fn extract_proof_git_shas(
    locator_key: &str,
    proof: Option<&super::EndOfLifeProof>,
) -> Vec<CanonicalGitSha> {
    let Some(p) = proof else {
        return Vec::new();
    };
    match p {
        super::EndOfLifeProof::PrTerminal { state } => vec![CanonicalGitSha {
            kind: "pr-state".to_owned(),
            name: locator_key.to_owned(),
            value: format!("{state:?}"),
        }],
        super::EndOfLifeProof::MergedPr {
            url,
            head_ref_oid,
            tip_sha,
            ..
        } => vec![CanonicalGitSha {
            kind: "pr-head".to_owned(),
            name: url.clone(),
            value: format!("{head_ref_oid}:{tip_sha}"),
        }],
        super::EndOfLifeProof::LocalAncestor { base, tip_sha } => vec![CanonicalGitSha {
            kind: "tip".to_owned(),
            name: base.clone(),
            value: tip_sha.clone(),
        }],
        super::EndOfLifeProof::RemoteAbsent => Vec::new(),
    }
}

/// Encode raw lossless `ignored_exact` bytes into sorted lowercase hex strings.
#[must_use]
pub fn encode_ignored_exact(ignored_exact: Option<&[Vec<u8>]>) -> Vec<String> {
    let Some(raw) = ignored_exact else {
        return Vec::new();
    };
    let mut out: Vec<String> = raw.iter().map(|b| hex_lower(b)).collect();
    out.sort();
    out.dedup();
    out
}

#[derive(Serialize)]
struct CanonicalPlanDocument {
    schema: u32,
    command: &'static str,
    effective_policy: CleanPolicy,
    overrides: Vec<RefusalKey>,
    targets: Vec<CanonicalTarget>,
}

/// Serialize `input` into canonical deterministic JSON bytes and hash them
/// via [`DigestPort::sha256`], returning `"sha256:<64-lowercase-hex>"`.
#[must_use]
pub fn compute_plan_fingerprint(
    input: &PlanFingerprintInput<'_>,
    digest: &dyn DigestPort,
) -> String {
    let mut overrides = input.overrides.to_vec();
    overrides.sort();
    overrides.dedup();

    let mut targets = input.targets.clone();
    for t in &mut targets {
        t.manifests.sort();
        t.git_shas.sort();
        t.git_shas.dedup();
        t.ignored_exact_hex.sort();
        t.ignored_exact_hex.dedup();
        t.refusals.sort();
        t.pre_gate_refusals.sort();
    }
    targets.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.type_key.cmp(&b.type_key))
            .then_with(|| a.canonical_locator.cmp(&b.canonical_locator))
    });

    let doc = CanonicalPlanDocument {
        schema: PLAN_FINGERPRINT_SCHEMA,
        command: input.command,
        effective_policy: input.effective_policy,
        overrides,
        targets,
    };
    let bytes = serde_json::to_vec(&doc).expect("canonical plan payload is infallible JSON");
    let hash = digest.sha256(&bytes);
    format!("sha256:{}", hex_lower(&hash))
}

/// Validate the `--expect-plan <fp>` CLI argument before any work runs.
///
/// # Errors
/// `BROT201` (`ErrorCode::Usage`) when `--expect-plan` is empty or whitespace.
pub fn validate_expected_plan_flag(expected: Option<&str>) -> Result<(), BrotError> {
    if let Some(fp) = expected
        && fp.trim().is_empty()
    {
        return Err(BrotError::new(
            ErrorCode::Usage,
            "--expect-plan requires a non-empty plan fingerprint from --dry-run",
        )
        .with_hint("run with --dry-run to obtain plan_fingerprint, then pass --expect-plan <fp>"));
    }
    Ok(())
}

/// Verify that `--expect-plan <expected>` matches the freshly computed `actual`
/// canonical `plan_fingerprint` (ADR-0001 §3.2 item 4, §5 `Q3.B`).
///
/// # Errors
/// `BROT509` (`ErrorCode::TargetChanged`) when the expected fingerprint differs
/// from `actual`.
pub fn verify_expected_plan(expected: &str, actual: &str) -> Result<(), BrotError> {
    if expected == actual {
        return Ok(());
    }
    Err(BrotError::new(
        ErrorCode::TargetChanged,
        format!(
            "plan fingerprint mismatch: expected {expected}, got {actual}; target state drifted since --dry-run"
        ),
    )
    .with_hint(format!(
        "re-run with --dry-run to review the updated plan, then pass --expect-plan {actual} --yes"
    )))
}

// ---------------------------------------------------------------------------
// Shared Q3.B confirmation policy evaluator (all 5 Q4.A levels preserved)
// ---------------------------------------------------------------------------

/// Inputs to Stage 9 / sweep policy evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyContext {
    /// Effective `[clean] policy` (all 5 `Q4.A` levels).
    pub policy: CleanPolicy,
    /// Calling trust level (`Agent` and `AgentRequested` are identical under
    /// `Q3.B`: `--on-behalf-of user` never weakens policy).
    pub source: Source,
    /// Computed plan risk class.
    pub risk: RiskClass,
    /// Whether this invocation covers more than one target (`confirm-each` vs
    /// `confirm-batch`).
    pub batch: bool,
    /// `--yes`.
    pub yes: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// Whether `--expect-plan <fp>` was supplied and verified against the
    /// live canonical `plan_fingerprint` (`Q3.B`).
    pub plan_bound: bool,
}

/// What Stage 9 / sweep consent must do under the effective policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Proceed directly without prompting.
    Proceed,
    /// Prompt interactively for this object.
    PromptObject,
    /// Prompt interactively once for the batch.
    PromptBatch,
    /// Refuse without prompting (`BROT205`, `BROT402`, or `BROT505`).
    Refuse(BrotError),
}

fn consent_err(target: &str, why: impl Into<String>, hint: impl Into<String>) -> PolicyDecision {
    PolicyDecision::Refuse(
        BrotError::new(
            ErrorCode::ConsentUnavailable,
            format!("{target}: {}", why.into()),
        )
        .with_hint(hint),
    )
}

fn trust_err(target: &str, policy: CleanPolicy, source: Source) -> PolicyDecision {
    PolicyDecision::Refuse(
        BrotError::new(
            ErrorCode::TrustRefused,
            format!(
                "{target}: {} caller cannot satisfy clean.policy '{}'",
                source.article(),
                policy.as_str()
            ),
        )
        .with_hint(
            "run as a human at a terminal, or from an agent session with --expect-plan <fp> --yes after reviewing --dry-run",
        ),
    )
}

/// Standard `auto` (D-3 / R8.1 / R8.2) rules: `--yes` consents, `--no-input`
/// without `--yes` refuses `BROT205`, non-TTY proceeds autonomously, TTY
/// prompts.
fn standard_auto(target: &str, ctx: PolicyContext, is_sweep: bool) -> PolicyDecision {
    if ctx.yes {
        return PolicyDecision::Proceed;
    }
    if ctx.no_input {
        return consent_err(
            target,
            "--no-input was given without --yes",
            "pass --yes to consent without a prompt",
        );
    }
    if !ctx.stdin_tty {
        return PolicyDecision::Proceed;
    }
    if is_sweep {
        PolicyDecision::PromptBatch
    } else {
        PolicyDecision::PromptObject
    }
}

/// Confirmation-required `Q3.B` rules shared by `confirm-each`,
/// `confirm-batch`, and `soft-risk` items under `auto-low-risk` across BOTH
/// `brot object clean` and `brot sweep`.
///
/// `--on-behalf-of user` (`Source::AgentRequested`) is treated identically to
/// `Source::Agent`: non-TTY agents MUST supply `--expect-plan <fp> --yes`.
fn require_confirmation(
    target: &str,
    ctx: PolicyContext,
    allow_batch: bool,
    fp_hint: Option<&str>,
    is_sweep: bool,
) -> PolicyDecision {
    let policy = ctx.policy;
    let cmd_name = if is_sweep {
        "brot sweep"
    } else {
        "brot object clean <id>"
    };
    let expect_flag = match fp_hint {
        Some(fp) => format!("--expect-plan {fp} --yes"),
        None => "--expect-plan <fp> --yes".to_owned(),
    };
    match ctx.source {
        Source::Hook | Source::Unattributed => trust_err(target, policy, ctx.source),
        Source::Agent | Source::AgentRequested => {
            if !allow_batch && ctx.batch {
                let hint = if is_sweep {
                    "clean one object at a time with 'brot object clean <id> --dry-run' and '--expect-plan <fp> --yes', or have a human run 'brot sweep' interactively at a TTY".to_owned()
                } else {
                    "run separate 'brot object clean <id> --dry-run' and 'brot object clean <id> --expect-plan <fp> --yes' commands for one object at a time, or run as a human at a TTY".to_owned()
                };
                return consent_err(
                    target,
                    "clean.policy 'confirm-each' requires confirming one object at a time",
                    hint,
                );
            }
            if ctx.plan_bound && ctx.yes {
                return PolicyDecision::Proceed;
            }
            if ctx.plan_bound && !ctx.yes {
                return consent_err(
                    target,
                    format!(
                        "clean.policy '{}' requires --yes alongside --expect-plan (risk: {})",
                        policy.as_str(),
                        ctx.risk.as_str()
                    ),
                    format!("re-run '{cmd_name} {expect_flag}' after reviewing --dry-run"),
                );
            }
            let hint = if allow_batch {
                format!(
                    "review '{cmd_name} --dry-run', get user approval, and re-run with {expect_flag} (or run as a human at a TTY)"
                )
            } else {
                format!(
                    "review '{cmd_name} --dry-run', get user approval for one object at a time, and re-run with {expect_flag} (or run as a human at a TTY)"
                )
            };
            consent_err(
                target,
                format!(
                    "clean.policy '{}' requires plan-bound confirmation (--expect-plan <fp> --yes) for agent callers (risk: {})",
                    policy.as_str(),
                    ctx.risk.as_str()
                ),
                hint,
            )
        }
        Source::Human => {
            if ctx.yes {
                return PolicyDecision::Proceed;
            }
            if ctx.no_input {
                return consent_err(
                    target,
                    "--no-input was given without --yes",
                    "pass --yes to consent without a prompt",
                );
            }
            if ctx.stdin_tty {
                if allow_batch && (ctx.batch || is_sweep) && policy != CleanPolicy::ConfirmEach {
                    PolicyDecision::PromptBatch
                } else {
                    PolicyDecision::PromptObject
                }
            } else {
                consent_err(
                    target,
                    format!(
                        "clean.policy '{}' requires interactive confirmation or --yes",
                        policy.as_str()
                    ),
                    "pass --yes or run interactively at a TTY",
                )
            }
        }
    }
}

/// Evaluate Stage 9 policy enforcement for one claiming object in `brot object clean`.
#[must_use]
pub fn evaluate(id: ObjectId, ctx: PolicyContext) -> PolicyDecision {
    evaluate_with_hint(id, ctx, None)
}

/// Like [`evaluate`], attaching the computed `plan_fingerprint` to `BROT205`
/// hints when available so callers can act directly.
#[must_use]
pub fn evaluate_with_hint(
    id: ObjectId,
    ctx: PolicyContext,
    plan_fingerprint: Option<&str>,
) -> PolicyDecision {
    let target = format!("{id} was not cleaned");
    if ctx.risk == RiskClass::HardStop {
        return PolicyDecision::Refuse(BrotError::new(
            ErrorCode::DenyList,
            format!("{target}: hard-stop refusal cannot be bypassed by policy"),
        ));
    }
    match ctx.policy {
        CleanPolicy::Direct => PolicyDecision::Proceed,
        CleanPolicy::Auto => standard_auto(&target, ctx, false),
        CleanPolicy::AutoLowRisk => match ctx.risk {
            RiskClass::Low => standard_auto(&target, ctx, false),
            RiskClass::SoftRisk => {
                require_confirmation(&target, ctx, true, plan_fingerprint, false)
            }
            RiskClass::HardStop => unreachable!("handled above"),
        },
        CleanPolicy::ConfirmBatch => {
            require_confirmation(&target, ctx, true, plan_fingerprint, false)
        }
        CleanPolicy::ConfirmEach => {
            require_confirmation(&target, ctx, false, plan_fingerprint, false)
        }
    }
}

/// Evaluate confirmation policy for `brot sweep` using the exact same `Q3.B`
/// rules as `brot object clean` (ADR-0001 §3.2 item 4, §5).
#[must_use]
pub fn evaluate_sweep_policy(
    ctx: PolicyContext,
    ready_count: usize,
    plan_fingerprint: &str,
) -> PolicyDecision {
    let target = format!("sweep refused ({ready_count} ready item(s))");
    if ctx.risk == RiskClass::HardStop {
        return PolicyDecision::Refuse(BrotError::new(
            ErrorCode::DenyList,
            format!("{target}: hard-stop refusal cannot be bypassed by policy"),
        ));
    }
    match ctx.policy {
        CleanPolicy::Direct => PolicyDecision::Proceed,
        CleanPolicy::Auto => standard_auto(&target, ctx, true),
        CleanPolicy::AutoLowRisk => match ctx.risk {
            RiskClass::Low => standard_auto(&target, ctx, true),
            RiskClass::SoftRisk => {
                require_confirmation(&target, ctx, true, Some(plan_fingerprint), true)
            }
            RiskClass::HardStop => unreachable!("handled above"),
        },
        CleanPolicy::ConfirmBatch => {
            require_confirmation(&target, ctx, true, Some(plan_fingerprint), true)
        }
        CleanPolicy::ConfirmEach => {
            require_confirmation(&target, ctx, false, Some(plan_fingerprint), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::clean::model::RefusalKey;
    use crate::clean::walk::{MountTable, walk};
    use crate::fakes::{FakeDigest, FakeFs};

    fn ctx(policy: CleanPolicy, source: Source, risk: RiskClass) -> PolicyContext {
        PolicyContext {
            policy,
            source,
            risk,
            batch: false,
            yes: false,
            no_input: false,
            stdin_tty: false,
            plan_bound: false,
        }
    }

    /// P22-TS02: `classify_plan` maps clean reversible plans to `low`,
    /// `--mode hard` / overridable refusals to `soft-risk`, and
    /// never-overridable / stale-entry submodules refusals to `hard-stop`.
    #[test]
    fn p22_ts02_classify_plan_covers_all_three_risk_classes() {
        let mut quarantine = CleanPlan::only(Effect::Quarantine {
            root: PathBuf::from("/w/a"),
        });
        quarantine.mode = Some(DeleteMode::Quarantine);
        assert_eq!(classify_plan(&quarantine, &[], false), RiskClass::Low);

        let mut trash = CleanPlan::only(Effect::Trash {
            root: PathBuf::from("/w/a"),
        });
        trash.mode = Some(DeleteMode::Trash);
        assert_eq!(classify_plan(&trash, &[], false), RiskClass::Low);

        let mut hard = CleanPlan::only(Effect::Unlink {
            root: PathBuf::from("/w/a"),
        });
        hard.mode = Some(DeleteMode::Hard);
        assert_eq!(classify_plan(&hard, &[], false), RiskClass::SoftRisk);

        let print = CleanPlan::only(Effect::PrintCommand {
            argv: vec!["gcloud".into()],
            then: "brot object mark-cleaned obj_1".into(),
        });
        assert_eq!(classify_plan(&print, &[], false), RiskClass::Low);

        for key in RefusalKey::ALL
            .iter()
            .copied()
            .filter(|k| !k.never_overridable())
        {
            let refusals = [Refusal::new(key, "test")];
            assert_eq!(
                classify_plan(&quarantine, &refusals, false),
                RiskClass::SoftRisk,
                "{key}"
            );
        }

        for key in RefusalKey::ALL
            .iter()
            .copied()
            .filter(|k| k.never_overridable())
        {
            let refusals = [
                Refusal::new(RefusalKey::DirtyTree, "soft"),
                Refusal::new(key, "hard"),
            ];
            assert_eq!(
                classify_plan(&quarantine, &refusals, false),
                RiskClass::HardStop,
                "{key}"
            );
        }

        let sub = [Refusal::new(RefusalKey::Submodules, "stale")];
        assert_eq!(classify_plan(&quarantine, &sub, true), RiskClass::HardStop);
        assert_eq!(classify_plan(&quarantine, &sub, false), RiskClass::SoftRisk);
    }

    /// P23-TS01: soft-delete modes beyond local files (`archive`, `backup-ref`,
    /// `close`) classify as `low` risk when all checks pass, while `hard` on
    /// worktrees or local branches classifies as `soft-risk`.
    #[test]
    fn p23_ts01_classify_plan_soft_delete_modes_are_low_risk_and_hard_is_soft_risk() {
        for mode in [
            DeleteMode::Quarantine,
            DeleteMode::Trash,
            DeleteMode::Archive,
            DeleteMode::BackupRef,
            DeleteMode::Print,
            DeleteMode::Close,
        ] {
            let mut plan = CleanPlan::only(Effect::MarkOnly);
            plan.mode = Some(mode);
            assert_eq!(
                classify_plan(&plan, &[], false),
                RiskClass::Low,
                "soft mode {mode} should be low risk"
            );
        }

        let mut rb_backup = CleanPlan::only(Effect::GitBranchDeleteRemote {
            common_dir: PathBuf::from("/repo/.git"),
            remote: "origin".into(),
            branch_ref: "refs/heads/feat".into(),
            sha: "a".repeat(40),
            backup_ref: Some("refs/brot/backup/1/1".into()),
            tracking_ref: "refs/remotes/origin/feat".into(),
        });
        rb_backup.mode = Some(DeleteMode::BackupRef);
        assert_eq!(classify_plan(&rb_backup, &[], false), RiskClass::Low);
        let closed = [Refusal::new(RefusalKey::PrClosedUnmerged, "closed")];
        assert_eq!(
            classify_plan(&rb_backup, &closed, false),
            RiskClass::SoftRisk
        );
        let default_br = [Refusal::new(RefusalKey::DefaultBranch, "default")];
        assert_eq!(
            classify_plan(&rb_backup, &default_br, false),
            RiskClass::HardStop
        );
        let mut rb_hard = rb_backup.clone();
        rb_hard.mode = Some(DeleteMode::Hard);
        assert_eq!(classify_plan(&rb_hard, &[], false), RiskClass::SoftRisk);

        let mut wt_hard = CleanPlan::only(Effect::GitWorktreeRemove {
            common_dir: PathBuf::from("/repo/.git"),
            path: PathBuf::from("/repo-wt"),
            force: false,
            stale_entry: false,
        });
        wt_hard.mode = Some(DeleteMode::Hard);
        assert_eq!(classify_plan(&wt_hard, &[], false), RiskClass::SoftRisk);

        let mut br_hard = CleanPlan::only(Effect::GitBranchDeleteLocal {
            common_dir: PathBuf::from("/repo/.git"),
            branch_ref: "refs/heads/topic".into(),
            sha: "a".repeat(40),
            backup_ref: None,
        });
        br_hard.mode = Some(DeleteMode::Hard);
        assert_eq!(classify_plan(&br_hard, &[], false), RiskClass::SoftRisk);

        let mut pr_close = CleanPlan::only(Effect::GhPrClose {
            url: "https://github.com/o/r/pull/7".into(),
            preserved_branch: Some("feat/x".into()),
        });
        pr_close.mode = Some(DeleteMode::Close);
        let pr_open = [Refusal::new(RefusalKey::PrOpen, "still open")];
        assert_eq!(
            classify_plan(&pr_close, &pr_open, false),
            RiskClass::SoftRisk
        );
    }

    /// Q3.B + Q4.A policy evaluation matrix across all 5 policies, caller
    /// trust levels, risk classes, `--expect-plan` plan binding, and batch flags.
    #[test]
    fn q3b_policy_evaluation_matrix_all_five_levels() {
        assert_eq!(CleanPolicy::ALL.len(), 5, "Q4.A keeps all 5 policy levels");
        let id = ObjectId(1);

        // Hard-stop is never bypassed under any policy, even `direct` with human + --yes + plan_bound.
        for &policy in CleanPolicy::ALL {
            let c = PolicyContext {
                yes: true,
                stdin_tty: true,
                plan_bound: true,
                ..ctx(policy, Source::Human, RiskClass::HardStop)
            };
            assert!(
                matches!(evaluate(id, c), PolicyDecision::Refuse(e) if e.code == ErrorCode::DenyList),
                "{policy}"
            );
        }

        // Under Q3.B, `--on-behalf-of user` (`AgentRequested`) NEVER weakens policy:
        // both `Agent` and `AgentRequested` behave identically on bare `--yes` (refused BROT205)
        // and succeed ONLY with `plan_bound && yes`.
        for source in [Source::Agent, Source::AgentRequested] {
            // `confirm-each`: bare --yes refused BROT205; plan_bound without --yes refused BROT205;
            // single + plan_bound + --yes proceeds; batch + plan_bound + --yes refused BROT205.
            assert!(matches!(
                evaluate(
                    id,
                    PolicyContext {
                        yes: true,
                        ..ctx(CleanPolicy::ConfirmEach, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
            ));
            assert!(matches!(
                evaluate(
                    id,
                    PolicyContext {
                        plan_bound: true,
                        yes: false,
                        ..ctx(CleanPolicy::ConfirmEach, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
            ));
            assert_eq!(
                evaluate(
                    id,
                    PolicyContext {
                        plan_bound: true,
                        yes: true,
                        ..ctx(CleanPolicy::ConfirmEach, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Proceed
            );
            assert!(matches!(
                evaluate(
                    id,
                    PolicyContext {
                        plan_bound: true,
                        yes: true,
                        batch: true,
                        ..ctx(CleanPolicy::ConfirmEach, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
            ));

            // `confirm-batch`: bare --yes refused BROT205; batch + plan_bound + --yes proceeds.
            assert!(matches!(
                evaluate(
                    id,
                    PolicyContext {
                        yes: true,
                        batch: true,
                        ..ctx(CleanPolicy::ConfirmBatch, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
            ));
            assert_eq!(
                evaluate(
                    id,
                    PolicyContext {
                        plan_bound: true,
                        yes: true,
                        batch: true,
                        ..ctx(CleanPolicy::ConfirmBatch, source, RiskClass::Low)
                    }
                ),
                PolicyDecision::Proceed
            );

            // `auto-low-risk`: low proceeds autonomously; soft-risk requires plan_bound + --yes.
            assert_eq!(
                evaluate(id, ctx(CleanPolicy::AutoLowRisk, source, RiskClass::Low)),
                PolicyDecision::Proceed
            );
            assert!(matches!(
                evaluate(
                    id,
                    PolicyContext {
                        yes: true,
                        ..ctx(CleanPolicy::AutoLowRisk, source, RiskClass::SoftRisk)
                    }
                ),
                PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
            ));
            assert_eq!(
                evaluate(
                    id,
                    PolicyContext {
                        plan_bound: true,
                        yes: true,
                        ..ctx(CleanPolicy::AutoLowRisk, source, RiskClass::SoftRisk)
                    }
                ),
                PolicyDecision::Proceed
            );

            // `auto`: proceeds autonomously without TTY.
            assert_eq!(
                evaluate(id, ctx(CleanPolicy::Auto, source, RiskClass::SoftRisk)),
                PolicyDecision::Proceed
            );
        }

        // Unattributed -> BROT402.
        assert!(matches!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    plan_bound: true,
                    ..ctx(CleanPolicy::ConfirmEach, Source::Unattributed, RiskClass::Low)
                }
            ),
            PolicyDecision::Refuse(e) if e.code == ErrorCode::TrustRefused
        ));

        // Human TTY prompts per object under `confirm-each`, once for batch under `confirm-batch`.
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    stdin_tty: true,
                    batch: true,
                    ..ctx(CleanPolicy::ConfirmEach, Source::Human, RiskClass::Low)
                }
            ),
            PolicyDecision::PromptObject
        );
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    stdin_tty: true,
                    batch: true,
                    ..ctx(CleanPolicy::ConfirmBatch, Source::Human, RiskClass::Low)
                }
            ),
            PolicyDecision::PromptBatch
        );

        // `direct`: proceeds even on TTY or --no-input without --yes.
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    stdin_tty: true,
                    no_input: true,
                    ..ctx(CleanPolicy::Direct, Source::Human, RiskClass::SoftRisk)
                }
            ),
            PolicyDecision::Proceed
        );

        // `audit_caller_label` demotes AgentRequested -> "agent" with on_behalf_of hint.
        assert_eq!(audit_caller_label(Source::AgentRequested), "agent");
        assert_eq!(on_behalf_of_hint(Source::AgentRequested), Some("user"));
        assert_eq!(on_behalf_of_hint(Source::Agent), None);
    }

    #[test]
    fn canonical_plan_fingerprint_is_order_independent_and_content_bound() {
        let fs = FakeFs::new();
        fs.write("/w/dir/a.txt", b"hello")
            .write("/w/dir/sub/b.txt", b"world")
            .symlink("/w/dir/link", "a.txt");
        let root = Path::new("/w/dir");
        let parent = OpenDir::open(&fs, Path::new("/w")).unwrap();
        let m1 = walk(&fs, &parent, root, &MountTable::read(&fs)).unwrap();
        let cm1 = hash_walk_manifest(&fs, root, Some(&m1)).unwrap();

        let target = |id: i64, manifest: CanonicalRootManifest| CanonicalTarget {
            handoff: None,
            id: ObjectId(id),
            type_key: "directory".to_owned(),
            canonical_locator: format!("directory:/w/dir-{id}"),
            outcome_kind: "clean".to_owned(),
            delete_mode: Some(DeleteMode::Quarantine),
            effective_policy: CleanPolicy::ConfirmBatch,
            risk_class: RiskClass::Low,
            effects: vec![canonical_effect(&Effect::Quarantine {
                root: root.to_path_buf(),
            })],
            manifests: vec![manifest],
            git_shas: Vec::new(),
            ignored_exact_hex: Vec::new(),
            ignored_loss: None,
            refusals: Vec::new(),
            pre_gate_refusals: Vec::new(),
        };

        let fp_ab = compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "object-clean",
                effective_policy: CleanPolicy::ConfirmBatch,
                overrides: &[RefusalKey::Unmerged, RefusalKey::DirtyTree],
                targets: vec![target(1, cm1.clone()), target(2, cm1.clone())],
            },
            &FakeDigest,
        );
        let fp_ba = compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "object-clean",
                effective_policy: CleanPolicy::ConfirmBatch,
                overrides: &[RefusalKey::DirtyTree, RefusalKey::Unmerged],
                targets: vec![target(2, cm1.clone()), target(1, cm1.clone())],
            },
            &FakeDigest,
        );
        assert_eq!(fp_ab, fp_ba, "canonical sort must be order-independent");
        assert!(fp_ab.starts_with("sha256:") && fp_ab.len() == 7 + 64);

        // Same-length in-place edit changes content digest -> changes plan_fingerprint -> BROT509!
        fs.write("/w/dir/sub/b.txt", b"worlX");
        let m2 = walk(&fs, &parent, root, &MountTable::read(&fs)).unwrap();
        let cm2 = hash_walk_manifest(&fs, root, Some(&m2)).unwrap();
        let fp_edited = compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "object-clean",
                effective_policy: CleanPolicy::ConfirmBatch,
                overrides: &[RefusalKey::DirtyTree, RefusalKey::Unmerged],
                targets: vec![target(1, cm2), target(2, cm1)],
            },
            &FakeDigest,
        );
        assert_ne!(fp_ab, fp_edited, "in-place content edit must drift");
        let drift = verify_expected_plan(&fp_ab, &fp_edited).unwrap_err();
        assert_eq!(drift.code, ErrorCode::TargetChanged);
        assert!(verify_expected_plan(&fp_ab, &fp_ab).is_ok());

        // Unreadable file fails closed when hashing manifest.
        fs.set_mode("/w/dir/a.txt", 0o000);
        let err = hash_walk_manifest(&fs, root, Some(&m2)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
    }
}
