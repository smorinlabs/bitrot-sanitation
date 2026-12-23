#!/usr/bin/env python3
"""Fill a new worktree's target folder with third-party packages compiled in another checkout.

    seed_target.py CHECKOUT

Run it from the root of a worktree that has no target folder yet. It copies the everyday (`dev`)
build output of CHECKOUT, another checkout of this repository, and then removes this workspace's
own packages from the copy, so the worktree always builds its own code. Packages that differ
between the two checkouts are compiled as usual.

It holds CHECKOUT's Cargo locks while it copies, and refuses if a build is running there. The copy
is made in `target/seeding` and moved into place once it is complete, because Cargo would trust a
half-finished one. It deletes only through `cargo clean`.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

from clean_target import release, target_folder, try_locks


class Refused(Exception):
    """A reason not to copy anything."""


def repository(checkout: Path) -> str | None:
    """The Git folder that all checkouts of one repository share, or None outside Git."""
    found = subprocess.run(
        ["git", "-C", str(checkout), "rev-parse", "--path-format=absolute", "--git-common-dir"],
        capture_output=True,
        text=True,
        check=False,
    )
    return found.stdout.strip() if found.returncode == 0 else None


def copy(sources: list[Path], folder: Path) -> None:
    """Copy with times kept, because Cargo compares them. Share disk blocks where possible."""
    flags = ["-cRp"] if sys.platform == "darwin" else ["-a", "--reflink=auto"]
    subprocess.run(["cp", *flags, *map(str, sources), str(folder)], check=True)


def seed(checkout: Path) -> None:
    if repository(checkout) != repository(Path()):
        raise Refused(f"{checkout} is not a checkout of this repository")
    target = target_folder()
    if target.exists():
        raise Refused(f"this checkout already has {target}. To replace it, run `just clean-all`")
    source = target_folder(checkout)
    if not (source / "CACHEDIR.TAG").is_file() or not (source / "debug").is_dir():
        raise Refused(f"nothing to copy: {checkout} has no everyday build. Run `just build` there")

    locks, busy = try_locks(source)
    if busy is not None:
        busy.close()
        release(locks)
        raise Refused(f"a build is running in {checkout}. Try again when it finishes")

    staging = target / "seeding"
    staging.mkdir(parents=True)
    try:
        # Cargo's tag comes first: `cargo clean` needs it to remove an unfinished copy.
        shutil.copy2(source / "CACHEDIR.TAG", target)
        shutil.copy2(source / "CACHEDIR.TAG", staging)
        debug = staging / "debug"
        debug.mkdir()
        # `incremental` holds only this workspace's own output.
        copy([path for path in (source / "debug").iterdir() if path.name != "incremental"], debug)
        subprocess.run(
            ["cargo", "clean", "--workspace", "--target-dir", str(staging)],
            check=True,
        )
        for path in staging.iterdir():
            path.replace(target / path.name)
        staging.rmdir()
    except BaseException:
        subprocess.run(["cargo", "clean", "--target-dir", str(target)], check=False)
        raise
    finally:
        release(locks)


def main(args: list[str]) -> int:
    if len(args) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    # rustup's Cargo comes first, because it uses the version in rust-toolchain.toml.
    cargo_home = os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))
    os.environ["PATH"] = f"{cargo_home}/bin:{os.environ['PATH']}"
    try:
        seed(Path(args[0]))
    except Refused as reason:
        print(f"Nothing copied: {reason}.", file=sys.stderr)
        return 1
    print("Copied the compiled third-party packages. The next build compiles this project's own.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except subprocess.CalledProcessError as err:
        sys.exit(err.returncode)  # The command has already printed why.
