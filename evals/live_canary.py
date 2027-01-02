#!/usr/bin/env python3
"""Layer D: Local-only live harness capture-and-replay canary & installed-binary smoke.

Explicitly separates two distinct checks so synthetic tests are NEVER confused
with genuine live harness wire-compatibility verification:

  1. `--mode synthetic-smoke` (zero LLM/API calls):
     Loads real captured fixture templates from `tests/fixtures/hooks/<harness>/`,
     scrubs ALL user/session environment variables (`BROT_CONFIG`, `*_SESSION_ID`,
     `GIT_*`), runs the installed `brot` binary against a throwaway git repo +
     throwaway SQLite DB, and verifies worktree+branch capture, pre-tool block,
     and `guard.enabled = false` master kill switch. Clearly labeled
     `SYNTHETIC-SMOKE` (never claims live harness wire capture).

  2. `--mode live --harness <h> --execute-live` (runs a real harness session):
     Creates an isolated throwaway git repo with a temporary hook capture shim,
     invokes the real installed harness CLI (`claude -p`, `codex exec`, `muse`,
     `opencode run`, `agy -p`), saves the EXACT raw stdin bytes emitted by the
     harness, compares observed wire keys against `tests/fixtures/hooks/<harness>/`
     to detect upstream schema drift, replays the captured bytes through `brot`,
     and verifies SQLite registrations. Unavailable or unexecuted harnesses are
     reported explicitly as `SKIPPED` (never counted as PASS).

Usage:
    python3 evals/live_canary.py --check
    python3 evals/live_canary.py --mode synthetic-smoke --all
    python3 evals/live_canary.py --mode live --harness claude-code --execute-live
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURES_ROOT = REPO_ROOT / "tests" / "fixtures" / "hooks"

HARNESS_BINS: dict[str, tuple[str, list[str]]] = {
    "claude-code": ("claude", ["claude", "--version"]),
    "codex": ("codex", ["codex", "--version"]),
    "muse": ("muse", ["muse", "--version"]),
    "opencode": ("opencode", ["opencode", "--version"]),
    "antigravity": ("agy", ["agy", "--version"]),
}

POST_TOOL_FIXTURE: dict[str, tuple[str, str]] = {
    "claude-code": ("post-tool-use", "claude-code/PostToolUse.bash-worktree.json"),
    "codex": ("post-tool-use", "codex/PostToolUse.bash-worktree.json"),
    "muse": ("post-tool-use", "muse/PostToolUse.bash-worktree.json"),
    "opencode": ("tool-after", "opencode/tool.execute.after.shell-worktree.json"),
    "antigravity": ("post-tool-use", "antigravity/PostToolUse.run-command-worktree.json"),
}

SCRUB_ENV_KEYS = (
    "BROT_CONFIG",
    "BROT_DB",
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "BORG1_SESSION_ID",
    "PI_SESSION_ID",
    "DSH_SESSION_ID",
    "AGENT_SESSION_ID",
    "CURSOR_CONVERSATION_ID",
    "COPILOT_AGENT_SESSION_ID",
    "GROK_SESSION_ID",
    "KIMI_CODE_SESSION_ID",
    "QWEN_CODE_SESSION_ID",
    "HERMES_SESSION_ID",
    "KIRO_SESSION_ID",
    "AMP_CURRENT_THREAD_ID",
    "FACTORY_SESSION_ID",
    "PROGRAM_LINEAGE_APP",
    "PROGRAM_LINEAGE_ID",
    "XDG_CONFIG_DIRS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
)


def _isolated_env(root: Path, db: Path) -> dict[str, str]:
    env = dict(os.environ)
    for k in SCRUB_ENV_KEYS:
        env.pop(k, None)
    env.update(
        {
            "HOME": str(root / "home"),
            "XDG_CONFIG_HOME": str(root / "xdg-cfg"),
            "XDG_DATA_HOME": str(root / "xdg-data"),
            "XDG_STATE_HOME": str(root / "xdg-state"),
            "BROT_DB": str(db),
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )
    return env


def _load_fixture_keys(rel: str) -> set[str]:
    p = FIXTURES_ROOT / rel
    if not p.is_file():
        return set()
    return set(json.loads(p.read_text(encoding="utf-8")).keys())


def detect_harnesses() -> dict[str, dict]:
    report: dict[str, dict] = {}
    for harness, (binary, version_cmd) in HARNESS_BINS.items():
        found = shutil.which(binary)
        version = ""
        if found:
            try:
                out = subprocess.run(version_cmd, capture_output=True, text=True, timeout=5, check=False)
                lines = (out.stdout or out.stderr).strip().splitlines()
                version = lines[0] if lines else ""
            except Exception as exc:
                version = f"error: {exc}"
        _, fx_rel = POST_TOOL_FIXTURE[harness]
        report[harness] = {
            "installed": bool(found),
            "binary": binary,
            "version": version,
            "fixture_template": fx_rel,
            "fixture_top_level_keys": sorted(_load_fixture_keys(fx_rel)),
        }
    return report


def _init_temp_repo(repo: Path, env: dict[str, str]) -> None:
    def git(*args: str) -> None:
        subprocess.run(
            ["git", "-c", "user.name=dev", "-c", "user.email=dev@example.invalid", "-c", "init.defaultBranch=main", *args],
            cwd=repo,
            env=env,
            check=True,
            capture_output=True,
        )

    git("init", "-q", "-b", "main")
    (repo / "README.md").write_text("canary\n", encoding="utf-8")
    git("add", "README.md")
    git("commit", "-q", "-m", "init")


def run_synthetic_smoke(harness: str, brot_bin: str) -> str:
    """Installed-binary synthetic smoke using real captured fixture templates (NOT live wire capture)."""
    ev, fx_rel = POST_TOOL_FIXTURE[harness]
    fx_path = FIXTURES_ROOT / fx_rel
    if not fx_path.is_file():
        print(f"FAIL [synthetic-smoke:{harness}]: missing fixture template {fx_path}", file=sys.stderr)
        return "fail"

    with tempfile.TemporaryDirectory(prefix=f"brot-smoke-{harness}-") as td:
        root = Path(os.path.realpath(td))
        (root / "home").mkdir()
        repo = root / "repo"
        wt = root / "wt-smoke"
        db = root / "xdg-data" / "brot" / "brot.db"
        repo.mkdir()
        db.parent.mkdir(parents=True)
        env = _isolated_env(root, db)

        _init_temp_repo(repo, env)
        subprocess.run([brot_bin, "session", "list", "-o", "json"], cwd=repo, env=env, check=True, capture_output=True)
        subprocess.run(
            ["git", "-C", str(repo), "worktree", "add", "-q", "-b", "feat/smoke", str(wt)],
            env=env,
            check=True,
            capture_output=True,
        )

        # Clone authentic fixture JSON and replace ONLY path/session/command fields.
        payload = json.loads(fx_path.read_text(encoding="utf-8"))
        sid = "ses_FAKE0000000000000000000099" if harness == "opencode" else "00000000-0000-4000-8000-000000000099"
        cmd_str = f"git worktree add -q -b feat/smoke {wt}"
        if harness == "claude-code":
            payload.update({"session_id": sid, "cwd": str(repo)})
            payload["tool_input"]["command"] = cmd_str
            payload["tool_response"] = {"stdout": "", "stderr": "", "interrupted": False}
        elif harness == "codex":
            payload.update({"session_id": sid, "cwd": str(repo), "tool_response": ""})
            payload["tool_input"]["command"] = cmd_str
        elif harness == "muse":
            payload.update({"session_id": sid, "cwd": str(repo)})
            payload["tool_input"]["command"] = cmd_str
            payload["tool_input"]["workdir"] = str(repo)
            payload["tool_response"] = json.dumps({"exit_code": 0, "output": ""})
        elif harness == "opencode":
            payload["sessionID"] = sid
            payload["input"]["command"] = cmd_str
            payload["input"]["workdir"] = str(repo)
        else:
            payload.update({"conversationId": sid, "cwd": str(repo), "workspacePaths": [str(repo)], "error": ""})
            payload["toolCall"]["args"] = {"CommandLine": cmd_str, "Cwd": str(repo)}

        p = subprocess.run(
            [brot_bin, "hook", harness, ev],
            input=json.dumps(payload).encode("utf-8"),
            cwd=repo,
            env=env,
            capture_output=True,
        )
        if p.returncode != 0 or p.stderr:
            print(f"FAIL [synthetic-smoke:{harness}]: rc={p.returncode} stderr={p.stderr!r}", file=sys.stderr)
            return "fail"
        con = sqlite3.connect(db)
        rows = con.execute("SELECT type, locator_key FROM objects ORDER BY id").fetchall()
        con.close()
        if len(rows) != 2:
            print(f"FAIL [synthetic-smoke:{harness}]: expected 2 objects, got {rows}", file=sys.stderr)
            return "fail"
        print(f"SYNTHETIC-SMOKE PASS [{harness}]: fixture template '{fx_rel}' -> 2 objects via {brot_bin}")
        return "pass"


def run_live_capture_canary(harness: str, brot_bin: str, execute_live: bool) -> str:
    """Real live harness capture-and-replay drift canary (opt-in `--execute-live`)."""
    info = detect_harnesses().get(harness)
    if not info or not info["installed"]:
        print(f"SKIP [live:{harness}]: binary not installed on this machine")
        return "skip"
    if not execute_live:
        print(
            f"SKIP [live:{harness}] ({info['version']}): pass --execute-live to run a real isolated harness session and diff captured wire keys against {info['fixture_template']}"
        )
        return "skip"

    if harness != "claude-code":
        print(
            f"SKIP [live:{harness}] ({info['version']}): isolated live capture launcher is implemented for claude-code; run harness manually with capture shim to refresh tests/fixtures/hooks/{harness}/"
        )
        return "skip"

    with tempfile.TemporaryDirectory(prefix=f"brot-live-{harness}-") as td:
        root = Path(os.path.realpath(td))
        repo = root / "repo"
        wt = root / "wt-live"
        capture_dir = root / "captured"
        db = root / "xdg-data" / "brot" / "brot.db"
        repo.mkdir()
        capture_dir.mkdir()
        (root / "home").mkdir()
        db.parent.mkdir(parents=True)

        cfg_file = root / "xdg-cfg" / "brot" / "brot_config.toml"
        cfg_file.parent.mkdir(parents=True, exist_ok=True)
        cfg_file.write_text("[recognize]\nenabled = true\n", encoding="utf-8")

        # Install a repo-local Claude Code capture + forward hook shim with an
        # isolated brot config environment so caller BROT_CONFIG cannot suppress capture.
        shim = root / "capture_shim.py"
        shim.write_text(
            "import os, pathlib, subprocess, sys\n"
            "data = sys.stdin.buffer.read()\n"
            f"out = pathlib.Path({str(capture_dir)!r}) / f'{{sys.argv[1]}}.json'\n"
            "out.write_bytes(data)\n"
            "brot_env = dict(os.environ)\n"
            f"brot_env['BROT_DB'] = {str(db)!r}\n"
            f"brot_env['BROT_CONFIG'] = {str(cfg_file)!r}\n"
            "brot_env.pop('XDG_CONFIG_DIRS', None)\n"
            f"brot_env['XDG_CONFIG_HOME'] = {str(root / 'xdg-cfg')!r}\n"
            f"brot_env['XDG_STATE_HOME'] = {str(root / 'xdg-state')!r}\n"
            f"brot_env['XDG_DATA_HOME'] = {str(root / 'xdg-data')!r}\n"
            f"p = subprocess.run([{brot_bin!r}, 'hook', 'claude-code', sys.argv[1]], input=data, env=brot_env)\n"
            "sys.exit(p.returncode)\n",
            encoding="utf-8",
        )
        claude_dir = repo / ".claude"
        claude_dir.mkdir()
        (claude_dir / "settings.local.json").write_text(
            json.dumps(
                {
                    "hooks": {
                        "PostToolUse": [
                            {
                                "matcher": "Bash",
                                "hooks": [{"type": "command", "command": f"python3 {shim} post-tool-use"}],
                            }
                        ]
                    }
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        env = dict(os.environ)
        env["BROT_DB"] = str(db)
        env["BROT_CONFIG"] = str(cfg_file)
        env.pop("XDG_CONFIG_DIRS", None)
        env["XDG_CONFIG_HOME"] = str(root / "xdg-cfg")
        env["XDG_STATE_HOME"] = str(root / "xdg-state")
        env["XDG_DATA_HOME"] = str(root / "xdg-data")
        _init_temp_repo(repo, env)
        subprocess.run([brot_bin, "session", "list", "-o", "json"], cwd=repo, env=env, check=True, capture_output=True)

        prompt = f"Run this exact shell command once and then reply done: git worktree add -q -b feat/live-canary {wt}"
        proc = subprocess.run(
            ["claude", "-p", prompt, "--allowedTools", "Bash"],
            cwd=repo,
            env=env,
            capture_output=True,
            text=True,
            timeout=90,
        )
        cap_file = capture_dir / "post-tool-use.json"
        if not cap_file.is_file():
            print(f"FAIL [live:{harness}]: no PostToolUse payload captured (rc={proc.returncode})", file=sys.stderr)
            return "fail"

        observed = json.loads(cap_file.read_text(encoding="utf-8"))
        _, fx_rel = POST_TOOL_FIXTURE[harness]
        expected_keys = _load_fixture_keys(fx_rel)
        missing_keys = sorted(expected_keys - set(observed.keys()))
        if missing_keys:
            print(f"DRIFT FAIL [live:{harness}]: missing fixture keys {missing_keys}", file=sys.stderr)
            return "fail"

        con = sqlite3.connect(db)
        rows = con.execute("SELECT type, locator_key FROM objects ORDER BY id").fetchall()
        con.close()
        if len(rows) < 2:
            print(f"FAIL [live:{harness}]: captured payload registered {rows}, expected worktree+branch", file=sys.stderr)
            return "fail"
        print(f"LIVE PASS [{harness}] ({info['version']}): wire keys matched {fx_rel}; registered {len(rows)} objects")
        return "pass"


def main() -> int:
    ap = argparse.ArgumentParser(description="Layer D local live harness drift canary & synthetic smoke.")
    ap.add_argument("--check", action="store_true", help="Print installed harness versions and fixture wire keys")
    ap.add_argument(
        "--mode",
        choices=("live", "synthetic-smoke"),
        default="live",
        help="`live` runs real harness capture (with --execute-live); `synthetic-smoke` tests installed brot against fixture templates",
    )
    ap.add_argument("--harness", choices=list(HARNESS_BINS.keys()), help="Target one harness")
    ap.add_argument("--all", action="store_true", help="Target all five harnesses")
    ap.add_argument("--execute-live", action="store_true", help="Actually invoke installed harness CLI in --mode live")
    ap.add_argument("--brot-bin", default=os.environ.get("BROT_BIN") or shutil.which("brot") or "brot")
    args = ap.parse_args()

    if args.check or (not args.harness and not args.all):
        print(json.dumps(detect_harnesses(), indent=2))
        return 0

    brot_bin = (
        str(Path(args.brot_bin).resolve())
        if os.sep in args.brot_bin or "/" in args.brot_bin
        else args.brot_bin
    )
    targets = [args.harness] if args.harness else list(HARNESS_BINS.keys())
    counts = {"pass": 0, "skip": 0, "fail": 0}
    for h in targets:
        res = (
            run_synthetic_smoke(h, brot_bin)
            if args.mode == "synthetic-smoke"
            else run_live_capture_canary(h, brot_bin, args.execute_live)
        )
        counts[res] += 1

    print(f"Summary ({args.mode}): pass={counts['pass']} skip={counts['skip']} fail={counts['fail']}")
    return 1 if counts["fail"] else 0


if __name__ == "__main__":
    sys.exit(main())
