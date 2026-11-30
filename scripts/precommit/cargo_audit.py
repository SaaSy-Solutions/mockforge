#!/usr/bin/env python3
"""Run `cargo audit` over every lockfile of the repository, with audit.toml
as the single source of truth for ignored advisories.

The cargo-audit CLI has no native config-file support, so the pre-commit
hook previously duplicated the ignore list inline. This wrapper reads
audit.toml once and forwards each id as `--ignore`.

The repository has more than one lockfile. Beside the root workspace's, each
workspace that stands alone has its own: the fuzz targets, the example
plugins, the SigV4a regression tests, the vendored signer. Until #1631 the
audit ran over the root's alone, and an advisory in any other gated nothing.
The wrapper now audits each of them with the same ignores, and fails on the
first that has a vulnerability. It also refuses the two ways such a lockfile
goes wrong unseen: one carried by a member of the root workspace, which
cargo never reads, and one cargo would not write as it is for the manifests
it resolves.

With `--file LOCKFILE` among the arguments, that lockfile alone is audited,
as before, and nothing is checked of the others. Any other arguments passed
to this script are appended to each cargo-audit invocation unchanged.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT_LOCKFILE = Path("Cargo.lock")


def load_ignored_ids(config_path: Path) -> list[str]:
    if not config_path.exists():
        return []
    with config_path.open("rb") as f:
        data = tomllib.load(f)
    ids: list[str] = []
    for entry in data.get("advisories", {}).get("ignore", []):
        if isinstance(entry, str):
            ids.append(entry)
        elif isinstance(entry, dict) and "id" in entry:
            ids.append(entry["id"])
    return ids


def resolve_cargo() -> str:
    """Locate the cargo binary.

    The Security Audit CI job sets `CARGO_HOME=/tmp/cargo-mockforge-<run_id>`
    and `dtolnay/rust-toolchain` adds `$CARGO_HOME/bin` to `GITHUB_PATH`.
    That propagates fine for bash steps, but the wrapper here has been
    observed to fail with `FileNotFoundError: 'cargo'` on the self-hosted
    runner anyway (#447 / PR #497 Security Audit) — most likely a
    step-boundary PATH-propagation race where `subprocess.call(["cargo",
    ...])` sees a PATH that does not include the toolchain dir even though
    the previous bash step found cargo fine.

    Falling back to the conventional rustup-managed locations
    (`$CARGO_HOME/bin`, `~/.cargo/bin`) keeps the wrapper working when
    `shutil.which` returns `None`. We only return absolute paths to a
    binary that actually exists and is executable — preserving the
    original ENOENT failure mode for true "no rust toolchain installed"
    environments instead of masking those.
    """
    found = shutil.which("cargo")
    if found:
        return found
    candidates = [
        os.environ.get("CARGO_HOME"),
        os.path.expanduser("~/.cargo"),
    ]
    for base in candidates:
        if not base:
            continue
        candidate = os.path.join(base, "bin", "cargo")
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return "cargo"


def tracked_lockfiles(root: Path) -> list[Path]:
    """Every `Cargo.lock` the repository tracks, relative to `root`, the
    root workspace's own first and the rest by path.

    Outside a git checkout (a source archive, say) the tree is walked
    instead, past what is built or installed rather than written.
    """
    listed = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--", "*Cargo.lock"],
        capture_output=True,
        text=True,
    )
    if listed.returncode == 0 and listed.stdout:
        found = [Path(name) for name in listed.stdout.split("\0") if name]
    else:
        skip = {"target", "node_modules", ".git"}
        found = [
            path.relative_to(root)
            for path in root.rglob("Cargo.lock")
            if not skip & set(path.relative_to(root).parts[:-1])
        ]
    return sorted(found, key=lambda path: (path != ROOT_LOCKFILE, path.parts))


def audit(lockfile: Path | None, ids: list[str], arguments: list[str]) -> int:
    """`cargo audit` over `lockfile`, or over the one of the working
    directory when `None`, ignoring `ids`; `arguments` go as they are."""
    cmd = [resolve_cargo(), "audit"]
    for adv_id in ids:
        cmd.extend(["--ignore", adv_id])
    if lockfile is not None:
        cmd.extend(["--file", lockfile.as_posix()])
    cmd.extend(arguments)
    return subprocess.call(cmd)


def workspace_manifest(directory: Path) -> Path | None:
    """The manifest of the workspace `directory` belongs to, as cargo says;
    `None` where cargo cannot say."""
    located = subprocess.run(
        [
            resolve_cargo(),
            "locate-project",
            "--workspace",
            "--message-format",
            "plain",
        ],
        cwd=directory,
        capture_output=True,
        text=True,
    )
    if located.returncode != 0:
        return None
    said = located.stdout.strip().splitlines()
    return (directory / said[0]).resolve() if said else None


def lockfile_problems(root: Path, lockfiles: list[Path]) -> list[str]:
    """What is wrong with the lockfiles, as lines for the error stream:
    one a member of the root workspace carries, one that is not its own
    workspace's, and one cargo would change for the manifests it resolves.
    """
    problems: list[str] = []
    for lockfile in lockfiles:
        directory = (root / lockfile.parent).resolve()
        workspace = workspace_manifest(directory)
        if workspace is None:
            problems.append(f"{lockfile.as_posix()}: cargo cannot say which workspace it belongs to")
            continue
        if workspace == (root / "Cargo.toml").resolve():
            if lockfile != ROOT_LOCKFILE:
                problems.append(
                    f"{lockfile.as_posix()}: a member of the root workspace carries its own lockfile, "
                    "which cargo never reads"
                )
            continue
        if workspace != (directory / "Cargo.toml").resolve():
            problems.append(
                f"{lockfile.as_posix()}: it sits in a workspace whose manifest is elsewhere "
                f"({workspace}), so it is not that workspace's lockfile"
            )
            continue
        # The dependencies are resolved for this, which is the point: with
        # `--no-deps` there is nothing for `--locked` to check.
        metadata = subprocess.run(
            [
                resolve_cargo(),
                "metadata",
                "--locked",
                "--format-version",
                "1",
            ],
            cwd=directory,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        if metadata.returncode != 0:
            errors = [
                line.strip()
                for line in metadata.stderr.splitlines()
                if line.strip().startswith("error:")
            ]
            # Cargo says so itself when the lockfile is behind: it would have
            # to update it, and `--locked` forbids that. Any other failure
            # (a crate it could not fetch, say) leaves the lockfile unchecked.
            behind = [line for line in errors if "--locked" in line]
            said = (
                "cargo would change it for the manifests it resolves"
                if behind
                else "it could not be checked against the manifests it resolves"
            )
            why = (behind or errors or ["error: cargo metadata --locked failed"])[0]
            problems.append(f"{lockfile.as_posix()}: {said}: {why}")
    return problems


def names_a_lockfile(arguments: list[str]) -> bool:
    """Whether `--file LOCKFILE`, or `--file=LOCKFILE`, is among them."""
    return any(arg == "--file" or arg.startswith("--file=") for arg in arguments)


def main() -> int:
    ids = load_ignored_ids(Path("audit.toml"))
    if names_a_lockfile(sys.argv[1:]):
        # One lockfile is named: it alone, as before.
        return audit(None, ids, sys.argv[1:])
    root = Path.cwd()
    lockfiles = tracked_lockfiles(root)
    for lockfile in lockfiles:
        if lockfile != ROOT_LOCKFILE:
            print(f"auditing {lockfile.as_posix()}", flush=True)
        # The root's is the one `cargo audit` takes by default, as it always did.
        chosen = None if lockfile == ROOT_LOCKFILE else lockfile
        code = audit(chosen, ids, sys.argv[1:])
        if code != 0:
            return code
    problems = lockfile_problems(root, lockfiles)
    for problem in problems:
        print(f"error: {problem}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
