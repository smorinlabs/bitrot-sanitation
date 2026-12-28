//! Opt-in handoff reporting. No background maintenance on this path.
use std::io::{self, Write};

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::config::Ownership;
use bitrot_sanitation_core::model::{ObjectId, SessionId};
use bitrot_sanitation_core::service::Services;
use bitrot_sanitation_core::service::handoff::{History, Operation, Receipt, Request};
use clap::{Args, Subcommand};

use crate::commands::Call;
use crate::render::{Rendered, row};

/// Targets and explanation shared by all handoff operations.
#[derive(Debug, Args)]
pub struct Targets {
    /// Objects on this machine, named explicitly
    #[arg(required = true, value_name = "ID")]
    ids: Vec<ObjectId>,
    /// Why this session is responsible or has finished
    #[arg(long)]
    reason: String,
}

/// A completion or owner decision with optional supporting evidence.
#[derive(Debug, Args)]
pub struct Report {
    #[command(flatten)]
    targets: Targets,
    /// Supporting facts, such as a merged PR URL
    #[arg(long)]
    evidence: Option<String>,
}

/// Inspect owners and record responsibility without changing registrations.
#[derive(Debug, Subcommand)]
pub enum HandoffCmd {
    /// Inspect my objects and receipts, or exact IDs outside my session
    List {
        /// Local object IDs
        ids: Vec<ObjectId>,
    },
    /// Report that this session is done. Leave cleanup to an owner
    Complete(Report),
    /// Report completion and request targeted, reversible Git cleanup
    #[command(
        after_help = "Use --on-behalf-of user only for an explicit user instruction. A claim never cleans anything. Review 'object clean ID --dry-run' before using --yes --expect-plan."
    )]
    Claim {
        #[command(flatten)]
        targets: Targets,
        /// Supporting facts, such as the verified PR URL
        #[arg(long)]
        evidence: String,
        /// Full expected Git tip SHA from the PR head commit
        #[arg(long)]
        head: String,
    },
    /// As sole owner, name a worker that may claim responsibility
    Assign {
        #[command(flatten)]
        report: Report,
        /// Local session ID, such as ses_2
        #[arg(long)]
        to: SessionId,
    },
    /// As sole owner, cancel claims and prevent new ones until reassigned
    Revoke(Report),
}

pub(crate) fn run(
    cmd: HandoffCmd,
    svc: &Services<'_>,
    call: &Call<'_>,
) -> Result<Rendered, BrotError> {
    let policy = call.config.clean.ownership;
    let (op, report, head, to) = match cmd {
        HandoffCmd::List { ids } => {
            return Ok(Rendered::Handoffs(
                policy,
                svc.handoff_list_checked(call.caller, &ids, policy, Some(call.recovery_probe()))?,
            ));
        }
        HandoffCmd::Complete(r) => (Operation::Complete, r, None, None),
        HandoffCmd::Claim {
            targets,
            evidence,
            head,
        } => (
            Operation::Claim,
            Report {
                targets,
                evidence: Some(evidence),
            },
            Some(head),
            None,
        ),
        HandoffCmd::Assign { report, to } => (Operation::Assign, report, None, Some(to)),
        HandoffCmd::Revoke(r) => (Operation::Revoke, r, None, None),
    };
    let req = Request {
        op,
        ids: &report.targets.ids,
        to,
        reason: &report.targets.reason,
        evidence: report.evidence.as_deref(),
        head: head.as_deref(),
    };
    Ok(Rendered::Handoffs(
        policy,
        svc.handoff_checked(call.caller, &req, policy, Some(call.recovery_probe()))?,
    ))
}

pub(crate) fn receipt_line(a: &Receipt, out: &mut dyn Write) -> io::Result<()> {
    let verb = match a.event.op {
        Operation::Complete => "completed",
        Operation::Claim => "claimed cleanup",
        Operation::Assign => "assigned cleanup",
        Operation::Revoke => "revoked cleanup",
    };
    let state = if !a.current_registration && a.current_lifetime {
        " (earlier registration)"
    } else if a.current_lifetime {
        ""
    } else {
        " (historical)"
    };
    let to = a
        .event
        .to
        .as_ref()
        .map_or_else(String::new, |s| format!(" to {s}"));
    row!(
        out,
        "  {}  {}  {} {verb}{to}{state}  {}",
        a.id,
        a.ts,
        a.actor,
        a.event.reason
    )?;
    if let Some(e) = &a.event.evidence {
        row!(out, "    Evidence  {e}")?;
    }
    if let Some(tip) = &a.event.head {
        row!(out, "    Expected Git tip  {tip}")?;
    }
    if let Some(why) = &a.event.deferred {
        row!(out, "    Completion only. {why}")?;
    }
    Ok(())
}

pub(crate) fn table(policy: Ownership, rows: &[History], out: &mut dyn Write) -> io::Result<()> {
    row!(out, "Ownership policy  {}", policy.as_str())?;
    if rows.is_empty() {
        return row!(out, "No objects or handoffs in this session");
    }
    for h in rows {
        let mut owners = h
            .owners
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        if owners.is_empty() {
            owners.push_str("none");
        }
        let mine = if h.owned { " (yours)" } else { "" };
        row!(
            out,
            "{}  {}  {}  owners {owners}{mine}",
            h.id,
            h.status,
            h.locator
        )?;
        for a in &h.receipts {
            if h.recorded.is_none_or(|key| a.id == key) {
                receipt_line(a, out)?;
            }
        }
        if let Some(candidate) = h.candidate
            && let Some(claim) = h.receipts.iter().find(|a| a.id == candidate)
        {
            row!(
                out,
                "  {} may preview 'brot object clean {} --dry-run' using {candidate}. Git and safety checks still apply.",
                claim.actor,
                h.id
            )?;
        }
    }
    Ok(())
}
