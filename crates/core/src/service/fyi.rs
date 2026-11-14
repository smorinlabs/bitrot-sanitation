//! The session-start context (FR-STAT-7, FR-OBJ-5c; design §10.1
//! "Output", §7): what `brot hook` gives the harness at session start.
//!
//! It covers only the starting session's related objects (the D-21 walk)
//! and lists two things, nothing else:
//!
//! - blockers that cleared since the session last saw them: a blocker now
//!   `satisfied` (the time of the `blocker-evaluate` action that satisfied
//!   it) or `resolved` (its `resolved_at`), later than the session's
//!   `last_fyi_at`. A blocker resolved by a session in the scope is left
//!   out: that session resolved it, so it has seen it;
//! - the still-open `agent` blockers.
//!
//! Objects that are `cleaned` or `gone` are left out, as `blocker list`
//! leaves them out. An object a hook registered carries the
//! [`VALIDATION_LABEL`]. The text is built from stored rows only (reads
//! never evaluate, FR-OBJ-4) and is bounded: at most [`MAX_ITEMS`] items
//! per list, each line at most [`MAX_LINE`] characters, control characters
//! replaced, so the whole text stays under [`MAX_CHARS`] characters.

use serde_json::Value;

use super::evaluate::evaluation_candidates;
use super::scope::VALIDATION_LABEL;
use crate::error::BrotError;
use crate::model::{Action, BlockerKind, BlockerRow, BlockerState, ObjectRow, SessionId};
use crate::store::StoreRead;
use crate::types::display_locator;

/// Items shown per list; the rest are counted (design §10.3, the Codex
/// row: "counts plus the first 10 items").
pub const MAX_ITEMS: usize = 10;
/// Characters per line, after which a line is cut with `…`.
pub const MAX_LINE: usize = 200;
/// An upper bound on the whole text, in characters: three header lines,
/// two lists of [`MAX_ITEMS`] lines and two "more" lines, each at most
/// [`MAX_LINE`].
pub const MAX_CHARS: usize = (3 + 2 * MAX_ITEMS + 2) * (MAX_LINE + 1);

/// One blocker the context lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyiItem {
    /// The blocker.
    pub blocker: BlockerRow,
    /// Its object.
    pub object: ObjectRow,
    /// When it cleared (cleared items only).
    pub cleared_at: Option<String>,
}

/// What the session-start context covers for one session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionFyi {
    /// The lower bound used for "cleared since": the session's own
    /// `last_fyi_at`, else the latest one in its D-21 scope, else none.
    pub since: Option<String>,
    /// Blockers that cleared after `since`, by blocker ID.
    pub cleared: Vec<FyiItem>,
    /// Open `agent` blockers, by blocker ID.
    pub open_agent: Vec<FyiItem>,
    /// Open or satisfied `checked` blockers in scope that an evaluation
    /// would check: the background refresh has work only when non-zero.
    pub checked: usize,
}

/// When `b` cleared, if it is cleared now: `resolved_at`, or the time of
/// the latest `blocker-evaluate` action that took it to `satisfied`
/// (falling back to its last evaluation for rows without one).
fn cleared_at(r: &dyn StoreRead, b: &BlockerRow) -> Result<Option<String>, BrotError> {
    Ok(match b.state {
        BlockerState::Open => None,
        BlockerState::Resolved => b.resolved_at.clone(),
        BlockerState::Satisfied => {
            let id = serde_json::to_value(b.id).unwrap_or(Value::Null);
            r.actions(Some(b.object_id))?
                .iter()
                .filter(|a| a.action == Action::BlockerEvaluate)
                .filter(|a| {
                    serde_json::from_str::<Value>(&a.detail)
                        .is_ok_and(|d| d["blocker"] == id && d["to"] == "satisfied")
                })
                .map(|a| a.ts.clone())
                .max()
                .or_else(|| b.last_evaluated_at.clone())
        }
    })
}

/// The session-start context's content for `session` (FR-STAT-7).
///
/// # Errors
/// Storage failure.
pub fn session_fyi(r: &dyn StoreRead, session: SessionId) -> Result<SessionFyi, BrotError> {
    let own = r.session(session)?.and_then(|s| s.last_fyi_at);
    let related = r.related_sessions(session)?;
    let since = match own {
        Some(t) => Some(t),
        None => {
            let mut latest = None;
            for s in related.iter().copied() {
                let t = r.session(s)?.and_then(|s| s.last_fyi_at);
                latest = latest.max(t);
            }
            latest
        }
    };
    let objects: Vec<ObjectRow> = r
        .related_objects(session)?
        .into_iter()
        .filter(|o| o.status.is_outstanding())
        .collect();
    let mut fyi = SessionFyi {
        checked: evaluation_candidates(r, &objects)?.len(),
        since,
        ..SessionFyi::default()
    };
    for o in &objects {
        for b in r.blockers(Some(o.id))? {
            if b.kind == BlockerKind::Agent && b.state == BlockerState::Open {
                fyi.open_agent.push(FyiItem {
                    blocker: b,
                    object: o.clone(),
                    cleared_at: None,
                });
                continue;
            }
            // A blocker resolved from inside the scope was seen there.
            if b.state == BlockerState::Resolved
                && b.resolved_by_session.is_some_and(|s| related.contains(&s))
            {
                continue;
            }
            let Some(at) = cleared_at(r, &b)? else {
                continue;
            };
            if fyi.since.as_ref().is_none_or(|s| at > *s) {
                fyi.cleared.push(FyiItem {
                    blocker: b,
                    object: o.clone(),
                    cleared_at: Some(at),
                });
            }
        }
    }
    fyi.cleared.sort_by_key(|i| i.blocker.id);
    fyi.open_agent.sort_by_key(|i| i.blocker.id);
    Ok(fyi)
}

/// One line: control characters become spaces and the line is cut at
/// [`MAX_LINE`] characters.
fn line(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= MAX_LINE {
        return clean;
    }
    let mut cut: String = clean.chars().take(MAX_LINE - 1).collect();
    cut.push('…');
    cut
}

/// `2026-11-14 09:14Z` from a stored timestamp.
fn minute(ts: &str) -> String {
    match (ts.get(..10), ts.get(11..16)) {
        (Some(d), Some(t)) => format!("{d} {t}Z"),
        _ => ts.to_owned(),
    }
}

/// `obj_4 file /w/a.txt`, plus the validation label for an object a hook
/// registered.
fn object_text(o: &ObjectRow) -> String {
    let mut s = format!(
        "{} {} {}",
        o.id,
        o.type_key,
        display_locator(&o.locator_key)
    );
    if o.needs_validation {
        s.push_str(" (");
        s.push_str(VALIDATION_LABEL);
        s.push(')');
    }
    s
}

/// What the blocker waits for: `path-absent /w/x` or `"text"`.
fn what(b: &BlockerRow) -> String {
    match (&b.condition, &b.text) {
        (Some(c), _) => format!("{c} {}", b.reference.as_deref().unwrap_or(""))
            .trim_end()
            .to_owned(),
        (None, Some(t)) => format!("\"{t}\""),
        (None, None) => String::new(),
    }
}

fn section(out: &mut Vec<String>, title: &str, items: &[FyiItem]) {
    if items.is_empty() {
        return;
    }
    out.push(format!("{title} ({}):", items.len()));
    for i in items.iter().take(MAX_ITEMS) {
        let when = match &i.cleared_at {
            Some(at) => format!(" · {} {}", i.blocker.state, minute(at)),
            None => String::new(),
        };
        out.push(line(&format!(
            "- {} on {}: {}{when}",
            i.blocker.id,
            object_text(&i.object),
            what(&i.blocker)
        )));
    }
    if items.len() > MAX_ITEMS {
        out.push(format!(
            "- … and {} more; run 'brot blocker list --mine'",
            items.len() - MAX_ITEMS
        ));
    }
}

impl SessionFyi {
    /// The context text, or `None` when there is nothing to say (an empty
    /// context prints nothing at all).
    #[must_use]
    pub fn render(&self) -> Option<String> {
        if self.cleared.is_empty() && self.open_agent.is_empty() {
            return None;
        }
        let mut out = vec![
            "brot: blockers on this session's related objects (details: brot blocker list --mine)"
                .to_owned(),
        ];
        section(
            &mut out,
            "Cleared since this session last saw them",
            &self.cleared,
        );
        section(&mut out, "Still-open agent blockers", &self.open_agent);
        Some(out.join("\n"))
    }
}
