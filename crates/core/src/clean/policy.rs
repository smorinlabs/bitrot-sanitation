//! Stored cleanup policy enforcement and risk classification
//! (design §9, §13; P22, T4 `C-2`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`).
//!
//! Pure functions: no I/O, no store access. Every risk class and policy
//! decision is computed deterministically from the plan, collected refusals,
//! effective [`CleanPolicy`], caller trust [`Source`], and stage-9 flags.

use super::model::{CleanPlan, Effect, Refusal, RiskClass};
use crate::config::{CleanPolicy, DeleteMode};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, Source};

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

/// Inputs to stage-9 policy evaluation for one claiming object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyContext {
    /// Effective `[clean] policy`.
    pub policy: CleanPolicy,
    /// Calling trust level.
    pub source: Source,
    /// Computed plan risk class.
    pub risk: RiskClass,
    /// Whether this invocation has more than one unique object (used for
    /// `confirm-each` vs `confirm-batch` batch handling).
    pub batch: bool,
    /// `--yes`.
    pub yes: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
}

/// What stage 9 must do for a claiming object under the effective policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Proceed directly to stage 10 without prompting.
    Proceed,
    /// Prompt interactively for this object.
    PromptObject,
    /// Prompt interactively once for the batch (handled by the batch loop).
    PromptBatch,
    /// Refuse without prompting (`BROT205` or `BROT402` or `BROT505`).
    Refuse(BrotError),
}

fn consent_err(id: ObjectId, why: impl Into<String>, hint: impl Into<String>) -> PolicyDecision {
    PolicyDecision::Refuse(
        BrotError::new(
            ErrorCode::ConsentUnavailable,
            format!("{id} was not cleaned: {}", why.into()),
        )
        .with_hint(hint),
    )
}

fn trust_err(id: ObjectId, policy: CleanPolicy, source: Source) -> PolicyDecision {
    PolicyDecision::Refuse(
        BrotError::new(
            ErrorCode::TrustRefused,
            format!(
                "{id} was not cleaned: {} caller cannot satisfy clean.policy '{}'",
                source.article(),
                policy.as_str()
            ),
        )
        .with_hint("run as a human at a terminal, or from an agent session with user approval (--on-behalf-of user --yes)"),
    )
}

/// Standard `auto` (D-3 / R8.1 / R8.2) stage-9 rules: `--yes` consents,
/// `--no-input` without `--yes` refuses `BROT205`, non-TTY proceeds
/// autonomously, TTY prompts per object.
fn standard_auto(id: ObjectId, ctx: PolicyContext) -> PolicyDecision {
    if ctx.yes {
        return PolicyDecision::Proceed;
    }
    if ctx.no_input {
        return consent_err(
            id,
            "--no-input was given without --yes",
            "pass --yes to consent without a prompt",
        );
    }
    if !ctx.stdin_tty {
        return PolicyDecision::Proceed;
    }
    PolicyDecision::PromptObject
}

/// Confirmation-required stage-9 rules shared by `confirm-each`,
/// `confirm-batch`, and `soft-risk` items under `auto-low-risk`.
fn require_confirmation(id: ObjectId, ctx: PolicyContext, allow_batch: bool) -> PolicyDecision {
    let policy = ctx.policy;
    match ctx.source {
        Source::Hook | Source::Unattributed => trust_err(id, policy, ctx.source),
        Source::Agent => {
            let hint = if allow_batch {
                "show the --dry-run plan, get user approval, and re-run with --on-behalf-of user --yes (or run as a human)"
            } else {
                "show the --dry-run plan, get user approval for one object at a time, and re-run with --on-behalf-of user --yes (or run as a human)"
            };
            consent_err(
                id,
                format!(
                    "clean.policy '{}' requires explicit user confirmation (risk: {})",
                    policy.as_str(),
                    ctx.risk.as_str()
                ),
                hint,
            )
        }
        Source::AgentRequested => {
            if !allow_batch && ctx.batch {
                return consent_err(
                    id,
                    "clean.policy 'confirm-each' requires confirming one object at a time",
                    "run separate 'brot object clean <id> --on-behalf-of user --yes' commands after user approval, or run as a human",
                );
            }
            if ctx.yes {
                return PolicyDecision::Proceed;
            }
            if ctx.no_input {
                return consent_err(
                    id,
                    "--no-input was given without --yes",
                    "pass --yes alongside --on-behalf-of user after user approval",
                );
            }
            if ctx.stdin_tty {
                if allow_batch && ctx.batch && policy == CleanPolicy::ConfirmBatch {
                    PolicyDecision::PromptBatch
                } else {
                    PolicyDecision::PromptObject
                }
            } else {
                consent_err(
                    id,
                    format!(
                        "clean.policy '{}' requires --yes with --on-behalf-of user when stdin is not a terminal",
                        policy.as_str()
                    ),
                    "pass --on-behalf-of user --yes after user approval",
                )
            }
        }
        Source::Human => {
            if ctx.yes {
                return PolicyDecision::Proceed;
            }
            if ctx.no_input {
                return consent_err(
                    id,
                    "--no-input was given without --yes",
                    "pass --yes to consent without a prompt",
                );
            }
            if ctx.stdin_tty {
                if allow_batch && ctx.batch && policy == CleanPolicy::ConfirmBatch {
                    PolicyDecision::PromptBatch
                } else {
                    PolicyDecision::PromptObject
                }
            } else {
                consent_err(
                    id,
                    format!(
                        "clean.policy '{}' requires interactive confirmation or --yes",
                        policy.as_str()
                    ),
                    "pass --yes or run at a terminal",
                )
            }
        }
    }
}

/// Evaluate stage-9 policy enforcement for a claiming object.
#[must_use]
pub fn evaluate(id: ObjectId, ctx: PolicyContext) -> PolicyDecision {
    // Defense in depth: hard stops are never bypassed by any policy.
    if ctx.risk == RiskClass::HardStop {
        return PolicyDecision::Refuse(BrotError::new(
            ErrorCode::DenyList,
            format!("{id} was not cleaned: hard-stop refusal cannot be bypassed by policy"),
        ));
    }
    match ctx.policy {
        CleanPolicy::Direct => PolicyDecision::Proceed,
        CleanPolicy::Auto => standard_auto(id, ctx),
        CleanPolicy::AutoLowRisk => match ctx.risk {
            RiskClass::Low => standard_auto(id, ctx),
            RiskClass::SoftRisk => require_confirmation(id, ctx, true),
            RiskClass::HardStop => unreachable!("handled above"),
        },
        CleanPolicy::ConfirmBatch => require_confirmation(id, ctx, true),
        CleanPolicy::ConfirmEach => require_confirmation(id, ctx, false),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::clean::model::RefusalKey;

    fn ctx(policy: CleanPolicy, source: Source, risk: RiskClass) -> PolicyContext {
        PolicyContext {
            policy,
            source,
            risk,
            batch: false,
            yes: false,
            no_input: false,
            stdin_tty: false,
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

        // Overridable refusals -> soft-risk.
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

        // Never-overridable refusals -> hard-stop (even alongside a soft-risk).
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

        // Stale-entry `submodules` is non-overridable -> hard-stop.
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

        // P31-TS01: remote-branch `backup-ref` is `low` risk when clean, `hard`
        // is `soft-risk`, `pr-closed-unmerged` is `soft-risk`, and `default-branch`
        // is `hard-stop`.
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

        // P27-TS01: an open PR gated by `BROT504:pr-open` is `soft-risk`,
        // while a merged/closed PR (`MarkOnly`, zero refusals) stays `low`.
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

    /// P22-TS03: pure policy evaluation matrix across all 5 policies, caller
    /// trust levels, risk classes, and batch flags.
    #[test]
    fn p22_ts03_policy_evaluation_matrix() {
        let id = ObjectId(1);

        // Hard-stop is never bypassed under any policy, even `direct` with human + --yes.
        for &policy in CleanPolicy::ALL {
            let c = PolicyContext {
                yes: true,
                stdin_tty: true,
                ..ctx(policy, Source::Human, RiskClass::HardStop)
            };
            assert!(
                matches!(evaluate(id, c), PolicyDecision::Refuse(e) if e.code == ErrorCode::DenyList),
                "{policy}"
            );
        }

        // `confirm-each`: agent refused BROT205 even with --yes; unattributed BROT402;
        // agent-requested single --yes proceeds, batch refused BROT205; human TTY prompts per object.
        assert!(matches!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    ..ctx(CleanPolicy::ConfirmEach, Source::Agent, RiskClass::Low)
                }
            ),
            PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
        ));
        assert!(matches!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    ..ctx(CleanPolicy::ConfirmEach, Source::Unattributed, RiskClass::Low)
                }
            ),
            PolicyDecision::Refuse(e) if e.code == ErrorCode::TrustRefused
        ));
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    ..ctx(
                        CleanPolicy::ConfirmEach,
                        Source::AgentRequested,
                        RiskClass::Low
                    )
                }
            ),
            PolicyDecision::Proceed
        );
        assert!(matches!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    batch: true,
                    ..ctx(CleanPolicy::ConfirmEach, Source::AgentRequested, RiskClass::Low)
                }
            ),
            PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
        ));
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

        // `confirm-batch`: agent-requested batch with --yes proceeds; human TTY batch prompts once.
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    batch: true,
                    ..ctx(
                        CleanPolicy::ConfirmBatch,
                        Source::AgentRequested,
                        RiskClass::Low
                    )
                }
            ),
            PolicyDecision::Proceed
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

        // `auto-low-risk`: agent proceeds on low, refused BROT205 on soft-risk even with --yes.
        assert_eq!(
            evaluate(
                id,
                ctx(CleanPolicy::AutoLowRisk, Source::Agent, RiskClass::Low)
            ),
            PolicyDecision::Proceed
        );
        assert!(matches!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    ..ctx(CleanPolicy::AutoLowRisk, Source::Agent, RiskClass::SoftRisk)
                }
            ),
            PolicyDecision::Refuse(e) if e.code == ErrorCode::ConsentUnavailable
        ));
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    yes: true,
                    ..ctx(
                        CleanPolicy::AutoLowRisk,
                        Source::AgentRequested,
                        RiskClass::SoftRisk
                    )
                }
            ),
            PolicyDecision::Proceed
        );

        // `auto`: agent proceeds on low and soft-risk without TTY; TTY without --yes prompts.
        assert_eq!(
            evaluate(
                id,
                ctx(CleanPolicy::Auto, Source::Agent, RiskClass::SoftRisk)
            ),
            PolicyDecision::Proceed
        );
        assert_eq!(
            evaluate(
                id,
                PolicyContext {
                    stdin_tty: true,
                    ..ctx(CleanPolicy::Auto, Source::Human, RiskClass::Low)
                }
            ),
            PolicyDecision::PromptObject
        );

        // `direct`: proceeds without prompt even on TTY or --no-input without --yes.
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
    }
}
