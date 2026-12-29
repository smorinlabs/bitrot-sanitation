"""Unit tests for `scripts/test_changed.py` (stdlib only)."""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_changed  # noqa: E402

PKG_DIR = {
    "bitrot-sanitation": "",
    "bitrot-sanitation-core": "crates/core",
    "bitrot-sanitation-setup": "crates/setup",
    "bitrot-sanitation-cli": "crates/cli",
}
REV_DEPS = {
    "bitrot-sanitation-core": {
        "bitrot-sanitation-setup",
        "bitrot-sanitation-cli",
        "bitrot-sanitation",
    },
    "bitrot-sanitation-setup": {"bitrot-sanitation-cli", "bitrot-sanitation"},
    "bitrot-sanitation-cli": {"bitrot-sanitation"},
    "bitrot-sanitation": set(),
}
ROOT_PKG = "bitrot-sanitation"


def plan(
    paths: list[str],
    *,
    added_deleted: set[str] | None = None,
    fail_closed: str | None = None,
    skip_reason: str | None = None,
    prepush: bool = False,
    prepush_mode: str = "1",
) -> dict:
    return test_changed.plan_selection(
        "worktree",
        paths,
        added_deleted or set(),
        fail_closed,
        skip_reason,
        PKG_DIR,
        REV_DEPS,
        ROOT_PKG,
        prepush=prepush,
        prepush_mode=prepush_mode,
    )


class SelectionRulesSpec(unittest.TestCase):
    def test_pure_docs_fast_skip_inner_and_prepush(self) -> None:
        docs = [
            "README.md",
            "PROJECTS.md",
            "CONFORMANCE.md",
            "docs/setup.md",
            "docs/adr/0001-three-plane-state-and-libbrot-boundary.md",
            ".claude/settings.json",
            "LICENSE",
        ]
        for prepush in (False, True):
            p = plan(docs, prepush=prepush, prepush_mode="1")
            self.assertEqual(p["mode"], "skip")
            self.assertEqual(p["reason"], "docs-only changes")
            self.assertFalse(p["run_doctests"])
            self.assertEqual(p["packages"], [])

    def test_code_tested_docs_route_to_traceability_or_prepush_full(self) -> None:
        for doc in ("docs/requirements.md", "docs/design.md"):
            inner = plan([doc])
            self.assertEqual(inner["mode"], "targeted")
            self.assertEqual(
                inner["nextest_expr"],
                "(package(bitrot-sanitation) & binary(=integration) & test(traceability::))",
            )
            self.assertEqual(inner["packages"], ["bitrot-sanitation"])

            prepush_changed = plan([doc], prepush=True, prepush_mode="changed")
            self.assertEqual(prepush_changed["mode"], "targeted")
            self.assertTrue(prepush_changed["run_doctests"])

            prepush_full = plan([doc], prepush=True, prepush_mode="1")
            self.assertEqual(prepush_full["mode"], "full-workspace")
            self.assertTrue(prepush_full["run_doctests"])

    def test_evals_readme_is_not_docs_skip(self) -> None:
        p = plan(["evals/README.md"])
        self.assertEqual(p["mode"], "targeted")
        self.assertTrue(p["run_evals_hygiene"])
        self.assertEqual(p["nextest_expr"], "(package(bitrot-sanitation) & (binary(=hook_evals)))")

        py_only = plan(["evals/scrub.py"])
        self.assertEqual(py_only["mode"], "targeted")
        self.assertTrue(py_only["run_evals_hygiene"])
        self.assertIsNone(py_only["nextest_expr"])

    def test_core_tests_only_does_not_fan_out(self) -> None:
        p = plan(["crates/core/tests/integration/contract_path.rs"])
        self.assertEqual(p["mode"], "targeted")
        self.assertEqual(p["packages"], ["bitrot-sanitation-core"])
        self.assertEqual(p["nextest_expr"], "package(bitrot-sanitation-core)")
        self.assertFalse(p["run_doctests"])

    def test_prepush_changed_new_core_test_triggers_workspace_edges(self) -> None:
        new_file = "crates/core/tests/new_test.rs"
        p = plan([new_file], added_deleted={new_file}, prepush=True, prepush_mode="changed")
        self.assertEqual(p["mode"], "targeted")
        self.assertIn("package(bitrot-sanitation-core)", p["nextest_expr"])
        self.assertIn("test(workspace_edges::)", p["nextest_expr"])
        self.assertTrue(p["run_doctests"])

    def test_crate_src_fans_out_through_reverse_closure(self) -> None:
        core = plan(["crates/core/src/status.rs"])
        self.assertEqual(sorted(core["packages"]), sorted(PKG_DIR.keys()))

        setup = plan(["crates/setup/src/install.rs"])
        self.assertEqual(
            setup["packages"],
            ["bitrot-sanitation", "bitrot-sanitation-cli", "bitrot-sanitation-setup"],
        )

        cli = plan(["crates/cli/src/cloud.rs"])
        self.assertEqual(cli["packages"], ["bitrot-sanitation", "bitrot-sanitation-cli"])

        root = plan(["src/clean_env.rs"])
        self.assertEqual(root["packages"], ["bitrot-sanitation"])

    def test_root_test_binary_narrowing_and_fixtures(self) -> None:
        self.assertEqual(
            plan(["tests/p05/clean_claims.rs"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=p05)))",
        )
        self.assertEqual(
            plan(["tests/worktree_support/mod.rs"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=p05)))",
        )
        self.assertEqual(
            plan(["tests/fixtures/bin/git"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=p05)))",
        )
        self.assertEqual(
            plan(["tests/integration/cli_hook.rs"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=integration)))",
        )
        self.assertEqual(
            plan(["tests/fixtures/harness-config/claude-code/settings.json"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=integration)))",
        )
        self.assertEqual(
            plan(["tests/hook_evals/hook_evals.rs"])["nextest_expr"],
            "(package(bitrot-sanitation) & (binary(=hook_evals)))",
        )

        hooks_fx = plan(["tests/fixtures/hooks/claude-code/SessionStart.json"])
        self.assertEqual(hooks_fx["packages"], ["bitrot-sanitation", "bitrot-sanitation-core"])
        self.assertIn("binary(=hook_evals)", hooks_fx["nextest_expr"])
        self.assertIn("binary(=integration)", hooks_fx["nextest_expr"])
        self.assertNotIn("binary(=p05)", hooks_fx["nextest_expr"])

        skill_fx = plan(["tests/fixtures/skill/skill_stub_cli_v0.12.0.md"])
        self.assertEqual(
            skill_fx["packages"],
            ["bitrot-sanitation", "bitrot-sanitation-cli", "bitrot-sanitation-setup"],
        )

    def test_scripts_route_to_python_only(self) -> None:
        p = plan(["scripts/doctor.py"])
        self.assertEqual(p["mode"], "targeted")
        self.assertTrue(p["run_scripts"])
        self.assertFalse(p["run_tool_drift"])
        self.assertIsNone(p["nextest_expr"])
        self.assertEqual(p["packages"], [])

        drift = plan(["scripts/check_tool_drift.py"])
        self.assertTrue(drift["run_scripts"])
        self.assertTrue(drift["run_tool_drift"])

    def test_global_and_unclassified_fail_closed(self) -> None:
        for path in ("Cargo.toml", "build.rs", ".config/nextest.toml", "unknown/file.xyz"):
            p = plan([path])
            self.assertEqual(p["mode"], "full-workspace", path)
            self.assertIsNone(p["nextest_expr"], path)

        ci = plan(["lefthook.yml"])
        self.assertEqual(ci["mode"], "full-workspace")
        self.assertTrue(ci["run_scripts"])
        self.assertTrue(ci["run_tool_drift"])

    def test_prepush_modes_and_delete_only_skip(self) -> None:
        # Default BROT_PREPUSH_TESTS=1 upgrades any non-doc change to full workspace + doctests.
        p_full = plan(["crates/core/tests/integration/contract_path.rs"], prepush=True, prepush_mode="1")
        self.assertEqual(p_full["mode"], "full-workspace")
        self.assertTrue(p_full["run_doctests"])

        # BROT_PREPUSH_TESTS=changed keeps diff-scoped TIA + doctests.
        p_changed = plan(
            ["crates/core/tests/integration/contract_path.rs"], prepush=True, prepush_mode="changed"
        )
        self.assertEqual(p_changed["mode"], "targeted")
        self.assertEqual(p_changed["nextest_expr"], "package(bitrot-sanitation-core)")
        self.assertTrue(p_changed["run_doctests"])

        # Delete-only push fast-skips in both modes.
        p_del = plan([], skip_reason="delete-only push", prepush=True, prepush_mode="1")
        self.assertEqual(p_del["mode"], "skip")
        self.assertEqual(p_del["reason"], "delete-only push")

    def test_clean_child_env_scrubs_all_git_repo_vars(self) -> None:
        dirty = {key: "/poisoned" for key in test_changed.GIT_REPO_ENV_VARS}
        dirty["PATH"] = "/usr/local/bin:/usr/bin"
        dirty["KEEP_ME"] = "ok"
        cleaned = test_changed.clean_child_env(dirty)
        for key in test_changed.GIT_REPO_ENV_VARS:
            self.assertNotIn(key, cleaned)
        self.assertEqual(cleaned["KEEP_ME"], "ok")


class GitCollectionSpec(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="brot-tia-test-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.origin = self.root / "origin.git"
        self.repo = self.root / "repo"
        self.origin.mkdir()
        self.repo.mkdir()
        self.git(self.origin, "init", "--quiet", "--bare", "-b", "main")
        self.git(self.repo, "init", "--quiet", "-b", "main")
        self.git(self.repo, "remote", "add", "origin", str(self.origin))
        (self.repo / "README.md").write_text("init\n", encoding="utf-8")
        self.commit("init")
        self.git(self.repo, "push", "--quiet", "-u", "origin", "main")

    def git(self, cwd: Path, *args: str) -> str:
        env = test_changed.clean_child_env() | {
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        res = subprocess.run(
            [
                "git",
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                *args,
            ],
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res.returncode, 0, f"git {args}: {res.stderr}")
        return res.stdout.strip()

    def commit(self, msg: str) -> str:
        self.git(self.repo, "add", "--all")
        self.git(self.repo, "commit", "--quiet", "-m", msg)
        return self.git(self.repo, "rev-parse", "HEAD")

    def test_dirty_tree_detects_untracked_and_clean_tree_falls_back_to_merge_base(self) -> None:
        self.git(self.repo, "checkout", "--quiet", "-b", "feat/x")
        (self.repo / "crates/core/tests").mkdir(parents=True)
        (self.repo / "crates/core/tests/new_test.rs").write_text("#[test] fn t() {}\n", encoding="utf-8")
        scope, paths, ad, fail_closed, _ = test_changed.collect_changes(self.repo, None)
        self.assertEqual(scope, "worktree")
        self.assertEqual(paths, ["crates/core/tests/new_test.rs"])
        self.assertIn("crates/core/tests/new_test.rs", ad)
        self.assertIsNone(fail_closed)

        self.commit("add core test")
        scope2, paths2, _, fail_closed2, _ = test_changed.collect_changes(self.repo, None)
        self.assertTrue(scope2.endswith("..HEAD"))
        self.assertEqual(paths2, ["crates/core/tests/new_test.rs"])
        self.assertIsNone(fail_closed2)

    def test_prepush_stdin_handles_delete_only_docs_only_and_code_push(self) -> None:
        # Delete-only push
        del_line = f"(delete) {test_changed.ZERO_SHA} refs/heads/old {'a' * 40}\n"
        res = test_changed.collect_prepush_stdin_changes(self.repo, del_line)
        assert res is not None
        scope, paths, _, fail_closed, skip_reason = res
        self.assertEqual(scope, "prepush(delete-only)")
        self.assertEqual(paths, [])
        self.assertIsNone(fail_closed)
        self.assertEqual(skip_reason, "delete-only push")

        # Docs-only branch push
        self.git(self.repo, "checkout", "--quiet", "-b", "docs/fix")
        (self.repo / "README.md").write_text("updated\n", encoding="utf-8")
        docs_sha = self.commit("update readme")
        line = f"refs/heads/docs/fix {docs_sha} refs/heads/docs/fix {test_changed.ZERO_SHA}\n"
        res2 = test_changed.collect_prepush_stdin_changes(self.repo, line)
        assert res2 is not None
        _, paths2, _, fail_closed2, _ = res2
        self.assertEqual(paths2, ["README.md"])
        self.assertIsNone(fail_closed2)
        self.assertEqual(plan(paths2, prepush=True, prepush_mode="1")["mode"], "skip")

        # Code commit push on existing remote SHA
        (self.repo / "src").mkdir(exist_ok=True)
        (self.repo / "src/lib.rs").write_text("// hi\n", encoding="utf-8")
        code_sha = self.commit("touch lib")
        line3 = f"refs/heads/docs/fix {code_sha} refs/heads/docs/fix {docs_sha}\n"
        res3 = test_changed.collect_prepush_stdin_changes(self.repo, line3)
        assert res3 is not None
        _, paths3, _, fail_closed3, _ = res3
        self.assertEqual(paths3, ["src/lib.rs"])
        self.assertIsNone(fail_closed3)
        self.assertEqual(plan(paths3, prepush=True, prepush_mode="1")["mode"], "full-workspace")

    def test_unborn_head_and_unknown_base_fail_closed(self) -> None:
        empty = self.root / "empty"
        empty.mkdir()
        self.git(empty, "init", "--quiet", "-b", "main")
        _, _, _, fail_unborn, _ = test_changed.collect_changes(empty, None)
        self.assertIsNotNone(fail_unborn)

        _, _, _, fail_base, _ = test_changed.collect_changes(self.repo, "refs/heads/does-not-exist")
        self.assertIsNotNone(fail_base)

    def test_prepush_escape_hatch_prints_rationale_and_exits_zero(self) -> None:
        buf = io.StringIO()
        with mock.patch.dict(os.environ, {"BROT_PREPUSH_TESTS": "0"}):
            with redirect_stdout(buf):
                rc = test_changed.main(["--prepush"])
        self.assertEqual(rc, 0)
        self.assertIn("BROT_PREPUSH_TESTS=0", buf.getvalue())
        self.assertIn("targets=skip", buf.getvalue())

    def test_json_output_and_doctor_prepush_report(self) -> None:
        # Verify --json output from the real repo root is valid JSON.
        repo_root = Path(__file__).resolve().parent.parent
        done = subprocess.run(
            [sys.executable, "-B", "scripts/test_changed.py", "--json", "--dry-run"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        parsed = json.loads(done.stdout)
        self.assertIn("mode", parsed)
        self.assertIn("packages", parsed)


if __name__ == "__main__":
    unittest.main()
