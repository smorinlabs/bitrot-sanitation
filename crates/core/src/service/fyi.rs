//! The session-start and post-compaction contexts (FR-STAT-7, FR-OBJ-5c,
//! T4 `SL-04`; design §10.1 "Output", §7): what `brot hook` gives the
//! harness at session start and after context compaction.
//!
//! Both cover only the session's related objects (the D-21 walk), leaving
//! out `cleaned` and `gone` objects, and build text from stored rows only
//! (reads never evaluate, FR-OBJ-4; no background refresh on compaction,
//! NFR-2):
//!
//! - **Session start** ([`session_fyi`]): lists blockers that cleared since
//!   the session last saw them (`satisfied` or `resolved` outside the scope,
//!   later than `last_fyi_at`) and the still-open `agent` blockers.
//! - **Post-compaction** ([`post_compact_fyi`], P21): lists the session's
//!   outstanding tracked objects, blockers that cleared since the session
//!   last saw them, and all still-open blockers (`agent` first, then
//!   `checked`).
//!
//! An object a hook registered carries the [`VALIDATION_LABEL`]. Both texts
//! are bounded: at most [`MAX_LINES`] lines, at most [`MAX_ITEMS`] items per
//! list, each line at most [`MAX_LINE`] characters, control and bidi
//! characters replaced with spaces, so the whole text stays under
//! [`MAX_CHARS`] characters and [`MAX_BYTES`] bytes (fewer items are shown
//! when it would not). An item reads blocker, its condition or text, its
//! state, then the object, its locator and the validation label; a long line
//! shortens the locator in the middle and then the blocker's text, never the
//! label or state.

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
/// The most lines a rendered context may take (1 header + up to 24 section
/// lines).
pub const MAX_LINES: usize = 25;
/// Characters per line, after which a line is cut with `…`.
pub const MAX_LINE: usize = 200;
/// The most bytes the whole text may take: 4 KiB, well inside the
/// smallest harness limit design §10.3 notes (Codex's ~2,500-token cap on
/// `additionalContext`, so at most about 1 token per 1.6 bytes even for
/// text that tokenizes badly). Items past it are counted, not shown.
pub const MAX_BYTES: usize = 4096;
/// An upper bound on the whole text, in characters: [`MAX_LINES`] lines,
/// each at most [`MAX_LINE`] characters plus a newline.
pub const MAX_CHARS: usize = MAX_LINES * (MAX_LINE + 1);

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
    /// would check, other than `cloud-gone` (the refresh runs no check
    /// command): the background refresh has work only when non-zero.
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

/// What the post-compaction context covers for one session (P21, T4 `SL-04`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostCompactFyi {
    /// The lower bound used for "cleared since": the session's own
    /// `last_fyi_at`, else the latest one in its D-21 scope, else none.
    pub since: Option<String>,
    /// Outstanding related objects in the session's D-21 scope, by object ID.
    pub objects: Vec<ObjectRow>,
    /// Blockers that cleared after `since`, by blocker ID.
    pub cleared: Vec<FyiItem>,
    /// Still-open blockers (`agent` first, then `checked`, each by blocker ID).
    pub open_blockers: Vec<FyiItem>,
}

struct ScopeInputs {
    related: Vec<SessionId>,
    since: Option<String>,
    objects: Vec<ObjectRow>,
}

/// The D-21 scope's related sessions, "cleared since" timestamp, and
/// outstanding objects (sorted by ID).
fn scope_inputs(r: &dyn StoreRead, session: SessionId) -> Result<ScopeInputs, BrotError> {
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
    let mut objects: Vec<ObjectRow> = r
        .related_objects(session)?
        .into_iter()
        .filter(|o| o.status.is_outstanding())
        .collect();
    objects.sort_by_key(|o| o.id);
    Ok(ScopeInputs {
        related,
        since,
        objects,
    })
}

/// If `b` cleared after `since` (and was not resolved by a session inside
/// `related`), returns the timestamp when it cleared.
fn cleared_since(
    r: &dyn StoreRead,
    b: &BlockerRow,
    related: &[SessionId],
    since: Option<&str>,
) -> Result<Option<String>, BrotError> {
    // A blocker resolved from inside the scope was seen there.
    if b.state == BlockerState::Resolved
        && b.resolved_by_session.is_some_and(|s| related.contains(&s))
    {
        return Ok(None);
    }
    let Some(at) = cleared_at(r, b)? else {
        return Ok(None);
    };
    Ok(since.is_none_or(|s| at.as_str() > s).then_some(at))
}

/// The session-start context's content for `session` (FR-STAT-7).
///
/// # Errors
/// Storage failure.
pub fn session_fyi(r: &dyn StoreRead, session: SessionId) -> Result<SessionFyi, BrotError> {
    let ScopeInputs {
        related,
        since,
        objects,
    } = scope_inputs(r, session)?;
    let mut fyi = SessionFyi {
        // The refresh runs no check command (design §11), so a
        // `cloud-gone` blocker alone does not start one.
        checked: evaluation_candidates(r, &objects)?
            .iter()
            .filter(|b| b.condition != Some(crate::model::ConditionKind::CloudGone))
            .count(),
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
            if let Some(at) = cleared_since(r, &b, &related, fyi.since.as_deref())? {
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

/// The post-compaction context's content for `session` (P21, T4 `SL-04`).
///
/// Built from stored rows only (never evaluates and never starts a
/// background refresh, NFR-2).
///
/// # Errors
/// Storage failure.
pub fn post_compact_fyi(
    r: &dyn StoreRead,
    session: SessionId,
) -> Result<PostCompactFyi, BrotError> {
    let ScopeInputs {
        related,
        since,
        objects,
    } = scope_inputs(r, session)?;
    let mut fyi = PostCompactFyi {
        since,
        objects: objects.clone(),
        ..PostCompactFyi::default()
    };
    for o in &objects {
        for b in r.blockers(Some(o.id))? {
            if b.state == BlockerState::Open {
                fyi.open_blockers.push(FyiItem {
                    blocker: b,
                    object: o.clone(),
                    cleared_at: None,
                });
                continue;
            }
            if let Some(at) = cleared_since(r, &b, &related, fyi.since.as_deref())? {
                fyi.cleared.push(FyiItem {
                    blocker: b,
                    object: o.clone(),
                    cleared_at: Some(at),
                });
            }
        }
    }
    fyi.cleared.sort_by_key(|i| i.blocker.id);
    fyi.open_blockers
        .sort_by_key(|i| (i.blocker.kind != BlockerKind::Agent, i.blocker.id));
    Ok(fyi)
}

/// Whether `c` could break a line or reorder the text a reader sees: a
/// control character (a newline, a tab, ESC, a carriage return, …), the
/// Unicode line and paragraph separators, or a bidirectional control.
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

/// `text` with every [`unsafe_char`] replaced by a space, so one item
/// stays one line and no terminal or bidi sequence reaches the harness.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect()
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// `s` cut to `max` characters at its end, marked with `…`.
fn cut_end(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `s` shortened to `max` characters in the middle, keeping its start and
/// its end (a path's root and its last components), marked with `…`.
fn cut_middle(s: &str, max: usize) -> String {
    let n = width(s);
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

/// The fewest locator characters kept when a line must be shortened.
const MIN_LOCATOR: usize = 24;

/// One item line, at most [`MAX_LINE`] characters, in reading order:
/// what the blocker is and its state, then the object, then its locator,
/// then the validation label. The fixed parts (IDs, state, time, type,
/// label) are always kept. When the line is too long the locator is
/// shortened in the middle first (down to [`MIN_LOCATOR`]), then the
/// blocker's text or reference at its end.
fn item_line(i: &FyiItem) -> String {
    let state = match &i.cleared_at {
        Some(at) => format!("{} {}", i.blocker.state, minute(at)),
        None => i.blocker.state.to_string(),
    };
    let head = format!("- {} ", i.blocker.id);
    let object = format!(" · {} · on {} {} ", state, i.object.id, i.object.type_key);
    let label = if i.object.needs_validation {
        format!(" ({VALIDATION_LABEL})")
    } else {
        String::new()
    };
    // An agent blocker's text is cut inside its quotes.
    let quoted = i.blocker.condition.is_none() && i.blocker.text.is_some();
    let what = clean(&what(&i.blocker));
    let locator = clean(display_locator(&i.object.locator_key));
    let fixed = width(&head) + width(&object) + width(&label);
    let room = MAX_LINE.saturating_sub(fixed);
    let (what, locator) = if width(&what) + width(&locator) <= room {
        (what, locator)
    } else {
        let loc_room = room
            .saturating_sub(width(&what))
            .max(MIN_LOCATOR.min(width(&locator)));
        let locator = cut_middle(&locator, loc_room);
        let max = room.saturating_sub(width(&locator));
        let what = if quoted && width(&what) > max {
            let inner: String = what.chars().skip(1).take(width(&what) - 2).collect();
            format!("\"{}\"", cut_end(&inner, max.saturating_sub(2)))
        } else {
            cut_end(&what, max)
        };
        (what, locator)
    };
    clean(&format!("{head}{what}{object}{locator}{label}"))
}

/// `2026-11-14 09:14Z` from a stored timestamp.
fn minute(ts: &str) -> String {
    match (ts.get(..10), ts.get(11..16)) {
        (Some(d), Some(t)) => format!("{d} {t}Z"),
        _ => ts.to_owned(),
    }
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

/// One tracked-object line, at most [`MAX_LINE`] characters, in reading order:
/// object ID, type, status, then its locator, then the validation label. The
/// fixed parts (ID, type, status, label) are always kept when they fit; a long
/// locator is shortened in the middle.
fn object_line(o: &ObjectRow) -> String {
    let head = format!("- {} {} · {} · ", o.id, clean(&o.type_key), o.status);
    let label = if o.needs_validation {
        format!(" ({VALIDATION_LABEL})")
    } else {
        String::new()
    };
    let locator = clean(display_locator(&o.locator_key));
    let fixed = width(&head) + width(&label);
    let line = if fixed < MAX_LINE {
        let locator = cut_middle(&locator, MAX_LINE - fixed);
        format!("{head}{locator}{label}")
    } else {
        cut_end(&format!("{head}{locator}{label}"), MAX_LINE)
    };
    clean(&line)
}

fn objects_section(out: &mut Vec<String>, items: &[ObjectRow], shown: usize) {
    if items.is_empty() {
        return;
    }
    out.push(format!("Tracked objects ({}):", items.len()));
    for o in items.iter().take(shown) {
        out.push(object_line(o));
    }
    if items.len() > shown {
        out.push(format!(
            "- … and {} more; run 'brot object list'",
            items.len() - shown
        ));
    }
}

fn section(out: &mut Vec<String>, title: &str, items: &[FyiItem], shown: usize) {
    if items.is_empty() {
        return;
    }
    out.push(format!("{title} ({}):", items.len()));
    for i in items.iter().take(shown) {
        out.push(item_line(i));
    }
    if items.len() > shown {
        out.push(format!(
            "- … and {} more; run 'brot blocker list --mine'",
            items.len() - shown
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
        // Fewer items per list until the text fits [`MAX_BYTES`]; with no
        // item shown, it is three short lines of counts.
        let mut shown = MAX_ITEMS;
        loop {
            let text = self.render_with(shown);
            if text.len() <= MAX_BYTES || shown == 0 {
                return Some(text);
            }
            shown -= 1;
        }
    }

    fn render_with(&self, shown: usize) -> String {
        let mut out = vec![
            "brot: blockers on this session's related objects (details: brot blocker list --mine)"
                .to_owned(),
        ];
        section(
            &mut out,
            "Cleared since this session last saw them",
            &self.cleared,
            shown,
        );
        section(
            &mut out,
            "Still-open agent blockers",
            &self.open_agent,
            shown,
        );
        out.join("\n")
    }
}

impl PostCompactFyi {
    /// The post-compaction context text, or `None` when there is nothing to
    /// say (no outstanding related objects and no blockers to report).
    #[must_use]
    pub fn render(&self) -> Option<String> {
        if self.objects.is_empty() && self.cleared.is_empty() && self.open_blockers.is_empty() {
            return None;
        }
        // Fewer items per list until the text fits both [`MAX_LINES`] and
        // [`MAX_BYTES`]; with no item shown, it is at most seven short lines
        // of counts.
        let mut shown = MAX_ITEMS;
        loop {
            let lines = self.render_lines(shown);
            let text = lines.join("\n");
            if (lines.len() <= MAX_LINES && text.len() <= MAX_BYTES) || shown == 0 {
                return Some(text);
            }
            shown -= 1;
        }
    }

    fn render_lines(&self, shown: usize) -> Vec<String> {
        let mut out = vec![
            "brot: tracked objects and blockers after compaction (details: brot object list; brot blocker list --mine)"
                .to_owned(),
        ];
        objects_section(&mut out, &self.objects, shown);
        section(
            &mut out,
            "Cleared since this session last saw them",
            &self.cleared,
            shown,
        );
        section(&mut out, "Open blockers", &self.open_blockers, shown);
        out
    }
}
