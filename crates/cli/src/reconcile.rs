//! `brot reconcile` command execution and rendering (table, json, jsonl, name).

use std::io::{self, Write};

use bitrot_sanitation_core::config::{Config, DurationValue};
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{ReconcileReport, ReconcileRequest, Scope, Services};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde_json::{Value, json};

use crate::commands::ReconcileArgs;
use crate::render::{Rendered, json_line, row};
use crate::{Runtime, UnmigratedStore};

/// Execute `brot reconcile`, parsing flags before touching storage and opening
/// read-only for `--dry-run` (never creating or migrating a database).
///
/// # Errors
/// Invalid `--older-than` duration, behind-schema dry run, interrupted signal,
/// or storage failure.
pub(crate) fn run(
    args: &ReconcileArgs,
    rt: &Runtime<'_>,
    caller: &Caller,
    config: &Config,
) -> Result<Rendered, BrotError> {
    let older_than = args
        .older_than
        .as_deref()
        .map(|d| DurationValue::from_flag(d).map(|v| v.duration))
        .transpose()?;
    let network_override = if args.local_only {
        Some(false)
    } else if args.network {
        Some(true)
    } else {
        None
    };
    let network_enabled = network_override.unwrap_or(config.reconcile.network);
    let scope = if args.all || args.background {
        Scope::All
    } else {
        Scope::Caller
    };
    let store = if args.dry_run {
        match (rt.open_read_only)()? {
            UnmigratedStore::Current(s) => s,
            UnmigratedStore::Behind(v) => {
                return Err(BrotError::new(
                    ErrorCode::SchemaTooNew,
                    format!("database schema v{v} is behind this brot; a dry run never migrates"),
                )
                .with_hint("run 'brot doctor --fix' to migrate, then retry"));
            }
            UnmigratedStore::Missing => {
                return Ok(Rendered::Reconcile(Box::new(ReconcileReport {
                    dry_run: true,
                    network_enabled,
                    network_checks_used: 0,
                    network_cap_reached: false,
                    deadline_expired: false,
                    verify_checked: 0,
                    verified_closes: Vec::new(),
                    reopened_closes: Vec::new(),
                    reopen_skipped: Vec::new(),
                    verify_skipped: 0,
                    open_checked: 0,
                    reconciled_open: Vec::new(),
                    open_confirmed_alive: 0,
                    open_skipped: 0,
                    superseded: 0,
                    within_sla: 0,
                    past_sla: 0,
                    sla_items: Vec::new(),
                    unverified_closes_remaining: 0,
                    bypasses_total: 0,
                })));
            }
        }
    } else {
        (rt.open_store)()?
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
    let report = svc.reconcile(
        caller,
        &ReconcileRequest {
            scope,
            dry_run: args.dry_run,
            network_override,
            verify_only: args.verify_only,
            open_only: args.open_only,
            older_than,
            past_sla_only: args.past_sla,
            background: args.background,
            config: &config.reconcile,
            forge: rt.forge,
            git_run: Some(rt.clean.git),
            locks: rt.clean_error.is_none().then_some(rt.clean.locks),
        },
    )?;
    Ok(Rendered::Reconcile(Box::new(report)))
}

fn format_age(seconds: i64) -> String {
    if seconds <= 0 {
        return "0s".to_owned();
    }
    if seconds >= 86_400 {
        return format!("{}d", seconds / 86_400);
    }
    if seconds >= 3_600 {
        return format!("{}h", seconds / 3_600);
    }
    if seconds >= 60 {
        return format!("{}m", seconds / 60);
    }
    format!("{seconds}s")
}

/// Render `ReconcileReport` in human-readable `table` format.
pub(crate) fn table(r: &ReconcileReport, out: &mut dyn Write) -> io::Result<()> {
    let prefix = if r.dry_run {
        "reconcile (dry-run):"
    } else {
        "reconcile:"
    };
    let mut header = format!(
        "{prefix} network={}",
        if r.network_enabled { "on" } else { "off" }
    );
    if r.network_checks_used > 0 || r.network_cap_reached {
        header.push_str(&format!("  network-checks={}", r.network_checks_used));
        if r.network_cap_reached {
            header.push_str(" (cap reached)");
        }
    }
    if r.deadline_expired {
        header.push_str("  (deadline expired)");
    }
    if r.superseded > 0 {
        header.push_str(&format!("  superseded={}", r.superseded));
    }
    row!(out, "{header}")?;

    if r.verify_checked > 0 || r.verify_skipped > 0 {
        row!(
            out,
            "  close verification: {} checked, {} verified, {} reopened, {} skipped",
            r.verify_checked,
            r.verified_closes.len(),
            r.reopened_closes.len(),
            r.verify_skipped
        )?;
        let verify_verb = if r.dry_run {
            "would verify"
        } else {
            "verified"
        };
        for v in &r.verified_closes {
            let rule = v
                .rule
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            row!(
                out,
                "    {}  {}  {}  {verify_verb}{rule} ({})",
                v.id,
                v.type_key,
                v.locator,
                v.reason
            )?;
        }
        let reopen_verb = if r.dry_run {
            "would reopen"
        } else {
            "reopened"
        };
        for o in &r.reopened_closes {
            let rule = o
                .rule
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            row!(
                out,
                "    {}  {}  {}  {reopen_verb}{rule} -> {} ({})",
                o.id,
                o.type_key,
                o.locator,
                o.restored_status,
                o.reason
            )?;
        }
        for s in &r.reopen_skipped {
            row!(
                out,
                "    {}  {}  {}  reopen skipped ({})",
                s.id,
                s.type_key,
                s.locator,
                s.reason
            )?;
        }
    }

    if r.open_checked > 0 || r.open_skipped > 0 {
        row!(
            out,
            "  open reconciliation: {} checked, {} reconciled, {} alive, {} skipped",
            r.open_checked,
            r.reconciled_open.len(),
            r.open_confirmed_alive,
            r.open_skipped
        )?;
        let mark_verb = if r.dry_run { "would mark" } else { "marked" };
        for o in &r.reconciled_open {
            let bypass = if o.bypass { "; bypass" } else { "" };
            row!(
                out,
                "    {}  {}  {}  {mark_verb} {} -> {} ({}{bypass})",
                o.id,
                o.type_key,
                o.locator,
                o.prior_status,
                o.new_status,
                o.reason
            )?;
        }
    }

    row!(
        out,
        "  sla: {} past SLA, {} within SLA  (unverified closes remaining: {}, bypasses: {})",
        r.past_sla,
        r.within_sla,
        r.unverified_closes_remaining,
        r.bypasses_total
    )?;
    for item in &r.sla_items {
        let sla = item.sla.as_deref().unwrap_or("off");
        let past = if item.past_sla { "  [past SLA]" } else { "" };
        let orphan = if item.orphaned { "  (orphaned)" } else { "" };
        row!(
            out,
            "    {}  {}  {}  {}  age={}  sla={sla}{past}{orphan}",
            item.id,
            item.type_key,
            item.locator,
            item.status,
            format_age(item.age_seconds)
        )?;
    }
    Ok(())
}

/// Identifiers touched or surfaced by `brot reconcile` (`-o name`).
pub(crate) fn names(r: &ReconcileReport) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |id: String| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    for v in &r.verified_closes {
        push(v.id.to_string());
    }
    for o in &r.reopened_closes {
        push(o.id.to_string());
    }
    for o in &r.reconciled_open {
        push(o.id.to_string());
    }
    for item in &r.sla_items {
        push(item.id.to_string());
    }
    out
}

/// JSON envelope (`-o json`).
#[must_use]
pub(crate) fn json_doc(r: &ReconcileReport) -> Value {
    json!({ "reconcile": r })
}

fn with_kind(kind: &str, v: &impl serde::Serialize) -> Value {
    let mut v = json!(v);
    if let Some(map) = v.as_object_mut() {
        map.insert("kind".to_owned(), json!(kind));
    }
    v
}

/// Streaming JSONL records (`-o jsonl`), ending with a `kind: "summary"` record.
pub(crate) fn jsonl(r: &ReconcileReport, out: &mut dyn Write) -> io::Result<()> {
    for v in &r.verified_closes {
        json_line(out, &with_kind("verified-close", v))?;
    }
    for o in &r.reopened_closes {
        json_line(out, &with_kind("reopened-close", o))?;
    }
    for o in &r.reconciled_open {
        json_line(out, &with_kind("reconciled-open", o))?;
    }
    for item in &r.sla_items {
        json_line(out, &with_kind("sla-item", item))?;
    }
    let mut summary = json!(r);
    if let Some(map) = summary.as_object_mut() {
        map.remove("verified_closes");
        map.remove("reopened_closes");
        map.remove("reconciled_open");
        map.remove("sla_items");
        map.insert("kind".to_owned(), json!("summary"));
    }
    json_line(out, &summary)
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::config::SlaDuration;
    use bitrot_sanitation_core::model::{CloseMetadata, CloseVerification, Status, StatusUpdate};
    use bitrot_sanitation_core::ports::PrState;
    use bitrot_sanitation_core::store;

    use crate::tests_support::Harness;

    #[test]
    fn reconcile_flags_mutual_exclusion_and_formats() {
        let mut h = Harness::new();
        assert_eq!(
            h.err(&["brot", "reconcile", "--local-only", "--network"]),
            "BROT201"
        );
        assert_eq!(
            h.err(&["brot", "reconcile", "--verify-only", "--open-only"]),
            "BROT201"
        );
        assert_eq!(
            h.err(&["brot", "reconcile", "--older-than", "not-a-duration"]),
            "BROT201"
        );

        // Register a file (then remove it on disk) and a PR (mark unverified closed, still open on forge).
        h.fs.file("/Users/s/tmp/vanished.txt");
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/vanished.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "object",
            "register",
            "https://github.com/org/repo/pull/77",
            "--type",
            "pr",
        ]);
        h.fs.remove("/Users/s/tmp/vanished.txt");
        h.forge
            .pr("https://github.com/org/repo/pull/77", PrState::Open);
        store::write(h.store.as_ref(), |tx| {
            tx.set_status(
                bitrot_sanitation_core::model::ObjectId(2),
                &StatusUpdate {
                    status: Status::Cleaned,
                    reason: "auto-closed by hook (X202)".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-11-12T08:00:00.000Z".to_owned(),
                    now: "2026-11-12T08:00:00.000Z".to_owned(),
                    planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                        Status::Cleaned,
                        "2026-11-12T08:00:00.000Z",
                    ),
                },
            )?;
            tx.set_close_metadata(
                bitrot_sanitation_core::model::ObjectId(2),
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X202".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )
        })
        .unwrap();

        // Dry-run renders preview across table, json, jsonl, and name without writing.
        let dry_table = h.ok(&["brot", "reconcile", "--all", "--dry-run"]);
        assert!(dry_table.contains("reconcile (dry-run):"), "{dry_table}");
        assert!(
            dry_table.contains("would reopen [X202] -> active"),
            "{dry_table}"
        );
        assert!(
            dry_table.contains("would mark active -> gone"),
            "{dry_table}"
        );

        let dry_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "reconcile", "--all", "--dry-run", "-o", "json"]))
                .unwrap();
        assert_eq!(dry_json["reconcile"]["dry_run"], true);
        assert_eq!(
            dry_json["reconcile"]["reopened_closes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            dry_json["reconcile"]["reconciled_open"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let dry_jsonl = h.ok(&["brot", "reconcile", "--all", "--dry-run", "-o", "jsonl"]);
        let lines: Vec<serde_json::Value> = dry_jsonl
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(lines.iter().any(|l| l["kind"] == "reopened-close"));
        assert!(lines.iter().any(|l| l["kind"] == "reconciled-open"));
        assert_eq!(lines.last().unwrap()["kind"], "summary");

        let dry_names = h.ok(&["brot", "reconcile", "--all", "--dry-run", "-o", "name"]);
        assert_eq!(dry_names, "obj_2\nobj_1\n");

        // Real run applies changes.
        h.config.reconcile.sla = SlaDuration::parse("1d").unwrap();
        let real_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "reconcile", "--all", "-o", "json"])).unwrap();
        assert_eq!(real_json["reconcile"]["dry_run"], false);
        assert_eq!(
            real_json["reconcile"]["reopened_closes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            real_json["reconcile"]["reconciled_open"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn object_list_older_than_and_past_sla_filters() {
        let mut h = Harness::new();
        h.fs.file("/Users/s/tmp/old.txt");
        h.fs.file("/Users/s/tmp/fresh.txt");
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/old.txt",
            "--type",
            "file",
        ]);
        // Advance clock by 10 days before registering fresh.txt.
        h.clock.advance(
            bitrot_sanitation_core::config::DurationValue::from_flag("10d")
                .unwrap()
                .duration,
        );
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/tmp/fresh.txt",
            "--type",
            "file",
        ]);

        assert_eq!(
            h.err(&["brot", "object", "list", "--older-than", "bad"]),
            "BROT201"
        );
        let older = h.ok(&[
            "brot",
            "object",
            "list",
            "--all",
            "--older-than",
            "5d",
            "-o",
            "name",
        ]);
        assert_eq!(older, "obj_1\n");

        // Default SLA is 14d (neither past SLA yet); lower file SLA to 7d.
        assert_eq!(
            h.ok(&[
                "brot",
                "object",
                "list",
                "--all",
                "--past-sla",
                "-o",
                "name"
            ]),
            ""
        );
        h.config
            .reconcile
            .sla_by_type
            .insert("file".to_owned(), SlaDuration::parse("7d").unwrap());
        assert_eq!(
            h.ok(&[
                "brot",
                "object",
                "list",
                "--all",
                "--past-sla",
                "-o",
                "name"
            ]),
            "obj_1\n"
        );
    }
}
