#!/usr/bin/env python3
"""Select and run tests impacted by changed files in `bitrot-sanitation`.

Zero external dependencies (Python 3.11+ stdlib only). Follows the unified
`--workspace` compilation rule so feature unification (`test-util`, `trace`)
never thrashes `target/debug`, and filters execution through `cargo nextest`
`[profile.tdd]` (`inherits = "default"`).

Usage:
    python3 -B scripts/test_changed.py [base] [--dry-run] [--list-packages] [--json]
    python3 -B scripts/test_changed.py --prepush [--dry-run] [--json]

Environment variables (for `--prepush`):
    BROT_PREPUSH_TESTS=1        (default) Full active workspace + doctests on
                                non-doc pushes; pure docs/delete-only pushes
                                fast-skip.
    BROT_PREPUSH_TESTS=changed  Diff-scoped TIA + doctests.
    BROT_PREPUSH_TESTS=0        Skip pre-push tests (prints 1-line rationale).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

ZERO_SHA = "0" * 40

GIT_REPO_ENV_VARS = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
)

GLOBAL_FILES = frozenset(
    {
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "rust-toolchain.toml",
        ".config/nextest.toml",
        "clippy.toml",
        "deny.toml",
    }
)

CI_TOOL_FILES = frozenset(
    {
        "justfile",
        "Makefile",
        "mise.toml",
        "lefthook.yml",
    }
)

PURE_DOC_FILES = frozenset(
    {
        "README.md",
        "PROJECTS.md",
        "CONFORMANCE.md",
        "CHANGELOG.md",
        ".gitignore",
        "AGENTS.md",
        "CLAUDE.md",
    }
)

CODE_TESTED_DOCS = frozenset(
    {
        "docs/requirements.md",
        "docs/design.md",
    }
)


def run_git(repo: Path, *args: str, check: bool = False) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        ["git", "-c", "core.quotePath=false", *args],
        cwd=repo,
        capture_output=True,
        check=check,
    )


def parse_z_paths(raw: bytes) -> list[str]:
    return [p.decode("utf-8", errors="surrogateescape") for p in raw.split(b"\0") if p]


def is_shallow(repo: Path) -> bool:
    result = run_git(repo, "rev-parse", "--is-shallow-repository")
    return result.returncode == 0 and result.stdout.strip() == b"true"


def rev_parse_commit(repo: Path, ref: str) -> str | None:
    result = run_git(repo, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}")
    if result.returncode != 0:
        return None
    sha = result.stdout.decode("utf-8", errors="replace").strip()
    return sha or None


def resolve_default_base(repo: Path, target: str = "HEAD") -> str | None:
    candidates: list[str] = []
    sym = run_git(repo, "symbolic-ref", "--quiet", "refs/remotes/origin/HEAD")
    if sym.returncode == 0:
        ref = sym.stdout.decode("utf-8", errors="replace").strip()
        if ref:
            candidates.append(ref)
    candidates.extend(["origin/main", "main"])
    for ref in candidates:
        if rev_parse_commit(repo, ref) is not None:
            mb = run_git(repo, "merge-base", ref, target)
            if mb.returncode == 0 and mb.stdout.strip():
                return mb.stdout.decode("utf-8", errors="replace").strip()
    return None


def collect_changes(
    repo: Path, explicit_base: str | None
) -> tuple[str, list[str], set[str], str | None, str | None]:
    """Return `(scope, changed_paths, added_or_deleted, fail_closed_reason, skip_reason)`."""
    if rev_parse_commit(repo, "HEAD") is None:
        return ("unborn-head", [], set(), "unborn HEAD (fail-closed)", None)

    if explicit_base:
        if rev_parse_commit(repo, explicit_base) is None:
            return (
                f"base:{explicit_base}",
                [],
                set(),
                f"unknown base {explicit_base!r} (fail-closed)",
                None,
            )
        mb = run_git(repo, "merge-base", explicit_base, "HEAD")
        if mb.returncode != 0 or not mb.stdout.strip():
            return (
                f"base:{explicit_base}",
                [],
                set(),
                f"no merge-base with {explicit_base!r} (fail-closed)",
                None,
            )
        base_sha = mb.stdout.decode("utf-8", errors="replace").strip()
        diff_paths = parse_z_paths(
            run_git(repo, "diff", "--no-renames", "--name-only", "-z", base_sha).stdout
        )
        untracked = parse_z_paths(
            run_git(repo, "ls-files", "--others", "--exclude-standard", "-z").stdout
        )
        ad = parse_z_paths(
            run_git(
                repo, "diff", "--no-renames", "--diff-filter=AD", "--name-only", "-z", base_sha
            ).stdout
        )
        return (
            f"{explicit_base}..WT",
            sorted(set(diff_paths) | set(untracked)),
            set(ad) | set(untracked),
            None,
            None,
        )

    # Default dirty-tree check: staged + unstaged + deleted + untracked vs HEAD.
    diff_head = parse_z_paths(
        run_git(repo, "diff", "--no-renames", "--name-only", "-z", "HEAD").stdout
    )
    untracked = parse_z_paths(
        run_git(repo, "ls-files", "--others", "--exclude-standard", "-z").stdout
    )
    dirty_paths = sorted(set(diff_head) | set(untracked))
    if dirty_paths:
        ad = parse_z_paths(
            run_git(
                repo, "diff", "--no-renames", "--diff-filter=AD", "--name-only", "-z", "HEAD"
            ).stdout
        )
        return ("worktree", dirty_paths, set(ad) | set(untracked), None, None)

    # Clean working tree: auto-fallback to `<merge-base>..HEAD`.
    if is_shallow(repo):
        return ("shallow-clean", [], set(), "shallow clone on clean tree (fail-closed)", None)
    base_sha = resolve_default_base(repo, "HEAD")
    if not base_sha:
        return ("clean-no-base", [], set(), "could not resolve merge-base (fail-closed)", None)
    branch_paths = parse_z_paths(
        run_git(repo, "diff", "--no-renames", "--name-only", "-z", f"{base_sha}..HEAD").stdout
    )
    ad = parse_z_paths(
        run_git(
            repo, "diff", "--no-renames", "--diff-filter=AD", "--name-only", "-z", f"{base_sha}..HEAD"
        ).stdout
    )
    return (f"{base_sha[:12]}..HEAD", sorted(set(branch_paths)), set(ad), None, None)


def collect_prepush_stdin_changes(
    repo: Path, stdin_text: str
) -> tuple[str, list[str], set[str], str | None, str | None] | None:
    """Parse Git `pre-push` stdin lines (`<local_ref> <local_sha> <remote_ref> <remote_sha>`).

    Returns `None` when `stdin_text` contains no ref updates so callers can fall
    back to `collect_changes`.
    """
    raw_lines = [line.strip() for line in stdin_text.splitlines() if line.strip()]
    if not raw_lines:
        return None

    updates: list[tuple[str, str, str, str]] = []
    for line in raw_lines:
        parts = line.split()
        if len(parts) != 4:
            return ("prepush-stdin", [], set(), f"malformed pre-push line (fail-closed)", None)
        updates.append((parts[0], parts[1], parts[2], parts[3]))

    if all(local_sha == ZERO_SHA for _, local_sha, _, _ in updates):
        return ("prepush(delete-only)", [], set(), None, "delete-only push")

    changed: set[str] = set()
    added_deleted: set[str] = set()
    scope_parts: list[str] = []

    for local_ref, local_sha, _remote_ref, remote_sha in updates:
        if local_sha == ZERO_SHA:
            continue
        local_commit = rev_parse_commit(repo, local_sha)
        if local_commit is None:
            return (
                "prepush-stdin",
                [],
                set(),
                f"unresolvable local ref {local_ref} ({local_sha[:12]}) (fail-closed)",
                None,
            )

        if remote_sha != ZERO_SHA and rev_parse_commit(repo, remote_sha) is not None:
            rev_range = f"{remote_sha}..{local_commit}"
            scope_parts.append(f"{remote_sha[:12]}..{local_commit[:12]}")
            changed.update(
                parse_z_paths(
                    run_git(repo, "diff", "--no-renames", "--name-only", "-z", rev_range).stdout
                )
            )
            added_deleted.update(
                parse_z_paths(
                    run_git(
                        repo,
                        "diff",
                        "--no-renames",
                        "--diff-filter=AD",
                        "--name-only",
                        "-z",
                        rev_range,
                    ).stdout
                )
            )
            continue

        # New remote ref (remote_sha == ZERO_SHA) or unseen remote SHA.
        if is_shallow(repo):
            return ("prepush-stdin", [], set(), "shallow clone on new ref push (fail-closed)", None)
        unpushed = run_git(repo, "rev-list", local_commit, "--not", "--remotes")
        if unpushed.returncode != 0:
            return (
                "prepush-stdin",
                [],
                set(),
                "failed to enumerate unpushed commits (fail-closed)",
                None,
            )
        if not unpushed.stdout.strip():
            # Pushing a branch/tag pointing at a commit already on a remote.
            scope_parts.append(f"{local_commit[:12]}(existing)")
            continue

        base_sha = resolve_default_base(repo, local_commit)
        if not base_sha:
            return (
                "prepush-stdin",
                [],
                set(),
                f"no merge-base for new ref {local_ref} (fail-closed)",
                None,
            )
        rev_range = f"{base_sha}..{local_commit}"
        scope_parts.append(f"{base_sha[:12]}..{local_commit[:12]}")
        changed.update(
            parse_z_paths(
                run_git(repo, "diff", "--no-renames", "--name-only", "-z", rev_range).stdout
            )
        )
        added_deleted.update(
            parse_z_paths(
                run_git(
                    repo,
                    "diff",
                    "--no-renames",
                    "--diff-filter=AD",
                    "--name-only",
                    "-z",
                    rev_range,
                ).stdout
            )
        )

    scope = "prepush(" + ",".join(dict.fromkeys(scope_parts)) + ")"
    return (scope, sorted(changed), added_deleted, None, None)


def load_workspace_graph(repo: Path) -> tuple[dict[str, str], dict[str, set[str]], str]:
    """Return `(pkg_to_rel_dir, rev_deps, root_pkg_name)` across all `workspace_members`."""
    out = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"],
        cwd=repo,
        text=True,
    )
    meta = json.loads(out)
    ws_root = Path(meta["workspace_root"]).resolve()
    member_ids = set(meta["workspace_members"])
    pkgs = [p for p in meta["packages"] if p["id"] in member_ids]
    names = {p["name"] for p in pkgs}
    pkg_dir: dict[str, str] = {}
    rev: dict[str, set[str]] = {p["name"]: set() for p in pkgs}
    root_pkg = ""
    for p in pkgs:
        manifest_dir = Path(p["manifest_path"]).resolve().parent
        rel = manifest_dir.relative_to(ws_root).as_posix()
        rel = "" if rel == "." else rel
        pkg_dir[p["name"]] = rel
        if rel == "":
            root_pkg = p["name"]
        for dep in p["dependencies"]:
            if dep["name"] in names:
                rev[dep["name"]].add(p["name"])
    return pkg_dir, rev, root_pkg


def reverse_closure(seeds: set[str], rev: dict[str, set[str]]) -> set[str]:
    visited = set(seeds)
    stack = list(seeds)
    while stack:
        cur = stack.pop()
        for dependent in rev.get(cur, ()):
            if dependent not in visited:
                visited.add(dependent)
                stack.append(dependent)
    return visited


def is_pure_doc(path: str) -> bool:
    if path in PURE_DOC_FILES or path.startswith("LICENSE"):
        return True
    if path.startswith(".claude/"):
        return True
    if path.startswith("docs/") and path.endswith(".md") and path not in CODE_TESTED_DOCS:
        return True
    return False


def plan_selection(
    scope: str,
    paths: list[str],
    added_deleted: set[str],
    fail_closed: str | None,
    skip_reason: str | None,
    pkg_dir: dict[str, str],
    rev: dict[str, set[str]],
    root_pkg: str,
    *,
    prepush: bool = False,
    prepush_mode: str = "1",
) -> dict[str, Any]:
    """Compute the deterministic test execution plan from changed paths."""
    all_pkgs = sorted(pkg_dir.keys())

    if fail_closed:
        return {
            "scope": scope,
            "mode": "full-workspace",
            "reason": fail_closed,
            "packages": all_pkgs,
            "nextest_expr": None,
            "run_doctests": prepush,
            "run_scripts": False,
            "run_tool_drift": False,
            "run_evals_hygiene": False,
            "paths": paths,
        }

    if not paths:
        return {
            "scope": scope,
            "mode": "skip",
            "reason": skip_reason or "no changed files",
            "packages": [],
            "nextest_expr": None,
            "run_doctests": False,
            "run_scripts": False,
            "run_tool_drift": False,
            "run_evals_hygiene": False,
            "paths": [],
        }

    subcrates = sorted(((d, name) for name, d in pkg_dir.items() if d), key=lambda x: -len(x[0]))

    global_workspace = False
    global_reasons: list[str] = []
    affected_pkgs: set[str] = set()
    root_binaries: set[str] = set()
    extra_exprs: list[str] = []
    reasons: list[str] = []
    run_scripts = False
    run_tool_drift = False
    run_evals_hygiene = False
    need_doctests = False
    all_docs = True

    for p in paths:
        if is_pure_doc(p):
            continue
        all_docs = False

        if p in GLOBAL_FILES or p.startswith(".cargo/"):
            global_workspace = True
            global_reasons.append(f"global:{p}")
            continue

        if p in CI_TOOL_FILES or p.startswith(".github/") or p.startswith(".flox/"):
            global_workspace = True
            run_scripts = True
            run_tool_drift = True
            global_reasons.append(f"ci/tools:{p}")
            continue

        if p in CODE_TESTED_DOCS:
            extra_exprs.append(f"(package({root_pkg}) & binary(=integration) & test(traceability::))")
            reasons.append(f"traceability:{p}")
            continue

        if p.startswith("scripts/"):
            run_scripts = True
            if p in ("scripts/check_tool_drift.py", "scripts/test_tool_drift.py"):
                run_tool_drift = True
            reasons.append(f"scripts:{p}")
            continue

        if p.startswith("evals/"):
            run_evals_hygiene = True
            if p.startswith("evals/corpus/") or p in ("evals/capabilities.toml", "evals/README.md"):
                root_binaries.add("hook_evals")
            reasons.append(f"evals:{p}")
            continue

        matched_sub = False
        for d, name in subcrates:
            prefix = d + "/"
            if p.startswith(prefix):
                matched_sub = True
                sub_rel = p[len(prefix) :]
                if sub_rel.startswith("tests/"):
                    affected_pkgs.add(name)
                    if prepush and p in added_deleted and p.endswith(".rs"):
                        extra_exprs.append(
                            f"(package({root_pkg}) & binary(=integration) & test(workspace_edges::))"
                        )
                    reasons.append(f"tests-only:{name}")
                else:
                    closed = reverse_closure({name}, rev)
                    affected_pkgs |= closed
                    if name == "bitrot-sanitation-core":
                        need_doctests = True
                    reasons.append(f"crate:{name}->+{len(closed)}")
                break
        if matched_sub:
            continue

        if p.startswith("src/"):
            affected_pkgs.add(root_pkg)
            reasons.append(f"crate:{root_pkg}")
            continue

        if p.startswith("tests/integration/") or p.startswith("tests/fixtures/harness-config/"):
            root_binaries.add("integration")
            reasons.append("root-test:integration")
            continue

        if (
            p.startswith("tests/p05/")
            or p.startswith("tests/worktree_support/")
            or p.startswith("tests/fixtures/bin/")
            or p == "tests/support/p05.rs"
        ):
            root_binaries.add("p05")
            if p in added_deleted and p.startswith("tests/p05/") and p.endswith(".rs"):
                extra_exprs.append(
                    f"(package({root_pkg}) & binary(=integration) & test(workspace_edges::))"
                )
            reasons.append("root-test:p05")
            continue

        if p.startswith("tests/hook_evals/"):
            root_binaries.add("hook_evals")
            if p in added_deleted and p.endswith(".rs"):
                extra_exprs.append(
                    f"(package({root_pkg}) & binary(=integration) & test(workspace_edges::))"
                )
            reasons.append("root-test:hook_evals")
            continue

        if p.startswith("tests/support/") or p.startswith("tests/proptest-regressions/"):
            root_binaries |= {"integration", "p05", "hook_evals"}
            reasons.append("root-test:support")
            continue

        if p.startswith("tests/fixtures/hooks/"):
            affected_pkgs.add("bitrot-sanitation-core")
            root_binaries |= {"integration", "hook_evals"}
            reasons.append("fixtures:hooks")
            continue

        if p.startswith("tests/fixtures/skill/"):
            affected_pkgs |= reverse_closure({"bitrot-sanitation-setup"}, rev)
            reasons.append("fixtures:skill")
            continue

        global_workspace = True
        global_reasons.append(f"unclassified:{p}")

    if all_docs:
        return {
            "scope": scope,
            "mode": "skip",
            "reason": "docs-only changes",
            "packages": [],
            "nextest_expr": None,
            "run_doctests": False,
            "run_scripts": False,
            "run_tool_drift": False,
            "run_evals_hygiene": False,
            "paths": paths,
        }

    # Outer loop default (`BROT_PREPUSH_TESTS=1`): any non-doc push runs the
    # full active workspace + doctests (plus any impacted Python/eval checks).
    if prepush and prepush_mode != "changed":
        reason_parts = list(dict.fromkeys(global_reasons + reasons))
        return {
            "scope": scope,
            "mode": "full-workspace",
            "reason": "prepush-full(" + ", ".join(reason_parts) + ")",
            "packages": all_pkgs,
            "nextest_expr": None,
            "run_doctests": True,
            "run_scripts": run_scripts,
            "run_tool_drift": run_tool_drift,
            "run_evals_hygiene": run_evals_hygiene,
            "paths": paths,
        }

    if global_workspace:
        return {
            "scope": scope,
            "mode": "full-workspace",
            "reason": ", ".join(dict.fromkeys(global_reasons)),
            "packages": all_pkgs,
            "nextest_expr": None,
            "run_doctests": prepush,
            "run_scripts": run_scripts,
            "run_tool_drift": run_tool_drift,
            "run_evals_hygiene": run_evals_hygiene,
            "paths": paths,
        }

    clauses: list[str] = []
    if root_pkg in affected_pkgs:
        for pkg in sorted(affected_pkgs):
            clauses.append(f"package({pkg})")
    else:
        for pkg in sorted(affected_pkgs):
            clauses.append(f"package({pkg})")
        if root_binaries:
            bin_clauses = " | ".join(f"binary(={b})" for b in sorted(root_binaries))
            clauses.append(f"(package({root_pkg}) & ({bin_clauses}))")
        for ex in dict.fromkeys(extra_exprs):
            clauses.append(ex)

    expr = " | ".join(clauses) if clauses else None
    pkgs_list = sorted(affected_pkgs | ({root_pkg} if (root_binaries or extra_exprs) else set()))
    return {
        "scope": scope,
        "mode": "targeted",
        "reason": ", ".join(dict.fromkeys(reasons)),
        "packages": pkgs_list,
        "nextest_expr": expr,
        "run_doctests": prepush and (need_doctests or bool(pkgs_list)),
        "run_scripts": run_scripts,
        "run_tool_drift": run_tool_drift,
        "run_evals_hygiene": run_evals_hygiene,
        "paths": paths,
    }


def format_rationale(plan: dict[str, Any]) -> str:
    target_desc: list[str] = []
    if plan["mode"] == "skip":
        target_desc.append("none")
    elif plan["mode"] == "full-workspace":
        target_desc.append("workspace(all)")
    elif plan["nextest_expr"]:
        target_desc.append(f"nextest[{plan['nextest_expr']}]")

    if plan["run_doctests"]:
        target_desc.append("doctests")
    if plan["run_scripts"]:
        target_desc.append("test-scripts")
    if plan["run_tool_drift"]:
        target_desc.append("check-tool-drift")
    if plan["run_evals_hygiene"]:
        target_desc.append("evals-hygiene")

    return (
        f"[test-changed] scope={plan['scope']} | reason={plan['reason']} "
        f"| targets={'+'.join(target_desc)}"
    )


def clean_child_env(base_env: dict[str, str] | None = None) -> dict[str, str]:
    """Scrub Git repo-selection env vars and apply the macOS `xcrun -f git` fast-path."""
    env = dict(os.environ if base_env is None else base_env)
    for key in GIT_REPO_ENV_VARS:
        env.pop(key, None)
    if sys.platform == "darwin" and shutil.which("git", path=env.get("PATH")) == "/usr/bin/git":
        try:
            real_git = subprocess.check_output(["xcrun", "-f", "git"], text=True).strip()
            if real_git and real_git != "/usr/bin/git":
                env["PATH"] = f"{os.path.dirname(real_git)}:{env.get('PATH', '')}"
        except (OSError, subprocess.CalledProcessError):
            pass
    return env


def main(argv: list[str] | None = None, *, stdin_text: str | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run tests impacted by changed files in bitrot-sanitation."
    )
    parser.add_argument("base", nargs="?", default=None, help="Optional git base ref.")
    parser.add_argument("--dry-run", action="store_true", help="Print plan without running tests.")
    parser.add_argument(
        "--list-packages",
        action="store_true",
        help="Print impacted workspace package names (one per line) and exit.",
    )
    parser.add_argument("--json", action="store_true", dest="as_json", help="Print plan as JSON.")
    parser.add_argument(
        "--prepush",
        action="store_true",
        help="Outer-loop pre-push mode (reads Git pre-push refs from stdin when piped).",
    )
    args = parser.parse_args(argv)

    prepush_mode = os.environ.get("BROT_PREPUSH_TESTS", "1").strip().lower()
    if args.prepush and prepush_mode == "0":
        print("[test-changed] scope=prepush | reason=BROT_PREPUSH_TESTS=0 | targets=skip")
        return 0

    top = run_git(Path.cwd(), "rev-parse", "--show-toplevel")
    if top.returncode != 0 or not top.stdout.strip():
        print("test_changed.py: must run inside a Git repository", file=sys.stderr)
        return 2
    repo = Path(top.stdout.decode("utf-8", errors="replace").strip())

    pkg_dir, rev, root_pkg = load_workspace_graph(repo)

    collected = None
    if args.prepush and args.base is None:
        raw_stdin = stdin_text
        if raw_stdin is None and not sys.stdin.isatty():
            raw_stdin = sys.stdin.read()
        if raw_stdin:
            collected = collect_prepush_stdin_changes(repo, raw_stdin)

    if collected is None:
        collected = collect_changes(repo, args.base)

    scope, paths, added_deleted, fail_closed, skip_reason = collected
    plan = plan_selection(
        scope,
        paths,
        added_deleted,
        fail_closed,
        skip_reason,
        pkg_dir,
        rev,
        root_pkg,
        prepush=args.prepush,
        prepush_mode=prepush_mode,
    )

    if args.as_json:
        print(json.dumps(plan, indent=2))
        return 0

    if args.list_packages:
        for pkg in plan["packages"]:
            print(pkg)
        return 0

    print(format_rationale(plan), flush=True)
    if args.dry_run or plan["mode"] == "skip":
        return 0

    env = clean_child_env()

    if plan["run_tool_drift"]:
        res = subprocess.run([sys.executable, "-B", "scripts/check_tool_drift.py"], cwd=repo, env=env)
        if res.returncode != 0:
            return res.returncode

    if plan["run_scripts"]:
        res = subprocess.run(
            [sys.executable, "-B", "-m", "unittest", "discover", "-s", "scripts", "-p", "test_*.py"],
            cwd=repo,
            env=env,
        )
        if res.returncode != 0:
            return res.returncode

    if plan["run_evals_hygiene"]:
        res = subprocess.run([sys.executable, "-B", "evals/test_hygiene.py"], cwd=repo, env=env)
        if res.returncode != 0:
            return res.returncode
        res = subprocess.run(
            [sys.executable, "-B", "evals/hygiene_check.py", "evals/"], cwd=repo, env=env
        )
        if res.returncode != 0:
            return res.returncode

    if plan["mode"] == "full-workspace" or plan["nextest_expr"]:
        cmd = [
            "cargo",
            "nextest",
            "run",
            "--locked",
            "--workspace",
            "--profile",
            "tdd",
            "--no-tests=pass",
        ]
        if plan["nextest_expr"]:
            cmd.extend(["-E", plan["nextest_expr"]])
        res = subprocess.run(cmd, cwd=repo, env=env)
        if res.returncode != 0:
            return res.returncode

    if plan["run_doctests"]:
        res = subprocess.run(
            ["cargo", "test", "--workspace", "--doc", "--locked"], cwd=repo, env=env
        )
        if res.returncode != 0:
            return res.returncode

    return 0


if __name__ == "__main__":
    sys.exit(main())
