//! `pr` (design §2, §6.2): `https://<host>/<owner>/<repo>/pull/<n>`.

use super::{Condition, Existence, Locator, ObjectType, RawLocator, Tri, locator, usage};
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::ports::{EvalPorts, Ports, PrState};

/// A pull request URL.
#[derive(Debug, Clone, Copy)]
pub struct PrType;

/// Normalize a PR host: ASCII lowercase, validate port (`1..=65535`), strip
/// `:443` unconditionally (canonical output scheme is always `https://`),
/// strip `:80` when the input scheme was `http://`, and collapse
/// `www.github.com` to `github.com`.
fn normalize_pr_host(raw: &str, is_http: bool) -> Option<String> {
    if raw.is_empty() || raw.contains('@') || raw.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let (host_part, port): (String, Option<u16>) = if lower.starts_with('[') {
        // Bracketed IPv6 literal, validated via `Ipv6Addr` (MI06), optionally
        // followed by `:port`.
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
            || h.contains('[')
            || h.contains(']')
            || port_str.is_empty()
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let p: u16 = port_str.parse().ok().filter(|&p| p > 0)?;
        (h.to_owned(), Some(p))
    } else {
        if lower.contains('[') || lower.contains(']') {
            return None;
        }
        (lower, None)
    };
    if host_part.is_empty() {
        return None;
    }
    let collapsed = if host_part == "www.github.com" {
        "github.com"
    } else {
        host_part.as_str()
    };
    let kept_port = port.filter(|&p| p != 443 && !(is_http && p == 80));
    Some(match kept_port {
        Some(p) => format!("{collapsed}:{p}"),
        None => collapsed.to_owned(),
    })
}

/// Strip `https://` or `http://`, query/fragment, and split
/// `(raw_host, is_http, path_segments)`.
fn split_http_url(input: &str) -> Option<(&str, bool, Vec<&str>)> {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    let (rest, is_http) = if lower.starts_with("https://") {
        (&s[8..], false)
    } else if lower.starts_with("http://") {
        (&s[7..], true)
    } else {
        return None;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/')?;
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    Some((host, is_http, segs))
}

fn parse_pr_number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok().filter(|&n| n > 0)
}

/// Canonicalize a web PR URL: `https` scheme, lowercased host (`:443` stripped
/// unconditionally, `:80` stripped for `http://`, `www.github.com` collapsed to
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
    let (raw_host, is_http, segs) = split_http_url(input).ok_or_else(bad)?;
    let host = normalize_pr_host(raw_host, is_http).ok_or_else(bad)?;
    match segs.as_slice() {
        [owner, repo, "pull", n, ..]
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace) =>
        {
            let n = parse_pr_number(n).ok_or_else(bad)?;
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
    let (raw_host, is_http, segs) = split_http_url(input).ok_or_else(bad)?;
    let host = normalize_pr_host(raw_host, is_http).ok_or_else(bad)?;
    match (host.as_str(), segs.as_slice()) {
        ("api.github.com", ["repos", owner, repo, "pulls", n, ..])
            if !owner.chars().any(char::is_whitespace)
                && !repo.chars().any(char::is_whitespace) =>
        {
            let n = parse_pr_number(n).ok_or_else(bad)?;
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
            let n = parse_pr_number(n).ok_or_else(bad)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbio::canonical_pr_url_v14;

    #[test]
    fn canonical_pr_url_idempotency_and_v13_parity_across_ports_schemes_and_ipv6() {
        let valid_cases = [
            (
                "https://github.com/Acme/Repo/pull/42",
                "https://github.com/acme/repo/pull/42",
            ),
            (
                "http://ghe.example:443/O/R/pull/7",
                "https://ghe.example/o/r/pull/7",
            ),
            (
                "http://ghe.example:00443/O/R/pull/007",
                "https://ghe.example/o/r/pull/7",
            ),
            (
                "http://ghe.example:80/O/R/pull/7",
                "https://ghe.example/o/r/pull/7",
            ),
            (
                "https://ghe.example:80/O/R/pull/7",
                "https://ghe.example:80/o/r/pull/7",
            ),
            (
                "https://ghe.example:443/O/R/pull/7",
                "https://ghe.example/o/r/pull/7",
            ),
            (
                "https://ghe.example:08443/O/R/pull/7/files?w=1#diff",
                "https://ghe.example:8443/o/r/pull/7",
            ),
            (
                "HTTPS://WWW.GitHub.COM:443/Acme/Repo/pull/0012/commits",
                "https://github.com/acme/repo/pull/12",
            ),
            (
                "http://www.github.com:80/Acme/Repo/pull/12",
                "https://github.com/acme/repo/pull/12",
            ),
            (
                "https://[::1]:443/Acme/Repo/pull/9",
                "https://[::1]/acme/repo/pull/9",
            ),
            (
                "http://[::1]:443/Acme/Repo/pull/9",
                "https://[::1]/acme/repo/pull/9",
            ),
            (
                "http://[::1]:80/Acme/Repo/pull/9",
                "https://[::1]/acme/repo/pull/9",
            ),
            (
                "https://[::1]:8443/Acme/Repo/pull/9",
                "https://[::1]:8443/acme/repo/pull/9",
            ),
            (
                "https://[2001:DB8::1]/Acme/Repo/pull/9",
                "https://[2001:db8::1]/acme/repo/pull/9",
            ),
        ];

        for (raw, expected) in valid_cases {
            let first = canonical_pr_url(raw).unwrap_or_else(|e| panic!("failed {raw}: {e}"));
            assert_eq!(first, expected, "raw={raw}");
            let second = canonical_pr_url(&first).expect("second pass must succeed");
            assert_eq!(second, first, "C1 idempotency violated for {raw}");
            let frozen = canonical_pr_url_v14(raw);
            assert_eq!(
                frozen.as_deref(),
                Some(first.as_str()),
                "v14 frozen parity violated for {raw}"
            );
            assert_eq!(
                canonical_pr_url_v14(&first).as_deref(),
                Some(first.as_str()),
                "frozen C1 idempotency violated for {raw}"
            );
        }

        let invalid_cases = [
            "https://github.com/acme/repo/pull/+42",
            "https://github.com/acme/repo/pull/-1",
            "https://github.com/acme/repo/pull/0",
            "https://ghe.example:0/acme/repo/pull/7",
            "https://ghe.example:65536/acme/repo/pull/7",
            "https://ghe.example:999999/acme/repo/pull/7",
            "https://[::1]:0/acme/repo/pull/7",
            "https://[::1]:70000/acme/repo/pull/7",
            "https://::1:443/acme/repo/pull/7",
            "https://[]/acme/repo/pull/7",
            "https://[not-ipv6]/acme/repo/pull/7",
            "https://user:pass@github.com/acme/repo/pull/7",
            "ftp://github.com/acme/repo/pull/7",
        ];

        for bad in invalid_cases {
            assert!(
                canonical_pr_url(bad).is_err(),
                "expected canonical_pr_url to reject {bad}"
            );
            assert_eq!(
                canonical_pr_url_v14(bad),
                None,
                "expected canonical_pr_url_v14 to reject {bad}"
            );
        }

        // API PR URL fallback also rejects `+42` and respects port normalization.
        assert!(canonical_pr_url_or_api("https://api.github.com/repos/a/b/pulls/+42").is_err());
        assert_eq!(
            canonical_pr_url_or_api("http://ghe.corp:443/api/v3/repos/Acme/Demo/pulls/007")
                .unwrap(),
            "https://ghe.corp/acme/demo/pull/7"
        );
        // T15: unmatched brackets in non-IPv6 hosts are rejected in both live and frozen parsers.
        for bad in [
            "https://ghe.example]/api/v3/repos/org/repo/pulls/7",
            "https://ghe.example]/org/repo/pull/7",
            "https://ghe.example]:443/org/repo/pull/7",
            "https://ghe.[example/org/repo/pull/7",
            "https://ghe.[example:8443/org/repo/pull/7",
        ] {
            assert!(
                canonical_pr_url_or_api(bad).is_err(),
                "live parser must reject {bad}"
            );
            assert!(
                canonical_pr_url_v14(bad).is_none(),
                "frozen v14 parser must reject {bad}"
            );
        }
    }

    #[test]
    fn canonical_pr_url_exhaustive_combination_matrix_is_idempotent_and_matches_v14() {
        let schemes = ["http://", "https://", "HTTP://", "HTTPS://"];
        let hosts = [
            "github.com",
            "www.github.com",
            "WWW.GitHub.COM",
            "ghe.corp",
            "[::1]",
        ];
        let ports = [
            "", ":80", ":443", ":00443", ":0080", ":8443", ":08443", ":0", ":65536",
        ];
        let nums = ["1", "0042", "0", "+42", "abc"];
        let tails = ["", "/files", "?w=1", "#top", "/commits?a=1#b"];

        for scheme in schemes {
            for host in hosts {
                for port in ports {
                    for num in nums {
                        for tail in tails {
                            let url = format!("{scheme}{host}{port}/Org/Repo/pull/{num}{tail}");
                            let live = canonical_pr_url(&url).ok();
                            let frozen = canonical_pr_url_v14(&url);
                            assert_eq!(live, frozen, "parity mismatch for {url}");
                            if let Some(canon) = live {
                                assert_eq!(
                                    canonical_pr_url(&canon).ok().as_deref(),
                                    Some(canon.as_str()),
                                    "idempotency failed for {url} -> {canon}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
