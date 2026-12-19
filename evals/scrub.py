#!/usr/bin/env python3
"""Hermetic scrubber for converting raw session excerpts into generic eval cases.

Replaces user home paths, encoded project slugs, SSH/HTTPS GitHub URLs,
`-R`/`--repo`/`repos/<o>/<r>` flags, `{{HOME}}/src/<repo>` project paths,
private/internal/Apple hostnames, emails, UUIDs, and token-like strings across
BOTH dictionary keys and values, then validates the output through
`evals/hygiene_check.py` BEFORE writing to disk.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path

from hygiene_check import (
    APPROVED_ORGS,
    APPROVED_REPOS,
    LOCAL_HOST_RE,
    PRIVATE_HOST_RE,
    SECRET_RE,
    check_value,
)

APPROVED_ORGS_LIST = sorted(APPROVED_ORGS)
APPROVED_REPOS_LIST = sorted(APPROVED_REPOS)

UUID_RE = re.compile(
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
)
EMAIL_RE = re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b")
GH_SSH_SCP_RE = re.compile(r"(git@github\.com:)([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)")
GH_URL_RE = re.compile(
    r"((?:https?|ssh)://(?:[^/\s@]+@)?github\.com(?::\d+)?/)([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)"
)
GH_REPO_FLAG_RE = re.compile(
    r"((?:(?<!\S)(?:-R|--repo)(?:=|\s+)|(?<!\S)repos/|gh\s+repo\s+create\s+)"
    r"""['"`]?(?:[A-Za-z0-9.-]+\.[A-Za-z]{2,}/)?)([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)"""
)
SRC_REPO_RE = re.compile(
    r"(\{\{HOME\}\}/(?:src|c|code|projects|repos)/)([A-Za-z0-9._-]+)"
)
HEX32_RE = re.compile(r"\b[0-9a-fA-F]{32}\b")
USER_HOME_RE = re.compile(r"/(?:Users|home)/([A-Za-z0-9._-]+)")
SLUG_HOME_RE = re.compile(r"-(?:Users|home)-([A-Za-z0-9._]+)-([A-Za-z0-9._]+)-([A-Za-z0-9._-]+)")
OPENCODE_SES_RE = re.compile(r"\bses_[A-Za-z0-9]{10,}\b")
AGENT_ID_RE = re.compile(r"\ba[0-9a-f]{16}\b")


class Scrubber:
    """Deterministic, relational-preserving scrubber for session artifacts."""

    def __init__(
        self,
        *,
        org_map: dict[str, str] | None = None,
        repo_map: dict[str, str] | None = None,
        literal_map: dict[str, str] | None = None,
    ) -> None:
        self.org_map = dict(org_map or {})
        self.repo_map = dict(repo_map or {})
        self.literal_map = dict(literal_map or {})
        self._uuids: dict[str, str] = {}
        self._oc_ids: dict[str, str] = {}
        self._agent_ids: dict[str, str] = {}
        self._auto_orgs: dict[str, str] = {}
        self._auto_repos: dict[str, str] = {}

    def _map_org(self, org: str) -> str:
        if org in APPROVED_ORGS:
            return org
        if org in self.org_map:
            return self.org_map[org]
        if org not in self._auto_orgs:
            idx = len(self._auto_orgs) % len(APPROVED_ORGS_LIST)
            self._auto_orgs[org] = APPROVED_ORGS_LIST[idx]
        return self._auto_orgs[org]

    def _map_repo(self, repo: str) -> str:
        suffix = ".git" if repo.endswith(".git") else ""
        base = repo[:-4] if suffix else repo
        if base in APPROVED_REPOS:
            return repo
        if base in self.repo_map:
            return self.repo_map[base] + suffix
        if base not in self._auto_repos:
            if len(self._auto_repos) >= len(APPROVED_REPOS_LIST):
                raise ValueError(
                    f"too many distinct unmapped repos ({len(self._auto_repos) + 1} > {len(APPROVED_REPOS_LIST)}); supply --repo-map"
                )
            self._auto_repos[base] = APPROVED_REPOS_LIST[len(self._auto_repos)]
        return self._auto_repos[base] + suffix

    def _map_uuid(self, raw: str) -> str:
        key = raw.lower()
        if key not in self._uuids:
            n = len(self._uuids) + 1
            self._uuids[key] = f"00000000-0000-4000-8000-{n:012d}"
        return self._uuids[key]

    def scrub_str(self, s: str) -> str:
        # 1. Explicit longest-first literal replacements (hostnames, custom paths, repos).
        for src in sorted(self.literal_map.keys(), key=len, reverse=True):
            s = s.replace(src, self.literal_map[src])

        # 2. Encoded project slugs of ANY mid-segment (-Users-<user>-<dir>-<repo>).
        def repl_slug(m: re.Match[str]) -> str:
            repo = self._map_repo(m.group(3))
            return f"-Users-dev-src-{repo}"

        s = SLUG_HOME_RE.sub(repl_slug, s)

        # 3. GitHub SSH (`git@github.com:org/repo`) & HTTPS/SSH URLs BEFORE email scrubbing!
        def repl_gh_ssh(m: re.Match[str]) -> str:
            return f"__SSH_GH__{self._map_org(m.group(2))}/{self._map_repo(m.group(3))}"

        s = GH_SSH_SCP_RE.sub(repl_gh_ssh, s)

        def repl_gh_url(m: re.Match[str]) -> str:
            prefix = re.sub(r"//[^/\s@]+@", "//", m.group(1))
            return f"{prefix}{self._map_org(m.group(2))}/{self._map_repo(m.group(3))}"

        s = GH_URL_RE.sub(repl_gh_url, s)

        # 4. Bare `-R org/repo`, `--repo org/repo`, `repos/org/repo`, `gh repo create org/repo`.
        def repl_repo_flag(m: re.Match[str]) -> str:
            return f"{m.group(1)}{self._map_org(m.group(2))}/{self._map_repo(m.group(3))}"

        s = GH_REPO_FLAG_RE.sub(repl_repo_flag, s)

        # 5. Home directory prefixes -> {{HOME}}, then normalize {{HOME}}/(src|c|code|...)/<repo>.
        s = USER_HOME_RE.sub("{{HOME}}", s)

        def repl_src_repo(m: re.Match[str]) -> str:
            return f"{{{{HOME}}}}/src/{self._map_repo(m.group(2))}"

        s = SRC_REPO_RE.sub(repl_src_repo, s)

        # 6. Private/internal/Apple hostnames, emails, tokens, 32-hex IDs, relational IDs.
        s = PRIVATE_HOST_RE.sub("host.example.invalid", s)
        s = LOCAL_HOST_RE.sub("dev-workstation", s)
        s = EMAIL_RE.sub("dev@example.invalid", s)
        s = s.replace("__SSH_GH__", "git@github.com:")
        s = SECRET_RE.sub("REDACTED_TOKEN", s)
        s = HEX32_RE.sub("00000000000000000000000000000000", s)
        s = UUID_RE.sub(lambda m: self._map_uuid(m.group(0)), s)

        def repl_oc(m: re.Match[str]) -> str:
            k = m.group(0)
            if k not in self._oc_ids:
                self._oc_ids[k] = f"ses_FAKE{len(self._oc_ids) + 1:022d}"
            return self._oc_ids[k]

        s = OPENCODE_SES_RE.sub(repl_oc, s)

        def repl_agent(m: re.Match[str]) -> str:
            k = m.group(0)
            if k not in self._agent_ids:
                self._agent_ids[k] = f"a{len(self._agent_ids) + 1:016d}"
            return self._agent_ids[k]

        s = AGENT_ID_RE.sub(repl_agent, s)
        return s

    def scrub_value(self, v):
        if isinstance(v, str):
            return self.scrub_str(v)
        if isinstance(v, list):
            return [self.scrub_value(x) for x in v]
        if isinstance(v, dict):
            out = {}
            for k, val in v.items():
                sk = self.scrub_str(str(k))
                if sk in out:
                    raise KeyCollisionError("scrubbed dictionary keys collided; refusing lossy write")
                out[sk] = self.scrub_value(val)
            return out
        return v


class KeyCollisionError(ValueError):
    """Raised when distinct original keys collide after scrubbing (never logs raw keys)."""


def _no_duplicate_input_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    out: dict[str, object] = {}
    for k, v in pairs:
        if k in out:
            raise KeyCollisionError("input JSON contains duplicate object keys")
        out[k] = v
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description="Scrub raw session JSON into a hermetic eval case.")
    ap.add_argument("--in", dest="inp", required=True, help="Input JSON path")
    ap.add_argument("--out", dest="out", required=True, help="Output JSON path")
    ap.add_argument("--org-map", default="{}", help="JSON object mapping org -> synthetic org")
    ap.add_argument("--repo-map", default="{}", help="JSON object mapping repo -> synthetic repo")
    ap.add_argument("--literal-map", default="{}", help="JSON object of literal string replacements")
    ap.add_argument("--map-file", help="Optional local JSON file containing {org_map, repo_map, literal_map}")
    args = ap.parse_args()

    org_map = json.loads(args.org_map)
    repo_map = json.loads(args.repo_map)
    literal_map = json.loads(args.literal_map)
    if args.map_file:
        extra = json.loads(Path(args.map_file).read_text(encoding="utf-8"))
        org_map.update(extra.get("org_map", {}))
        repo_map.update(extra.get("repo_map", {}))
        literal_map.update(extra.get("literal_map", {}))

    cur_user = os.environ.get("USER")
    extra_forbidden: list[str] = []
    if cur_user and cur_user not in ("dev", "root", "runner", "ci", "vscode"):
        literal_map.setdefault(f"/Users/{cur_user}", "{{HOME}}")
        literal_map.setdefault(f"/home/{cur_user}", "{{HOME}}")
        extra_forbidden.append(cur_user)

    scrubber = Scrubber(org_map=org_map, repo_map=repo_map, literal_map=literal_map)
    try:
        data = json.loads(
            Path(args.inp).read_text(encoding="utf-8"),
            object_pairs_hook=_no_duplicate_input_keys,
        )
        cleaned = scrubber.scrub_value(data)
    except KeyCollisionError as exc:
        print(f"SCRUB GATE REFUSED WRITE: {exc}", file=sys.stderr)
        return 1

    errs = check_value(args.out, cleaned, extra_forbidden)
    if errs:
        for e in errs:
            print("SCRUB GATE REFUSED WRITE:", e, file=sys.stderr)
        return 1

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(cleaned, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
