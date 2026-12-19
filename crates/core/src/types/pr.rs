//! `pr` (design §2, §6.2): `https://<host>/<owner>/<repo>/pull/<n>`.

use super::{Condition, Existence, Locator, ObjectType, RawLocator, Tri, locator, usage};
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports, PrState};

/// A pull request URL.
#[derive(Debug, Clone, Copy)]
pub struct PrType;

/// Normalize a PR host: ASCII lowercase, strip the scheme's default port
/// (`:443` for `https`, `:80` for `http`), and collapse `www.github.com`
/// to `github.com`.
fn normalize_pr_host(raw: &str, default_port: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('@') || raw.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let stripped = if lower.starts_with('[') {
        // Bracketed IPv6 literal, optionally followed by `:port`.
        let close = lower.find(']')?;
        let host_part = &lower[..=close];
        let after = &lower[close + 1..];
        if after.is_empty() {
            host_part
        } else {
            let port = after.strip_prefix(':')?;
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            if port == default_port {
                host_part
            } else {
                &lower
            }
        }
    } else if let Some((h, port)) = lower.rsplit_once(':') {
        if h.is_empty() || port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if port == default_port { h } else { &lower }
    } else {
        &lower
    };
    if stripped.is_empty() {
        return None;
    }
    let collapsed = if stripped == "www.github.com" {
        "github.com"
    } else {
        stripped
    };
    Some(collapsed.to_owned())
}

/// Strip `https://` or `http://`, query/fragment, and split
/// `(raw_host, default_port, path_segments)`.
fn split_http_url(input: &str) -> Option<(&str, &'static str, Vec<&str>)> {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    let (rest, default_port) = if lower.starts_with("https://") {
        (&s[8..], "443")
    } else if lower.starts_with("http://") {
        (&s[7..], "80")
    } else {
        return None;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/')?;
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    Some((host, default_port, segs))
}

/// Canonicalize a web PR URL: `https` scheme, lowercased host (default
/// scheme port `:443`/`:80` stripped, `www.github.com` collapsed to
/// `github.com`), lowercased `<owner>` and `<repo>`, no trailing parts
/// (`/files`, query, fragment), no leading zeros in the number.
///
/// # Errors
/// `BROT201` when the input is not a web PR URL.
pub fn canonical_pr_url(input: &str) -> Result<String, BrotError> {
    let bad = || {
        usage(format!(
            "'{input}' is not a PR URL (expected https://<host>/<owner>/<repo>/pull/<n>)"
        ))
    };
    let (raw_host, default_port, segs) = split_http_url(input).ok_or_else(bad)?;
    let host = normalize_pr_host(raw_host, default_port).ok_or_else(bad)?;
    match segs.as_slice() {
        [owner, repo, "pull", n, ..]
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace) =>
        {
            let n: u64 = n.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
            Ok(format!(
                "https://{host}/{}/{}/pull/{n}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            ))
        }
        _ => Err(bad()),
    }
}

/// Canonicalize either a web PR URL or a GitHub / GHES REST API PR URL
/// (`https://api.github.com/repos/<owner>/<repo>/pulls/<n>` or
/// `https://<host>/api/v3/repos/<owner>/<repo>/pulls/<n>`) to its canonical
/// web PR URL. Used only for explicit API response fallbacks, never for
/// plain-text stdout scraping.
///
/// # Errors
/// `BROT201` when the input is neither a web PR URL nor a recognized API PR URL.
pub fn canonical_pr_url_or_api(input: &str) -> Result<String, BrotError> {
    if let Ok(web) = canonical_pr_url(input) {
        return Ok(web);
    }
    let bad = || {
        usage(format!(
            "'{input}' is not a PR URL (expected https://<host>/<owner>/<repo>/pull/<n>)"
        ))
    };
    let (raw_host, default_port, segs) = split_http_url(input).ok_or_else(bad)?;
    let host = normalize_pr_host(raw_host, default_port).ok_or_else(bad)?;
    match (host.as_str(), segs.as_slice()) {
        ("api.github.com", ["repos", owner, repo, "pulls", n, ..])
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace) =>
        {
            let n: u64 = n.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
            Ok(format!(
                "https://github.com/{}/{}/pull/{n}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            ))
        }
        (_, ["api", "v3", "repos", owner, repo, "pulls", n, ..])
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace) =>
        {
            let n: u64 = n.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?;
            Ok(format!(
                "https://{host}/{}/{}/pull/{n}",
                owner.to_ascii_lowercase(),
                repo.to_ascii_lowercase()
            ))
        }
        _ => Err(bad()),
    }
}

/// Canonical `objects.locator_key` for a PR given its canonical URL.
#[must_use]
pub fn pr_locator_key(canonical_url: &str) -> String {
    format!("pr:{canonical_url}")
}

impl ObjectType for PrType {
    fn key(&self) -> &'static str {
        "pr"
    }

    fn canonicalize(&self, raw: &RawLocator, _ports: &Ports<'_>) -> Result<Locator, BrotError> {
        let url = canonical_pr_url(&raw.input)?;
        Ok(locator("pr", None, &url, [("url", url.clone())]))
    }

    fn locate(&self, _loc: &Locator, _ports: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Unknown(
            "checking a PR needs the network".to_owned(),
        ))
    }

    fn conditions(&self) -> &'static [ConditionKind] {
        &[ConditionKind::PrMergedOrClosed]
    }

    /// Asks the forge, which is a network call (NFR-2a).
    fn evaluate(&self, cond: &Condition<'_>, ports: &EvalPorts<'_>) -> Tri {
        if cond.kind != ConditionKind::PrMergedOrClosed {
            return super::not_declared(self.key(), cond.kind);
        }
        match ports.forge.pr_state(cond.reference) {
            Ok(PrState::Merged | PrState::Closed) => Tri::True,
            Ok(PrState::Open) => Tri::False,
            Err(e) => Tri::Unknown(format!("checking {}: {e}", cond.reference)),
        }
    }

    fn check(
        &self,
        obj: &super::ObjectView<'_>,
        ports: &super::CheckPorts<'_>,
    ) -> Result<crate::clean::TypeCheck, BrotError> {
        crate::clean::forge::check(obj, ports)
    }

    fn plan_clean(
        &self,
        obj: &super::ObjectView<'_>,
        _mode: crate::config::DeleteMode,
        ports: &super::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        crate::clean::forge::plan_clean(obj, ports)
    }
}
