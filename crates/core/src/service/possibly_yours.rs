//! What a session may have created without `brot` seeing it (P54, FR-STAT-3).
//!
//! A hook sees the command an agent ran, not what a script did inside it.
//! This compares when each unregistered worktree and local branch was created
//! with the periods in which the session's commands ran. A match is a
//! question for the agent: nothing is registered, and every session whose
//! command was running is asked.
//!
//! Creation times come from Git's own files, so `git` runs only for a match.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;

use super::Services;
use super::doctor_core::register_command;
use crate::error::BrotError;
use crate::model::{HookEventRow, HookOutcome, SessionId, format_ts};
use crate::ports::{FileKind, FsPort};
use crate::store;
use crate::types::{Locator, RawLocator};

/// How long a command with no recorded end counts as running. A command that
/// was denied or killed has none either.
const UNFINISHED: SignedDuration = SignedDuration::from_hours(1);

/// An unregistered worktree or local branch that the session may have made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PossiblyYours {
    /// The type.
    #[serde(rename = "type")]
    pub type_key: &'static str,
    /// The locator, as `object register` shows it.
    pub locator: String,
    /// When it was created.
    pub created_at: String,
    /// The command that registers it.
    pub register: String,
}

/// The result of one search.
#[derive(Debug, Default)]
pub(super) struct Search {
    /// The matches, by type and locator.
    pub items: Vec<PossiblyYours>,
    /// What could not be checked.
    pub problems: Vec<String>,
}

/// A span of time, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    from: Timestamp,
    to: Timestamp,
}

impl Span {
    const fn at(t: Timestamp) -> Self {
        Self { from: t, to: t }
    }

    fn meets(self, periods: &[Self]) -> bool {
        periods
            .iter()
            .any(|p| p.from <= self.to && self.from <= p.to)
    }
}

/// When the commands of one session ran, from its events in order of time.
/// Calls that overlap are one period. Each end closes one start, so an end
/// without a start is not used. While a start has no end, its command may
/// still be running: the period stays open until the next event that ends
/// the agent's turn or session, for at most [`UNFINISHED`].
fn command_periods<'a>(
    events: impl Iterator<Item = (&'a str, Timestamp)>,
    now: Timestamp,
) -> Vec<Span> {
    /// The open period: its first start, its last start, its last end, and
    /// how many starts have no end yet.
    struct Open {
        from: Timestamp,
        started: Timestamp,
        ended: Option<Timestamp>,
        running: usize,
    }
    let close = |o: &Open, next: Timestamp| Span {
        from: o.from,
        to: match o.ended {
            // Stored times are cut to a millisecond.
            Some(end) if o.running == 0 => end
                .checked_add(SignedDuration::from_millis(1))
                .unwrap_or(end),
            _ => next.min(o.started.checked_add(UNFINISHED).unwrap_or(next)),
        },
    };
    let mut out = Vec::new();
    let mut open: Option<Open> = None;
    for (event, at) in events {
        match event {
            "pre-tool" => match &mut open {
                Some(o) if o.running > 0 && at.duration_since(o.started) <= UNFINISHED => {
                    o.started = at;
                    o.running += 1;
                }
                _ => {
                    out.extend(open.as_ref().map(|o| close(o, at)));
                    open = Some(Open {
                        from: at,
                        started: at,
                        ended: None,
                        running: 1,
                    });
                }
            },
            "post-tool-use" | "post-tool-use-failure" | "tool-after" => {
                if let Some(o) = open.as_mut().filter(|o| o.running > 0) {
                    o.ended = Some(at);
                    o.running -= 1;
                }
            }
            // These can arrive while a command runs; a subagent's end is
            // stored for its parent.
            "subagent-start" | "subagent-stop" | "post-compact" => {}
            _ => out.extend(open.take().map(|o| close(&o, at))),
        }
    }
    out.extend(open.map(|o| close(&o, now)));
    out
}

/// The time of the first reflog entry when that entry is a creation: the
/// whole second that Git stored.
fn reflog_creation(line: &[u8]) -> Option<Span> {
    // `<old> <new> <name> <<email>> <seconds> <zone>`, a tab, the message.
    let head = line.split(|&b| b == b'\t').next()?;
    let old = head.split(|&b| b == b' ').next()?;
    if old.len() < 40 || old.iter().any(|&b| b != b'0') {
        return None;
    }
    let close = head.iter().rposition(|&b| b == b'>')?;
    let time = std::str::from_utf8(&head[close + 1..]).ok()?;
    let secs: i64 = time.split_whitespace().next()?.parse().ok()?;
    let from = Timestamp::from_second(secs).ok()?;
    let to = from
        .checked_add(SignedDuration::from_nanos(999_999_999))
        .ok()?;
    Some(Span { from, to })
}

/// When a local branch was created, from its reflog file: the file's own
/// creation time when it agrees with the first entry, or else that entry.
fn branch_created(birth: Option<Timestamp>, first_line: &[u8]) -> Option<Span> {
    let entry = reflog_creation(first_line)?;
    Some(match birth {
        Some(t) if entry.from <= t && t <= entry.to => Span::at(t),
        _ => entry,
    })
}

/// When a linked worktree was created: when its folder in the repository was,
/// or else the first entry of its `HEAD` reflog.
fn worktree_created(fs: &dyn FsPort, admin: &Path) -> io::Result<Option<Span>> {
    if let Some(t) = fs.created(admin)? {
        return Ok(Some(Span::at(t)));
    }
    Ok(fs
        .first_line(&admin.join("logs/HEAD"))?
        .and_then(|l| reflog_creation(&l)))
}

/// The linked worktree behind the folder `admin`, when it was created in one
/// of `periods` and still exists.
fn worktree_in(
    fs: &dyn FsPort,
    admin: &Path,
    periods: &[Span],
) -> io::Result<Option<(PathBuf, Timestamp)>> {
    if fs.lstat(admin)? != Some(FileKind::Dir) {
        return Ok(None);
    }
    let Some(made) = worktree_created(fs, admin)?.filter(|s| s.meets(periods)) else {
        return Ok(None);
    };
    // `<worktree>/.git`, which Git can also store relative to `admin`.
    let Some(link) = fs.first_line(&admin.join("gitdir"))? else {
        return Ok(None);
    };
    let link = admin.join(String::from_utf8(link).map_err(io::Error::other)?);
    if fs.lstat(&link)?.is_none() {
        return Ok(None);
    }
    Ok(link.parent().map(|root| (root.to_path_buf(), made.from)))
}

/// The linked worktrees of `repo` created in one of `periods`. One that
/// cannot be read goes to `problems`.
fn worktrees(
    fs: &dyn FsPort,
    repo: &Path,
    periods: &[Span],
    problems: &mut Vec<String>,
) -> io::Result<Vec<(PathBuf, Timestamp)>> {
    let dir = repo.join("worktrees");
    let mut out = Vec::new();
    if fs.lstat(&dir)?.is_none() {
        return Ok(out);
    }
    for (name, _) in fs.dir_entries(&dir)? {
        let admin = dir.join(name);
        match worktree_in(fs, &admin, periods) {
            Ok(found) => out.extend(found),
            Err(e) => problems.push(format!("{}: {e}", admin.display())),
        }
    }
    Ok(out)
}

/// The local branches of `repo` created in one of `periods`, by full ref.
/// What cannot be read goes to `problems`.
fn branches(
    fs: &dyn FsPort,
    repo: &Path,
    periods: &[Span],
    problems: &mut Vec<String>,
) -> io::Result<BTreeMap<String, Timestamp>> {
    if fs.lstat(&repo.join("reftable"))?.is_some() {
        return Err(io::Error::other(
            "creation times cannot be read from the reftable format",
        ));
    }
    let logs = repo.join("logs");
    let mut out = BTreeMap::new();
    let mut dirs = vec!["refs/heads".to_owned()];
    while let Some(dir) = dirs.pop() {
        let path = logs.join(&dir);
        let entries = match fs.lstat(&path) {
            Ok(Some(FileKind::Dir)) => fs.dir_entries(&path),
            Ok(_) => continue,
            Err(e) => Err(e),
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(e) => {
                problems.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        for (name, _) in entries {
            let file = path.join(&name);
            let Some(name) = name.to_str() else {
                problems.push(format!("{}: the name is not UTF-8", file.display()));
                continue;
            };
            let reference = format!("{dir}/{name}");
            let made = match fs.lstat(&file) {
                Ok(Some(FileKind::Dir)) => {
                    dirs.push(reference);
                    continue;
                }
                Ok(Some(FileKind::File)) => fs.first_line(&file).and_then(|line| {
                    Ok(branch_created(
                        fs.created(&file)?,
                        &line.unwrap_or_default(),
                    ))
                }),
                Ok(_) => continue,
                Err(e) => Err(e),
            };
            match made {
                Ok(made) => {
                    if let Some(made) = made.filter(|s| s.meets(periods)) {
                        out.insert(reference, made.from);
                    }
                }
                Err(e) => problems.push(format!("{}: {e}", file.display())),
            }
        }
    }
    Ok(out)
}

impl Services<'_> {
    /// The unregistered worktrees and local branches that were created while
    /// a command of `session`, or of a session it continued as or spawned,
    /// was running. Reads only, and only this machine.
    ///
    /// Every repository that holds an object `brot` knows is searched, and
    /// the one at `cwd`, until `deadline`.
    ///
    /// # Errors
    /// Storage failure. What else cannot be read is in [`Search::problems`].
    pub(super) fn possibly_yours(
        &self,
        session: SessionId,
        cwd: Option<&Path>,
        deadline: Option<Instant>,
    ) -> Result<Search, BrotError> {
        let (events, known) = store::read(self.store, |r| {
            Ok((r.related_hook_events(session)?, r.objects(None)?))
        })?;
        let periods = session_periods(&events, self.clock.now());
        let mut search = Search::default();
        if periods.is_empty() {
            return Ok(search);
        }

        let here = cwd
            .and_then(|c| self.ports.git.common_dir(c).ok())
            .and_then(|c| self.ports.fs.realpath(&c).ok());
        let mut repos: BTreeSet<PathBuf> = known
            .iter()
            .filter(|o| matches!(o.type_key.as_str(), "worktree" | "branch"))
            .filter_map(|o| {
                Locator::from_stored(
                    if o.type_key == "branch" {
                        "branch"
                    } else {
                        "worktree"
                    },
                    o.subtype.clone(),
                    &o.locator_key,
                    &o.locator_json,
                )
                .ok()
            })
            .filter_map(|l| l.fields.get("repo").map(PathBuf::from))
            .collect();
        repos.extend(here);

        let mut found = Vec::new();
        let total = repos.len();
        for (done, repo) in repos.iter().enumerate() {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                search.problems.push(format!(
                    "the time limit was reached after {done} of {total} repositories"
                ));
                break;
            }
            self.search_repo(repo, &periods, &mut found, &mut search.problems);
        }
        found.sort_by(|(a, _), (b, _)| (a.type_key, &a.key).cmp(&(b.type_key, &b.key)));
        search.items = store::read(self.store, |r| {
            let mut out = Vec::new();
            for (loc, made) in &found {
                if r.object_by_locator(loc.type_key, &loc.key)?.is_none() {
                    out.push(PossiblyYours {
                        type_key: loc.type_key,
                        locator: loc.display().to_owned(),
                        created_at: format_ts(*made),
                        register: register_command(loc),
                    });
                }
            }
            Ok(out)
        })?;
        Ok(search)
    }

    fn search_repo(
        &self,
        repo: &Path,
        periods: &[Span],
        found: &mut Vec<(Locator, Timestamp)>,
        problems: &mut Vec<String>,
    ) {
        let fs = self.ports.fs;
        let failed =
            |what: &str, e: &dyn std::fmt::Display| format!("{what} of {}: {e}", repo.display());
        match worktrees(fs, repo, periods, problems) {
            Ok(made) => {
                for (root, at) in made {
                    let raw = RawLocator::new(root.display().to_string(), root.clone());
                    match self
                        .types
                        .get("worktree")
                        .and_then(|t| t.canonicalize(&raw, &self.ports))
                    {
                        // A copied repository still names the worktrees of
                        // the one it was copied from.
                        Ok(loc) if loc.fields.get("repo").map(Path::new) == Some(repo) => {
                            found.push((loc, at));
                        }
                        Ok(_) => {}
                        Err(e) => problems.push(failed("a worktree", &e.message)),
                    }
                }
            }
            Err(e) => problems.push(failed("the worktrees", &e)),
        }
        match branches(fs, repo, periods, problems) {
            Ok(made) if made.is_empty() => {}
            Ok(made) => match self.local_branches(repo) {
                Ok(listed) => {
                    for item in listed {
                        match item {
                            Ok(loc) => {
                                if let Some(at) = loc.fields.get("ref").and_then(|r| made.get(r)) {
                                    found.push((loc, *at));
                                }
                            }
                            Err(e) => problems.push(failed("the branches", &e.message)),
                        }
                    }
                }
                Err(e) => problems.push(failed("the branches", &e.message)),
            },
            Err(e) => problems.push(failed("the branches", &e)),
        }
    }

    /// The branches `doctor --discover` would list for `repo`.
    fn local_branches(&self, repo: &Path) -> Result<Vec<Result<Locator, BrotError>>, BrotError> {
        let near = Locator {
            type_key: "branch",
            subtype: None,
            key: String::new(),
            fields: BTreeMap::from([("repo".to_owned(), repo.display().to_string())]),
        };
        Ok(self.types.get("branch")?.discover(&[near], &self.ports))
    }
}

/// The periods of every session in `events`.
fn session_periods(events: &[HookEventRow], now: Timestamp) -> Vec<Span> {
    let mut by: BTreeMap<SessionId, Vec<(&str, Timestamp)>> = BTreeMap::new();
    for e in events.iter().filter(|e| e.outcome != HookOutcome::Error) {
        if let (Some(s), Ok(at)) = (e.session_id, e.received_at.parse()) {
            by.entry(s).or_default().push((&e.event, at));
        }
    }
    by.into_values()
        .flat_map(|mut ev| {
            ev.sort_by_key(|(_, at)| *at);
            command_periods(ev.into_iter(), now)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: i64) -> Timestamp {
        Timestamp::from_millisecond(1_800_000_000_000 + ms).unwrap()
    }

    /// Periods as milliseconds.
    fn periods(events: &[(&str, i64)], now: i64) -> Vec<(i64, i64)> {
        command_periods(events.iter().map(|(e, at)| (*e, t(*at))), t(now))
            .into_iter()
            .map(|s| {
                let ms = |x: Timestamp| x.as_millisecond() - 1_800_000_000_000;
                (ms(s.from), ms(s.to))
            })
            .collect()
    }

    const PRE: &str = "pre-tool";
    const POST: &str = "post-tool-use";

    #[test]
    fn a_command_runs_from_its_start_to_its_end() {
        assert_eq!(
            periods(
                &[
                    ("session-start", 0),
                    (PRE, 10),
                    (POST, 20),
                    (PRE, 30),
                    ("post-tool-use-failure", 40),
                    (PRE, 50),
                    ("tool-after", 60)
                ],
                99
            ),
            [(10, 21), (30, 41), (50, 61)]
        );
    }

    #[test]
    fn overlapping_calls_are_one_period_and_a_stray_end_is_not_used() {
        assert_eq!(
            periods(&[(PRE, 10), (PRE, 12), (POST, 20), (POST, 30)], 99),
            [(10, 31)]
        );
        assert_eq!(
            periods(&[(POST, 5), (PRE, 10), (POST, 20), (POST, 90)], 99),
            [(10, 21)]
        );
    }

    #[test]
    fn a_start_without_an_end_stops_at_the_next_event_or_after_an_hour() {
        assert_eq!(periods(&[(PRE, 10), ("stop", 70)], 99), [(10, 70)]);
        assert_eq!(periods(&[(PRE, 10)], 99), [(10, 99)], "still running");
        let hour = 3_600_000;
        assert_eq!(periods(&[(PRE, 10)], 5 * hour), [(10, 10 + hour)]);
        // A denied command, then another one much later.
        assert_eq!(
            periods(
                &[(PRE, 10), (PRE, 3 * hour), (POST, 3 * hour + 5)],
                5 * hour
            ),
            [(10, 10 + hour), (3 * hour, 3 * hour + 6)]
        );
    }

    #[test]
    fn a_subagent_or_a_compaction_does_not_end_a_command() {
        assert_eq!(
            periods(
                &[
                    (PRE, 10),
                    ("subagent-start", 12),
                    ("subagent-stop", 15),
                    ("post-compact", 17),
                    (POST, 20)
                ],
                99
            ),
            [(10, 21)]
        );
    }

    #[test]
    fn a_long_call_keeps_its_period_open_past_shorter_ones() {
        // A starts, B starts and ends, C starts and ends, A ends.
        let mut ev = vec![
            (PRE, 10),
            (PRE, 11),
            (POST, 12),
            (PRE, 20),
            (POST, 21),
            (POST, 50),
        ];
        assert_eq!(periods(&ev, 99), [(10, 51)]);
        // Without A's end it may still be running.
        ev.pop();
        assert_eq!(periods(&ev, 99), [(10, 99)]);
        ev.push(("stop", 60));
        assert_eq!(periods(&ev, 99), [(10, 60)]);
    }

    const OID: &str = "1111111111111111111111111111111111111111";

    fn entry(old: &str, secs: i64) -> Vec<u8> {
        format!("{old} {OID} A B <a@b.c> {secs} +0100\tbranch: Created from main").into_bytes()
    }

    #[test]
    fn a_whole_second_matches_any_part_of_it() {
        let zero = "0".repeat(40);
        let second = branch_created(None, &entry(&zero, 1_800_000_000)).unwrap();
        let period = |from, to| {
            [Span {
                from: t(from),
                to: t(to),
            }]
        };
        assert!(second.meets(&period(600, 756)));
        assert!(second.meets(&period(-500, 0)));
        assert!(second.meets(&period(999, 1500)));
        assert!(!second.meets(&period(1000, 1500)));
        assert!(!second.meets(&period(-500, -1)));
    }

    #[test]
    fn the_file_time_is_used_only_when_it_agrees_with_the_first_entry() {
        let zero = "0".repeat(40);
        let line = entry(&zero, 1_800_000_000);
        assert_eq!(branch_created(Some(t(671)), &line), Some(Span::at(t(671))));
        // A copied repository: the files are newer than the branches.
        let copied = branch_created(Some(t(60_000)), &line).unwrap();
        assert_eq!(copied.from, t(0));
        assert!(!copied.meets(&[Span::at(t(60_000))]));
    }

    #[test]
    fn without_a_creation_entry_there_is_no_time() {
        for line in [
            entry(OID, 1_800_000_000),
            Vec::new(),
            b"garbage".to_vec(),
            b"0000 x".to_vec(),
            format!("{zero} {OID} A B <a@b.c>", zero = "0".repeat(40)).into_bytes(),
        ] {
            assert_eq!(branch_created(Some(t(0)), &line), None, "{line:?}");
        }
        // A name need not be UTF-8.
        let mut latin = format!("{} {OID} Ren", "0".repeat(40)).into_bytes();
        latin.extend(b"\xe9 <a@b.c> 1800000000 +0000\tbranch: x");
        assert_eq!(branch_created(None, &latin).unwrap().from, t(0));
        // SHA-256 repositories have longer IDs.
        assert!(branch_created(None, &entry(&"0".repeat(64), 1_800_000_000)).is_some());
    }
}
