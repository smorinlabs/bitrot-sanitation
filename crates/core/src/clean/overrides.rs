//! Stage 7, the override gate (design §9.2; owner decision D-D): an
//! override clears only the refusals it names. Pure functions; the
//! pipeline persists the `override` action in step 10a.

use serde_json::{Value, json};

use super::model::{ApprovedPlan, Effect, Refusal, RefusalKey};
use crate::error::{BrotError, ErrorCode};

/// The command-line flags of the gate.
#[derive(Debug, Clone, Copy)]
pub struct OverrideFlags<'a> {
    /// `--force`.
    pub force: bool,
    /// `--force-agent`.
    pub force_agent: bool,
    /// Every `--override <key>`.
    pub overrides: &'a [RefusalKey],
    /// `--reason`.
    pub reason: Option<&'a str>,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// Whether the caller is a `human`.
    pub human: bool,
}

impl OverrideFlags<'_> {
    /// Whether any force flag was given.
    #[must_use]
    pub const fn forced(&self) -> bool {
        self.force || self.force_agent
    }
}

fn usage(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

/// The flag rules of §9.2, checked once per command before any object:
/// `BROT201` for a bad combination (an override without a force flag, a
/// force flag without an override, a key that is never overridable,
/// `--force-agent` without `--reason`), then `BROT402` for `--force`
/// without a TTY or from a caller that is not `human`.
///
/// # Errors
/// `BROT201` or `BROT402`.
pub fn validate(f: &OverrideFlags<'_>) -> Result<(), BrotError> {
    if f.force && f.force_agent {
        return Err(usage("--force and --force-agent cannot be used together"));
    }
    if !f.overrides.is_empty() && !f.forced() {
        return Err(
            usage("--override needs --force (a person at a terminal) or --force-agent")
                .with_hint("for example: --force-agent --override BROT504:no-check --reason '…'"),
        );
    }
    if f.forced() && f.overrides.is_empty() {
        return Err(usage(
            "--force and --force-agent clear only the refusals named with --override <key>",
        )
        .with_hint("run with --dry-run to see each refusal's key"));
    }
    if let Some(k) = f.overrides.iter().find(|k| k.never_overridable()) {
        return Err(usage(format!("{k} can never be overridden")));
    }
    if f.force_agent && f.reason.is_none_or(|r| r.trim().is_empty()) {
        return Err(usage("--force-agent needs --reason <text>"));
    }
    if f.force && !(f.stdin_tty && f.human) {
        return Err(BrotError::new(
            ErrorCode::TrustRefused,
            "--force is for a person at a terminal",
        )
        .with_hint("an agent uses --force-agent with --reason"));
    }
    Ok(())
}

/// What stage 7 decided for one object.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Gate {
    /// The collected keys an `--override` named, in the order found.
    pub cleared: Vec<RefusalKey>,
    /// The collected refusals no `--override` named.
    pub uncleared: Vec<Refusal>,
    /// The given keys that matched no refusal of this object.
    pub unused: Vec<RefusalKey>,
}

impl Gate {
    /// The refusal the object stops with: the code of the first uncleared
    /// refusal (`BROT503`, `BROT504` or `BROT506`), listing every uncleared
    /// key. An uncleared `BROT503:unevaluated-blocker` also names the other
    /// way out: a fresh evaluation, then the clean again.
    #[must_use]
    pub fn error(&self) -> Option<BrotError> {
        let first = self.uncleared.first()?;
        let mut keys: Vec<&str> = Vec::new();
        for r in &self.uncleared {
            if !keys.contains(&r.key.as_str()) {
                keys.push(r.key.as_str());
            }
        }
        let detail: Vec<String> = self
            .uncleared
            .iter()
            .map(|r| format!("{}: {}", r.key, r.message))
            .collect();
        let flags: Vec<String> = keys.iter().map(|k| format!("--override {k}")).collect();
        let evaluate = if keys.contains(&RefusalKey::UnevaluatedBlocker.as_str()) {
            "run 'brot blocker evaluate --all' first, then clean again; or "
        } else {
            ""
        };
        Some(
            BrotError::new(first.key.code(), format!("refused: {}", detail.join("; "))).with_hint(
                format!(
                    "{evaluate}to clear them by name: --force-agent --reason '…' {}",
                    flags.join(" ")
                ),
            ),
        )
    }
}

/// Decide the collected refusals of one object (stages 4 and 6b).
#[must_use]
pub fn gate(collected: &[Refusal], overrides: &[RefusalKey]) -> Gate {
    let mut g = Gate::default();
    for r in collected {
        if overrides.contains(&r.key) {
            if !g.cleared.contains(&r.key) {
                g.cleared.push(r.key);
            }
        } else {
            g.uncleared.push(r.clone());
        }
    }
    for k in overrides {
        if !collected.iter().any(|r| r.key == *k) && !g.unused.contains(k) {
            g.unused.push(*k);
        }
    }
    g
}

/// The effect variants an approved plan runs, as recorded in the
/// `override` action: each effect's name, with ` --force` on a worktree
/// removal the cleared keys selected it for.
#[must_use]
pub fn variants(plan: &ApprovedPlan) -> Vec<String> {
    plan.plan()
        .effects
        .iter()
        .map(|e| match e {
            Effect::GitWorktreeRemove { force: true, .. } => format!("{} --force", e.name()),
            _ => e.name().to_owned(),
        })
        .collect()
}

/// The `override` action's `detail` (§9.2): the session and trust level
/// (also on the action row), the flag, the reason (empty when a person gave
/// none), every cleared key, and the effect variants selected.
#[must_use]
pub fn detail(
    plan: &ApprovedPlan,
    flags: &OverrideFlags<'_>,
    session: Option<String>,
    trust: &str,
) -> Value {
    json!({
        "session": session,
        "trust": trust,
        "flag": if flags.force { "--force" } else { "--force-agent" },
        "reason": flags.reason.unwrap_or(""),
        "cleared": plan.cleared(),
        "variant": variants(plan),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::model::CleanPlan;
    use std::path::PathBuf;

    fn agent(keys: &[RefusalKey]) -> OverrideFlags<'_> {
        OverrideFlags {
            force: false,
            force_agent: true,
            overrides: keys,
            reason: Some("done"),
            stdin_tty: false,
            human: false,
        }
    }

    fn human(keys: &[RefusalKey], tty: bool, is_human: bool) -> OverrideFlags<'_> {
        OverrideFlags {
            force: true,
            force_agent: false,
            overrides: keys,
            reason: None,
            stdin_tty: tty,
            human: is_human,
        }
    }

    fn code(f: &OverrideFlags<'_>) -> Option<ErrorCode> {
        validate(f).err().map(|e| e.code)
    }

    /// P05-TS07, the flag lines.
    #[test]
    fn ts07_flag_rules() {
        let k = [RefusalKey::NoCheck];
        assert_eq!(code(&agent(&k)), None);
        assert_eq!(code(&human(&k, false, true)), Some(ErrorCode::TrustRefused));
        assert_eq!(code(&human(&k, true, false)), Some(ErrorCode::TrustRefused));
        assert_eq!(code(&human(&k, true, true)), None, "no reason needed");
        for reason in [None, Some(""), Some("  ")] {
            let f = OverrideFlags {
                reason,
                ..agent(&k)
            };
            assert_eq!(code(&f), Some(ErrorCode::Usage), "{reason:?}");
        }
        let bare = OverrideFlags {
            force_agent: false,
            ..agent(&k)
        };
        assert_eq!(code(&bare), Some(ErrorCode::Usage), "--override alone");
        assert_eq!(code(&agent(&[])), Some(ErrorCode::Usage));
        assert_eq!(code(&human(&[], true, true)), Some(ErrorCode::Usage));
        let never: Vec<RefusalKey> = RefusalKey::ALL
            .iter()
            .copied()
            .filter(|k| k.never_overridable())
            .collect();
        assert_eq!(never.len(), 8);
        for n in never {
            let keys = [RefusalKey::NoCheck, n];
            assert_eq!(code(&agent(&keys)), Some(ErrorCode::Usage), "{n}");
        }
    }

    fn refusal(k: RefusalKey) -> Refusal {
        Refusal::new(k, k.as_str())
    }

    /// P05-TS07: an override clears only the refusal it names; the rest
    /// stop the object with the first one's code; unmatched keys are
    /// listed as unused.
    #[test]
    fn ts07_an_override_clears_only_what_it_names() {
        let collected = [
            refusal(RefusalKey::DirtyTree),
            refusal(RefusalKey::EscapingSymlink),
        ];
        let g = gate(
            &collected,
            &[RefusalKey::EscapingSymlink, RefusalKey::Unmerged],
        );
        assert_eq!(g.cleared, [RefusalKey::EscapingSymlink]);
        assert_eq!(g.unused, [RefusalKey::Unmerged]);
        let e = g.error().expect("still refused");
        assert_eq!(e.code, ErrorCode::TypeCheckRefused);
        assert!(e.message.contains("BROT504:dirty-tree"), "{}", e.message);
        let g = gate(&collected[1..], &[]);
        assert_eq!(g.error().map(|e| e.code), Some(ErrorCode::SanityRefused));
        let all = [RefusalKey::DirtyTree, RefusalKey::EscapingSymlink];
        assert!(gate(&collected, &all).error().is_none());
    }

    /// P05-TS07: the `override` action's detail, and the variant that only
    /// `dirty-tree` or `submodules` selects.
    #[test]
    fn ts07_the_override_detail_records_keys_reason_and_variant() {
        let wt = |cleared: &[RefusalKey]| {
            CleanPlan::only(Effect::GitWorktreeRemove {
                common_dir: PathBuf::from("/r/.git"),
                path: PathBuf::from("/r/wt"),
                force: false,
                stale_entry: false,
            })
            .approve(cleared)
        };
        assert_eq!(
            variants(&wt(&[RefusalKey::DirtyTree])),
            ["GitWorktreeRemove --force"]
        );
        for k in [
            RefusalKey::UnpushedCommits,
            RefusalKey::Unmerged,
            RefusalKey::EscapingSymlink,
            RefusalKey::IgnoredRepository,
            RefusalKey::NestedRepository,
        ] {
            assert_eq!(variants(&wt(&[k])), ["GitWorktreeRemove"], "{k}");
        }
        let keys = [RefusalKey::DirtyTree];
        let d = detail(&wt(&keys), &human(&keys, true, true), None, "human");
        assert_eq!(d["reason"], "", "a person's empty reason");
        assert_eq!(d["flag"], "--force");
        assert_eq!(d["cleared"], json!(["BROT504:dirty-tree"]));
        assert_eq!(d["trust"], "human");
        assert_eq!(d["variant"], json!(["GitWorktreeRemove --force"]));
    }
}
