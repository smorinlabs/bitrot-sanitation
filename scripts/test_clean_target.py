"""Tests for clean_target.py, seed_target.py, and doctor.py. Standard library only, but they run the real Cargo."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
LAYOUT_FILES = {
    "outside/Cargo.toml": '[package]\nname = "outside"\nversion = "0.1.0"\nedition = "2024"\n',
    "outside/src/lib.rs": "",
    "repo/Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2024"\n\n'
    '[dependencies]\noutside = { path = "../outside" }\n\n[workspace]\n',
    "repo/src/main.rs": "fn main() {}\n",
    "repo/.gitignore": "/target\n/started\n/go\n",
}
# Holds the build open until the test writes `go`, for 30 s at most.
SLOW_BUILD_SCRIPT = """fn main() {
    std::fs::write("started", "").unwrap();
    for _ in 0..600 {
        if std::path::Path::new("go").exists() { return; }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("never released");
}
"""


class WorkspaceCase(unittest.TestCase):
    """Each test gets a workspace with one package, `demo`, which depends on `outside`, a package
    that isn't part of the workspace."""

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="brot-clean-target-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.repo = self.root / "repo"
        for name, text in LAYOUT_FILES.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        shutil.copy(SCRIPTS.parent / "rust-toolchain.toml", self.repo)
        self.env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("CARGO_BUILD_", "CARGO_PROFILE_", "CARGO_TARGET_", "GIT_"))
            and key not in ("RUSTUP_TOOLCHAIN", "RUSTFLAGS", "RUSTC_WRAPPER")
        }
        self.env["CARGO_TERM_COLOR"] = "never"
        cargo_home = self.env.get("CARGO_HOME", str(Path.home() / ".cargo"))
        self.env["PATH"] = f"{cargo_home}/bin:{self.env['PATH']}"
        self.git("init", "--quiet")
        self.build()
        self.commit("first")

    def run_in(self, folder: Path, *command: str, **env: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            command, cwd=folder, env=self.env | env, capture_output=True, text=True, check=False
        )

    def run_in_repo(self, *command: str, **env: str) -> subprocess.CompletedProcess[str]:
        return self.run_in(self.repo, *command, **env)

    def git(self, *args: str) -> None:
        identity = ("-c", "user.name=test", "-c", "user.email=test@example.invalid")
        options = ("-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null")
        done = self.run_in_repo("git", *identity, *options, *args)
        self.assertEqual(done.returncode, 0, done.stderr)

    def commit(self, message: str) -> None:
        self.git("add", "--all")
        self.git("commit", "--quiet", "--message", message)

    def build(self, folder: Path | None = None) -> list[str]:
        """Build, and return the packages that Cargo compiled."""
        done = self.run_in(folder or self.repo, "cargo", "build", "--offline")
        self.assertEqual(done.returncode, 0, done.stderr)
        return sorted(re.findall(r"Compiling (\S+) ", done.stderr))

    def start_held_build(self, message: str) -> subprocess.Popen[bytes]:
        """Commit a build script that waits for the file `go`, and return once it is running."""
        (self.repo / "build.rs").write_text(SLOW_BUILD_SCRIPT, encoding="utf-8")
        self.commit(message)
        build = subprocess.Popen(
            ["cargo", "build", "--offline", "--quiet"], cwd=self.repo, env=self.env
        )
        self.addCleanup(build.wait)
        self.addCleanup((self.repo / "go").touch)
        for _ in range(400):
            if (self.repo / "started").exists():
                break
            time.sleep(0.05)
        self.assertTrue((self.repo / "started").exists(), "the build must have started")
        return build


class CleanTargetSpec(WorkspaceCase):
    def clean(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        return self.run_in_repo(sys.executable, "-B", str(SCRIPTS / "clean_target.py"), *args, **env)

    def after_pull(self) -> str:
        """What the `post-merge` hook in lefthook.yml runs."""
        done = self.clean("version", "HEAD~1", "HEAD")
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def set_version(self, version: str) -> None:
        manifest = self.repo / "Cargo.toml"
        text = manifest.read_text(encoding="utf-8")
        manifest.write_text(
            text.replace('version = "0.1.0"', f'version = "{version}"', 1), encoding="utf-8"
        )

    def test_keeps_outside_packages(self) -> None:
        (self.repo / "notes.md").write_text("", encoding="utf-8")
        self.commit("same version")
        self.after_pull()
        self.assertEqual(self.build(), [], "same version: nothing to clean")

        self.set_version("0.2.0")
        self.build()
        self.commit("new version")
        self.assertIn("version changed", self.after_pull())
        self.assertEqual(self.build(), ["demo"], "new version")

        self.assertEqual(self.clean("workspace").returncode, 0)
        self.assertEqual(self.build(), ["demo"], "`just clean`")

        self.assertEqual(self.clean("all").returncode, 0)
        self.assertEqual(self.build(), ["demo", "outside"], "`just clean-all`")

    def test_refuses_a_folder_that_cargo_did_not_make(self) -> None:
        note = self.root / "notes/debug/keep.md"
        note.parent.mkdir(parents=True)
        note.write_text("", encoding="utf-8")
        for mode in ("workspace", "all"):
            done = self.clean(mode, CARGO_TARGET_DIR=str(self.root / "notes"))
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn("CACHEDIR.TAG", done.stderr)
        self.assertEqual([path.name for path in note.parent.iterdir()], ["keep.md"])
        self.assertTrue((self.repo / "target/debug").is_dir(), "the real one stays too")

    def test_does_not_break_a_running_build(self) -> None:
        self.set_version("0.2.0")
        build = self.start_held_build("new version")

        self.assertIn("a build is running", self.after_pull())

        clean = subprocess.Popen(
            [sys.executable, "-B", str(SCRIPTS / "clean_target.py"), "all"],
            cwd=self.repo,
            env=self.env,
            stdout=subprocess.PIPE,
            text=True,
        )
        assert clean.stdout is not None
        self.addCleanup(clean.stdout.close)
        self.assertIn("Waiting for a running build", clean.stdout.readline())
        self.assertTrue((self.repo / "target/debug").is_dir(), "nothing removed yet")
        (self.repo / "go").touch()
        self.assertEqual(build.wait(), 0, "the build must finish")
        self.assertEqual(clean.wait(), 0)
        self.assertFalse((self.repo / "target").exists())

    def test_doctor_warns_about_a_large_folder(self) -> None:
        doctor = (sys.executable, "-B", str(SCRIPTS / "doctor.py"))
        self.assertIn("[ok]      target/debug", self.run_in_repo(*doctor, "1000").stdout)
        large = self.run_in_repo(*doctor, "-1")
        self.assertEqual(large.returncode, 0, large.stderr)
        self.assertIn("[warn]    target/debug", large.stdout)
        self.assertIn("[missing] cleanup after a version change", large.stdout)
        self.assertIn(f"MiB  {self.repo}", large.stdout)

    def test_doctor_does_not_install_rust(self) -> None:
        empty = self.root / "rustup"
        done = self.run_in_repo(
            sys.executable, "-B", str(SCRIPTS / "doctor.py"), "1000", RUSTUP_HOME=str(empty)
        )
        self.assertIn("[missing] Rust 1.", done.stdout)
        self.assertFalse((empty / "toolchains").exists(), "nothing was installed")


class SeedTargetSpec(WorkspaceCase):
    """`just seed-target`, run in a second worktree of the same repository."""

    def setUp(self) -> None:
        super().setUp()
        self.worktree = self.root / "worktree"
        self.git("worktree", "add", "--quiet", str(self.worktree))

    def seed(self, folder: Path, source: Path) -> subprocess.CompletedProcess[str]:
        return self.run_in(folder, sys.executable, "-B", str(SCRIPTS / "seed_target.py"), str(source))

    def refusal(self, folder: Path, source: Path) -> str:
        done = self.seed(folder, source)
        self.assertNotEqual(done.returncode, 0, done.stdout)
        return done.stderr

    def test_copies_only_outside_packages(self) -> None:
        (self.worktree / "src/main.rs").write_text(
            'fn main() { println!("from the worktree"); }\n', encoding="utf-8"
        )
        done = self.seed(self.worktree, Path("../repo"))
        self.assertEqual(done.returncode, 0, done.stderr)
        left = sorted(path.name for path in (self.worktree / "target").iterdir())
        self.assertEqual(left, [".rustc_info.json", "CACHEDIR.TAG", "debug"])

        self.assertEqual(self.build(self.worktree), ["demo"])
        printed = self.run_in(self.worktree, "target/debug/demo").stdout
        self.assertEqual(printed, "from the worktree\n")
        self.assertEqual(self.build(), [], "the source is intact")

    def test_refuses_unsafe_sources(self) -> None:
        self.assertIn("already has", self.refusal(self.repo, self.worktree))
        self.assertIn("nothing to copy", self.refusal(self.worktree, self.worktree))
        self.assertIn("not a checkout of this", self.refusal(self.worktree, self.root / "outside"))

        build = self.start_held_build("held build")
        self.assertIn("a build is running", self.refusal(self.worktree, self.repo))
        self.assertFalse((self.worktree / "target").exists(), "a refusal leaves nothing behind")
        (self.repo / "go").touch()
        self.assertEqual(build.wait(), 0, "the build must finish")

        # A failure part of the way through must not leave output that Cargo would trust.
        (self.worktree / "Cargo.lock").write_text("not a lock file", encoding="utf-8")
        self.refusal(self.worktree, self.repo)
        self.assertFalse((self.worktree / "target/debug").exists(), "no half-finished output")


if __name__ == "__main__":
    unittest.main()
