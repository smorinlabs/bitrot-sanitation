//! `cloud` (design §2, FR-CLOUD-1, record only in P02):
//! `provider/account-or-project/region/resource-type/resource-id`.

use super::{Condition, Existence, Locator, ObjectType, RawLocator, Tri, locator, usage};
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports};

/// A cloud resource.
#[derive(Debug, Clone, Copy)]
pub struct CloudType;

impl ObjectType for CloudType {
    fn key(&self) -> &'static str {
        "cloud"
    }

    /// The first four `/`-separated parts are the provider, account or
    /// project, region, and resource type; the rest is the resource ID,
    /// which may itself contain `/`.
    fn canonicalize(&self, raw: &RawLocator, _ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let s = raw.input.trim();
        let parts: Vec<&str> = s.splitn(5, '/').collect();
        let [provider, account, region, kind, id] = parts.as_slice() else {
            return Err(usage(format!(
                "'{s}' is not a cloud locator \
                 (expected provider/account/region/resource-type/resource-id)"
            )));
        };
        if parts.iter().any(|p| p.trim().is_empty() || *p != p.trim()) {
            return Err(usage(format!(
                "every part of cloud locator '{s}' must be non-empty, without surrounding spaces"
            )));
        }
        Ok(locator(
            "cloud",
            None,
            s,
            [
                ("provider", (*provider).to_owned()),
                ("account", (*account).to_owned()),
                ("region", (*region).to_owned()),
                ("resource_type", (*kind).to_owned()),
                ("resource_id", (*id).to_owned()),
            ],
        ))
    }

    fn locate(&self, _loc: &Locator, _ports: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Unknown(
            "no check command is registered".to_owned(),
        ))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::CloudGone]
    }

    /// No check command runs before P06, so the answer is always unknown.
    fn evaluate(&self, cond: &Condition<'_>, _ports: &EvalPorts<'_>) -> Tri {
        if cond.kind != ConditionKind::CloudGone {
            return super::not_declared(self.key(), cond.kind);
        }
        Tri::Unknown("no check command is registered".to_owned())
    }
}
