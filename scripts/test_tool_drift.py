"""Tests for check_tool_drift.py. Standard library only."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_tool_drift

MISE = """
[tools]
just = "1.2.3"
typos = "4.5.6"
"github:someone/ryl" = "0.7.0"
"""
INSTALL = {
    "just": {"pkg-path": "just", "version": "1.2.3"},
    "typos": {"pkg-path": "typos", "version": "4.5.6"},
    "ryl": {"flake": "github:someone/recipes?dir=ryl"},
}
LOCKED = {"just": "1.2.3", "typos": "4.5.6", "ryl": "0.7.0"}


class ToolDriftSpec(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.write("mise.toml", MISE)
        self.write_flox(INSTALL, LOCKED)

    def write(self, name: str, text: str) -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def write_flox(self, install: dict, locked: dict, lock_install: dict | None = None) -> None:
        lines = ["[install]"]
        for name, entry in install.items():
            lines += [f'{name}.{key} = "{value}"' for key, value in entry.items()]
        self.write(".flox/env/manifest.toml", "\n".join(lines))
        lock = {
            "manifest": {"install": install if lock_install is None else lock_install},
            "packages": [
                {"install_id": name, "version": version, "system": system}
                for name, version in locked.items()
                for system in ("aarch64-darwin", "x86_64-linux")
            ],
        }
        self.write(".flox/env/manifest.lock", json.dumps(lock))

    def assert_problem(self, *parts: str) -> None:
        problems = check_tool_drift.find_problems(self.root)
        self.assertEqual(len(problems), 1, problems)
        for part in parts:
            self.assertIn(part, problems[0])

    def test_matching_files_have_no_problems(self) -> None:
        self.assertEqual(check_tool_drift.find_problems(self.root), [])

    def test_different_versions_are_reported(self) -> None:
        self.write("mise.toml", MISE.replace("4.5.6", "4.5.7"))
        self.assert_problem("typos", "4.5.7", "4.5.6")

    def test_a_flake_version_comes_from_the_lock_file(self) -> None:
        self.write_flox(INSTALL, LOCKED | {"ryl": "0.8.0"})
        self.assert_problem("ryl", "0.7.0", "0.8.0")

    def test_the_lock_file_must_resolve_every_system_to_the_listed_version(self) -> None:
        lock_file = self.root / ".flox/env/manifest.lock"
        original = lock_file.read_text(encoding="utf-8")
        for tool in ("just", "ryl"):
            for change in ("different", "missing"):
                with self.subTest(tool=tool, change=change):
                    lock = json.loads(original)
                    first = next(p for p in lock["packages"] if p["install_id"] == tool)
                    if change == "different":
                        first["version"] = "0.0.1"
                    else:
                        lock["packages"].remove(first)
                    lock_file.write_text(json.dumps(lock), encoding="utf-8")
                    self.assert_problem(tool, "manifest.lock", "aarch64-darwin")

    def test_a_tool_missing_from_either_side_is_reported(self) -> None:
        self.write("mise.toml", MISE.replace('just = "1.2.3"\n', ""))
        self.assert_problem("just", "mise.toml")
        self.write("mise.toml", MISE + 'lychee = "0.1.0"\n')
        self.assert_problem("lychee", ".flox/env/manifest.toml")

    def test_a_version_that_is_not_exact_is_reported(self) -> None:
        self.write("mise.toml", MISE.replace("1.2.3", "latest"))
        self.assert_problem("just", "latest", "exact")

    def test_a_flox_package_without_a_version_is_reported(self) -> None:
        install = INSTALL | {"just": {"pkg-path": "just"}}
        self.write_flox(install, LOCKED)
        self.assert_problem("just", "exact")

    def test_an_old_lock_file_is_reported(self) -> None:
        old = INSTALL | {"just": {"pkg-path": "just", "version": "1.2.2"}}
        self.write_flox(INSTALL, LOCKED, lock_install=old)
        self.assert_problem("manifest.lock", "flox activate")

    def test_other_pins_must_match(self) -> None:
        for name, text in {
            "justfile": 'typos_version := "4.5.0"',
            "Justfile": 'cargo_tools := "typos:typos-cli@4.5.0"',
            ".github/workflows/ci.yml": "tool: just@1.2.3,typos@4.5.0,mold@9.9.9",
            ".github/actions/tools/action.yml": 'archive="typos_4.5.0_linux_amd64.tar.gz"',
            ".github/workflows/lint.yaml": f"uses: someone/typos@{'a' * 40} # v4.5.0",
            "scripts/install-typos.sh": "# Install Typos 4.5.0 from upstream",
            "nix/typos/flake.nix": 'version = "4.5.0";',
            ".github/actions/get/action.yml": "curl -L https://github.com/x/typos/releases/download/v4.5.0/t.gz",
            ".github/actions/url/action.yml": 'url="https://github.com/x/typos/releases/download/typos-v4.5.0/a"',
            "scripts/install-typos.sh ": "version=4.5.0",
            ".github/workflows/links.yml": "typosVersion: v4.5.0",
            ".github/workflows/next.yml": "tool: typos@4.5.6-rc1",
            ".github/workflows/build.yml": "tool: typos@4.5.6+x",
        }.items():
            with self.subTest(name=name):
                name = name.strip()
                self.write(name, text)
                pin = next(v for v in ("4.5.6-rc1", "4.5.6+x", "4.5.0") if v in text)
                self.assert_problem("typos", name, f"typos is {pin} in", "4.5.6")
                (self.root / name).unlink()

    def test_similar_names_are_not_mixed_up(self) -> None:
        self.write(
            ".github/workflows/ci.yml",
            "uses: someone/setup-just@v9.9.9\ntool: just-lsp@9.9.9,not-typos@9.9.9",
        )
        self.assertEqual(check_tool_drift.find_problems(self.root), [])

    def test_a_tool_in_the_justfile_table_must_be_in_both_files(self) -> None:
        self.write("Justfile", 'ubi_tools := "lychee:ubi:someone/lychee@lychee-v0.1.0"')
        self.assert_problem("lychee", "Justfile", "mise.toml")

    def test_a_line_the_reader_does_not_support_is_reported(self) -> None:
        self.write("mise.toml", MISE + 'lychee = { version = "0.1.0" }\n')
        self.assert_problem("mise.toml", "lychee = {")
        self.write("mise.toml", MISE + '[tools.lychee]\nversion = "0.1.0"\n')
        self.assert_problem("mise.toml", "[tools.lychee]")

    def test_comments_and_other_tables_are_ignored(self) -> None:
        tools = MISE.replace("[tools]", "[tools] # note")
        self.write("mise.toml", "[env] # note\nX = { a = 1 }\n" + tools + "# note\n\n[settings]\ny = true\n")
        self.assertEqual(check_tool_drift.find_problems(self.root), [])

    def test_an_installer_prefix_is_not_a_tool(self) -> None:
        self.write("Justfile", "# just install-tool ubi:someone/lychee@v0.1.0")
        self.assertEqual(check_tool_drift.find_problems(self.root), [])


if __name__ == "__main__":
    unittest.main()
