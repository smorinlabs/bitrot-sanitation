#!/usr/bin/env python3
"""Check that every file listing a development tool gives the same version.

Compares mise.toml, the Flox environment in .flox/env/, and any versions pinned in the justfile,
GitHub workflows, install scripts, and nix/ recipes. It only reads files, so it needs neither
mise nor Flox. Run it from the repository's root folder.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

MISE = "mise.toml"
FLOX = ".flox/env/manifest.toml"
LOCK = ".flox/env/manifest.lock"
PIN_FILES = (
    "[Jj]ustfile",
    ".github/**/*.yml",
    ".github/**/*.yaml",
    "scripts/install-*.sh",
)
# Only common pre-release names count as part of a version, so `v0.5.4-x86_64-linux` is still 0.5.4.
VERSION = r"v?(\d+\.\d+\.\d+(?:-(?:alpha|beta|dev|pre|rc)[\w.-]*|\+[\w.]+)?)"
# An entry in the justfile's tool table, such as `lychee:ubi:lycheeverse/lychee@lychee-v0.24.2`.
TABLE_ENTRY = re.compile(rf"(?<![\w:/.-])(?!ubi:)([a-z][\w-]*):[\w:/.-]+@(?:[a-z]+-)?{VERSION}")


def pin_pattern(tool: str) -> re.Pattern[str]:
    """Match `tool@1.2.3`, `tool_1.2.3`, `tool 1.2.3`, `tool_version := "1.2.3"`, `toolVersion: v1.2.3`,
    `tool@<commit> # v1.2.3`, and `tool/releases/download/v1.2.3`."""
    name = re.escape(tool)
    underscored = re.escape(tool.replace("-", "_"))
    return re.compile(
        rf"(?<![\w.-])(?:{name}(?:-cli)?(?:@[0-9a-f]{{40}} # |(?:[@_ ]|/releases/download/)(?:{name}-)?)"
        rf"|{underscored}_?version\W+){VERSION}",
        re.IGNORECASE,
    )


class UnsupportedLine(Exception):
    pass


def read_table(root: Path, file: str, table: str) -> dict[str, str]:
    """Read the `key = "value"` lines of one TOML table. Python before 3.11 has no TOML reader."""
    values: dict[str, str] = {}
    current = ""
    for line in (root / file).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if header := re.fullmatch(r"\[([^\[\]]+)\](?:\s*#.*)?", line):
            current = header[1]
            if current.startswith(f"{table}."):
                raise UnsupportedLine(f"{file} has a separate table, which this check can't read: {line}")
        elif current == table and line and not line.startswith("#"):
            entry = re.fullmatch(r'("?)([^"=\s]+)\1 = "([^"]*)"', line)
            if not entry:
                raise UnsupportedLine(f'{file} has a line other than `tool = "version"`: {line}')
            values[entry[2]] = entry[3]
    return values


def find_problems(root: Path) -> list[str]:
    problems: list[str] = []

    install: dict[str, dict[str, str]] = {}
    try:
        # `github:owenlamont/ryl` installs `ryl`.
        mise = {re.split("[:/]", k)[-1]: v for k, v in read_table(root, MISE, "tools").items()}
        for key, value in read_table(root, FLOX, "install").items():
            name, _, field = key.partition(".")
            install.setdefault(name, {})[field] = value
    except UnsupportedLine as error:
        return [str(error)]
    lock = json.loads((root / LOCK).read_text(encoding="utf-8"))
    if lock["manifest"]["install"] != install:
        problems.append(f"{LOCK} is older than {FLOX}: run `flox activate` once, then commit both")
        return problems
    resolved = {(package["install_id"], package["system"]): package["version"] for package in lock["packages"]}
    systems = sorted({system for _, system in resolved})
    flox: dict[str, str] = {}
    for name, entry in install.items():
        locked = {system: resolved.get((name, system), "none") for system in systems}
        # A flake names a recipe instead of a version, so compare its lock entries with mise.toml.
        flox[name] = entry.get("version", mise.get(name, "") if "flake" in entry else "")
        wrong = [f"{version} on {system}" for system, version in locked.items() if version != flox[name]]
        if flox[name] and wrong:
            source = MISE if "flake" in entry else FLOX
            problems.append(f"{name} is {flox[name]} in {source} but {LOCK} has {', '.join(wrong)}")

    for tool in sorted(mise.keys() | flox.keys()):
        if tool not in mise or tool not in flox:
            present, absent = (MISE, FLOX) if tool in mise else (FLOX, MISE)
            problems.append(f"{tool} is in {present} but not in {absent}")
            continue
        inexact = [
            f"{file} has {version or 'none'!r}"
            for file, version in ((MISE, mise[tool]), (FLOX, flox[tool]))
            if not re.fullmatch(VERSION, version)
        ]
        if inexact:
            problems.append(f"{tool} needs an exact version: {', '.join(inexact)}")
        elif mise[tool] != flox[tool]:
            problems.append(f"{tool} is {mise[tool]} in {MISE} but {flox[tool]} in {FLOX}")

    known = {tool: version for tool, version in mise.items() if flox.get(tool) == version}
    patterns = {tool: pin_pattern(tool) for tool in known}
    pins: set[tuple[str, str, str]] = set()
    for path in sorted({path for glob in PIN_FILES for path in root.glob(glob)}):
        file, text = path.relative_to(root).as_posix(), path.read_text(encoding="utf-8")
        for tool, pattern in patterns.items():
            pins |= {(tool, file, version) for version in pattern.findall(text)}
        if path.name.lower() == "justfile":
            table = {tool for tool, _ in TABLE_ENTRY.findall(text)}
            for tool in sorted(table - mise.keys() - flox.keys()):
                problems.append(f"{tool} is in {file} but not in {MISE} or {FLOX}")
    # These name the tool in their path: nix/<tool>/flake.nix and scripts/install-<tool>.sh.
    named = [(path.parent.name, path) for path in root.glob("nix/*/flake.nix")]
    named += [(path.stem[len("install-") :], path) for path in root.glob("scripts/install-*.sh")]
    for tool, path in named:
        for version in re.findall(rf'\bversion ?= ?"?{VERSION}', path.read_text(encoding="utf-8")):
            pins.add((tool, path.relative_to(root).as_posix(), version))
    for tool, file, version in sorted(pins):
        if tool in known and version != known[tool]:
            problems.append(f"{tool} is {version} in {file} but {known[tool]} in {MISE} and {FLOX}")
    return problems


def main() -> int:
    problems = find_problems(Path.cwd())
    for problem in problems:
        print(f"DRIFT {problem}", file=sys.stderr)
    if problems:
        return 1
    print("Tool versions match in mise.toml, the Flox environment, and the other pins.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
