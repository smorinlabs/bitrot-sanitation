//! Shared pure matcher and locator extractor for user-defined custom rules
//! (`[[guard.custom-rules]]` and `[[recognize.custom-rules]]`).
//!
//! Zero I/O, zero regexes, strictly linear-time over bounded shell argv slices.

use crate::rules::CustomLocatorSource;

/// Check whether resolved command `argv` matches a custom rule's `argv_prefix`,
/// `require_any_flag`, and `exclude_any_flag`.
#[must_use]
pub fn matches_argv(
    argv: &[Option<String>],
    argv_prefix: &[String],
    require_any_flag: &[String],
    exclude_any_flag: &[String],
    allow_abs_bin: bool,
) -> bool {
    if argv_prefix.is_empty() || argv.len() < argv_prefix.len() {
        return false;
    }
    let Some(first) = argv[0].as_deref() else {
        return false;
    };
    let head_match = first == argv_prefix[0]
        || (allow_abs_bin
            && first.starts_with('/')
            && first.rsplit('/').next() == Some(argv_prefix[0].as_str()));
    if !head_match {
        return false;
    }
    for (got, want) in argv[1..argv_prefix.len()].iter().zip(&argv_prefix[1..]) {
        if got.as_deref() != Some(want.as_str()) {
            return false;
        }
    }
    let rest = &argv[argv_prefix.len()..];
    if !exclude_any_flag.is_empty() && has_any_flag(rest, exclude_any_flag) {
        return false;
    }
    if !require_any_flag.is_empty() && !has_any_flag(rest, require_any_flag) {
        return false;
    }
    true
}

/// Whether `rest` (before `--`) contains at least one flag matching `wanted`.
///
/// Matches exact flag tokens (`--force`, `-cR`), `--flag=value` prefixes for
/// long flags, and clustered short flags (e.g. `-R` matches `-cR`).
fn has_any_flag(rest: &[Option<String>], wanted: &[String]) -> bool {
    for word in rest {
        let Some(a) = word.as_deref() else {
            continue;
        };
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a == "-" {
            continue;
        }
        for flag in wanted {
            if flag_matches(a, flag) {
                return true;
            }
        }
    }
    false
}

fn flag_matches(arg: &str, wanted: &str) -> bool {
    if arg == wanted {
        return true;
    }
    if wanted.starts_with("--")
        && let Some(after) = arg.strip_prefix(wanted)
        && after.starts_with('=')
    {
        return true;
    }
    // Single-letter short flag (e.g. `-R`) matches clustered short flags like `-cR`.
    if wanted.len() == 2
        && wanted.starts_with('-')
        && !wanted.starts_with("--")
        && arg.starts_with('-')
        && !arg.starts_with("--")
        && arg.len() > 2
        && let Some(ch) = wanted.chars().nth(1)
        && arg[1..].contains(ch)
    {
        return true;
    }
    false
}

/// Extract static non-flag positional operands after `argv_prefix`.
///
/// Stops option skipping after `--`. Words starting with `-` (except bare `-`)
/// before `--` are treated as options and skipped.
#[must_use]
pub fn extract_operands(rest: &[Option<String>]) -> Vec<String> {
    let mut out = Vec::new();
    let mut options = true;
    for word in rest {
        let Some(a) = word.as_deref() else {
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            continue;
        }
        if !a.is_empty() {
            out.push(a.to_owned());
        }
    }
    out
}

/// Extract positional non-flag operands after `argv_prefix`, preserving
/// unresolved words (`None`) in their original slot so `Arg(n)` / `LastArg`
/// never shifts a later literal into an earlier unresolved position.
fn extract_positional_slots(rest: &[Option<String>]) -> Vec<Option<String>> {
    let mut out = Vec::new();
    let mut options = true;
    for word in rest {
        let Some(a) = word.as_deref() else {
            out.push(None);
            continue;
        };
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a != "-" {
            continue;
        }
        if !a.is_empty() {
            out.push(Some(a.to_owned()));
        }
    }
    out
}

/// Extract a raw locator from `rest` or `stdout` per `source`.
#[must_use]
pub fn extract_locator(
    source: &CustomLocatorSource,
    rest: &[Option<String>],
    stdout: Option<&str>,
    last_for_stdout: bool,
    stdout_redirected: bool,
) -> Option<String> {
    match source {
        CustomLocatorSource::LastArg => extract_positional_slots(rest).pop().flatten(),
        CustomLocatorSource::Arg(idx) => extract_positional_slots(rest).into_iter().nth(*idx)?,
        CustomLocatorSource::Flag(flag) => extract_flag_value(rest, flag),
        CustomLocatorSource::StdoutLine => {
            if !last_for_stdout || stdout_redirected {
                return None;
            }
            let text = stdout?;
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            match (lines.next(), lines.next()) {
                (Some(only), None) if !only.is_empty() => Some(only.to_owned()),
                _ => None,
            }
        }
    }
}

fn extract_flag_value(rest: &[Option<String>], flag: &str) -> Option<String> {
    let mut i = 0;
    while let Some(word) = rest.get(i) {
        let Some(a) = word.as_deref() else {
            i += 1;
            continue;
        };
        if a == "--" {
            break;
        }
        if a == flag {
            return rest
                .get(i + 1)
                .and_then(|v| v.as_deref())
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
        }
        if let Some(after) = a.strip_prefix(flag)
            && let Some(val) = after.strip_prefix('=')
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
        i += 1;
    }
    None
}
