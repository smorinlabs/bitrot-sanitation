//! Single shared validation & auto-eligibility evaluator (`Q1 = Option 2`,
//! amending `FR-OBJ-5b`; P36).
//!
//! Used identically by `brot status`, `brot sweep`, and `brot object clean`
//! (Stage 3 and Step 10b) so `sweep` can never bypass checks that `object clean`
//! enforces, and exact proof is logged to `action_log` without permanently
//! flipping `objects.needs_validation` on the row.

use serde::Serialize;

use crate::clean::EndOfLifeProof;
use crate::model::{ObjectRow, ValidationReason};

/// Exact machine-verified proof recorded in `action_log` (`detail.auto_validated_proof`)
/// when a `needs_validation` object is auto-reconciled or passes all 5 hook
/// Git auto-eligibility gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutoValidatedProof {
    /// What satisfied the validation gate (`zero-deletion-reconcile`,
    /// `merged-pr-exact-sha`, or `verified-local-merge`).
    pub proof_kind: &'static str,
    /// Merged PR URL, when proven via a merged GitHub PR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// GitHub PR `headRefOid`, when proven via a merged GitHub PR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_ref_oid: Option<String>,
    /// Live branch or worktree tip SHA at verification time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip_sha: Option<String>,
    /// Recorded `creation_sha` when proven via local-only merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_sha: Option<String>,
}

/// Inputs to [`evaluate`].
#[derive(Debug, Clone, Copy)]
pub struct EligibilityInput<'a> {
    /// Stored object row.
    pub row: &'a ObjectRow,
    /// Effective provenance reason (`row.provenance.validation_reason` or
    /// legacy/imported derivation from `scope::effective_validation_reason`).
    pub validation_reason: Option<ValidationReason>,
    /// Whether cleaning this object deletes nothing (already-merged/closed PR,
    /// confirmed-absent item, or already-deleted remote branch).
    pub is_zero_deletion_reconcile: bool,
    /// Gate 3: caller holds disposal authority and no other live session owns it.
    pub has_disposal_authority: bool,
    /// Gate 2: positive end-of-life proof established by live type checks.
    pub proof: Option<&'a EndOfLifeProof>,
    /// Gate 4: every safety check passed at `low` risk (no refusals, no unknown/offline).
    pub all_checks_low_risk: bool,
    /// Gate 5: cleanup effect is reversible (`archive`, `backup-ref`,
    /// `quarantine`, `trash`, or `MarkOnly`; never `hard`).
    pub reversible_effect: bool,
}

/// Outcome of the single shared provenance/validation gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EligibilityDecision {
    /// Object does not require validation (`!row.needs_validation`).
    Validated,
    /// Hook-captured item requires zero deletion (merged/closed PR, confirmed-absent,
    /// or already-deleted remote branch) and auto-reconciles safely.
    AutoReconcile {
        /// Proof recorded in `action_log`.
        proof: AutoValidatedProof,
    },
    /// Hook-captured Git artifact (`worktree` or `branch`) satisfied all 5 gates.
    /// Callers record `proof` in `action_log` WITHOUT flipping `needs_validation`
    /// on the `objects` row.
    HookGitAutoEligible {
        /// Proof recorded in `action_log`.
        proof: AutoValidatedProof,
    },
    /// Strictly gated: requires manual `brot object validate <id>`.
    Gated {
        /// Clear explanation of which gate failed.
        reason: String,
    },
}

impl EligibilityDecision {
    /// Whether this object passes the validation gate without manual `validate`.
    #[must_use]
    pub const fn is_eligible(&self) -> bool {
        !matches!(self, Self::Gated { .. })
    }

    /// Proof to record in `action_log`, if the gate passed via auto-eligibility
    /// or zero-deletion auto-reconciliation.
    #[must_use]
    pub const fn proof(&self) -> Option<&AutoValidatedProof> {
        match self {
            Self::AutoReconcile { proof } | Self::HookGitAutoEligible { proof } => Some(proof),
            Self::Validated | Self::Gated { .. } => None,
        }
    }
}

/// Whether a `needs_validation` row could *potentially* satisfy auto-eligibility
/// or zero-deletion auto-reconciliation once live checks run (used in `object
/// clean` Stage 3 to short-circuit strictly gated rows before running git/gh).
#[must_use]
pub fn may_auto_qualify(
    row: &ObjectRow,
    validation_reason: Option<ValidationReason>,
    is_confirmed_absent: bool,
) -> bool {
    if !row.needs_validation {
        return true;
    }
    // Always strictly gated: unattributed, imported, recovered, revived.
    if validation_reason != Some(ValidationReason::HookCapture) {
        return false;
    }
    if is_confirmed_absent {
        return true;
    }
    matches!(row.type_key.as_str(), "worktree" | "branch" | "pr")
}

/// Evaluate whether `input.row` passes the validation/provenance gate (`Q1`).
#[must_use]
pub fn evaluate(input: &EligibilityInput<'_>) -> EligibilityDecision {
    let row = input.row;
    if !row.needs_validation {
        return EligibilityDecision::Validated;
    }

    // Always strictly gated: unattributed, imported, recovered, revived (or unknown legacy).
    match input.validation_reason {
        Some(ValidationReason::HookCapture) => {}
        Some(other) => {
            return EligibilityDecision::Gated {
                reason: format!(
                    "provenance '{}' always requires manual 'brot object validate {}'",
                    other.as_str(),
                    row.id
                ),
            };
        }
        None => {
            return EligibilityDecision::Gated {
                reason: format!(
                    "unverified provenance requires manual 'brot object validate {}'",
                    row.id
                ),
            };
        }
    }

    // Zero-deletion auto-reconciliation for hook-captured items (already-merged/closed PR,
    // confirmed-absent artifact, or already-deleted remote branch).
    if input.is_zero_deletion_reconcile {
        if !input.has_disposal_authority {
            return EligibilityDecision::Gated {
                reason: "caller lacks disposal authority".to_owned(),
            };
        }
        return EligibilityDecision::AutoReconcile {
            proof: AutoValidatedProof {
                proof_kind: "zero-deletion-reconcile",
                pr_url: None,
                head_ref_oid: None,
                tip_sha: None,
                creation_sha: row.provenance.creation_sha.clone(),
            },
        };
    }

    // All hook-captured files/directories/cloud/custom items stay strictly gated (no `/tmp` exemption).
    if !matches!(row.type_key.as_str(), "worktree" | "branch") {
        return EligibilityDecision::Gated {
            reason: format!(
                "hook-captured {} requires manual 'brot object validate {}'",
                row.type_key, row.id
            ),
        };
    }

    // Gate 1: creation-proving capture (C102/C103-C105/C108 + `git worktree add -b`).
    // Plain `C101` on an existing branch/detached HEAD and plain `C106` push-to-existing stay gated.
    if !row.provenance.creation_proving {
        return EligibilityDecision::Gated {
            reason: format!(
                "hook capture did not prove creation of this {}; run 'brot object validate {}'",
                row.type_key, row.id
            ),
        };
    }

    // Gate 3: disposal authority.
    if !input.has_disposal_authority {
        return EligibilityDecision::Gated {
            reason: "caller lacks disposal authority (active or co-owned session)".to_owned(),
        };
    }

    // Gate 4: all safety checks pass at low risk.
    if !input.all_checks_low_risk {
        return EligibilityDecision::Gated {
            reason: "safety checks did not all pass at low risk".to_owned(),
        };
    }

    // Gate 5: reversible cleanup effect (never `hard`).
    if !input.reversible_effect {
        return EligibilityDecision::Gated {
            reason:
                "hook auto-eligibility requires a reversible mode (archive/backup-ref), never hard"
                    .to_owned(),
        };
    }

    // Gate 2: positive end-of-life proof beyond mere ancestry.
    match input.proof {
        Some(EndOfLifeProof::MergedPr {
            url,
            head_ref_oid,
            tip_sha,
            exact_sha_match: true,
            ..
        }) => EligibilityDecision::HookGitAutoEligible {
            proof: AutoValidatedProof {
                proof_kind: "merged-pr-exact-sha",
                pr_url: Some(url.clone()),
                head_ref_oid: Some(head_ref_oid.clone()),
                tip_sha: Some(tip_sha.clone()),
                creation_sha: row.provenance.creation_sha.clone(),
            },
        },
        Some(EndOfLifeProof::MergedPr {
            exact_sha_match: false,
            ..
        }) => EligibilityDecision::Gated {
            reason: "merged PR headRefOid does not exactly equal live branch tip".to_owned(),
        },
        Some(EndOfLifeProof::LocalAncestor { tip_sha, .. }) => {
            match row.provenance.creation_sha.as_deref() {
                Some(created) if !created.is_empty() && created != tip_sha.as_str() => {
                    EligibilityDecision::HookGitAutoEligible {
                        proof: AutoValidatedProof {
                            proof_kind: "verified-local-merge",
                            pr_url: None,
                            head_ref_oid: None,
                            tip_sha: Some(tip_sha.clone()),
                            creation_sha: Some(created.to_owned()),
                        },
                    }
                }
                Some(_) => EligibilityDecision::Gated {
                    reason: format!(
                        "branch tip {tip_sha} has not advanced past creation_sha; run 'brot object validate {}'",
                        row.id
                    ),
                },
                None => EligibilityDecision::Gated {
                    reason: format!(
                        "no creation_sha recorded to verify local-only merge; run 'brot object validate {}'",
                        row.id
                    ),
                },
            }
        }
        Some(EndOfLifeProof::RemoteAbsent) => EligibilityDecision::AutoReconcile {
            proof: AutoValidatedProof {
                proof_kind: "zero-deletion-reconcile",
                pr_url: None,
                head_ref_oid: None,
                tip_sha: None,
                creation_sha: row.provenance.creation_sha.clone(),
            },
        },
        Some(EndOfLifeProof::PrTerminal { .. }) | None => EligibilityDecision::Gated {
            reason: format!(
                "no positive end-of-life proof (exact merged PR or verified local merge); run 'brot object validate {}'",
                row.id
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CloseMetadata, ObjectCommands, ObjectId, ObjectProvenance, Status};

    fn row(type_key: &str, needs_validation: bool, prov: ObjectProvenance) -> ObjectRow {
        ObjectRow {
            id: ObjectId(7),
            type_key: type_key.to_owned(),
            subtype: None,
            locator_key: format!("{type_key}:/tmp/x"),
            locator_json: "{}".to_owned(),
            status: Status::Active,
            orphaned: false,
            needs_validation,
            status_checked_at: "t".to_owned(),
            status_reason: "r".to_owned(),
            commands: ObjectCommands::NONE,
            created_at: "t".to_owned(),
            updated_at: "t".to_owned(),
            close: CloseMetadata::default(),
            revision: 0,
            lifetime: 0,
            provenance: prov,
            planes: crate::model::ObjectPlanes::ephemeral_unknown(),
        }
    }

    #[test]
    fn non_hook_provenance_and_hook_files_stay_strictly_gated() {
        for reason in [
            ValidationReason::Unattributed,
            ValidationReason::Imported,
            ValidationReason::Recovered,
            ValidationReason::Revived,
        ] {
            let r = row(
                "branch",
                true,
                ObjectProvenance {
                    validation_reason: Some(reason),
                    creation_sha: Some("aaa".into()),
                    repo_common_dir: Some("/r/.git".into()),
                    creation_proving: true,
                },
            );
            let proof = EndOfLifeProof::MergedPr {
                number: 1,
                url: "https://github.com/o/r/pull/1".into(),
                head_ref_oid: "bbb".into(),
                tip_sha: "bbb".into(),
                exact_sha_match: true,
            };
            let d = evaluate(&EligibilityInput {
                row: &r,
                validation_reason: Some(reason),
                is_zero_deletion_reconcile: false,
                has_disposal_authority: true,
                proof: Some(&proof),
                all_checks_low_risk: true,
                reversible_effect: true,
            });
            assert!(!d.is_eligible(), "{reason:?} must stay gated: {d:?}");
        }

        // Hook-captured file even under /tmp stays strictly gated (no /tmp exemption).
        let f = row(
            "file",
            true,
            ObjectProvenance {
                validation_reason: Some(ValidationReason::HookCapture),
                creation_sha: None,
                repo_common_dir: None,
                creation_proving: true,
            },
        );
        let d = evaluate(&EligibilityInput {
            row: &f,
            validation_reason: Some(ValidationReason::HookCapture),
            is_zero_deletion_reconcile: false,
            has_disposal_authority: true,
            proof: None,
            all_checks_low_risk: true,
            reversible_effect: true,
        });
        assert!(!d.is_eligible(), "hook file must stay gated: {d:?}");
    }

    #[test]
    fn hook_git_artifact_passes_only_when_all_five_gates_hold() {
        let r = row(
            "branch",
            true,
            ObjectProvenance {
                validation_reason: Some(ValidationReason::HookCapture),
                creation_sha: Some("111".into()),
                repo_common_dir: Some("/r/.git".into()),
                creation_proving: true,
            },
        );
        let merged = EndOfLifeProof::MergedPr {
            number: 42,
            url: "https://github.com/o/r/pull/42".into(),
            head_ref_oid: "222".into(),
            tip_sha: "222".into(),
            exact_sha_match: true,
        };
        let ok = evaluate(&EligibilityInput {
            row: &r,
            validation_reason: Some(ValidationReason::HookCapture),
            is_zero_deletion_reconcile: false,
            has_disposal_authority: true,
            proof: Some(&merged),
            all_checks_low_risk: true,
            reversible_effect: true,
        });
        assert!(matches!(
            ok,
            EligibilityDecision::HookGitAutoEligible { .. }
        ));

        // Local merge past creation_sha passes; tip == creation_sha or missing creation_sha fails.
        let local_ok = EndOfLifeProof::LocalAncestor {
            base: "refs/heads/main".into(),
            tip_sha: "222".into(),
        };
        assert!(
            evaluate(&EligibilityInput {
                row: &r,
                validation_reason: Some(ValidationReason::HookCapture),
                is_zero_deletion_reconcile: false,
                has_disposal_authority: true,
                proof: Some(&local_ok),
                all_checks_low_risk: true,
                reversible_effect: true,
            })
            .is_eligible()
        );

        let local_same = EndOfLifeProof::LocalAncestor {
            base: "refs/heads/main".into(),
            tip_sha: "111".into(),
        };
        assert!(
            !evaluate(&EligibilityInput {
                row: &r,
                validation_reason: Some(ValidationReason::HookCapture),
                is_zero_deletion_reconcile: false,
                has_disposal_authority: true,
                proof: Some(&local_same),
                all_checks_low_risk: true,
                reversible_effect: true,
            })
            .is_eligible()
        );

        // Non-creation-proving (e.g. C101 existing branch / C106 push) stays gated.
        let mut non_creating = r.clone();
        non_creating.provenance.creation_proving = false;
        assert!(
            !evaluate(&EligibilityInput {
                row: &non_creating,
                validation_reason: Some(ValidationReason::HookCapture),
                is_zero_deletion_reconcile: false,
                has_disposal_authority: true,
                proof: Some(&merged),
                all_checks_low_risk: true,
                reversible_effect: true,
            })
            .is_eligible()
        );

        // Irreversible hard mode fails gate 5.
        assert!(
            !evaluate(&EligibilityInput {
                row: &r,
                validation_reason: Some(ValidationReason::HookCapture),
                is_zero_deletion_reconcile: false,
                has_disposal_authority: true,
                proof: Some(&merged),
                all_checks_low_risk: true,
                reversible_effect: false,
            })
            .is_eligible()
        );
    }
}
