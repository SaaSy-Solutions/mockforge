#!/usr/bin/env python3
"""
Version-reference drift gate.

Releases bump ``[workspace.package] version`` in Cargo.toml. A few docs quote
that number, and nothing bumped them with it: the README kept recommending
``mockforge:0.3.116`` while releases had reached 0.3.252.

What it checks
--------------

Each reference below must equal the workspace version:

- an exact container tag, ``ghcr.io/saasy-solutions/mockforge:0.3.252``, and
  the registry-less ``image: mockforge:0.3.252`` form used in Kubernetes
  examples
- a Cargo dependency on the CLI, ``mockforge-cli = "0.3.252"``
- the ``"version"`` field of the example health responses in
  docs/KUBERNETES_HEALTH_CHECKS.md

Changelogs, archived docs and generated mdBook output quote old releases on
purpose and are skipped. So is prose: to cite an older release in a sentence,
write it without one of the forms above ("version 0.3.116" rather than
``mockforge:0.3.116``).

Run from the repo root:
    python3 scripts/check_version_refs.py            # check; exit 1 on drift
    python3 scripts/check_version_refs.py --write    # rewrite stale references
    python3 scripts/check_version_refs.py --write --version 1.2.3

``scripts/release.sh`` runs the write form for the version being released,
before ``cargo release`` bumps Cargo.toml.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# (kind, pattern). Each pattern has one capturing group: the quoted version.
PATTERNS = [
    ("container tag", re.compile(r"ghcr\.io/saasy-solutions/mockforge:(\d+\.\d+\.\d+)")),
    ("container tag", re.compile(r"\bimage:\s*mockforge:(\d+\.\d+\.\d+)")),
    ("Cargo dependency", re.compile(r'mockforge-cli = "(\d+\.\d+\.\d+)"')),
]
# Patterns that only mean a version in one file.
FILE_PATTERNS = {
    "docs/KUBERNETES_HEALTH_CHECKS.md": [
        ("example response version", re.compile(r'"version": "(\d+\.\d+\.\d+)"')),
    ],
}

# Release history: every entry names an older version by design. And the
# gate's own test, which needs a stale pin to find.
SKIP_FILES = {
    "CHANGELOG.md",
    "book/src/reference/changelog.md",
    "scripts/tests/test_check_version_refs.py",
}
SKIP_PREFIXES = ("docs/archive/", "book/book/", ".git/", "node_modules/", "target/")

MAX_BYTES = 2 * 1024 * 1024


def workspace_version(root: Path) -> str:
    data = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    return data["workspace"]["package"]["version"]


def is_text(path: Path) -> bool:
    with path.open("rb") as handle:
        return b"\0" not in handle.read(8192)


def tracked_files(root: Path) -> list[Path]:
    """Text files to scan: the tracked ones in a checkout, everything under `root` otherwise."""
    if (root / ".git").exists():
        listed = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"],
            capture_output=True,
            check=False,
        )
        names = listed.stdout.decode("utf-8", "surrogateescape").split("\0") if listed.returncode == 0 else []
    else:
        names = sorted(path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file())

    files = []
    for name in names:
        path = root / name
        if not name or name in SKIP_FILES or name.startswith(SKIP_PREFIXES):
            continue
        if path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_BYTES and is_text(path):
            files.append(path)
    return files


def patterns_for(name: str) -> list[tuple[str, re.Pattern[str]]]:
    return PATTERNS + FILE_PATTERNS.get(name, [])


def with_version(match: re.Match[str], version: str) -> str:
    """The whole match with its captured version replaced."""
    whole = match.group(0)
    start = match.start(1) - match.start(0)
    end = match.end(1) - match.start(0)
    return whole[:start] + version + whole[end:]


def read_text(path: Path) -> str | None:
    try:
        return path.read_bytes().decode("utf-8")
    except UnicodeDecodeError:
        return None


def main() -> int:
    parser = argparse.ArgumentParser(description="Fail when a documented version pin differs from the workspace version.")
    parser.add_argument("--write", action="store_true", help="rewrite stale references instead of only reporting them")
    parser.add_argument("--version", help="expected version (default: the workspace version in Cargo.toml)")
    parser.add_argument("--root", type=Path, default=REPO, help="repository root to scan")
    args = parser.parse_args()

    try:
        expected = args.version or workspace_version(args.root)
    except (OSError, KeyError, tomllib.TOMLDecodeError) as error:
        print(f"version-reference check: ❌ cannot read the workspace version: {error}")
        return 2

    stale: list[tuple[str, int, str, str]] = []
    for path in tracked_files(args.root):
        name = path.relative_to(args.root).as_posix()
        text = read_text(path)
        if text is None:
            continue
        rewritten = text
        for kind, pattern in patterns_for(name):
            for match in pattern.finditer(rewritten):
                if match.group(1) != expected:
                    stale.append((name, rewritten.count("\n", 0, match.start()) + 1, kind, match.group(1)))
            if args.write:
                rewritten = pattern.sub(lambda match: with_version(match, expected), rewritten)
        if args.write and rewritten != text:
            # Bytes in, bytes out: leave the file's line endings as they are.
            path.write_bytes(rewritten.encode("utf-8"))

    total = len(stale)
    if args.write:
        changed = sorted({name for name, _, _, _ in stale})
        print(f"version-reference check: rewrote {total} reference(s) to {expected}")
        for name in changed:
            print(f"  {name}")
        return 0

    if stale:
        print(f"version-reference check: ❌ {total} reference(s) do not match workspace version {expected}\n")
        for name, line, kind, found in stale:
            print(f"  {name}:{line}: {kind} {found}")
        print("\n  Fix: python3 scripts/check_version_refs.py --write")
        return 1

    print(f"version-reference check: ✅ documented version references match workspace version {expected}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
