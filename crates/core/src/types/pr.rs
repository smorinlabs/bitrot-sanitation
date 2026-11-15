//! `pr` (design §2, §6.2): `https://<host>/<owner>/<repo>/pull/<n>`.

use super::{Condition, Existence, Locator, ObjectType, RawLocator, Tri, locator, usage};
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports, PrState};

/// A pull request URL.
#[derive(Debug, Clone, Copy)]
pub struct PrType;

/// Canonicalize a PR URL: `https` scheme, lowercased host, no trailing
/// parts (`/files`, query, fragment), no leading zeros in the number.
///
/// # Errors
/// `BROT201` when the input is not a PR URL.
pub fn canonical_pr_url(input: &str) -> Result<String, BrotError> {
    let bad = || {
        usage(format!(
            "'{input}' is not a PR URL (expected https://<host>/<owner>/<repo>/pull/<n>)"
        ))
    };
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &s[8..]
    } else if lower.starts_with("http://") {
        &s[7..]
    } else {
        return Err(bad());
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    if host.is_empty() || host.contains('@') {
        return Err(bad());
    }
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match segs.as_slice() {
        [owner, repo, "pull", n, ..] => {
            let n: u64 = n.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
            Ok(format!(
                "https://{}/{owner}/{repo}/pull/{n}",
                host.to_ascii_lowercase()
            ))
        }
        _ => Err(bad()),
    }
}

impl ObjectType for PrType {
    fn key(&self) -> &'static str {
        "pr"
    }

    fn canonicalize(&self, raw: &RawLocator, _ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let url = canonical_pr_url(&raw.input)?;
        Ok(locator("pr", None, &url, [("url", url.clone())]))
    }

    fn locate(&self, _loc: &Locator, _ports: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Unknown(
            "checking a PR needs the network".to_owned(),
        ))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::PrMergedOrClosed]
    }

    /// Asks the forge, which is a network call (NFR-2a).
    fn evaluate(&self, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
        if cond.kind != ConditionKind::PrMergedOrClosed {
            return super::not_declared(self.key(), cond.kind);
        }
        match ports.forge.pr_state(cond.reference) {
            Ok(PrState::Merged | PrState::Closed) => Tri::True,
            Ok(PrState::Open) => Tri::False,
            Err(e) => Tri::Unknown(format!("checking {}: {e}", cond.reference)),
        }
    }

    fn check(
        &self,
        obj: &super::ObjectView<'_>,
        ports: &super::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        crate::clean::forge::check(obj, ports)
    }

    fn plan_clean(
        &self,
        obj: &super::ObjectView<'_>,
        _mode: crate::config::DeleteMode,
        ports: &super::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        crate::clean::forge::plan_clean(obj, ports)
    }
}
