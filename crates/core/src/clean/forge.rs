//! `check` and `plan_clean` of `pr` (design §6.2): stage 5 reads the state
//! with `ForgeEffects::pr_view`. Lane C1.

use super::model::{CleanPlan, Effect, TypeCheck};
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

/// The type check of a PR: none, since closing is reversible.
///
/// # Errors
/// None.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Ok(TypeCheck::pass())
}

/// `GhPrClose` for an open PR, `MarkOnly` for a merged or closed one.
///
/// PR `close` mode closes an open PR without deleting its remote head branch,
/// recording the preserved branch ref in the plan and action log (`P23`).
///
/// # Errors
/// `BROT102`, `BROT103` or `BROT401` from the state read.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    let url = obj.locator.fields.get("url").cloned().ok_or_else(|| {
        BrotError::new(
            ErrorCode::Unexpected,
            format!("{} is not a pull request locator", obj.locator.display()),
        )
    })?;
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
    use crate::clean::model::End;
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

    fn plan(w: &ContractWorld) -> Result<CleanPlan, BrotError> {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(3),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        assert!(check(&obj, &w.check_ports()).unwrap().passes());
        plan_clean(&obj, &w.plan_ports())
    }

    fn execute(
        w: &ContractWorld,
        p: CleanPlan,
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
        crate::clean::effects::run(&p.approve(&[]), &cx)
    }

    #[test]
    fn an_open_pr_is_closed_and_a_finished_one_is_marked() {
        let w = ContractWorld::default();
        w.forge_effects.pr(URL, PrState::Open);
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
        let out = execute(&w, p, &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(
            w.forge_effects.calls(),
            [
                ("view".to_owned(), URL.to_owned()),
                ("close".to_owned(), URL.to_owned())
            ]
        );
        assert!(host.calls().contains(&HostCall::Checkpoint(
            crate::clean::Checkpoint::AfterPrClose
        )));

        for state in [PrState::Merged, PrState::Closed] {
            let w = ContractWorld::default();
            w.forge_effects.pr(URL, state);
            let p = plan(&w).unwrap();
            assert_eq!(p.effects, [Effect::MarkOnly]);
            assert_eq!(p.mode, Some(crate::config::DeleteMode::Close));
        }
    }

    /// P23-TS04: PR `close` mode closes an open PR without deleting its remote
    /// head branch and records the preserved branch ref in plan and outcome.
    #[test]
    fn p23_ts04_pr_close_mode_preserves_remote_branch_ref() {
        let w = ContractWorld::default();
        w.forge_effects
            .pr_with_head_ref(URL, PrState::Open, "feat/preserved-branch");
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
        let out = execute(&w, p, &host).unwrap();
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

    /// P05-TS23 and step 10c: `gh` failures keep their codes.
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
            assert_eq!(plan(&w).unwrap_err().code, code);

            // The fake fails the state read too: every case releases.
            let w = ContractWorld::default();
            w.forge_effects.pr(URL, PrState::Open);
            let p = plan(&w).unwrap();
            w.forge_effects.fail(f);
            let e = execute(&w, p, &RecordingHost::new()).unwrap_err();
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
