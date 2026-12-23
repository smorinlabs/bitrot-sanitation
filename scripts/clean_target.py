#!/usr/bin/env python3
"""Remove build output from this checkout's target folder without breaking a running build.

`cargo clean --workspace` waits for a running build, but plain `cargo clean` does not. Before
this script removes a whole folder, it takes the lock files that Cargo holds while it builds.
It deletes only through `cargo clean`, and only in the default `target` folder or in one that has
Cargo's `CACHEDIR.TAG` file. Run it from the workspace root:

    clean_target.py workspace         Remove this workspace's own output in every profile.
                                      Compiled third-party packages stay.
    clean_target.py all               Remove everything.
    clean_target.py version OLD NEW   For a git hook. Remove this workspace's own output if the
                                      project version differs between two commits. Skip it if
                                      a build is running, so git doesn't wait for it.
"""

from __future__ import annotations

import fcntl
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import IO

# Each Cargo profile and the folder it writes to.
PROFILES = {
    "dev": "debug",
    "debugging": "debugging",
    "profiling": "profiling",
    "release": "release",
}


def made_by_cargo(folder: Path) -> bool:
    """Whether this is a Cargo target folder: it has Cargo's tag, or it is the default one."""
    is_default = os.path.realpath(folder) == os.path.realpath("target")
    return is_default or (folder / "CACHEDIR.TAG").is_file()


def target_folder(checkout: Path = Path()) -> Path:
    """The target folder that Cargo really uses in a checkout. Its configuration can move it."""
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=checkout,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    )
    return Path(json.loads(metadata.stdout)["target_directory"])


def try_locks(folder: Path) -> tuple[list[IO[str]], IO[str] | None]:
    """Take every Cargo lock below `folder`, stopping at the first one that a build holds.

    Return the locks taken and the busy one, if any. Lock files sit in `target/debug`, or in
    `target/<platform>/debug` for a cross build.
    """
    held: list[IO[str]] = []
    for depth in ("*", "*/*"):
        for path in sorted(folder.glob(f"{depth}/.cargo*lock")):
            handle = path.open("a")
            try:
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return held, handle
            held.append(handle)
    return held, None


def release(locks: list[IO[str]]) -> None:
    for lock in locks:
        lock.close()


def wait_for_builds(folder: Path) -> list[IO[str]]:
    """Take every Cargo lock below `folder`, waiting for running builds.

    A build takes several locks. Letting go of all of ours before waiting for a busy one means
    that neither side can end up waiting for the other.
    """
    while True:
        held, busy = try_locks(folder)
        if busy is None:
            return held
        release(held)
        print("Waiting for a running build to finish...", flush=True)
        fcntl.flock(busy, fcntl.LOCK_EX)
        busy.close()


def version_changed(old: str, new: str) -> bool:
    """Whether a `version = ` line of the workspace differs between two commits."""
    diff = subprocess.run(
        ["git", "diff", "--no-ext-diff", "--no-color", old, new]
        + ["--", "Cargo.toml", "crates/*/Cargo.toml"],
        capture_output=True,
        text=True,
        check=False,
    )
    return re.search(r"^[-+]version = ", diff.stdout, flags=re.MULTILINE) is not None


def clean_folder(folder: Path) -> None:
    """Remove a whole target folder once no build is using it."""
    locks = wait_for_builds(folder)
    subprocess.run(["cargo", "clean", "--target-dir", str(folder)], check=True)
    release(locks)


def clean_workspace(target: Path) -> None:
    """Remove the workspace's own packages. Cargo waits for a running build by itself here."""
    for profile, folder in PROFILES.items():
        if (target / folder).is_dir():
            subprocess.run(
                ["cargo", "clean", "--workspace", "--profile", profile]
                + ["--target-dir", str(target)],
                check=True,
            )


def main(args: list[str]) -> int:
    mode = args[0] if args else ""
    if (mode, len(args)) not in (("workspace", 1), ("all", 1), ("version", 3)):
        print(__doc__, file=sys.stderr)
        return 2

    if mode == "version" and not version_changed(*args[1:]):
        return 0

    # rustup's Cargo comes first, because it uses the version in rust-toolchain.toml.
    cargo_home = os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))
    os.environ["PATH"] = f"{cargo_home}/bin:{os.environ['PATH']}"

    target = target_folder()
    if not target.is_dir():
        return 0
    if not made_by_cargo(target):
        reason = f"{target} has no CACHEDIR.TAG, so Cargo didn't make it"
        print(f"Nothing removed: {reason}.", file=sys.stderr)
        return 1

    if mode == "all":
        clean_folder(target)
        return 0

    if mode == "version":
        held, busy = try_locks(target)
        release(held)
        if busy is not None:
            busy.close()
            print("The project version changed, but a build is running. Run `just clean` later.")
            return 0
        print("The project version changed: removing this workspace's old output.", flush=True)
        clean_workspace(target)
        return 0

    clean_workspace(target)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except subprocess.CalledProcessError as err:
        sys.exit(err.returncode)  # Cargo has already printed why.
