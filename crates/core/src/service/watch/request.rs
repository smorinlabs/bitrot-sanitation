//! An optional creation key binds the caller's original request. An exact
//! retry only returns the existing watch, even if its trigger is now gone.
use super::{Add, Runner, Watch, changed, get, invalid, usage};
use crate::{
    BrotError,
    context::{Caller, SessionRef},
    store::{StoreRead, StoreTx},
};
use serde_json::json;

pub(super) struct Request {
    key: String,
    intent: String,
}
pub(super) fn digest(runner: &Runner<'_>, value: &serde_json::Value) -> String {
    runner
        .clean
        .digest
        .sha256(value.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
impl Request {
    pub fn new(
        spec: &Add<'_>,
        caller: &Caller,
        runner: &Runner<'_>,
        r: &dyn StoreRead,
    ) -> Result<Option<Self>, BrotError> {
        let Some(key) = spec.idempotency_key else {
            return Ok(None);
        };
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(usage(
                "use 1–128 letters, digits, dots, underscores or hyphens for --idempotency-key",
            ));
        }
        if spec.dry_run {
            return Ok(None);
        }
        let scope = match &caller.session {
            Some(SessionRef::Harness(h, s)) => json!([h, s]),
            Some(SessionRef::Id(id)) => {
                let s = r.session(*id)?.ok_or_else(|| super::not_found(*id))?;
                json!([s.harness, s.harness_session_id])
            }
            None => serde_json::Value::Null,
        };
        let key = format!(
            "watch.v1.request.{}",
            digest(runner, &json!([caller.source, scope, key]))
        );
        let intent = digest(
            runner,
            &json!([
                spec.name,
                spec.pids,
                spec.any,
                spec.session_ended,
                spec.unused,
                spec.object_unused,
                spec.unused_for,
                spec.expires_in,
                spec.trigger_timeout,
                spec.evaluate_on_timeout,
                spec.check_on_create,
                spec.check_on_trigger,
                spec.callback,
                spec.callback_cwd,
                spec.event_stdin,
                spec.timeout,
                spec.clean,
                spec.expect_plan,
                spec.yes,
                spec.flags.force,
                spec.flags.force_agent,
                spec.flags.reason,
                spec.flags.overrides,
                spec.clean.and(spec.cwd),
                spec.clean.and(spec.config)
            ]),
        );
        let intent = match spec.lifecycle {
            Some(event) => digest(runner, &json!([intent, event])),
            None => intent,
        };
        Ok(Some(Self { key, intent }))
    }
    pub fn lookup(
        &self,
        r: &dyn StoreRead,
        runner: &Runner<'_>,
    ) -> Result<Option<Watch>, BrotError> {
        let Some(value) = r.meta_get(&self.key)? else {
            return Ok(None);
        };
        let (id, intent): (String, String) = serde_json::from_str(&value).map_err(invalid)?;
        if intent != self.intent {
            return Err(changed(
                "idempotency key already used for different watch options",
            ));
        }
        let mut w = get(r, &id)?;
        w.verify_binding(runner, r)?;
        w.replayed = true;
        Ok(Some(w))
    }
    pub fn remember(&self, tx: &mut dyn StoreTx, id: &str) -> Result<(), BrotError> {
        tx.meta_set(&self.key, &json!([id, self.intent]).to_string())
    }
}
