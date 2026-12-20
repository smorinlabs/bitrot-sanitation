//! `check` and `plan_clean` of `pr` (design §6.2, P27): queries live PR
//! state with `ForgeEffects::pr_info`, gating open PRs behind the overridable
//! `BROT504:pr-open` refusal. Lane C1.

use super::model::{CleanPlan, Effect, EndOfLifeProof, Refusal, RefusalKey, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{ForgeFailure, PrState};
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The `BrotError` of a forge failure: `BROT401`, `BROT102` or `BROT103`.
#[must_use]
pub fn forge_error(what: &str, f: &ForgeFailure) -> BrotError {
    let e = BrotError::new(f.code(), format!("{what}: {}", f.message()));
    if f.code() == ErrorCode::GhUnauthenticated {
        e.with_hint("run: gh auth login")
    } else {
        e
    }
}

fn pr_url(obj: &ObjectView<'_>) -> Result<String, BrotError> {
    obj.locator.fields.get("url").cloned().ok_or_else(|| {
        BrotError::new(
            ErrorCode::Unexpected,
            format!("{} is not a pull request locator", obj.locator.display()),
        )
    })
}

/// The type check of a PR (design §6.2, P27): query live PR state via
/// `ForgeEffects::pr_info`.
///
/// - `Merged` or `Closed`: passes (`low` risk; `plan_clean` plans `MarkOnly`).
/// - `Open`: raises overridable `soft-risk` refusal `BROT504:pr-open` so
///   cleaning does not close a live PR without an explicit override.
///
/// # Errors
/// `BROT102`, `BROT103` or `BROT401` from the state read; `BROT000` if the
/// stored locator lacks `url`.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    let url = pr_url(obj)?;
    let info = ports
        .forge
        .pr_info(&url)
        .map_err(|f| forge_error(&format!("reading the state of {url}"), &f))?;
    match info.state {
        PrState::Merged => Ok(TypeCheck {
            proof: Some(EndOfLifeProof::PrTerminal {
                state: "merged".to_owned(),
            }),
            ..TypeCheck::default()
        }),
        PrState::Closed => Ok(TypeCheck {
            proof: Some(EndOfLifeProof::PrTerminal {
                state: "closed".to_owned(),
            }),
            ..TypeCheck::default()
        }),
        PrState::Open => {
            let mut evidence = vec![url.clone()];
            if let Some(branch) = info.head_ref {
                evidence.push(format!("head branch: {branch}"));
            }
            Ok(TypeCheck {
                refusals: vec![Refusal {
                    key: RefusalKey::PrOpen,
                    message: format!(
                        "pull request {url} is still open; closing an open PR requires an \
                         explicit override (--force --override BROT504:pr-open, or \
                         --force-agent --override BROT504:pr-open --reason \"...\")"
                    ),
                    evidence,
                }],
                ..TypeCheck::default()
            })
        }
    }
}

/// `GhPrClose` for an open PR, `MarkOnly` for a merged or closed one.
///
/// PR `close` mode closes an open PR without deleting its remote head branch,
/// recording the preserved branch ref in the plan and action log (`P23`).
///
/// # Errors
/// `BROT102`, `BROT103` or `BROT401` from the state read; `BROT000` if the
/// stored locator lacks `url`.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    let url = pr_url(obj)?;
    let info = ports
        .forge
        .pr_info(&url)
        .map_err(|f| forge_error(&format!("reading the state of {url}"), &f))?;
    let (effect, preserved_branch) = match info.state {
        PrState::Open => (
            Effect::GhPrClose {
                url,
                preserved_branch: info.head_ref.clone(),
            },
            info.head_ref,
        ),
        PrState::Merged | PrState::Closed => (Effect::MarkOnly, None),
    };
    let mut plan = CleanPlan::only(effect);
    plan.mode = Some(crate::config::DeleteMode::Close);
    plan.lists.preserved_branch = preserved_branch;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::clean::model::{End, RiskClass};
    use crate::fakes::{HostCall, RecordingHost};
    use crate::model::{ObjectId, Status};
    use crate::types::contract::ContractWorld;
    use crate::types::{ExecCx, Locator};

    const URL: &str = "https://github.com/o/r/pull/7";

    fn locator() -> Locator {
        Locator {
            type_key: "pr",
            subtype: None,
            key: format!("pr:{URL}"),
            fields: BTreeMap::from([("url".to_owned(), URL.to_owned())]),
        }
    }

    fn view(loc: &Locator) -> ObjectView<'_> {
        ObjectView {
            id: ObjectId(3),
            locator: loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        }
    }

    fn run_check(w: &ContractWorld) -> Result<TypeCheck, BrotError> {
        let loc = locator();
        check(&view(&loc), &w.check_ports())
    }

    fn plan(w: &ContractWorld) -> Result<CleanPlan, BrotError> {
        let loc = locator();
        plan_clean(&view(&loc), &w.plan_ports())
    }

    fn execute(
        w: &ContractWorld,
        p: CleanPlan,
        cleared: &[RefusalKey],
        host: &RecordingHost,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let ports = w.clean_ports();
        let cx = ExecCx {
            ports: &ports,
            host,
            object: ObjectId(3),
            type_key: "pr",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&p.approve(cleared), &cx)
    }

    /// P27-TS01: an open PR refuses with `BROT504:pr-open` (`soft-risk`,
    /// overridable), a merged or closed PR passes with `MarkOnly`, and an
    /// approved open PR closes via `GhPrClose`.
    #[test]
    fn an_open_pr_is_gated_and_a_finished_one_is_marked() {
        let w = ContractWorld::default();
        w.forge_effects.pr(URL, PrState::Open);
        let c = run_check(&w).unwrap();
        assert_eq!(c.keys(), [RefusalKey::PrOpen]);
        assert_eq!(c.refusals[0].key.risk_class(false), RiskClass::SoftRisk);
        assert!(
            c.refusals[0].message.contains("still open")
                && c.refusals[0]
                    .message
                    .contains("--force --override BROT504:pr-open")
                && c.refusals[0]
                    .message
                    .contains("--force-agent --override BROT504:pr-open --reason"),
            "{}",
            c.refusals[0].message
        );
        assert_eq!(c.refusals[0].evidence, [URL]);

        let p = plan(&w).unwrap();
        assert_eq!(
            p.effects,
            [Effect::GhPrClose {
                url: URL.into(),
                preserved_branch: None,
            }]
        );
        assert_eq!(p.mode, Some(crate::config::DeleteMode::Close));
        let host = RecordingHost::new();
        let out = execute(&w, p, &[RefusalKey::PrOpen], &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(
            w.forge_effects.calls(),
            [
                ("view".to_owned(), URL.to_owned()),
                ("view".to_owned(), URL.to_owned()),
                ("close".to_owned(), URL.to_owned()),
            ]
        );
        assert!(host.calls().contains(&HostCall::Checkpoint(
            crate::clean::Checkpoint::AfterPrClose
        )));

        for state in [PrState::Merged, PrState::Closed] {
            let w = ContractWorld::default();
            w.forge_effects.pr(URL, state);
            assert!(run_check(&w).unwrap().passes(), "{state:?}");
            let p = plan(&w).unwrap();
            assert_eq!(p.effects, [Effect::MarkOnly]);
            assert_eq!(p.mode, Some(crate::config::DeleteMode::Close));
            assert_eq!(p.lists.preserved_branch, None);
        }
    }

    /// P23-TS04 + P27-TS01: PR `close` mode gates an open PR with
    /// `BROT504:pr-open` (carrying the head branch in evidence), and when
    /// overridden closes it without deleting its remote head branch.
    #[test]
    fn p23_ts04_pr_close_mode_preserves_remote_branch_ref() {
        let w = ContractWorld::default();
        w.forge_effects
            .pr_with_head_ref(URL, PrState::Open, "feat/preserved-branch");
        let c = run_check(&w).unwrap();
        assert_eq!(c.keys(), [RefusalKey::PrOpen]);
        assert_eq!(
            c.refusals[0].evidence,
            [URL, "head branch: feat/preserved-branch"]
        );

        let p = plan(&w).unwrap();
        assert_eq!(p.mode, Some(crate::config::DeleteMode::Close));
        assert_eq!(
            p.lists.preserved_branch.as_deref(),
            Some("feat/preserved-branch")
        );
        assert_eq!(
            p.effects,
            [Effect::GhPrClose {
                url: URL.into(),
                preserved_branch: Some("feat/preserved-branch".into()),
            }]
        );
        let host = RecordingHost::new();
        let out = execute(&w, p, &[RefusalKey::PrOpen], &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(
            out.detail["effects"][0]["detail"]["preserved_branch"],
            "feat/preserved-branch"
        );
        assert_eq!(out.detail["effects"][0]["detail"]["keep_branch"], true);
        assert_eq!(
            w.forge_effects.head_ref(URL).as_deref(),
            Some("feat/preserved-branch")
        );
    }

    /// P05-TS23, P27-TS01 and step 10c: `gh` failures keep their codes in
    /// `check`, `plan_clean`, and `execute`.
    #[test]
    fn forge_failures_keep_their_codes() {
        for (f, code) in [
            (
                ForgeFailure::Unauthenticated("login".into()),
                ErrorCode::GhUnauthenticated,
            ),
            (
                ForgeFailure::Network("stopped at the limit".into()),
                ErrorCode::Transport,
            ),
            (ForgeFailure::Tool("odd".into()), ErrorCode::ExternalTool),
        ] {
            let w = ContractWorld::default();
            w.forge_effects.fail(f.clone());
            let check_err = run_check(&w).unwrap_err();
            assert_eq!(check_err.code, code);
            if code == ErrorCode::GhUnauthenticated {
                assert_eq!(check_err.hint.as_deref(), Some("run: gh auth login"));
            }
            assert_eq!(plan(&w).unwrap_err().code, code);

            // The fake fails the state read too: every case releases.
            let w = ContractWorld::default();
            w.forge_effects.pr(URL, PrState::Open);
            let p = plan(&w).unwrap();
            w.forge_effects.fail(f);
            let e = execute(&w, p, &[RefusalKey::PrOpen], &RecordingHost::new()).unwrap_err();
            assert_eq!(e.error.code, code);
            assert!(!e.keep_claim);
        }
    }

    /// A forge whose `pr_close` fails with `failure` and whose `pr_view`
    /// then answers `after`.
    struct CloseFails {
        failure: ForgeFailure,
        after: Result<PrState, ForgeFailure>,
    }

    impl crate::ports::ForgeEffects for CloseFails {
        fn pr_view(&self, _url: &str) -> Result<PrState, ForgeFailure> {
            self.after.clone()
        }

        fn pr_close(&self, _url: &str) -> Result<(), ForgeFailure> {
            Err(self.failure.clone())
        }
    }

    fn close_with(
        forge: &CloseFails,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let w = ContractWorld::default();
        let mut ports = w.clean_ports();
        ports.forge = forge;
        let host = RecordingHost::new();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: ObjectId(3),
            type_key: "pr",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        let p = CleanPlan::only(Effect::GhPrClose {
            url: URL.into(),
            preserved_branch: None,
        });
        crate::clean::effects::run(&p.approve(&[]), &cx)
    }

    /// An uncertain `gh pr close` failure is settled by the state: closed
    /// or merged finishes as cleaned and exits with the error; open
    /// releases; a state that cannot be read releases too.
    #[test]
    fn an_uncertain_close_is_settled_by_the_state() {
        let stopped = || ForgeFailure::Network("gh pr close did not finish".into());
        for state in [PrState::Closed, PrState::Merged] {
            let out = close_with(&CloseFails {
                failure: stopped(),
                after: Ok(state),
            })
            .unwrap();
            assert_eq!(out.end, Some(End::Cleaned));
            assert_eq!(out.exit.unwrap().code, ErrorCode::Transport);
        }
        let e = close_with(&CloseFails {
            failure: stopped(),
            after: Ok(PrState::Open),
        })
        .unwrap_err();
        assert!(!e.keep_claim);
        assert_eq!(e.error.code, ErrorCode::Transport);
        let e = close_with(&CloseFails {
            failure: ForgeFailure::Tool("output cut short".into()),
            after: Err(ForgeFailure::Network("offline".into())),
        })
        .unwrap_err();
        assert!(!e.keep_claim, "an unreadable state releases");
        assert!(e.error.message.contains("may or may not be closed"));
        assert!(
            e.error
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("brot object clean obj_3"))
        );
        // A login request proves nothing ran: release without a read.
        let e = close_with(&CloseFails {
            failure: ForgeFailure::Unauthenticated("gh auth login".into()),
            after: Ok(PrState::Closed),
        })
        .unwrap_err();
        assert!(!e.keep_claim);
        assert_eq!(e.error.code, ErrorCode::GhUnauthenticated);
    }
}
