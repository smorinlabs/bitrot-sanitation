#!/usr/bin/env python3
"""Report on the tools and the disk space that builds use. It changes nothing.

Usage, from the repository's root folder: doctor.py <size limit of target/debug in MiB>
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
from pathlib import Path


def output_of(*command: str) -> str:
    try:
        done = subprocess.run(command, capture_output=True, text=True, check=False)
    except OSError:
        return ""
    return done.stdout.strip()


def first_match(pattern: str, text: str) -> str:
    found = re.search(pattern, text, flags=re.MULTILINE)
    return found[1] if found else ""


def folder_mib(path: str) -> int:
    fields = output_of("du", "-sk", path).split()
    return int(fields[0]) // 1024 if fields else 0


def read_if_exists(path: str) -> str:
    return Path(path).read_text(encoding="utf-8") if Path(path).is_file() else ""


def report_tools() -> None:
    pin = first_match(r'^channel = "([^"]+)"', read_if_exists("rust-toolchain.toml"))
    # Without this, rustup downloads the pinned version when it is missing.
    os.environ["RUSTUP_AUTO_INSTALL"] = "0"
    plain = first_match(r"^cargo (\S+)", output_of("cargo", "--version"))
    if not shutil.which("cargo"):
        print("[missing] cargo (https://rustup.rs)")
    elif not plain:
        print(f"[missing] Rust {pin}, which the next build installs")
    elif plain == pin:
        print(f"[ok]      plain `cargo` is the pinned {pin}")
    else:
        print(f"[warn]    plain `cargo` is {plain}, not the pinned {pin}: {shutil.which('cargo')}")
    if shutil.which("lefthook"):
        print("[ok]      lefthook")
    else:
        print("[missing] lefthook, which runs the Git hooks (https://lefthook.dev/install)")
    hook = output_of("git", "rev-parse", "--git-path", "hooks/post-merge")
    if hook and "lefthook" in read_if_exists(hook):
        print("[ok]      cleanup after a version change is on")
    else:
        print("[missing] cleanup after a version change (run `just hooks-install`)")
    pre_push = output_of("git", "rev-parse", "--git-path", "hooks/pre-push")
    if pre_push and "lefthook" in read_if_exists(pre_push):
        print("[ok]      pre-push tests hook is on")
    else:
        print("[missing] pre-push tests hook (run `just hooks-install`)")


def report_build_output(limit_mib: int) -> None:
    size = folder_mib("target/debug")
    if size > limit_mib:
        print(f"[warn]    target/debug is {size:,} MiB, over {limit_mib:,}: run `just clean`")
    else:
        print(f"[ok]      target/debug is {size:,} MiB")


def report_worktrees() -> None:
    print("\nWorktrees (size of target/)")
    listing = output_of("git", "worktree", "list", "--porcelain").splitlines()
    paths = [line.removeprefix("worktree ") for line in listing if line.startswith("worktree ")]
    total = 0
    for index, path in enumerate(paths):
        size = folder_mib(f"{path}/target")
        total += size
        # Git lists the main checkout first, and that one is never a leftover. For the others this
        # is only a hint: a worktree that was just created looks the same as a finished one.
        looks_finished = (
            index > 0
            and os.path.realpath(path) != os.path.realpath(".")
            and output_of("git", "-C", path, "rev-list", "--count", "origin/main..HEAD") == "0"
            and not output_of("git", "-C", path, "status", "--porcelain")
        )
        note = "  looks finished: nothing uncommitted or unmerged" if looks_finished else ""
        print(f"{size:>7,} MiB  {path}{note}")
    print(f"{total:>7,} MiB  total")


if __name__ == "__main__":
    report_tools()
    report_build_output(int(sys.argv[1]))
    report_worktrees()
