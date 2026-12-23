//! Pre-tool raw-delete guard evaluation and message rendering (P24;
//! FR-HOOK-16, Q-GUARD, DEP-10).
//!
//! Splits work across [`HookDispatcher`](crate::hook::dispatch::HookDispatcher)'s
//! two phases so no filesystem or git query runs inside a SQLite transaction:
//! 1. [`prepare`] (in `gather`): resolves destructive [`DeleteTarget`]s using
//!    local ports only (zero network calls, `NFR-2`) and checks the effective
//!    [`DenyList`]. Never called on the benign fast path.
//! 2. [`match_store`] (in `apply`): matches the prepared targets against
//!    outstanding tracked objects in the store, then [`render_message`] formats
//!    a bounded, sanitized warning or block reason naming the matched object
//!    IDs (`brot object clean <ids>`) and/or protected paths.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::clean::CleanEnv;
use crate::clean::deny::{self, DenyList};
use crate::config::{Config, GuardMode};
use crate::model::{ObjectRow, QuarantineState};
use crate::ports::Ports;
use crate::recognize::DeleteTarget;
use crate::rules::GuardRuleAction;
use crate::store::{StoreRead, StoreResult};
use crate::types::{
    RawLocator, TypeRegistry, canonical_pr_url, display_locator, local_branch_locator_key,
    pr_locator_key, remote_branch_locator_key,
};

/// Maximum objects listed individually in a guard message.
const MAX_SHOWN_OBJECTS: usize = 5;
/// Maximum protected paths listed individually in a guard message.
const MAX_SHOWN_PROTECTED: usize = 3;
/// Maximum display characters per locator/path in a guard message.
const MAX_LOCATOR_CHARS: usize = 80;
/// Hard byte cap for a single guard warning or block reason.
const MAX_MESSAGE_BYTES: usize = 1024;

/// A resolved filesystem target from `rm`, `rmdir`, `unlink`, `trash`, or `find -delete`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPath {
    /// Normalized written and canonicalized forms to compare against stored
    /// `file`, `directory`, and `worktree` locators.
    pub forms: Vec<PathBuf>,
    /// Whether recursive deletion applies.
    pub recursive: bool,
    /// Effective guard severity for this target's rule.
    pub action: GuardRuleAction,
    /// Central registry rule ID (e.g. `"guard.rm"` or `"guard.custom.rimraf"`).
    pub rule_id: String,
    /// Optional fixed code for user-defined custom rules (e.g. `"UG102"`).
    pub custom_code: Option<String>,
}

/// A matched user-defined command-level guard rule (`target = "command"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCustomCommand {
    /// Fixed user rule code (e.g. `"UG101"`).
    pub rule_code: String,
    /// Full custom rule ID (e.g. `"guard.custom.limactl-delete"`).
    pub rule_id: String,
    /// Effective guard severity (`Warn` or `Block`).
    pub action: GuardRuleAction,
    /// User-supplied reason message.
    pub reason: String,
}

/// A resolved worktree target from `git worktree remove` or stale `git worktree prune`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    /// Normalized written, `realpath`, and (if needed) `toplevel` forms.
    pub forms: Vec<PathBuf>,
    /// Canonical repository common directory when scoped to one repo (e.g. `git worktree prune`).
    pub repo_dir: Option<PathBuf>,
    /// Effective guard severity for this target's rule.
    pub action: GuardRuleAction,
    /// Central registry rule ID (e.g. `"guard.git-worktree-remove"`).
    pub rule_id: &'static str,
}

/// A resolved canonical locator key (`branch` or `pr`) paired with its rule severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedKey {
    /// Canonical locator key (`branch:...` or `pr:...`).
    pub key: String,
    /// Effective guard severity for this target's rule.
    pub action: GuardRuleAction,
    /// All central registry rule IDs that targeted this key.
    pub rule_ids: Vec<&'static str>,
}

/// A resolved deny-list hit paired with `guard.deny-list`'s effective severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedProtected {
    /// Target path that matched the deny list.
    pub path: PathBuf,
    /// Human-readable deny reason.
    pub why: String,
    /// Effective guard severity for `guard.deny-list`.
    pub action: GuardRuleAction,
    /// Always `"guard.deny-list"`.
    pub rule_id: &'static str,
}

/// Targets resolved outside the database transaction during `gather`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreparedGuard {
    /// Resolved `rm` / `rmdir` / `unlink` / `trash` / `find -delete` targets.
    pub paths: Vec<PreparedPath>,
    /// Resolved `git worktree remove` and stale `git worktree prune` targets.
    pub worktrees: Vec<PreparedWorktree>,
    /// Canonical `branch:<common_dir>#<ref>[@<remote>=<url>]` locator keys to look up.
    pub branches: Vec<PreparedKey>,
    /// Canonical `pr:<url>` locator keys to look up.
    pub prs: Vec<PreparedKey>,
    /// Deny-listed / brot-managed paths matched during `gather`.
    pub protected: Vec<PreparedProtected>,
    /// Matched user-defined command-level guards (`[[guard.custom-rules]]`, `target = "command"`).
    pub custom_commands: Vec<PreparedCustomCommand>,
    /// Code-only warning for `hook.log` if an auxiliary check (such as building
    /// the deny list) failed fail-open.
    pub skipped: Option<String>,
}

/// Matches found against tracked objects, the deny list, and user custom guards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuardMatch {
    /// Outstanding tracked objects threatened by the command, sorted by ID.
    pub objects: Vec<ObjectRow>,
    /// Protected / deny-listed paths threatened by the command (`path`, `why`).
    pub protected: Vec<(PathBuf, String)>,
    /// Matched user-defined command-level guards (`(rule_code, rule_id, reason)`).
    pub custom_commands: Vec<(String, String, String)>,
    /// Deduplicated rule IDs that matched (built-in or `guard.custom.<name>`).
    pub rules: Vec<String>,
    /// Fixed codes for any matched user-defined custom rules (`rule_id -> code`).
    pub custom_codes: BTreeMap<String, String>,
    /// Strictest effective action across all matched objects, protected paths, and custom commands.
    pub effective_action: GuardRuleAction,
}

impl GuardMatch {
    /// Whether nothing matched or every matched rule resolved to `ignore`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        (self.objects.is_empty() && self.protected.is_empty() && self.custom_commands.is_empty())
            || self.effective_action == GuardRuleAction::Ignore
    }
}

/// Resolve raw [`DeleteTarget`]s outside the database transaction (local ports
/// only; zero network calls).
#[must_use]
pub fn prepare(
    targets: &[DeleteTarget],
    config: &Config,
    clean_env: Option<&CleanEnv>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> PreparedGuard {
    let mut out = PreparedGuard::default();
    if targets.is_empty() {
        return out;
    }

    let deny_action = config.guard.effective_rule("deny-list");
    let needs_deny = deny_action != GuardRuleAction::Ignore
        && targets.iter().any(|t| {
            matches!(
                t,
                DeleteTarget::Path { .. }
                    | DeleteTarget::Worktree { .. }
                    | DeleteTarget::CustomPath { .. }
            )
        });
    let resolved_deny = if needs_deny {
        match clean_env {
            Some(env) => match DenyList::build(env, config).and_then(|d| d.resolve(ports.fs)) {
                Ok(r) => Some(r),
                Err(e) => {
                    out.skipped = Some(format!(
                        "{}: the deny list could not be checked, so deny-list protection was skipped",
                        e.code
                    ));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    // Small cache for `dir -> canonical common_dir` so multi-branch commands
    // (`git branch -D a b`) query git at most once per directory.
    let mut common_cache: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut common_for = |dir: &Path| -> Option<PathBuf> {
        if let Some((_, cached)) = common_cache.iter().find(|(k, _)| k == dir) {
            return cached.clone();
        }
        let resolved = ports
            .git
            .common_dir(dir)
            .ok()
            .and_then(|c| ports.fs.realpath(&c).ok().or(Some(c)));
        common_cache.push((dir.to_path_buf(), resolved.clone()));
        resolved
    };

    for target in targets {
        let rule = target.rule();
        let action = config.guard.effective_rule(rule.as_str());
        let rule_id = rule.rule_id();
        match target {
            DeleteTarget::Path {
                path,
                cwd,
                recursive,
                ..
            } => {
                if !path.is_absolute() {
                    continue;
                }
                let written = deny::normalize(path);
                if deny_action != GuardRuleAction::Ignore
                    && let Some(ref deny_list) = resolved_deny
                {
                    match deny_list.matches_target(&written, *recursive, ports.fs) {
                        Ok(Some(denial)) => out.protected.push(PreparedProtected {
                            path: written.clone(),
                            why: denial.why,
                            action: deny_action,
                            rule_id: "guard.deny-list",
                        }),
                        Ok(None) => {}
                        Err(e) if out.skipped.is_none() => {
                            out.skipped = Some(format!(
                                "{}: a path could not be checked against the deny list",
                                e.code
                            ));
                        }
                        Err(_) => {}
                    }
                }
                if action != GuardRuleAction::Ignore {
                    let forms = path_forms(&written, cwd.as_deref(), types, ports);
                    out.paths.push(PreparedPath {
                        forms,
                        recursive: *recursive,
                        action,
                        rule_id: rule_id.to_owned(),
                        custom_code: None,
                    });
                }
            }
            DeleteTarget::Worktree { path, .. } => {
                if !path.is_absolute() {
                    continue;
                }
                let written = deny::normalize(path);
                if deny_action != GuardRuleAction::Ignore
                    && let Some(ref deny_list) = resolved_deny
                    && let Ok(Some(denial)) = deny_list.matches_target(&written, false, ports.fs)
                {
                    out.protected.push(PreparedProtected {
                        path: written.clone(),
                        why: denial.why,
                        action: deny_action,
                        rule_id: "guard.deny-list",
                    });
                }
                if action != GuardRuleAction::Ignore {
                    let mut forms = vec![written.clone()];
                    if let Ok(real) = ports.fs.realpath(&written) {
                        push_unique(&mut forms, real.clone());
                        // Only invoke `git rev-parse --show-toplevel` if the target
                        // does not directly hold `.git` (for example a subdirectory
                        // inside a linked worktree).
                        if matches!(ports.fs.lstat(&real.join(".git")), Ok(None))
                            && let Ok(top) = ports.git.toplevel(&real)
                        {
                            let top = ports.fs.realpath(&top).unwrap_or(top);
                            push_unique(&mut forms, top);
                        }
                    }
                    out.worktrees.push(PreparedWorktree {
                        forms,
                        repo_dir: None,
                        action,
                        rule_id,
                    });
                }
            }
            DeleteTarget::WorktreePrune { repo_dir } => {
                if action == GuardRuleAction::Ignore {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                let common = common_for(dir);
                for forms in missing_linked_worktrees(dir, ports) {
                    out.worktrees.push(PreparedWorktree {
                        forms,
                        repo_dir: common.clone(),
                        action,
                        rule_id,
                    });
                }
            }
            DeleteTarget::Branch {
                ref_name, repo_dir, ..
            } => {
                if action == GuardRuleAction::Ignore {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Some(common_str) = common.to_str()
                {
                    let key = local_branch_locator_key(common_str, ref_name);
                    push_prepared_key(&mut out.branches, key, action, rule_id);
                }
            }
            DeleteTarget::RemoteBranch {
                remote,
                ref_name,
                repo_dir,
                ..
            } => {
                if action == GuardRuleAction::Ignore {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Ok(remote_url) = ports.git.remote_url(&common, remote)
                    && let Some(common_str) = common.to_str()
                {
                    let key = remote_branch_locator_key(common_str, ref_name, remote, &remote_url);
                    push_prepared_key(&mut out.branches, key, action, rule_id);
                }
            }
            DeleteTarget::Pr {
                url,
                number,
                repo,
                cwd,
                ..
            } => {
                if action == GuardRuleAction::Ignore {
                    continue;
                }
                let resolved = if let Some(u) = url {
                    canonical_pr_url(u).ok()
                } else if let Some(n) = *number {
                    resolve_pr_number(n, repo.as_deref(), cwd.as_deref(), &mut common_for, ports)
                } else {
                    None
                };
                if let Some(u) = resolved {
                    let key = pr_locator_key(&u);
                    push_prepared_key(&mut out.prs, key, action, rule_id);
                }
            }
            DeleteTarget::ApiRemoteRef {
                hostname,
                owner_repo,
                ref_name,
                cwd,
            } => {
                if action == GuardRuleAction::Ignore {
                    continue;
                }
                let Some(dir) = cwd.as_deref() else {
                    continue;
                };
                let Some(target_host) = (match hostname.as_deref() {
                    Some(h) => normalize_authority_host("https", h),
                    None => Some("github.com".to_owned()),
                }) else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Ok(remote_url) = ports.git.remote_url(&common, "origin")
                    && let Some((origin_host, owner, repo)) = parse_remote_repo_url(&remote_url)
                    && origin_host.eq_ignore_ascii_case(&target_host)
                    && format!("{owner}/{repo}").eq_ignore_ascii_case(owner_repo)
                    && let Some(common_str) = common.to_str()
                {
                    let key =
                        remote_branch_locator_key(common_str, ref_name, "origin", &remote_url);
                    push_prepared_key(&mut out.branches, key, action, rule_id);
                }
            }
            DeleteTarget::CustomPath {
                path,
                cwd,
                recursive,
                rule_code,
                rule_id,
                config_key,
            } => {
                if !path.is_absolute() {
                    continue;
                }
                let custom_action = config.guard.effective_custom_rule(config_key);
                let written = deny::normalize(path);
                if deny_action != GuardRuleAction::Ignore
                    && let Some(ref deny_list) = resolved_deny
                    && let Ok(Some(denial)) =
                        deny_list.matches_target(&written, *recursive, ports.fs)
                {
                    out.protected.push(PreparedProtected {
                        path: written.clone(),
                        why: denial.why,
                        action: deny_action,
                        rule_id: "guard.deny-list",
                    });
                }
                if custom_action != GuardRuleAction::Ignore {
                    let forms = path_forms(&written, cwd.as_deref(), types, ports);
                    out.paths.push(PreparedPath {
                        forms,
                        recursive: *recursive,
                        action: custom_action,
                        rule_id: rule_id.clone(),
                        custom_code: Some(rule_code.clone()),
                    });
                }
            }
            DeleteTarget::CustomCommand {
                rule_code,
                rule_id,
                config_key,
                reason,
                ..
            } => {
                let custom_action = config.guard.effective_custom_rule(config_key);
                if custom_action == GuardRuleAction::Ignore {
                    continue;
                }
                if let Some(existing) = out
                    .custom_commands
                    .iter_mut()
                    .find(|c| c.rule_id == *rule_id)
                {
                    if custom_action > existing.action {
                        existing.action = custom_action;
                    }
                } else {
                    out.custom_commands.push(PreparedCustomCommand {
                        rule_code: rule_code.clone(),
                        rule_id: rule_id.clone(),
                        action: custom_action,
                        reason: reason.clone(),
                    });
                }
            }
            DeleteTarget::CustomClose { .. } => {}
        }
    }

    out
}

fn push_prepared_key(
    list: &mut Vec<PreparedKey>,
    key: String,
    action: GuardRuleAction,
    rule_id: &'static str,
) {
    if let Some(existing) = list.iter_mut().find(|k| k.key == key) {
        if action > existing.action {
            existing.action = action;
        }
        if !existing.rule_ids.contains(&rule_id) {
            existing.rule_ids.push(rule_id);
        }
    } else {
        list.push(PreparedKey {
            key,
            action,
            rule_ids: vec![rule_id],
        });
    }
}

/// Find linked worktree roots whose checkout directory is already missing on
/// disk (what `git worktree prune` is about to discard). Local git + FS only.
fn missing_linked_worktrees(repo: &Path, ports: &Ports<'_>) -> Vec<Vec<PathBuf>> {
    let Ok(linked) = ports.git.linked_worktrees(repo) else {
        return Vec::new();
    };
    let mut missing = Vec::new();
    for root in linked {
        if !matches!(ports.fs.lstat(&root), Ok(None)) {
            continue;
        }
        let written = deny::normalize(&root);
        let mut forms = vec![written.clone()];
        if let (Some(parent), Some(name)) = (written.parent(), written.file_name())
            && let Ok(real_parent) = ports.fs.realpath(parent)
        {
            push_unique(&mut forms, real_parent.join(name));
        }
        missing.push(forms);
    }
    missing
}

/// Match prepared targets against outstanding tracked objects in the store
/// (pure store reads; zero external I/O).
///
/// # Errors
/// Storage read failure.
pub fn match_store(r: &dyn StoreRead, prepared: &PreparedGuard) -> StoreResult<GuardMatch> {
    let mut objects: Vec<ObjectRow> = Vec::new();
    let mut rules: Vec<String> = Vec::new();
    let mut custom_codes: BTreeMap<String, String> = BTreeMap::new();
    let mut effective_action = GuardRuleAction::Ignore;

    let mut record_hit = |action: GuardRuleAction, rule_id: &str, code: Option<&str>| {
        if action > effective_action {
            effective_action = action;
        }
        if !rules.iter().any(|existing| existing == rule_id) {
            rules.push(rule_id.to_owned());
        }
        if let Some(c) = code {
            custom_codes.insert(rule_id.to_owned(), c.to_owned());
        }
    };

    if !prepared.paths.is_empty() || !prepared.worktrees.is_empty() {
        // ADR-0001 §2.2 & L3-HOOK-PERF-MAINT (#2): query ONLY live-locator
        // path-bearing candidates via `objects_live_status` (zero full-table
        // `objects(None)` scans). Held quarantine payloads are matched
        // separately by `quarantine_items.quarantine_path WHERE state = 'held'`.
        let live_types: &[&str] = if !prepared.paths.is_empty() {
            &["file", "directory", "worktree"]
        } else {
            &["worktree"]
        };
        for obj in r.live_objects(live_types)? {
            let Some(obj_path_str) = stored_object_path(&obj) else {
                continue;
            };
            let obj_path = Path::new(obj_path_str);
            let mut matched = false;
            for t in &prepared.paths {
                if t.forms
                    .iter()
                    .any(|f| f == obj_path || (t.recursive && obj_path.starts_with(f)))
                {
                    record_hit(t.action, &t.rule_id, t.custom_code.as_deref());
                    matched = true;
                }
            }
            if obj.type_key == "worktree" {
                let stored_repo = stored_worktree_repo(&obj).map(Path::new);
                for w in &prepared.worktrees {
                    let repo_ok = match (&w.repo_dir, stored_repo) {
                        (Some(expected), Some(actual)) => actual == expected.as_path(),
                        (Some(_), None) => false,
                        (None, _) => true,
                    };
                    if repo_ok && w.forms.iter().any(|f| f == obj_path) {
                        record_hit(w.action, w.rule_id, None);
                        matched = true;
                    }
                }
            }
            if matched {
                objects.push(obj);
            }
        }
        if !prepared.paths.is_empty() {
            for q in r.quarantine_items(&[QuarantineState::Held])? {
                let q_path = Path::new(&q.quarantine_path);
                let mut matched = false;
                for t in &prepared.paths {
                    if t.forms.iter().any(|f| {
                        f == q_path
                            || (t.recursive && q_path.starts_with(f))
                            || f.starts_with(q_path)
                    }) {
                        record_hit(t.action, &t.rule_id, t.custom_code.as_deref());
                        matched = true;
                    }
                }
                if matched && let Some(obj) = r.object(q.object_id)? {
                    objects.push(obj);
                }
            }
        }
    }

    for entry in &prepared.branches {
        if let Some(obj) = r.object_by_locator("branch", &entry.key)?
            && obj.is_live_locator()
        {
            for &rid in &entry.rule_ids {
                record_hit(entry.action, rid, None);
            }
            objects.push(obj);
        }
    }

    for entry in &prepared.prs {
        for obj in super::pr_alias::live_pr_aliases(r, &entry.key)? {
            if obj.is_live_locator() {
                for &rid in &entry.rule_ids {
                    record_hit(entry.action, rid, None);
                }
                objects.push(obj);
            }
        }
    }

    objects.sort_by_key(|o| o.id);
    objects.dedup_by_key(|o| o.id);

    let mut protected: Vec<(PathBuf, String)> = Vec::new();
    for p in &prepared.protected {
        if !protected.iter().any(|(existing, _)| existing == &p.path) {
            record_hit(p.action, p.rule_id, None);
            protected.push((p.path.clone(), p.why.clone()));
        }
    }

    let mut custom_commands: Vec<(String, String, String)> = Vec::new();
    for cc in &prepared.custom_commands {
        record_hit(cc.action, &cc.rule_id, Some(&cc.rule_code));
        custom_commands.push((cc.rule_code.clone(), cc.rule_id.clone(), cc.reason.clone()));
    }
    rules.sort_unstable();

    Ok(GuardMatch {
        objects,
        protected,
        custom_commands,
        rules,
        custom_codes,
        effective_action,
    })
}

/// Render a bounded, sanitized warning or block message using the strictest
/// matched rule's [`GuardRuleAction`].
#[must_use]
pub fn render_match(found: &GuardMatch) -> Option<(GuardRuleAction, String)> {
    let mode = match found.effective_action {
        GuardRuleAction::Ignore => return None,
        GuardRuleAction::Warn => GuardMode::Warn,
        GuardRuleAction::Block => GuardMode::Block,
    };
    render_message(mode, found).map(|msg| (found.effective_action, msg))
}

/// Render a bounded, sanitized warning or block message for `mode` and `found`.
/// Returns `None` when `mode == GuardMode::Off` or nothing matched.
#[must_use]
pub fn render_message(mode: GuardMode, found: &GuardMatch) -> Option<String> {
    if mode == GuardMode::Off
        || (found.objects.is_empty()
            && found.protected.is_empty()
            && found.custom_commands.is_empty())
    {
        return None;
    }
    let tag = match mode {
        GuardMode::Warn => "warn",
        GuardMode::Block => "blocked",
        GuardMode::Off => return None,
    };

    let mut clauses: Vec<String> = Vec::new();

    if !found.objects.is_empty() {
        let mut shown: Vec<String> = found
            .objects
            .iter()
            .take(MAX_SHOWN_OBJECTS)
            .map(|o| {
                let loc = cut_middle(
                    &clean_text(display_locator(&o.locator_key)),
                    MAX_LOCATOR_CHARS,
                );
                format!("{} ({} {loc})", o.id, clean_text(&o.type_key))
            })
            .collect();
        let extra = found.objects.len().saturating_sub(MAX_SHOWN_OBJECTS);
        if extra > 0 {
            shown.push(format!("and {extra} more"));
        }
        let ids: Vec<String> = found
            .objects
            .iter()
            .take(MAX_SHOWN_OBJECTS)
            .map(|o| o.id.to_string())
            .collect();
        let noun = if found.objects.len() == 1 {
            "tracked object"
        } else {
            "tracked objects"
        };
        clauses.push(format!(
            "raw delete targets {noun} {}. Use 'brot object clean {}' instead (or '--dry-run' first to inspect blockers and safety checks).",
            shown.join(", "),
            ids.join(" "),
        ));
    }

    if !found.protected.is_empty() {
        let mut shown: Vec<String> = found
            .protected
            .iter()
            .take(MAX_SHOWN_PROTECTED)
            .map(|(p, why)| {
                let path = cut_middle(&clean_text(&p.to_string_lossy()), MAX_LOCATOR_CHARS);
                let why = cut_middle(&clean_text(why), MAX_LOCATOR_CHARS);
                format!("{path} ({why})")
            })
            .collect();
        let extra = found.protected.len().saturating_sub(MAX_SHOWN_PROTECTED);
        if extra > 0 {
            shown.push(format!("and {extra} more"));
        }
        let noun = if found.protected.len() == 1 {
            "protected path"
        } else {
            "protected paths"
        };
        clauses.push(format!(
            "raw delete targets {noun} {}. Protected paths are guarded by brot's deny list (inspect with 'brot config view').",
            shown.join(", "),
        ));
    }

    if !found.custom_commands.is_empty() {
        for (_, _, reason) in found.custom_commands.iter().take(MAX_SHOWN_PROTECTED) {
            clauses.push(cut_middle(&clean_text(reason), 160));
        }
        let extra = found
            .custom_commands
            .len()
            .saturating_sub(MAX_SHOWN_PROTECTED);
        if extra > 0 {
            clauses.push(format!("and {extra} more custom rule(s)"));
        }
    }

    let suffix = if found.rules.is_empty() {
        String::new()
    } else {
        let labeled: Vec<String> = found
            .rules
            .iter()
            .map(|id| match crate::rules::find_rule(id) {
                Some(spec) => format!("{} ({})", spec.code, spec.id),
                None => match found.custom_codes.get(id) {
                    Some(code) => format!("{code} ({id})"),
                    None => id.clone(),
                },
            })
            .collect();
        format!(" [rules: {}]", labeled.join(", "))
    };
    let body = clean_text(&format!(
        "brot pre-tool guard ({tag}): {}",
        clauses.join(" ")
    ));
    let suffix = clean_text(&suffix);
    if suffix.is_empty() || body.len() + suffix.len() <= MAX_MESSAGE_BYTES {
        Some(cap_bytes(&format!("{body}{suffix}"), MAX_MESSAGE_BYTES))
    } else if suffix.len() < MAX_MESSAGE_BYTES {
        let budget = MAX_MESSAGE_BYTES - suffix.len();
        let trimmed_body = cap_bytes(&body, budget);
        Some(cap_bytes(
            &format!("{trimmed_body}{suffix}"),
            MAX_MESSAGE_BYTES,
        ))
    } else {
        Some(cap_bytes(&format!("{body}{suffix}"), MAX_MESSAGE_BYTES))
    }
}

pub(super) fn path_forms(
    written: &Path,
    cwd: Option<&Path>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> Vec<PathBuf> {
    let mut forms = vec![written.to_path_buf()];
    if let Some(s) = written.to_str()
        && let Ok(t) = types.get("file")
        && let Ok(loc) = t.canonicalize(&RawLocator::with_cwd(s, cwd.map(Path::to_path_buf)), ports)
        && let Some(canon) = loc.fields.get("path")
    {
        push_unique(&mut forms, PathBuf::from(canon));
    }
    forms
}

pub(super) fn push_unique(list: &mut Vec<PathBuf>, item: PathBuf) {
    if !list.contains(&item) {
        list.push(item);
    }
}

pub(super) fn stored_object_path(obj: &ObjectRow) -> Option<&str> {
    match obj.type_key.as_str() {
        "file" => obj.locator_key.strip_prefix("file:"),
        "directory" => obj.locator_key.strip_prefix("directory:"),
        "worktree" => obj
            .locator_key
            .strip_prefix("worktree:")
            .and_then(|rest| rest.split_once("?repo=").map(|(p, _)| p)),
        _ => None,
    }
}

pub(super) fn stored_worktree_repo(obj: &ObjectRow) -> Option<&str> {
    obj.locator_key
        .strip_prefix("worktree:")
        .and_then(|rest| rest.split_once("?repo=").map(|(_, r)| r))
}

pub(super) fn resolve_pr_number(
    number: u64,
    repo_flag: Option<&str>,
    cwd: Option<&Path>,
    common_for: &mut dyn FnMut(&Path) -> Option<PathBuf>,
    ports: &Ports<'_>,
) -> Option<String> {
    if let Some(spec) = repo_flag {
        let (host, owner, repo) = parse_repo_flag(spec)?;
        return canonical_pr_url(&format!("https://{host}/{owner}/{repo}/pull/{number}")).ok();
    }
    let dir = cwd?;
    let common = common_for(dir)?;
    let remote_url = ports.git.remote_url(&common, "origin").ok()?;
    let (host, owner, repo) = parse_remote_repo_url(&remote_url)?;
    canonical_pr_url(&format!("https://{host}/{owner}/{repo}/pull/{number}")).ok()
}

fn collapse_forge_host(host: &str) -> &str {
    match host {
        "www.github.com" | "ssh.github.com" => "github.com",
        other => other,
    }
}

fn parse_repo_flag(spec: &str) -> Option<(String, String, String)> {
    let trimmed = spec.trim();
    if trimmed.contains("://") {
        return parse_remote_repo_url(trimmed);
    }
    // Check `host:port/owner/repo[.git]` BEFORE SCP syntax (`[user@]host:owner/repo`)
    // so `-R ghe.corp:8443/Acme/Demo` and `-R [::1]:8443/Acme/Demo` resolve to the
    // HTTPS host:port rather than being misparsed as SCP (m1).
    if let Some((first_seg, rest)) = trimmed.split_once('/')
        && !first_seg.contains('@')
        && first_seg.contains(':')
    {
        let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if let [owner, repo] = segs.as_slice()
            && let Some(host) = normalize_authority_host("https", first_seg)
        {
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            if !owner.is_empty() && !repo.is_empty() {
                return Some((host, (*owner).to_owned(), repo.to_owned()));
            }
        }
    }
    if trimmed.contains(':') {
        return parse_remote_repo_url(trimmed);
    }
    let parts: Vec<&str> = trimmed
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [owner, repo] => {
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            (!owner.is_empty() && !repo.is_empty()).then(|| {
                (
                    "github.com".to_owned(),
                    (*owner).to_owned(),
                    repo.to_owned(),
                )
            })
        }
        [host, owner, repo] => {
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            let host_lc = host.to_ascii_lowercase();
            (!host_lc.is_empty() && !owner.is_empty() && !repo.is_empty()).then(|| {
                (
                    collapse_forge_host(&host_lc).to_owned(),
                    (*owner).to_owned(),
                    repo.to_owned(),
                )
            })
        }
        _ => None,
    }
}

/// Extract web forge host (preserving non-default HTTP/HTTPS ports and
/// validated RFC 5952 IPv6 brackets) from an authority component for `scheme`.
///
/// Transport ports on non-HTTP(S) schemes (`ssh`, `git`, `git+ssh`, ...) are
/// ALWAYS stripped because an SSH port (for example `:2222` or `ssh.github.com:443`)
/// is never a web HTTPS PR port (M1). Known GitHub host aliases (`www.github.com`,
/// `ssh.github.com`) collapse to `github.com`.
pub(super) fn normalize_authority_host(scheme: &str, authority: &str) -> Option<String> {
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if hostport.is_empty() || hostport.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = hostport.to_ascii_lowercase();
    let (host_part, port): (String, Option<u16>) = if lower.starts_with('[') {
        let close = lower.find(']')?;
        let ip: std::net::Ipv6Addr = lower[1..close].parse().ok()?;
        let after = &lower[close + 1..];
        if after.is_empty() {
            (format!("[{ip}]"), None)
        } else {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
            (format!("[{ip}]"), Some(p))
        }
    } else if let Some((h, port_str)) = lower.rsplit_once(':') {
        if h.is_empty()
            || h.contains(':')
            || port_str.is_empty()
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
        (h.to_owned(), Some(p))
    } else {
        (lower, None)
    };
    if host_part.is_empty() {
        return None;
    }
    let collapsed = collapse_forge_host(&host_part);
    let kept_port = match scheme {
        "https" => port.filter(|&p| p != 443),
        "http" => port.filter(|&p| p != 443 && p != 80),
        _ => None,
    };
    Some(match kept_port {
        Some(p) => format!("{collapsed}:{p}"),
        None => collapsed.to_owned(),
    })
}

pub(super) fn parse_remote_repo_url(url: &str) -> Option<(String, String, String)> {
    let s = url.trim();
    if let Some((scheme, rest)) = s.split_once("://") {
        let scheme_lc = scheme.to_ascii_lowercase();
        let rest = rest.split(['?', '#']).next().unwrap_or("");
        let (authority, path) = rest.split_once('/')?;
        let host = normalize_authority_host(&scheme_lc, authority)?;
        let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let [owner, repo] = segs.as_slice() else {
            return None;
        };
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        if host.is_empty() || owner.is_empty() || repo.is_empty() {
            return None;
        }
        return Some((host, (*owner).to_owned(), repo.to_owned()));
    }
    // SCP-like syntax: `[user@]host:owner/repo[.git]`, including bracketed IPv6
    // literals such as `git@[::1]:owner/repo.git` (MI06).
    let (user_part, after_at) = match s.rsplit_once('@') {
        Some((u, rest)) => (Some(u), rest),
        None => (None, s),
    };
    if user_part.is_some_and(|u| u.contains('/') || u.contains(':')) {
        return None;
    }
    let (host_raw, path) = if after_at.starts_with('[') {
        let close = after_at.find(']')?;
        let host = &after_at[..=close];
        let path = after_at[close + 1..].strip_prefix(':')?;
        (host, path)
    } else {
        let (host, path) = after_at.split_once(':')?;
        if host.contains('/') {
            return None;
        }
        (host, path)
    };
    let host = normalize_authority_host("ssh", host_raw)?;
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let [owner, repo] = segs.as_slice() else {
        return None;
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if host.is_empty() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((host, (*owner).to_owned(), repo.to_owned()))
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect()
}

fn cut_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let keep = max.saturating_sub(1);
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = s.chars().take(head).collect();
    out.push('…');
    out.extend(s.chars().skip(n - tail));
    out
}

fn cap_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    // Reserve 3 bytes for '…'.
    let mut end = max.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_repo_url_parses_https_ssh_and_scp_forms() {
        assert_eq!(
            parse_remote_repo_url("https://github.com/acme/demo.git"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("https://user:token@GitHub.COM/acme/demo"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("ssh://git@github.example.com:22/org/repo.git"),
            Some((
                "github.example.com".to_owned(),
                "org".to_owned(),
                "repo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("git@github.com:acme/demo.git"),
            Some((
                "github.com".to_owned(),
                "acme".to_owned(),
                "demo".to_owned()
            ))
        );
        assert_eq!(parse_remote_repo_url("/local/path/repo"), None);
    }

    #[test]
    fn remote_repo_url_strips_ssh_ports_and_maps_ssh_github_and_repo_flag_ports() {
        // SSH / git transport ports are never HTTPS web PR ports (M1).
        assert_eq!(
            parse_remote_repo_url("ssh://git@ghe.corp:2222/Org/Repo.git"),
            Some(("ghe.corp".to_owned(), "Org".to_owned(), "Repo".to_owned()))
        );
        assert_eq!(
            parse_remote_repo_url("git+ssh://git@ghe.corp:2222/Org/Repo.git"),
            Some(("ghe.corp".to_owned(), "Org".to_owned(), "Repo".to_owned()))
        );
        assert_eq!(
            parse_remote_repo_url("git://ghe.corp:9419/Org/Repo.git"),
            Some(("ghe.corp".to_owned(), "Org".to_owned(), "Repo".to_owned()))
        );
        assert_eq!(
            parse_remote_repo_url("ssh://git@ssh.github.com:443/Acme/Demo.git"),
            Some((
                "github.com".to_owned(),
                "Acme".to_owned(),
                "Demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("git@ssh.github.com:Acme/Demo.git"),
            Some((
                "github.com".to_owned(),
                "Acme".to_owned(),
                "Demo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("ssh://git@[::1]:2222/Acme/Demo.git"),
            Some(("[::1]".to_owned(), "Acme".to_owned(), "Demo".to_owned()))
        );
        // Non-default HTTP/HTTPS ports are preserved; :443 on http:// is stripped.
        assert_eq!(
            parse_remote_repo_url("https://ghe.corp:8443/Org/Repo.git"),
            Some((
                "ghe.corp:8443".to_owned(),
                "Org".to_owned(),
                "Repo".to_owned()
            ))
        );
        assert_eq!(
            parse_remote_repo_url("http://ghe.corp:443/Org/Repo.git"),
            Some(("ghe.corp".to_owned(), "Org".to_owned(), "Repo".to_owned()))
        );
        assert_eq!(
            parse_remote_repo_url("https://[::1]:8443/Org/Repo.git"),
            Some(("[::1]:8443".to_owned(), "Org".to_owned(), "Repo".to_owned()))
        );
        // `parse_repo_flag` recognizes `host:port/owner/repo` before SCP routing (m1).
        assert_eq!(
            parse_repo_flag("ghe.corp:8443/Acme/Demo"),
            Some((
                "ghe.corp:8443".to_owned(),
                "Acme".to_owned(),
                "Demo".to_owned()
            ))
        );
        assert_eq!(
            parse_repo_flag("ghe.corp:443/Acme/Demo"),
            Some(("ghe.corp".to_owned(), "Acme".to_owned(), "Demo".to_owned()))
        );
        assert_eq!(
            parse_repo_flag("[::1]:8443/Acme/Demo"),
            Some((
                "[::1]:8443".to_owned(),
                "Acme".to_owned(),
                "Demo".to_owned()
            ))
        );
        assert_eq!(
            parse_repo_flag("git@ghe.corp:Acme/Demo.git"),
            Some(("ghe.corp".to_owned(), "Acme".to_owned(), "Demo".to_owned()))
        );
        assert_eq!(
            parse_repo_flag("www.github.com/Acme/Demo"),
            Some((
                "github.com".to_owned(),
                "Acme".to_owned(),
                "Demo".to_owned()
            ))
        );
        // MI06: bracketed IPv6 validation and SCP IPv6 remote URLs.
        assert_eq!(
            parse_remote_repo_url("git@[::1]:Acme/Demo.git"),
            Some(("[::1]".to_owned(), "Acme".to_owned(), "Demo".to_owned()))
        );
        assert_eq!(parse_remote_repo_url("https://[]/Acme/Demo.git"), None);
        assert_eq!(parse_remote_repo_url("git@[]:Acme/Demo.git"), None);
        assert_eq!(
            normalize_authority_host("https", "ghe.corp:443").as_deref(),
            Some("ghe.corp")
        );
        assert_eq!(normalize_authority_host("https", "[]"), None);
    }

    #[test]
    fn push_prepared_key_retains_all_rule_ids_and_max_action() {
        let mut keys = Vec::new();
        push_prepared_key(
            &mut keys,
            "pr:https://github.com/acme/demo/pull/1".to_owned(),
            GuardRuleAction::Warn,
            "guard.gh-pr-merge-delete-branch",
        );
        push_prepared_key(
            &mut keys,
            "pr:https://github.com/acme/demo/pull/1".to_owned(),
            GuardRuleAction::Block,
            "guard.gh-pr-close",
        );
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].action, GuardRuleAction::Block);
        assert_eq!(
            keys[0].rule_ids,
            vec!["guard.gh-pr-merge-delete-branch", "guard.gh-pr-close"]
        );
    }

    #[test]
    fn render_message_preserves_rule_suffix_within_byte_budget() {
        let long_path = format!("/tmp/{}", "é".repeat(400));
        let found = GuardMatch {
            objects: Vec::new(),
            protected: vec![
                (PathBuf::from(&long_path), "protected reason".to_owned()),
                (
                    PathBuf::from(format!("{long_path}/a")),
                    "protected reason".to_owned(),
                ),
                (
                    PathBuf::from(format!("{long_path}/b")),
                    "protected reason".to_owned(),
                ),
                (
                    PathBuf::from(format!("{long_path}/c")),
                    "protected reason".to_owned(),
                ),
                (
                    PathBuf::from(format!("{long_path}/d")),
                    "protected reason".to_owned(),
                ),
            ],
            custom_commands: Vec::new(),
            rules: vec!["guard.deny-list".to_owned()],
            custom_codes: BTreeMap::new(),
            effective_action: GuardRuleAction::Block,
        };
        let msg = render_message(GuardMode::Block, &found).unwrap();
        assert!(msg.len() <= MAX_MESSAGE_BYTES, "len={}", msg.len());
        assert!(
            msg.contains("[rules: G304 (guard.deny-list)]"),
            "suffix lost in truncated message: {msg}"
        );
    }

    /// ADR-0001 §2.2 live-locator vs held-payload separation in `guard::match_store`:
    /// a historical `Quarantined` row's `original_path` does NOT match (so recreating
    /// an untracked or new live object at `original_path` is never shadowed by the
    /// historical row), whereas deleting the held `quarantine_path` payload IS matched!
    #[test]
    fn l1b_guard_matches_live_locators_and_held_quarantine_payload_separately() {
        use crate::fakes::{FakeFs, FakeGit};
        use crate::model::{
            LedgerState, NewObject, NewQuarantineItem, ObjectPlanes, QuarantineState, Status,
        };
        use crate::recognize::{DeleteRule, DeleteTarget};
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        fs.dir("/w").file("/w/recreated.txt");
        fs.dir("/q/m/1/1/item").file("/q/m/1/1/item/recreated.txt");
        let now = "2026-12-20T00:00:00Z";

        let q_id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/recreated.txt".to_owned(),
                locator_json: r#"{"path":"/w/recreated.txt"}"#.to_owned(),
                status: Status::Quarantined,
                needs_validation: false,
                status_reason: "quarantined".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes {
                    ledger_state: LedgerState::Quarantined,
                    ..ObjectPlanes::ephemeral_unknown()
                },
            })?;
            let qid = tx.insert_quarantine_item(&NewQuarantineItem {
                object_id: id,
                original_path: "/w/recreated.txt".to_owned(),
                quarantine_path: "/q/m/1/1/item/recreated.txt".to_owned(),
                attempt_token: "tok".to_owned(),
                now: now.to_owned(),
            })?;
            tx.set_quarantine_marker(qid, crate::model::QuarantineMarker::Verified, Some(now))?;
            tx.set_quarantine_state(qid, QuarantineState::Held, now)?;
            Ok(id)
        })
        .unwrap();

        let mut cfg = Config::default();
        cfg.guard.mode = GuardMode::Block;
        cfg.guard
            .rules
            .insert("rm".to_owned(), GuardRuleAction::Block);
        let types = builtin_registry();
        let ports = Ports { fs: &fs, git: &git };

        // 1. Deleting recreated file at `original_path` MUST NOT match historical `Quarantined` row.
        let prep_orig = prepare(
            &[DeleteTarget::Path {
                path: PathBuf::from("/w/recreated.txt"),
                cwd: Some(PathBuf::from("/w")),
                recursive: false,
                rule: DeleteRule::Rm,
            }],
            &cfg,
            None,
            &types,
            &ports,
        );
        assert!(
            !prep_orig.paths.is_empty(),
            "rm rule must be active so match_store negative check is non-vacuous"
        );
        let hit_orig = store::read(&store, |r| match_store(r, &prep_orig)).unwrap();
        assert!(
            hit_orig.objects.is_empty(),
            "historical Quarantined row must not shadow recreated original_path: {:?}",
            hit_orig.objects
        );

        // 2. Deleting the held `quarantine_path` payload MUST match `q_id`!
        let prep_q = prepare(
            &[DeleteTarget::Path {
                path: PathBuf::from("/q/m/1/1/item/recreated.txt"),
                cwd: Some(PathBuf::from("/q")),
                recursive: false,
                rule: DeleteRule::Rm,
            }],
            &cfg,
            None,
            &types,
            &ports,
        );
        let hit_q = store::read(&store, |r| match_store(r, &prep_q)).unwrap();
        assert_eq!(hit_q.objects.len(), 1);
        assert_eq!(hit_q.objects[0].id, q_id);
        assert_eq!(
            store.whole_object_reads(),
            0,
            "guard::match_store must use indexed live_objects instead of objects(None)"
        );
    }
}
