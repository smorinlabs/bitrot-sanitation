//! The `git` rules (FR-OBJ-9): `git worktree add`, `git branch <new>`,
//! `git checkout -b`, `git switch -c`.
//!
//! Every option is matched against an allow-list. An option the rule does
//! not know might take a value or change the meaning, so it registers
//! nothing. `-B`, `-C` and `-f` may reset an existing branch rather than
//! create one, so they register no branch.

use std::path::{Path, PathBuf};

use super::{Candidate, Rule};
use crate::types::RawLocator;

/// Global options that take the next word as their value and change
/// nothing a rule reads.
const GLOBAL_WITH_VALUE: &[&str] = &["-c", "--config-env"];

/// Global options that take no value and change nothing a rule reads.
const GLOBAL_FLAGS: &[&str] = &[
    "--no-pager",
    "-p",
    "--paginate",
    "-P",
    "--no-replace-objects",
    "--no-lazy-fetch",
    "--no-optional-locks",
    "--no-advice",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
];

/// Candidates from `git <args>`, run in `cwd`.
pub(super) fn recognize(
    args: &[Option<String>],
    cwd: Option<&Path>,
    enable_push_remote: bool,
    enable_clone: bool,
) -> Vec<Candidate> {
    let mut dir = cwd.map(Path::to_path_buf);
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            return Vec::new();
        };
        if a == "-C" {
            let Some(p) = args.get(i + 1).and_then(Option::as_deref) else {
                return Vec::new();
            };
            // `git -C ''` is a no-op.
            if !p.is_empty() {
                dir = under(dir.as_deref(), p);
            }
            i += 2;
        } else if GLOBAL_WITH_VALUE.contains(&a) {
            if args.get(i + 1).and_then(Option::as_deref).is_none() {
                return Vec::new();
            }
            i += 2;
        } else if GLOBAL_FLAGS.contains(&a)
            || a.starts_with("--config-env=")
            || a.starts_with("--exec-path=")
        {
            i += 1;
        } else if a.starts_with('-') {
            // --git-dir, --work-tree, --namespace, --bare, --super-prefix
            // move the repository; anything else is unknown.
            return Vec::new();
        } else {
            break;
        }
    }
    let rest = args.get(i + 1..).unwrap_or_default();
    match args.get(i).and_then(Option::as_deref) {
        Some("worktree") if rest.first().and_then(Option::as_deref) == Some("add") => {
            worktree_add(&rest[1..], dir.as_deref())
        }
        Some(sub) => {
            let Some(static_rest): Option<Vec<String>> = rest.iter().cloned().collect() else {
                return Vec::new();
            };
            match sub {
                "branch" => branch(&static_rest, dir.as_deref()),
                "checkout" => checkout(&static_rest, dir.as_deref()),
                "switch" => switch(&static_rest, dir.as_deref()),
                "push" if enable_push_remote => push_remote(&static_rest, dir.as_deref()),
                "clone" if enable_clone => clone_dir(&static_rest, dir.as_deref()),
                _ => Vec::new(),
            }
        }
        None => Vec::new(),
    }
}

/// `p` as an absolute path: itself, or joined to `dir` (`None` when the
/// directory is unknown). Joined as is: git resolves it physically.
fn under(dir: Option<&Path>, p: &str) -> Option<PathBuf> {
    let p = Path::new(p);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        dir.map(|d| d.join(p))
    }
}

/// git reads a new branch's name as a short name, even one that starts
/// with `refs/` (`git checkout -b refs/heads/main` makes
/// `refs/heads/refs/heads/main`), so the candidate is always the full ref
/// under `refs/heads/` (R1).
fn full_ref(name: &str) -> String {
    format!("refs/heads/{name}")
}

fn branch_candidate(name: &str, dir: Option<&Path>, rule: Rule) -> Option<Candidate> {
    if name.is_empty() {
        return None;
    }
    Some(Candidate {
        type_key: "branch",
        raw: RawLocator::with_cwd(full_ref(name), Some(dir?.to_path_buf())),
        rule,
        custom: None,
        exit_proved: false,
    })
}

/// The value of a short option `-x` given as `-x <v>` or `-x<v>`, and how
/// many words it used.
fn short_value<'a>(args: &'a [String], i: usize, flag: &str) -> Option<(&'a str, usize)> {
    let a = args.get(i)?;
    if a == flag {
        args.get(i + 1).map(|v| (v.as_str(), 2))
    } else {
        a.strip_prefix(flag).map(|v| (v, 1))
    }
}

/// Parse a clustered short flag word like `-qb`, `-fb`, `-dq`, `-bname` where
/// every character before `value_flag` (or `ignore_value_flag`) must be in
/// `allowed_bool_flags`.
enum ShortCluster<'a> {
    BoolOnly,
    Value(&'a str, usize),
    IgnoredValue(usize),
}

fn parse_short_cluster<'a>(
    args: &'a [Option<String>],
    i: usize,
    allowed_bool_flags: &[char],
    value_flag: Option<char>,
    ignore_value_flag: Option<char>,
) -> Option<ShortCluster<'a>> {
    let a = args.get(i)?.as_deref()?;
    if !a.starts_with('-') || a.starts_with("--") || a.len() < 2 {
        return None;
    }
    let rest = &a[1..];
    for (byte_idx, ch) in rest.char_indices() {
        if Some(ch) == value_flag {
            let tail = &rest[byte_idx + ch.len_utf8()..];
            return if tail.is_empty() {
                args.get(i + 1)
                    .and_then(Option::as_deref)
                    .map(|v| ShortCluster::Value(v, 2))
            } else {
                Some(ShortCluster::Value(tail, 1))
            };
        }
        if Some(ch) == ignore_value_flag {
            let tail = &rest[byte_idx + ch.len_utf8()..];
            return if tail.is_empty() {
                // Consume the next argument even if unresolvable, as long as it exists.
                args.get(i + 1).map(|_| ShortCluster::IgnoredValue(2))
            } else {
                Some(ShortCluster::IgnoredValue(1))
            };
        }
        if !allowed_bool_flags.contains(&ch) {
            return None;
        }
    }
    Some(ShortCluster::BoolOnly)
}

fn worktree_add(args: &[Option<String>], dir: Option<&Path>) -> Vec<Candidate> {
    const FLAGS: &[&str] = &[
        "-f",
        "--force",
        "-d",
        "--detach",
        "--checkout",
        "--no-checkout",
        "--lock",
        "-q",
        "--quiet",
        "--track",
        "--no-track",
        "--guess-remote",
        "--no-guess-remote",
        "--relative-paths",
        "--no-relative-paths",
    ];
    let mut new_branch: Option<&str> = None;
    let mut saw_detach = false;
    let mut saw_force_branch = false;
    // Track positional count and only require the first positional (`<path>`)
    // to be statically known; an unresolvable trailing `<commit-ish>` (such as
    // `git worktree add --detach /tmp/wt "$BASE"`) does not affect `<path>`.
    let mut pos_count = 0usize;
    let mut path_arg: Option<&str> = None;
    let mut i = 0;
    let mut options = true;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            if options && pos_count == 0 {
                // Could be a dynamic flag or dynamic path: do not guess.
                return Vec::new();
            }
            // Trailing `<commit-ish>` after a literal `<path>` is unused.
            pos_count += 1;
            i += 1;
            continue;
        };
        if !options || a == "-" || !a.starts_with('-') {
            if pos_count == 0 {
                path_arg = Some(a);
            }
            pos_count += 1;
            i += 1;
        } else if a == "--" {
            options = false;
            i += 1;
        } else if a == "--reason" {
            if args.get(i + 1).is_none() {
                return Vec::new();
            }
            i += 2;
        } else if FLAGS.contains(&a) || a.starts_with("--reason=") {
            if matches!(a, "-d" | "--detach") {
                saw_detach = true;
            }
            i += 1;
        } else if let Some(cluster) =
            parse_short_cluster(args, i, &['f', 'd', 'q'], Some('b'), Some('B'))
        {
            // Inspect only short option characters before any `-b`/`-B` value payload
            // so `-bdev` does not mistake `'d'` inside the branch name for `-d`.
            let flags_prefix = a[1..].split(['b', 'B']).next().unwrap_or("");
            if flags_prefix.contains('d') {
                saw_detach = true;
            }
            match cluster {
                ShortCluster::BoolOnly => i += 1,
                ShortCluster::Value(v, used) => {
                    if new_branch.replace(v).is_some() {
                        return Vec::new();
                    }
                    i += used;
                }
                ShortCluster::IgnoredValue(used) => {
                    // `-B` may reset an existing branch: not provably new.
                    saw_force_branch = true;
                    i += used;
                }
            }
        } else {
            // --orphan and anything unknown.
            return Vec::new();
        }
    }
    // Git rejects mutually exclusive `-b`, `-B`, and `-d`/`--detach`.
    if (new_branch.is_some() && (saw_detach || saw_force_branch))
        || (saw_detach && saw_force_branch)
    {
        return Vec::new();
    }
    let Some(path) = path_arg else {
        return Vec::new();
    };
    if pos_count > 2 || path.is_empty() {
        return Vec::new();
    }
    let Some(abs) = under(dir, path) else {
        return Vec::new();
    };
    let mut out = vec![Candidate {
        type_key: "worktree",
        raw: RawLocator::with_cwd(path, dir.map(Path::to_path_buf)),
        rule: Rule::GitWorktreeAdd,
        custom: None,
        exit_proved: false,
    }];
    if let Some(name) = new_branch.filter(|n| !n.is_empty()) {
        // The new worktree shares its repository's refs, so it names the
        // repository even when the starting directory is unknown.
        let mut raw = RawLocator::with_cwd(full_ref(name), dir.map(Path::to_path_buf));
        raw.repo = Some(abs);
        out.push(Candidate {
            type_key: "branch",
            raw,
            rule: Rule::GitWorktreeAddBranch,
            custom: None,
            exit_proved: false,
        });
    }
    out
}

fn is_track(a: &str) -> bool {
    matches!(a, "-t" | "--track" | "--no-track") || a.starts_with("--track=")
}

fn branch(args: &[String], dir: Option<&Path>) -> Vec<Candidate> {
    const FLAGS: &[&str] = &["-q", "--quiet", "--create-reflog"];
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    for a in args {
        let a = a.as_str();
        if !options || !a.starts_with('-') {
            positional.push(a);
        } else if a == "--" {
            options = false;
        } else if !(FLAGS.contains(&a) || is_track(a)) {
            // -d, -m, -c, -f, --list, -a, --show-current, … create nothing
            // or may reset an existing branch.
            return Vec::new();
        }
    }
    match positional.as_slice() {
        [name] | [name, _] => branch_candidate(name, dir, Rule::GitBranch)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Parse `checkout` / `switch` arguments: the one new branch named by
/// `short` or `long`, at most one start point, and only `flags` otherwise.
fn create_and_switch<'a>(
    args: &'a [String],
    short: &str,
    long: Option<&str>,
    flags: &[&str],
) -> Option<&'a str> {
    let short_char = short.strip_prefix('-')?.chars().next()?;
    let short_bools: Vec<char> = flags
        .iter()
        .filter_map(|f| {
            let r = f.strip_prefix('-')?;
            if r.starts_with('-') || r.chars().count() != 1 {
                None
            } else {
                r.chars().next()
            }
        })
        .chain(std::iter::once('t'))
        .collect();
    let mut name = None;
    let mut positional = 0;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let a = a.as_str();
        if !a.starts_with('-') || a == "-" {
            positional += 1;
            i += 1;
            continue;
        }
        let value = if a.starts_with(short) {
            short_value(args, i, short)
        } else if let Some(long) = long.filter(|l| a == *l) {
            args.get(i + 1)
                .filter(|_| a == long)
                .map(|v| (v.as_str(), 2))
        } else if let Some(v) = long.and_then(|l| a.strip_prefix(l)?.strip_prefix('=')) {
            Some((v, 1))
        } else if flags.contains(&a) || is_track(a) || a.starts_with("--conflict=") {
            i += 1;
            continue;
        } else if !a.starts_with("--") && a.len() > 2 {
            // Clustered short flags like `-qb <branch>`, `-fb <branch>`, `-qc <branch>`.
            let rest = &a[1..];
            let mut found: Option<(&'a str, usize)> = None;
            let mut ok = true;
            for (byte_idx, ch) in rest.char_indices() {
                if ch == short_char {
                    let tail = &rest[byte_idx + ch.len_utf8()..];
                    found = if tail.is_empty() {
                        args.get(i + 1).map(|v| (v.as_str(), 2))
                    } else {
                        Some((tail, 1))
                    };
                    if found.is_none() {
                        ok = false;
                    }
                    break;
                }
                if !short_bools.contains(&ch) {
                    ok = false;
                    break;
                }
            }
            if !ok {
                return None;
            }
            match found {
                Some(pair) => Some(pair),
                None => {
                    i += 1;
                    continue;
                }
            }
        } else {
            // -B, -C, --orphan, --detach, `--` (paths), anything unknown.
            return None;
        };
        let (v, used) = value?;
        if name.replace(v).is_some() {
            return None;
        }
        i += used;
    }
    if positional > 1 { None } else { name }
}

const SWITCHING_FLAGS: &[&str] = &[
    "-q",
    "--quiet",
    "-f",
    "--force",
    "-m",
    "--merge",
    "--progress",
    "--no-progress",
    "--guess",
    "--no-guess",
    "--recurse-submodules",
    "--no-recurse-submodules",
    "--ignore-other-worktrees",
];

fn checkout(args: &[String], dir: Option<&Path>) -> Vec<Candidate> {
    let mut flags = SWITCHING_FLAGS.to_vec();
    flags.extend(["-l", "--overwrite-ignore", "--no-overwrite-ignore"]);
    create_and_switch(args, "-b", None, &flags)
        .and_then(|n| branch_candidate(n, dir, Rule::GitCheckoutB))
        .into_iter()
        .collect()
}

fn switch(args: &[String], dir: Option<&Path>) -> Vec<Candidate> {
    let mut flags = SWITCHING_FLAGS.to_vec();
    flags.push("--discard-changes");
    create_and_switch(args, "-c", Some("--create"), &flags)
        .and_then(|n| branch_candidate(n, dir, Rule::GitSwitchC))
        .into_iter()
        .collect()
}

/// Opt-in `capture.git-push-remote-branch`: `git push [-u] <remote> <branch|src:dst>`.
fn push_remote(args: &[String], dir: Option<&Path>) -> Vec<Candidate> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    const FLAGS: &[&str] = &[
        "-u",
        "--set-upstream",
        "-f",
        "--force",
        "--force-with-lease",
        "--force-if-includes",
        "--no-verify",
        "-q",
        "--quiet",
        "-v",
        "--verbose",
        "--progress",
        "--no-progress",
        "--porcelain",
        "--atomic",
        "--no-atomic",
    ];
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let a = a.as_str();
        if !options || !a.starts_with('-') {
            positional.push(a);
            i += 1;
        } else if a == "--" {
            options = false;
            i += 1;
        } else if matches!(
            a,
            "-d" | "--delete" | "-n" | "--dry-run" | "--tags" | "--all" | "--mirror"
        ) {
            return Vec::new();
        } else if a == "-o" || a == "--push-option" || a == "--repo" {
            if args.get(i + 1).is_none() {
                return Vec::new();
            }
            i += 2;
        } else if FLAGS.contains(&a)
            || a.starts_with("--force-with-lease=")
            || a.starts_with("--push-option=")
            || a.starts_with("--recurse-submodules=")
        {
            i += 1;
        } else {
            return Vec::new();
        }
    }
    if positional.len() < 2 {
        return Vec::new();
    }
    let remote = positional[0];
    if remote.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for spec in &positional[1..] {
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        // Deletion refspec `:branch` is not a creation.
        if spec.is_empty() || spec.starts_with(':') {
            continue;
        }
        let (explicit_dst, target) = match spec.split_once(':') {
            Some((_, dst)) if !dst.is_empty() => (true, dst),
            Some(_) => continue,
            None => (false, spec),
        };
        if target == "HEAD" {
            continue;
        }
        let full = if target.starts_with("refs/heads/") {
            target.to_owned()
        } else if target.starts_with("refs/") {
            continue;
        } else if explicit_dst {
            full_ref(target)
        } else {
            // Keep unqualified refspecs bare so `filter_candidates` can verify
            // that `refs/heads/<name>` actually exists locally (avoiding tag-only pushes).
            target.to_owned()
        };
        let mut raw = RawLocator::with_cwd(full, Some(dir.to_path_buf()));
        raw.remote = Some(remote.to_owned());
        out.push(Candidate {
            type_key: "branch",
            raw,
            rule: Rule::GitPushRemoteBranch,
            custom: None,
            exit_proved: false,
        });
    }
    out
}

/// Opt-in `capture.git-clone`: `git clone [flags] <url> [<directory>]`.
fn clone_dir(args: &[String], dir: Option<&Path>) -> Vec<Candidate> {
    const FLAGS_NO_VAL: &[&str] = &[
        "-q",
        "--quiet",
        "-v",
        "--verbose",
        "--progress",
        "--no-checkout",
        "-n",
        "--single-branch",
        "--no-single-branch",
        "--no-tags",
        "--recurse-submodules",
        "--recursive",
        "--shallow-submodules",
        "--dissociate",
    ];
    const FLAGS_WITH_VAL: &[&str] = &[
        "-o",
        "--origin",
        "-b",
        "--branch",
        "--depth",
        "--shallow-since",
        "--shallow-exclude",
        "--filter",
        "-c",
        "--config",
        "-j",
        "--jobs",
        "--reference",
        "--reference-if-able",
        "--template",
    ];
    let mut positional: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let a = a.as_str();
        if !options || !a.starts_with('-') {
            positional.push(a);
            i += 1;
        } else if a == "--" {
            options = false;
            i += 1;
        } else if matches!(a, "--bare" | "--mirror") {
            return Vec::new();
        } else if FLAGS_WITH_VAL.contains(&a) {
            if args.get(i + 1).is_none() {
                return Vec::new();
            }
            i += 2;
        } else if FLAGS_NO_VAL.contains(&a)
            || a.starts_with("--depth=")
            || a.starts_with("--branch=")
            || a.starts_with("--origin=")
            || a.starts_with("--filter=")
            || a.starts_with("--config=")
            || a.starts_with("--jobs=")
        {
            i += 1;
        } else {
            return Vec::new();
        }
    }
    let target = match positional.as_slice() {
        [_, dest] if !dest.is_empty() => (*dest).to_owned(),
        [url] => {
            let trimmed = url.trim_end_matches('/');
            let stripped = trimmed.strip_suffix("/.git").unwrap_or(trimmed);
            let tail = stripped.rsplit(['/', ':']).next().unwrap_or("");
            let leaf = tail.strip_suffix(".git").unwrap_or(tail);
            if leaf.is_empty() || leaf == "." || leaf == ".." {
                return Vec::new();
            }
            leaf.to_owned()
        }
        _ => return Vec::new(),
    };
    if under(dir, &target).is_none() {
        return Vec::new();
    }
    vec![Candidate {
        type_key: "directory",
        raw: RawLocator::with_cwd(target, dir.map(Path::to_path_buf)),
        rule: Rule::GitClone,
        custom: None,
        exit_proved: false,
    }]
}

/// Opt-in `capture.git-clone` (`C107`) extension: `gh repo clone <repo> [<directory>] [-- <gitflags>]`.
pub(super) fn gh_repo_clone(args: &[Option<String>], dir: Option<&Path>) -> Vec<Candidate> {
    let mut positional: Vec<&str> = Vec::new();
    let mut i = 0;
    while let Some(word) = args.get(i) {
        let Some(a) = word.as_deref() else {
            return Vec::new();
        };
        if a == "--" {
            // Trailing arguments after `--` are passed straight to `git clone`
            // (e.g. `-- --depth 5`); ignore bare/mirror clones.
            if args[i + 1..]
                .iter()
                .flatten()
                .any(|f| matches!(f.as_str(), "--bare" | "--mirror"))
            {
                return Vec::new();
            }
            break;
        }
        if a.starts_with('-') {
            match a {
                "-u" | "--upstream-remote-name" => {
                    if args.get(i + 1).and_then(Option::as_deref).is_none() {
                        return Vec::new();
                    }
                    i += 2;
                }
                "--no-upstream" => i += 1,
                _ if a.starts_with("--upstream-remote-name=") => i += 1,
                _ => return Vec::new(),
            }
            continue;
        }
        positional.push(a);
        i += 1;
    }
    let target = match positional.as_slice() {
        [_, dest] if !dest.is_empty() => (*dest).to_owned(),
        [repo] => {
            let trimmed = repo.trim_end_matches('/');
            let leaf = trimmed
                .rsplit(['/', ':'])
                .next()
                .unwrap_or("")
                .strip_suffix(".git")
                .unwrap_or_else(|| trimmed.rsplit(['/', ':']).next().unwrap_or(""));
            if leaf.is_empty() || leaf == "." || leaf == ".." {
                return Vec::new();
            }
            leaf.to_owned()
        }
        _ => return Vec::new(),
    };
    if under(dir, &target).is_none() {
        return Vec::new();
    }
    vec![Candidate {
        type_key: "directory",
        raw: RawLocator::with_cwd(target, dir.map(Path::to_path_buf)),
        rule: Rule::GitClone,
        custom: None,
        exit_proved: false,
    }]
}
