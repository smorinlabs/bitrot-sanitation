//! Front-door `brot status` and `brot sweep` CLI dispatch and renderers (`P36`).
//!
//! - `brot status` ALWAYS opens the store read-only (`open_read_only`), never
//!   creates or migrates the database, never spawns background workers, exits
//!   `0` on missing DB (`NOT REGISTERED (0 evaluated)`) or findings, and exits
//!   `5` on behind-schema DB (`DB BEHIND`).
//! - `brot sweep` enforces caller authorization (`BROT402` exit `4`), never
//!   accepts `--force`, `--override`, or `--force-agent`, opens read-only on
//!   `--dry-run` or `open_unmigrated` on real runs (missing DB -> exit `0`,
//!   behind DB -> exit `5`), and propagates R6.1/R6.3 exit codes (`0` clean /
//!   leftovers / `raced`, `1` mid-execution error, `2` consent/usage, `3`
//!   missing explicit scope, `4` auth/trust, `5` behind DB).

use std::io::{self, Write};
use std::sync::Arc;

use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::ResolvedContext;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{
    PlannedAction, Services, StatusBucket, StatusRequest, StatusSweepItem, StatusSweepReport,
    SweepRequest, SweepVerdict, enforce_sweep_auth, preflight_missing_db,
};
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde_json::json;

use crate::commands::{StatusArgs, SweepArgs};
use crate::render::{Rendered, ReportedExit, json_line, row};
use crate::{Runtime, UnmigratedStore};

/// Dispatch `brot status` (100% strictly read-only).
///
/// # Errors
/// `BROT201` (exit 2) for human outside Git without explicit scope; `BROT301`
/// (exit 3) for missing explicit `--repo`/`--session`/`--explain`; `BROT501`
/// (exit 5) when DB schema is behind or newer.
pub(crate) fn run_status(
    a: &StatusArgs,
    rt: &Runtime<'_>,
    resolved: &ResolvedContext,
    config: &Config,
) -> Result<(Rendered, Option<Arc<dyn Store>>), BrotError> {
    let req = StatusRequest {
        context: resolved,
        repo: a.repo.as_deref(),
        all: a.all,
        offline: a.offline,
        local_only: a.local_only,
        details: a.details,
        explain: a.explain,
        cwd: rt.env.cwd.as_deref(),
        config,
        forge: rt.forge,
        liveness: rt.liveness,
        clean: rt.clean,
        budget: None,
    };
    let store = match (rt.open_read_only)()? {
        UnmigratedStore::Missing => {
            let report = preflight_missing_db("status", &req, rt.git)?;
            return Ok((Rendered::StatusSweep(Box::new(report)), None));
        }
        UnmigratedStore::Behind(v) => {
            return Err(crate::db_behind(v, (rt.database_facts)().latest));
        }
        UnmigratedStore::Current(s) => s,
    };
    let svc = Services {
        store: store.as_ref(),
        types: rt.types,
        ports: Ports {
            fs: rt.fs,
            git: rt.git,
        },
        clock: rt.clock,
        host: rt.host,
    };
    let report = svc.status(&req)?;
    Ok((Rendered::StatusSweep(Box::new(report)), Some(store)))
}

/// Dispatch `brot sweep`.
///
/// # Errors
/// `BROT402` (exit 4) for unattributed or agent `--session` sweep; `BROT201`
/// (exit 2) for conflicting scope flags or human outside Git without explicit
/// scope; `BROT301` (exit 3) for missing explicit `--repo`/`--session`;
/// `BROT501` (exit 5) when DB schema is behind or newer.
pub(crate) fn run_sweep(
    a: &SweepArgs,
    rt: &Runtime<'_>,
    resolved: &ResolvedContext,
    config: &Config,
    no_input: bool,
) -> Result<(Rendered, Option<Arc<dyn Store>>), BrotError> {
    enforce_sweep_auth(resolved)?;
    bitrot_sanitation_core::clean::policy::validate_expected_plan_flag(a.expect_plan.as_deref())?;
    let status_req = StatusRequest {
        context: resolved,
        repo: a.repo.as_deref(),
        all: a.all,
        offline: a.offline,
        local_only: a.local_only,
        details: a.details,
        explain: None,
        cwd: rt.env.cwd.as_deref(),
        config,
        forge: rt.forge,
        liveness: rt.liveness,
        clean: rt.clean,
        budget: None,
    };
    let store = if a.dry_run {
        match (rt.open_read_only)()? {
            UnmigratedStore::Missing => {
                let mut report = preflight_missing_db("sweep", &status_req, rt.git)?;
                report.dry_run = true;
                let fp = bitrot_sanitation_core::clean::policy::compute_plan_fingerprint(
                    &bitrot_sanitation_core::clean::policy::PlanFingerprintInput {
                        command: "sweep",
                        effective_policy: config.clean.policy,
                        overrides: &[],
                        targets: Vec::new(),
                    },
                    rt.clean.digest,
                );
                if let Some(expected) = a.expect_plan.as_deref()
                    && let Err(e) =
                        bitrot_sanitation_core::clean::policy::verify_expected_plan(expected, &fp)
                {
                    report.exit_error = Some(e);
                }
                report.plan_fingerprint = Some(fp);
                return Ok((Rendered::StatusSweep(Box::new(report)), None));
            }
            UnmigratedStore::Behind(v) => {
                return Err(crate::db_behind(v, (rt.database_facts)().latest));
            }
            UnmigratedStore::Current(s) => s,
        }
    } else {
        match (rt.open_unmigrated)()? {
            UnmigratedStore::Missing => {
                let mut report = preflight_missing_db("sweep", &status_req, rt.git)?;
                let fp = bitrot_sanitation_core::clean::policy::compute_plan_fingerprint(
                    &bitrot_sanitation_core::clean::policy::PlanFingerprintInput {
                        command: "sweep",
                        effective_policy: config.clean.policy,
                        overrides: &[],
                        targets: Vec::new(),
                    },
                    rt.clean.digest,
                );
                if let Some(expected) = a.expect_plan.as_deref()
                    && let Err(e) =
                        bitrot_sanitation_core::clean::policy::verify_expected_plan(expected, &fp)
                {
                    report.exit_error = Some(e);
                }
                report.plan_fingerprint = Some(fp);
                return Ok((Rendered::StatusSweep(Box::new(report)), None));
            }
            UnmigratedStore::Behind(v) => {
                return Err(crate::db_behind(v, (rt.database_facts)().latest));
            }
            UnmigratedStore::Current(s) => s,
        }
    };
    let svc = Services {
        store: store.as_ref(),
        types: rt.types,
        ports: Ports {
            fs: rt.fs,
            git: rt.git,
        },
        clock: rt.clock,
        host: rt.host,
    };
    let req = SweepRequest {
        status: status_req,
        dry_run: a.dry_run,
        fetch: a.fetch,
        yes: a.yes,
        expect_plan: a.expect_plan.as_deref(),
        fail_fast: a.fail_fast,
        no_input,
        confirm: rt.prompt,
    };
    let report = svc.sweep(&req)?;
    let ret_store = (report.exit_error.is_none()).then_some(store);
    Ok((Rendered::StatusSweep(Box::new(report)), ret_store))
}

/// Post-render exit error for `status` / `sweep` (R6.3):
/// - `BROT205` / `BROT201` (exit 2) when consent or usage failed after preview
/// - `BROT509` (exit 5) when `--expect-plan` drifted
/// - exit `1` when one or more items hit a mid-execution git/fs/transport error
/// - `None` (exit 0) for findings, leftovers, and `raced` rechecks!
#[must_use]
pub(crate) fn exit_error(r: &StatusSweepReport) -> Option<ReportedExit> {
    let err = r.exit_error.as_ref()?;
    let status = match err.code {
        ErrorCode::ConsentUnavailable | ErrorCode::Usage => Some(2),
        ErrorCode::TargetChanged => Some(5),
        _ => Some(1),
    };
    Some(ReportedExit {
        error: err.clone(),
        status,
    })
}

/// Compact, LLM-friendly table rendering (no ANSI, no wrapping, sanitized rows).
pub(crate) fn table(r: &StatusSweepReport, out: &mut dyn Write) -> io::Result<()> {
    let view_tag = if r.scope.view_only {
        " [view-only]"
    } else {
        ""
    };
    if r.scope.kind == "all" && r.scope.target == "all" {
        row!(out, "Scope: all ({}){view_tag}", r.scope.via)?;
    } else {
        row!(
            out,
            "Scope: {} {} ({}){view_tag}",
            r.scope.kind,
            r.scope.target,
            r.scope.via
        )?;
    }

    if !r.fetched_repos.is_empty() {
        row!(
            out,
            "Fetched (refs/remotes/* only): {}",
            r.fetched_repos.join(", ")
        )?;
    }

    if !r.registered {
        row!(out, "Status: NOT REGISTERED (0 evaluated)")?;
        if let Some(next) = &r.next_action {
            row!(out, "Next: {next}")?;
        }
        return Ok(());
    }

    if r.summary.evaluated == 0 {
        row!(out, "Summary: 0 outstanding")?;
        write_footers(r, out)?;
        return Ok(());
    }

    let summary_line = format_summary(r);
    row!(out, "Summary: {summary_line}")?;

    for item in &r.items {
        crate::watch::summaries(item.id, &item.watches, out)?;
        if let Some(last) = item.handoffs.iter().rev().find(|a| a.current_lifetime) {
            row!(
                out,
                "Handoff for {}  (full history: brot handoff list {})",
                item.id,
                item.id
            )?;
            crate::handoff::receipt_line(last, out)?;
        }
    }

    if r.explain.is_some() || r.details {
        for item in &r.items {
            write_detailed_item(item, out)?;
        }
        write_footers(r, out)?;
        return Ok(());
    }

    // Compact 1-row-per-object sections.
    let is_sweep_exec = r.command == "sweep" && !r.dry_run;
    if is_sweep_exec {
        write_verdict_section("Swept", r, SweepVerdict::Swept, out)?;
        write_verdict_section("Reconciled", r, SweepVerdict::Reconciled, out)?;
        write_verdict_section("Raced", r, SweepVerdict::Raced, out)?;
        write_verdict_section("Errors", r, SweepVerdict::Error, out)?;
    }
    write_bucket_section("Ready to sweep", r, StatusBucket::Ready, is_sweep_exec, out)?;
    write_bucket_section(
        "Not finished",
        r,
        StatusBucket::NotFinished,
        is_sweep_exec,
        out,
    )?;
    write_bucket_section(
        "Data at risk",
        r,
        StatusBucket::DataAtRisk,
        is_sweep_exec,
        out,
    )?;
    write_bucket_section(
        "Needs review",
        r,
        StatusBucket::NeedsReview,
        is_sweep_exec,
        out,
    )?;
    write_bucket_section("Blocked", r, StatusBucket::Blocked, is_sweep_exec, out)?;
    write_bucket_section(
        "Other sessions",
        r,
        StatusBucket::OtherSessions,
        is_sweep_exec,
        out,
    )?;
    write_bucket_section(
        "Unknown (fail-closed)",
        r,
        StatusBucket::Unknown,
        is_sweep_exec,
        out,
    )?;
    write_bucket_section("Pinned", r, StatusBucket::Pinned, is_sweep_exec, out)?;

    write_footers(r, out)
}

fn format_summary(r: &StatusSweepReport) -> String {
    let s = &r.summary;
    let mut parts = Vec::new();
    if s.swept > 0 {
        parts.push(format!("{} swept", s.swept));
    }
    if s.reconciled > 0 {
        parts.push(format!("{} reconciled", s.reconciled));
    }
    if s.raced > 0 {
        parts.push(format!("{} raced", s.raced));
    }
    if s.errors > 0 {
        parts.push(format!("{} error(s)", s.errors));
    }
    if s.ready > 0 {
        parts.push(format!("{} ready", s.ready));
    }
    if s.not_finished > 0 {
        parts.push(format!("{} not-finished", s.not_finished));
    }
    if s.data_at_risk > 0 {
        parts.push(format!("{} data-at-risk", s.data_at_risk));
    }
    if s.needs_review > 0 {
        parts.push(format!("{} needs-review", s.needs_review));
    }
    if s.blocked > 0 {
        parts.push(format!("{} blocked", s.blocked));
    }
    if s.other_sessions > 0 {
        parts.push(format!("{} other-sessions", s.other_sessions));
    }
    if s.unknown > 0 {
        parts.push(format!("{} unknown", s.unknown));
    }
    if s.pinned > 0 {
        parts.push(format!("{} pinned", s.pinned));
    }
    if s.quarantined > 0 {
        parts.push(format!("{} quarantined", s.quarantined));
    }
    let prefix = if r.dry_run {
        format!("{} evaluated (dry-run)", s.evaluated)
    } else {
        format!("{} evaluated", s.evaluated)
    };
    if parts.is_empty() {
        prefix
    } else {
        format!("{prefix} - {}", parts.join(", "))
    }
}

fn write_verdict_section(
    heading: &str,
    r: &StatusSweepReport,
    verdict: SweepVerdict,
    out: &mut dyn Write,
) -> io::Result<()> {
    let rows: Vec<&StatusSweepItem> = r.items.iter().filter(|i| i.verdict == verdict).collect();
    if rows.is_empty() {
        return Ok(());
    }
    row!(out, "{heading} ({}):", rows.len())?;
    for item in rows {
        let mut tail = item.outcome_note.clone().unwrap_or_default();
        if let Some(rc) = &item.restore_command {
            if !tail.is_empty() {
                tail.push_str("  ");
            }
            tail.push_str(&format!("restore: {rc}"));
        }
        if let Some(pr) = &item.pr_url {
            if !tail.is_empty() {
                tail.push_str("  ");
            }
            tail.push_str(&format!("PR: {pr}"));
        }
        row!(
            out,
            "  {:<8} {:<13} {}  {}",
            item.id,
            item.type_key,
            item.locator,
            tail
        )?;
    }
    Ok(())
}

fn write_bucket_section(
    heading: &str,
    r: &StatusSweepReport,
    bucket: StatusBucket,
    is_sweep_exec: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let rows: Vec<&StatusSweepItem> = r
        .items
        .iter()
        .filter(|i| {
            i.bucket == bucket
                && (!is_sweep_exec
                    || matches!(i.verdict, SweepVerdict::Skipped | SweepVerdict::Ready))
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    row!(out, "{heading} ({}):", rows.len())?;
    for item in rows {
        let check_tag = item
            .deciding_check
            .as_ref()
            .map(|c| format!("[{}] {}", c.code, c.detail))
            .unwrap_or_default();
        let action_tail = if is_sweep_exec
            && item.verdict == SweepVerdict::Skipped
            && let Some(note) = &item.outcome_note
        {
            format!(" ({note})")
        } else if bucket == StatusBucket::Ready {
            match item.planned_action {
                PlannedAction::Reconcile => " -> reconcile".to_owned(),
                PlannedAction::Clean => format!(
                    " -> clean ({})",
                    item.mode.map_or("reversible", |m| m.as_str())
                ),
                PlannedAction::Skip => String::new(),
            }
        } else if let Some(note) = &item.outcome_note
            && !check_tag.contains(note.as_str())
        {
            format!(" ({note})")
        } else {
            String::new()
        };
        row!(
            out,
            "  {:<8} {:<13} {}  {check_tag}{action_tail}",
            item.id,
            item.type_key,
            item.locator
        )?;
    }
    Ok(())
}

fn write_detailed_item(item: &StatusSweepItem, out: &mut dyn Write) -> io::Result<()> {
    row!(
        out,
        "{}  {}  {}  [{}]",
        item.id,
        item.type_key,
        item.locator,
        item.bucket.label()
    )?;
    if let Some(note) = &item.outcome_note {
        row!(out, "  outcome: {note}")?;
    }
    if let Some(rc) = &item.restore_command {
        row!(out, "  restore: {rc}")?;
    }
    if let Some(pr) = &item.pr_url {
        row!(out, "  pr: {pr}")?;
    }
    for c in &item.checks {
        let ref_tag = c
            .refusal_key
            .as_deref()
            .map(|k| format!(" [{k}]"))
            .unwrap_or_default();
        row!(
            out,
            "  {:<7} {:<5} {:<30}{ref_tag} {}",
            c.state.as_str(),
            c.code,
            c.id,
            c.detail
        )?;
        for ev in &c.evidence {
            row!(out, "    - {ev}")?;
        }
    }
    Ok(())
}

/// What the session may have created (P54): a question, so each item comes
/// with the command that answers yes.
fn write_possibly_yours(r: &StatusSweepReport, out: &mut dyn Write) -> io::Result<()> {
    if !r.possibly_yours.is_empty() {
        row!(
            out,
            "Possibly yours ({}): not tracked, and created while a command of this session ran — register only what your own command created; other agents may own the rest",
            r.possibly_yours.len()
        )?;
        for i in &r.possibly_yours {
            row!(
                out,
                "  {:<8} {}  created {}  register: {}",
                i.type_key,
                i.locator,
                i.created_at,
                i.register
            )?;
        }
    }
    for p in &r.possibly_yours_incomplete {
        row!(
            out,
            "Notice: untracked worktrees and branches were not all checked: {p}"
        )?;
    }
    Ok(())
}

fn write_footers(r: &StatusSweepReport, out: &mut dyn Write) -> io::Result<()> {
    write_possibly_yours(r, out)?;
    if r.summary.quarantined > 0 && !r.details && r.explain.is_none() {
        row!(
            out,
            "Quarantined ({}): held for purge — run 'brot quarantine list'",
            r.summary.quarantined
        )?;
    }
    if r.rate_limited {
        row!(
            out,
            "Notice: GitHub rate limit reached; remaining GitHub checks marked unknown (fail-closed)"
        )?;
    }
    if r.budget_exceeded {
        row!(
            out,
            "Notice: reporting time budget exceeded; remaining checks marked unknown (fail-closed) — re-run with --repo <path> or --offline"
        )?;
    }
    if r.scope.outside_repo_count > 0 {
        row!(
            out,
            "Outside repo: {} object(s) (pass --all to view)",
            r.scope.outside_repo_count
        )?;
    }
    if r.scope.same_repo_unowned_count > 0 {
        row!(
            out,
            "Same repo (unowned/orphaned): {} object(s) (run from a human TTY or with --all to inspect)",
            r.scope.same_repo_unowned_count
        )?;
    }
    for hint in &r.scope.fork_hints {
        row!(out, "Hint: {}", hint.message)?;
    }
    if r.suggest_fetch {
        row!(
            out,
            "Hint: some branches look unmerged locally; run 'brot sweep --fetch' to refresh refs/remotes/*"
        )?;
    }
    if let Some(fp) = &r.plan_fingerprint {
        row!(out, "Plan fingerprint: {fp}")?;
    }
    if let Some(next) = &r.next_action {
        row!(out, "Next: {next}")?;
    }
    Ok(())
}

/// Object IDs, one per line, for `-o name`.
pub(crate) fn names(r: &StatusSweepReport) -> Vec<String> {
    r.items.iter().map(|i| i.id.to_string()).collect()
}

/// JSON document for `-o json` / `--json` (pinned schema `"v": 1`).
pub(crate) fn json_doc(r: &StatusSweepReport) -> serde_json::Value {
    let mut doc = json!(r);
    if let Some(map) = doc.as_object_mut() {
        map.insert("v".to_owned(), json!(crate::render::JSON_SCHEMA_V1));
    }
    doc
}

/// JSONL stream for `-o jsonl`: one item JSON object per line.
pub(crate) fn jsonl(r: &StatusSweepReport, out: &mut dyn Write) -> io::Result<()> {
    for item in &r.items {
        json_line(out, item)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use bitrot_sanitation_core::clean::Checkpoint;
    use bitrot_sanitation_core::config::{CleanPolicy, DeleteMode};
    use bitrot_sanitation_core::fakes::FakeRepo;
    use bitrot_sanitation_core::model::{Liveness, ObjectId, SessionId, Status, StatusUpdate};
    use bitrot_sanitation_core::store::write;

    use crate::CliError;
    use crate::tests_support::{Harness as CliHarness, INFO};

    fn ok_json(h: &CliHarness, args: &[&str]) -> serde_json::Value {
        serde_json::from_str(&h.ok(args)).expect("valid json")
    }

    #[test]
    fn human_tty_defaults_to_repo_requires_scope_outside_git_and_confirms_all() {
        let mut h = CliHarness::new();
        h.env.stdin_tty = true;
        h.env.cwd = Some(PathBuf::from("/Users/s/not-a-repo"));
        h.fs.dir("/Users/s/not-a-repo");

        // Outside Git: human TTY without --repo/--session/--all fails BROT201 (exit 2).
        assert_eq!(h.err(&["brot", "status"]), "BROT201");
        assert_eq!(h.err(&["brot", "sweep"]), "BROT201");

        // Inside a Git repo: default scope is that repo, showing outside_repo_count!
        h.fs.dir("/Users/s/.local/share/brot")
            .file("/Users/s/.local/share/brot/brot.db");
        h.fs.dir("/Users/s/repo").file("/Users/s/repo/in-repo.txt");
        h.fs.dir("/Users/s/other")
            .file("/Users/s/other/outside.txt");
        h.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/repo/.git"),
            worktrees: vec![PathBuf::from("/Users/s/repo")],
            remotes: BTreeMap::new(),
            refs: BTreeSet::new(),
        });
        h.git_run
            .on(
                &["remote", "get-url", "--", "origin"],
                bitrot_sanitation_core::ports::GitOutput {
                    end: bitrot_sanitation_core::ports::GitEnd::Exit(2),
                    stdout: Vec::new(),
                    stderr: b"No such remote 'origin'".to_vec(),
                },
            )
            .on(
                &["worktree", "list", "--porcelain"],
                bitrot_sanitation_core::ports::GitOutput::ok("worktree /Users/s/repo\n\n"),
            );
        h.env.cwd = Some(PathBuf::from("/Users/s/repo"));

        // Register one object in-repo under an ended session, one outside-repo under an ended session,
        // and one in-repo under a LIVE session.
        h.env.set_harness_session(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            Some("ended-1"),
        );
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/repo/in-repo.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/other/outside.txt",
            "--type",
            "file",
        ]);

        h.env.set_harness_session(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            Some("live-1"),
        );
        h.fs.file("/Users/s/repo/live-owned.txt");
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/repo/live-owned.txt",
            "--type",
            "file",
        ]);

        // Mark `ended-1` (ses_1) ended; `live-1` (ses_2) stays active.
        write(h.store.as_ref(), |tx| {
            tx.set_session_liveness(SessionId(1), Liveness::Ended, "2026-12-19T10:00:00Z")
        })
        .unwrap();

        // Switch to human TTY (no harness session env).
        h.env
            .set_harness_session(bitrot_sanitation_core::model::Harness::ClaudeCode, None);
        let st_doc = ok_json(&h, &["brot", "status", "--json"]);
        assert_eq!(st_doc["scope"]["kind"], "repo");
        assert_eq!(st_doc["scope"]["via"], "via cwd");
        assert_eq!(st_doc["scope"]["outside_repo_count"], 1);
        assert_eq!(st_doc["summary"]["evaluated"], 2);

        // Human TTY `--session ses_2` targets that session directly (NOT view-only!).
        let st_ses = ok_json(&h, &["brot", "status", "--session", "ses_2", "--json"]);
        assert_eq!(st_ses["scope"]["kind"], "session");
        assert_eq!(st_ses["scope"]["view_only"], false);
        assert_eq!(st_ses["summary"]["ready"], 1);

        // Human TTY `--all` sweep ALWAYS requires explicit TTY confirmation even under `direct`!
        h.config.clean.policy = CleanPolicy::Direct;
        h.answers.borrow_mut().push(false); // decline `--all`
        let sw_declined = ok_json(&h, &["brot", "sweep", "--all", "--json"]);
        assert_eq!(sw_declined["summary"]["swept"], 0);
        assert!(
            h.prompts
                .borrow()
                .iter()
                .any(|p| p.contains("ALL repositories")),
            "expected explicit --all confirmation prompt, got: {:?}",
            h.prompts.borrow()
        );

        // Confirming `--all` sweeps BOTH ended-session objects (`in-repo.txt` + `outside.txt`)
        // while protecting `live-owned.txt` (K401 -> OtherSessions)!
        h.answers.borrow_mut().push(true);
        let sw_all = ok_json(&h, &["brot", "sweep", "--all", "--json"]);
        assert_eq!(sw_all["summary"]["swept"], 2, "{sw_all}");
        assert_eq!(sw_all["summary"]["other_sessions"], 1, "{sw_all}");
    }

    #[test]
    fn sweep_reports_raced_with_exit_zero_and_hard_error_with_exit_one_and_fail_fast() {
        let mut h = CliHarness::new();
        h.fs.dir("/Users/s/.local/share/brot")
            .file("/Users/s/.local/share/brot/brot.db");
        h.env.stdin_tty = false;
        h.env.set_harness_session(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            Some("agent-1"),
        );
        h.fs.file("/Users/s/tmp/a.txt");
        h.fs.file("/Users/s/tmp/b.txt");
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/a.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/b.txt",
            "--type",
            "file",
        ]);

        // 1. Execution-time race: flip obj_1 to `keep` right before Step 10a claim so
        //    `object_clean` refuses `BROT503` (NotCleanable) -> verdict `"raced"`, exit 0!
        let store_clone = Arc::clone(&h.store);
        let tripped = Arc::new(AtomicBool::new(false));
        h.checkpoints.at(Checkpoint::AfterLock, move || {
            if !tripped.swap(true, Ordering::SeqCst) {
                let _ = write(store_clone.as_ref(), |tx| {
                    tx.set_status(
                        ObjectId(1),
                        &StatusUpdate {
                            status: Status::Keep,
                            reason: "pinned concurrently".to_owned(),
                            needs_validation: false,
                            checked_at: "2026-12-19T10:00:00Z".to_owned(),
                            now: "2026-12-19T10:00:00Z".to_owned(),
                            planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                                Status::Keep,
                                "2026-12-19T10:00:00Z",
                            ),
                        },
                    )
                });
            }
        });
        let doc = ok_json(&h, &["brot", "sweep", "--json"]);
        assert_eq!(doc["summary"]["raced"], 1, "{doc}");
        assert_eq!(doc["summary"]["swept"], 1, "{doc}");
        let raced_item = doc["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "obj_1")
            .unwrap();
        assert_eq!(raced_item["verdict"], "raced");

        // 2. Hard execution error (`BROT102` I/O from Trash failure) -> exit 1,
        //    and `--fail-fast` skips the second item!
        let mut h2 = CliHarness::new();
        h2.fs
            .dir("/Users/s/.local/share/brot")
            .file("/Users/s/.local/share/brot/brot.db");
        h2.env.stdin_tty = false;
        h2.env.set_harness_session(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            Some("agent-2"),
        );
        h2.config
            .delete
            .mode_by_type
            .insert("file".to_owned(), DeleteMode::Trash);
        h2.trash.fail();
        h2.fs.file("/Users/s/tmp/e1.txt");
        h2.fs.file("/Users/s/tmp/e2.txt");
        h2.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/e1.txt",
            "--type",
            "file",
        ]);
        h2.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/e2.txt",
            "--type",
            "file",
        ]);

        let (res, out) = h2.run_with(&["brot", "sweep", "--fail-fast", "--json"], &INFO);
        match res.unwrap_err() {
            CliError::Reported {
                exit, emit_stderr, ..
            } => {
                assert_eq!(exit, Some(1), "mid-execution error must exit 1");
                assert!(emit_stderr);
            }
            other => panic!("expected CliError::Reported(exit=1), got {other:?}"),
        }
        let doc2: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc2["summary"]["errors"], 1, "{doc2}");
        let item2 = doc2["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "obj_2")
            .unwrap();
        assert_eq!(item2["verdict"], "skipped");
        assert_eq!(item2["outcome_note"], "skipped (--fail-fast)");
    }

    #[test]
    fn status_reporting_budget_exceeded_marks_pending_unknown_and_renders_footer() {
        use std::time::Duration;

        use bitrot_sanitation_core::context::{
            Caller, DetectionSource, ResolvedContext, SessionRef,
        };
        use bitrot_sanitation_core::model::{Harness, Source};
        use bitrot_sanitation_core::ports::{CleanPorts, Ports};
        use bitrot_sanitation_core::service::{Services, StatusBucket, StatusRequest};

        let mut h = CliHarness::new();
        h.fs.dir("/Users/s/.local/share/brot")
            .file("/Users/s/.local/share/brot/brot.db");
        h.env.stdin_tty = false;
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("agent-budget"));
        h.fs.file("/Users/s/tmp/b1.txt");
        h.fs.file("/Users/s/tmp/b2.txt");
        h.fs.file("/Users/s/tmp/q1.txt");
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/b1.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/b2.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/q1.txt",
            "--type",
            "file",
        ]);
        // Mark obj_3 quarantined to verify K404 short-circuit still runs before the budget check.
        write(h.store.as_ref(), |tx| {
            tx.set_status(
                ObjectId(3),
                &StatusUpdate {
                    status: Status::Quarantined,
                    reason: "quarantined by brot".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-12-19T10:00:00Z".to_owned(),
                    now: "2026-12-19T10:00:00Z".to_owned(),
                    planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                        Status::Quarantined,
                        "2026-12-19T10:00:00Z",
                    ),
                },
            )
        })
        .unwrap();

        let resolved = ResolvedContext {
            caller: Caller {
                session: Some(SessionRef::from_harness(
                    Harness::ClaudeCode,
                    "agent-budget",
                )),
                source: Source::Agent,
            },
            via: DetectionSource::EnvVar("CLAUDE_CODE_SESSION_ID"),
            explicit_session_flag: false,
            has_ambient_agent_env: true,
            stdin_tty: false,
        };
        let clean = CleanPorts {
            fs: &h.fs,
            at: &h.fs,
            mounts: &h.fs,
            git: &h.git_run,
            forge: &h.forge_effects,
            trash: &h.trash,
            locks: &h.locks,
            signals: &h.signals,
            tokens: &h.tokens,
            checkpoints: &h.checkpoints,
            digest: &bitrot_sanitation_core::fakes::FakeDigest,
            env: &h.clean_env,
        };
        let svc = Services {
            store: h.store.as_ref(),
            types: &h.types,
            ports: Ports {
                fs: &h.fs,
                git: &h.git,
            },
            clock: &h.clock,
            host: &h.host,
        };
        let req = StatusRequest {
            context: &resolved,
            repo: None,
            all: true,
            offline: false,
            local_only: false,
            details: false,
            explain: None,
            cwd: h.env.cwd.as_deref(),
            config: &h.config,
            forge: &h.forge,
            liveness: &h.live,
            clean: &clean,
            budget: Some(Duration::ZERO),
        };

        let report = svc.status(&req).expect("status with zero budget succeeds");
        assert!(report.budget_exceeded, "expected budget_exceeded = true");
        assert_eq!(report.summary.unknown, 2, "{report:?}");
        assert_eq!(report.summary.quarantined, 1, "{report:?}");
        assert_eq!(report.summary.pinned, 0, "{report:?}");
        assert!(
            h.forge_effects.calls().is_empty(),
            "expired budget must spawn zero forge calls"
        );
        for id in [ObjectId(1), ObjectId(2)] {
            let item = report
                .items
                .iter()
                .find(|i| i.id == id)
                .expect("active item present");
            assert_eq!(item.bucket, StatusBucket::Unknown);
            assert_eq!(
                item.deciding_check.as_ref().map(|c| c.detail.as_str()),
                Some("reporting time budget exceeded")
            );
        }
        let q_item = report
            .items
            .iter()
            .find(|i| i.id == ObjectId(3))
            .expect("quarantined item present");
        assert_eq!(q_item.bucket, StatusBucket::Quarantined);

        let mut buf = Vec::new();
        super::table(&report, &mut buf).expect("table render");
        let rendered = String::from_utf8(buf).expect("utf8");
        assert!(
            rendered.contains("Scope: all (--all)"),
            "expected clean Scope header:\n{rendered}"
        );
        assert!(
            rendered.contains("Notice: reporting time budget exceeded; remaining checks marked unknown (fail-closed) — re-run with --repo <path> or --offline"),
            "expected budget-exceeded footer notice:\n{rendered}"
        );
        assert!(
            rendered.contains("Quarantined (1): held for purge — run 'brot quarantine list'"),
            "expected quarantined footer:\n{rendered}"
        );

        let doc = super::json_doc(&report);
        assert_eq!(doc["budget_exceeded"], true);
        assert_eq!(doc["summary"]["unknown"], 2);
        assert_eq!(doc["summary"]["quarantined"], 1);
    }
}
