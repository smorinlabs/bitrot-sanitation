#!/usr/bin/env python3
"""Allow-list hygiene gate for `evals/corpus/` and `evals/capabilities.toml`.

Enforces hermeticity WITHOUT embedding private usernames or private project
names in the repository:
  1. No real `/Users/<name>` or `/home/<name>` paths (only `/Users/dev` or
     `{{HOME}}` placeholders).
  2. No encoded Claude project slugs outside `-Users-dev-src-<approved>`.
  3. Every GitHub URL (`https://github.com/...`, `git@github.com:...`,
     `ssh://...github.com/...`), `-R`/`--repo`, `repos/<o>/<r>`, and
     `gh repo create <o>/<r>` uses an approved synthetic org and repo.
  4. Every `{{HOME}}/src/<repo>` or `/Users/dev/src/<repo>` uses an approved
     synthetic repo name.
  5. No real emails (only `*@example.invalid` or `*@example.com`).
  6. No `.ts.net`, `.internal`, `.local`, `.corp`, `.lan`, or Apple hostnames.
  7. No token-like strings (`ghp_`, `github_pat_`, `sk-`, `sk_`, `pk_`,
     `xoxb-`/`xoxb_`, `glpat-`, `npm_`, `AKIA...`, JWTs) or non-zero 32-hex IDs.
  8. For JSON files, inspects BOTH decoded dictionary keys AND values, and
     reports violation category + JSON pointer without echoing sensitive values.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

APPROVED_ORGS = {"acme", "northwind", "example"}
APPROVED_REPOS = {
    "web-app",
    "api-service",
    "cli-kit",
    "ops-tools",
    "agent-plugins",
    "dotfiles",
    "data-pipe",
    "mobile-app",
    "worker-edge",
    "docs-site",
    "core-lib",
    "infra-kit",
    "sdk-rs",
    "sdk-ts",
    "demo-app",
    "sample-svc",
}
ALLOWED_EMAIL_DOMAINS = {"example.invalid", "example.com"}

USER_PATH_RE = re.compile(r"/(?:Users|home)/([A-Za-z0-9._-]+)")
SLUG_RE = re.compile(r"-(?:Users|home)-([A-Za-z0-9._]+)-([A-Za-z0-9._]+)-([A-Za-z0-9._-]+)")
SLUG_SHORT_RE = re.compile(r"-(?:Users|home)-([A-Za-z0-9._]+)(?:-|$)")
GH_URL_RE = re.compile(
    r"(?:https?://(?:[^/\s@]+@)?|ssh://(?:[^/\s@]+@)?|git@)github\.com(?::\d+)?[:/]([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)"
)
GH_BARE_HOST_RE = re.compile(r"\bgithub\.com[:/]([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)")
GH_REPO_FLAG_RE = re.compile(
    r"(?:(?<!\S)(?:-R|--repo)(?:=|\s+)|(?<!\S)repos/|gh\s+repo\s+create\s+)"
    r"""['"`]?(?:[A-Za-z0-9.-]+\.[A-Za-z]{2,}/)?([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)"""
)
SRC_REPO_RE = re.compile(
    r"(?:\{\{HOME\}\}|/(?:Users|home)/dev)/(?:src|c|code|projects|repos)/([A-Za-z0-9._-]+)"
)
EMAIL_RE = re.compile(r"\b[A-Za-z0-9._%+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b")
PRIVATE_HOST_RE = re.compile(
    r"\b[A-Za-z0-9][A-Za-z0-9.-]*\.(?:ts\.net|internal|local|corp|lan|home\.arpa)\b",
    re.I,
)
LOCAL_HOST_RE = re.compile(
    r"\b[A-Za-z0-9-]+-(?:MacBook|Mini|iMac|Studio)[A-Za-z0-9.-]*\b",
    re.I,
)
SECRET_RE = re.compile(
    r"(?:\b(?:ghp|gho|ghu|ghs|ghr|github_pat|sk|pk|xoxb|xoxp|glpat|npm|pypi)[_-][A-Za-z0-9_-]{10,}\b"
    r"|\bAKIA[0-9A-Z]{16}\b"
    r"|\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b)"
)
HEX32_RE = re.compile(r"\b[0-9a-fA-F]{32}\b")


def _clean_repo(raw: str) -> str:
    return raw.removesuffix(".git").rstrip(".,;:)'\"`")


def check_string(location: str, text: str, extra_forbidden: list[str]) -> list[str]:
    """Check one string without echoing sensitive text in error messages."""
    errs: list[str] = []

    for m in USER_PATH_RE.finditer(text):
        user = m.group(1)
        if user != "dev":
            errs.append(f"{location}: non-synthetic user path (category=user-home-path)")

    for m in SLUG_RE.finditer(text):
        user, mid, repo = m.group(1), m.group(2), _clean_repo(m.group(3))
        if user != "dev" or mid != "src" or repo not in APPROVED_REPOS:
            errs.append(f"{location}: non-synthetic encoded path slug (category=encoded-slug)")

    for m in SLUG_SHORT_RE.finditer(text):
        if m.group(1) != "dev":
            errs.append(f"{location}: non-synthetic encoded user slug (category=encoded-slug)")

    seen_gh_spans: set[tuple[int, int]] = set()
    for regex in (GH_URL_RE, GH_BARE_HOST_RE):
        for m in regex.finditer(text):
            span = m.span()
            if span in seen_gh_spans:
                continue
            seen_gh_spans.add(span)
            org = m.group(1)
            repo = _clean_repo(m.group(2))
            if org not in APPROVED_ORGS:
                errs.append(f"{location}: non-synthetic GitHub org (category=github-org)")
            if repo not in APPROVED_REPOS:
                errs.append(f"{location}: non-synthetic GitHub repo (category=github-repo)")

    for m in GH_REPO_FLAG_RE.finditer(text):
        org = m.group(1)
        repo = _clean_repo(m.group(2))
        if org not in APPROVED_ORGS:
            errs.append(f"{location}: non-synthetic repo flag org (category=repo-flag-org)")
        if repo not in APPROVED_REPOS:
            errs.append(f"{location}: non-synthetic repo flag name (category=repo-flag-repo)")

    for m in SRC_REPO_RE.finditer(text):
        repo = _clean_repo(m.group(1))
        if repo not in APPROVED_REPOS:
            errs.append(f"{location}: non-synthetic src repo path (category=src-repo-path)")

    # Strip recognized SSH GitHub prefixes (`git@github.com:`) before email check.
    text_no_ssh_gh = re.sub(r"git@github\.com:", "", text)
    for m in EMAIL_RE.finditer(text_no_ssh_gh):
        domain = m.group(1).lower()
        if domain not in ALLOWED_EMAIL_DOMAINS:
            errs.append(f"{location}: non-synthetic email domain (category=email)")

    if PRIVATE_HOST_RE.search(text):
        errs.append(f"{location}: private/internal hostname detected (category=private-host)")

    if LOCAL_HOST_RE.search(text):
        errs.append(f"{location}: Apple/local hostname detected (category=local-host)")

    if SECRET_RE.search(text):
        errs.append(f"{location}: token/secret pattern detected (category=secret-token)")

    for m in HEX32_RE.finditer(text):
        if m.group(0) != "0" * 32:
            errs.append(f"{location}: non-zero 32-hex identifier detected (category=hex32-id)")

    low = text.lower()
    for term in extra_forbidden:
        if term and term.lower() in low:
            errs.append(f"{location}: forbidden local term matched (category=extra-forbidden)")

    return errs


def check_value(root_label: str, value: Any, extra_forbidden: list[str], pointer: str = "") -> list[str]:
    """Recursively check decoded JSON keys and values."""
    errs: list[str] = []
    loc = f"{root_label}#{pointer or '/'}"
    if isinstance(value, str):
        errs.extend(check_string(loc, value, extra_forbidden))
    elif isinstance(value, list):
        for idx, item in enumerate(value):
            errs.extend(check_value(root_label, item, extra_forbidden, f"{pointer}/{idx}"))
    elif isinstance(value, dict):
        for idx, (k, v) in enumerate(value.items()):
            key_str = str(k)
            key_errs = check_string(
                f"{root_label}#{pointer or '/'}/<key[{idx}]>", key_str, extra_forbidden
            )
            errs.extend(key_errs)
            safe_seg = f"<key[{idx}]>" if key_errs else key_str
            errs.extend(check_value(root_label, v, extra_forbidden, f"{pointer}/{safe_seg}"))
    return errs


class _DuplicateKeyError(ValueError):
    """Raised when a JSON object contains duplicate keys (without echoing key text)."""


def _no_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for k, v in pairs:
        if k in out:
            raise _DuplicateKeyError("duplicate JSON object key")
        out[k] = v
    return out


def check_text(path: Path, text: str, extra_forbidden: list[str]) -> list[str]:
    """Validate a file's text (and decoded JSON structure when `.json`)."""
    if path.suffix == ".json":
        try:
            parsed = json.loads(text, object_pairs_hook=_no_duplicate_keys)
        except _DuplicateKeyError:
            return [f"{path}: duplicate JSON object key rejected (category=duplicate-json-key)"]
        except json.JSONDecodeError as exc:
            return [f"{path}: invalid JSON: {exc}"]
        return check_value(str(path), parsed, extra_forbidden)
    return check_string(str(path), text, extra_forbidden)


def main() -> int:
    ap = argparse.ArgumentParser(description="Verify evals corpus is fully scrubbed and hermetic.")
    ap.add_argument(
        "root",
        nargs="?",
        default=str(Path(__file__).resolve().parent / "corpus"),
        help="Directory or file to scan (default: evals/corpus)",
    )
    ap.add_argument(
        "--extra-forbidden",
        help="Optional newline-separated file of extra local terms to reject (never committed)",
    )
    args = ap.parse_args()

    extra: list[str] = []
    if args.extra_forbidden:
        extra.extend(
            line.strip()
            for line in Path(args.extra_forbidden).read_text(encoding="utf-8").splitlines()
            if line.strip() and not line.strip().startswith("#")
        )
    env_user = os.environ.get("USER", "")
    if env_user and env_user not in ("dev", "root", "runner", "ci", "vscode"):
        extra.append(env_user)

    root = Path(args.root)
    if root.is_file():
        files = [root]
    else:
        files = sorted(
            p for p in root.rglob("*") if p.is_file() and p.suffix in (".json", ".toml", ".md")
        )
    if not files:
        print(f"FAIL: no files found under {root}", file=sys.stderr)
        return 1

    all_errs: list[str] = []
    for f in files:
        all_errs.extend(check_text(f, f.read_text(encoding="utf-8"), extra))

    if all_errs:
        for e in all_errs:
            print("HYGIENE FAIL:", e, file=sys.stderr)
        return 1

    print(f"OK: hygiene check passed for {len(files)} files under {root}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
