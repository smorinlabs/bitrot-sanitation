//! Live observations are separate from the saved view and the effectful runner.
use super::{Decision, Directory, Runner, Services, Watch, changed, get, usage::Footprint};
use crate::model::ObjectId;
use crate::{BrotError, service::require_object, store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Registered {
    pub id: i64,
    pub lifetime: i64,
    pub directory: Directory,
    pub admin: Directory,
    common: Directory,
}
impl Registered {
    pub fn bind(svc: &Services<'_>, id: ObjectId) -> Result<Self, BrotError> {
        let obj = store::read(svc.store, |r| require_object(r, id))?;
        if obj.type_key != "worktree" || !obj.is_live_locator() || obj.needs_validation {
            return Err(changed("expected a validated live worktree"));
        }
        let locator: Value = serde_json::from_str(&obj.locator_json).map_err(changed)?;
        let path = Path::new(
            locator["path"]
                .as_str()
                .ok_or_else(|| changed("missing worktree path"))?,
        );
        let fs = svc.ports.fs;
        let git = svc.ports.git;
        let directory = Directory::bind(fs, path)?;
        let admin = Directory::bind(fs, &git.git_dir(path).map_err(changed)?)?;
        let common = Directory::bind(fs, &git.common_dir(path).map_err(changed)?)?;
        if directory.path != path
            || Directory::bind(fs, &git.toplevel(path).map_err(changed)?)? != directory
            || locator["repo"].as_str() != common.path.to_str()
            || admin == common
            || !admin.path.starts_with(common.path.join("worktrees"))
        {
            return Err(changed("registered linked worktree identity changed"));
        }
        Ok(Self {
            id: id.0,
            lifetime: obj.lifetime,
            directory,
            admin,
            common,
        })
    }
    pub fn footprint(&self) -> Footprint<'_> {
        Footprint {
            directory: &self.directory,
            admin: Some(&self.admin),
            objects: vec![ObjectId(self.id)],
            session: None,
        }
    }
}

fn report(svc: &Services<'_>, runner: &Runner<'_>, foot: &Footprint<'_>) -> Value {
    let mut usage = match runner
        .host
        .ok_or_else(|| changed("process probe unavailable"))
        .and_then(|host| foot.check(svc, host))
    {
        Ok((_, mut observation)) => {
            observation.identify(runner.live);
            json!(observation)
        }
        Err(e) => json!({"status":"unknown","reason":e.to_string(),"users":[]}),
    };
    usage["directory"] = json!(foot.directory);
    usage["private_git"] = json!(foot.admin);
    usage["objects"] = json!(foot.objects);
    usage["visibility"] = json!("registered sessions and OS-visible references at sampling time");
    usage
}

impl Services<'_> {
    pub fn watch_inspect(
        &self,
        runner: &Runner<'_>,
        path: Option<&Path>,
        object: Option<ObjectId>,
    ) -> Result<Value, BrotError> {
        let usage = match (path, object) {
            (Some(path), None) => report(
                self,
                runner,
                &Footprint {
                    directory: &Directory::bind(self.ports.fs, path)?,
                    admin: None,
                    objects: vec![],
                    session: None,
                },
            ),
            (None, Some(id)) => report(self, runner, &Registered::bind(self, id)?.footprint()),
            _ => return Err(super::usage("specify exactly one path or object")),
        };
        Ok(json!({"v":1,"observed_at":self.now(),"usage":usage}))
    }

    pub fn watch_explain(&self, runner: &Runner<'_>, id: &str) -> Result<Value, BrotError> {
        let w: Watch = store::read(self.store, |r| get(r, id))?;
        store::read(self.store, |r| w.verify_binding(runner, r))?;
        if w.state.pending()
            && let Some(obj) = &w.registered
            && Registered::bind(self, ObjectId(obj.id))? != *obj
        {
            return Err(changed("worktree changed since observation request"));
        }
        let live = w.footprint()?.map(|foot| report(self, runner, &foot));
        let trigger = if let Some(event) = &w.event {
            event.clone()
        } else if let super::Trigger::Lifecycle(binding) = &w.trigger {
            store::read(self.store, |r| binding.observe(r, runner, self.clock.now()))
                .map_or_else(|e| format!("unknown: {e}"), |o| o.reason)
        } else if matches!(w.trigger, super::Trigger::Unused) {
            "directory use condition".into()
        } else {
            match self.trigger(&w, runner) {
                Ok(Decision::Observed(t) | Decision::Wait(t)) => t,
                Err(e) => format!("unknown: {e}"),
                _ => "unknown".into(),
            }
        };
        Ok(
            json!({"v":1,"id":id,"observed_at":self.now(),"saved_state":w.state,"saved_reason":w.reason,
            "expires_at":w.policy.expires_at,"past_expiry":self.clock.now()>=w.expires()?,
            "trigger":trigger,"usage":live,"last_usage":w.observation,"unused_for":w.unused_for,
            "trigger_deadline":w.policy.trigger_deadline,"evaluate_on_timeout":w.policy.evaluate_on_timeout,"cleanup_authorized_by_inspection":false}),
        )
    }
}
