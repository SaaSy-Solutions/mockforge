"""The audit wrapper over every lockfile of the repository, without running
cargo-audit or cargo: what it would audit, and what it refuses."""

import importlib.machinery
import importlib.util
import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "precommit" / "cargo_audit.py"
loader = importlib.machinery.SourceFileLoader("cargo_audit", str(SCRIPT))
spec = importlib.util.spec_from_loader(loader.name, loader)
audit = importlib.util.module_from_spec(spec)
loader.exec_module(audit)


def git_listing(*names: str) -> subprocess.CompletedProcess:
    return subprocess.CompletedProcess(
        ["git"], 0, stdout="".join(f"{name}\0" for name in names), stderr=""
    )


def cargo_saying(manifest: str | None, returncode: int = 0) -> subprocess.CompletedProcess:
    said = "" if manifest is None else f"{manifest}\n"
    return subprocess.CompletedProcess(["cargo"], returncode, stdout=said, stderr="")


class TrackedLockfilesTests(unittest.TestCase):
    def test_git_names_them_and_the_root_s_comes_first(self):
        with patch.object(
            audit.subprocess,
            "run",
            return_value=git_listing(
                "examples/b/Cargo.lock", "Cargo.lock", "crates/a/Cargo.lock"
            ),
        ):
            found = audit.tracked_lockfiles(Path("/repo"))
            self.assertEqual(
                found,
                [
                    Path("Cargo.lock"),
                    Path("crates/a/Cargo.lock"),
                    Path("examples/b/Cargo.lock"),
                ],
            )
            # A path is written as the system writes it; the rest is the command.
            self.assertEqual(
                [arg.replace("\\", "/") for arg in audit.subprocess.run.call_args.args[0]],
                ["git", "-C", "/repo", "ls-files", "-z", "--", "*Cargo.lock"],
            )

    def test_outside_git_the_tree_is_walked_past_what_is_built(self):
        with tempfile.TemporaryDirectory() as made:
            root = Path(made)
            for where in [
                "Cargo.lock",
                "examples/p/Cargo.lock",
                "crates/x/target/Cargo.lock",
                "ui/node_modules/pkg/Cargo.lock",
                ".git/Cargo.lock",
            ]:
                (root / where).parent.mkdir(parents=True, exist_ok=True)
                (root / where).touch()
            with patch.object(
                audit.subprocess, "run", return_value=subprocess.CompletedProcess(["git"], 128)
            ):
                found = audit.tracked_lockfiles(root)
        self.assertEqual(found, [Path("Cargo.lock"), Path("examples/p/Cargo.lock")])


class LockfileProblemsTests(unittest.TestCase):
    def answers(self, workspaces: dict[str, str | None], failing: dict[str, str]):
        """A cargo that places each directory's workspace where `workspaces`
        says (by the lockfile's path; `None` for one it cannot place), and
        whose `metadata --locked` fails, saying what is in `failing`, for the
        lockfiles it names."""
        lock_of = {str((Path("/repo") / lock).parent.resolve()): lock for lock in workspaces}

        def run(command, cwd=None, **_):
            if command[1:3] == ["locate-project", "--workspace"]:
                lock = lock_of[str(Path(cwd).resolve())]
                return cargo_saying(workspaces[lock])
            self.assertEqual(command[1], "metadata")
            lock = lock_of[str(Path(cwd).resolve())]
            return subprocess.CompletedProcess(
                ["cargo"], 1 if lock in failing else 0, stdout="", stderr=failing.get(lock, "")
            )

        return run

    def test_a_well_made_set_has_no_problems(self):
        workspaces = {
            "Cargo.lock": "/repo/Cargo.toml",
            "crates/fuzz/Cargo.lock": "/repo/crates/fuzz/Cargo.toml",
            "vendor/s/Cargo.lock": "/repo/vendor/s/Cargo.toml",
        }
        with patch.object(audit.subprocess, "run", side_effect=self.answers(workspaces, {})):
            self.assertEqual(
                audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces))), []
            )

    def test_a_member_of_the_root_workspace_s_own_lockfile_is_refused(self):
        # Cargo never reads it: it is the root's lockfile that governs the member.
        workspaces = {
            "Cargo.lock": "/repo/Cargo.toml",
            "crates/server/Cargo.lock": "/repo/Cargo.toml",
        }
        with patch.object(audit.subprocess, "run", side_effect=self.answers(workspaces, {})):
            problems = audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces)))
        self.assertEqual(len(problems), 1)
        self.assertIn("crates/server/Cargo.lock: a member of the root workspace", problems[0])

    def test_a_lockfile_inside_a_workspace_rooted_elsewhere_is_refused(self):
        workspaces = {
            "Cargo.lock": "/repo/Cargo.toml",
            "examples/p/tools/Cargo.lock": "/repo/examples/p/Cargo.toml",
        }
        with patch.object(audit.subprocess, "run", side_effect=self.answers(workspaces, {})):
            problems = audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces)))
        self.assertEqual(len(problems), 1)
        self.assertIn("whose manifest is elsewhere", problems[0])

    def test_a_lockfile_cargo_would_change_is_refused_with_cargo_s_reason(self):
        workspaces = {
            "Cargo.lock": "/repo/Cargo.toml",
            "crates/fuzz/Cargo.lock": "/repo/crates/fuzz/Cargo.toml",
            "vendor/s/Cargo.lock": "/repo/vendor/s/Cargo.toml",
        }
        cargo_said = (
            "\n    Updating crates.io index\n"
            "error: cannot update the lock file /repo/crates/fuzz/Cargo.lock because "
            "--locked was passed to prevent this\n"
        )
        with patch.object(
            audit.subprocess,
            "run",
            side_effect=self.answers(workspaces, {"crates/fuzz/Cargo.lock": cargo_said}),
        ):
            problems = audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces)))
        self.assertEqual(
            problems,
            [
                "crates/fuzz/Cargo.lock: cargo would change it for the manifests it resolves: "
                "error: cannot update the lock file /repo/crates/fuzz/Cargo.lock because "
                "--locked was passed to prevent this"
            ],
        )

    def test_a_lockfile_cargo_could_not_check_is_said_so_not_mistaken_for_a_stale_one(self):
        workspaces = {
            "Cargo.lock": "/repo/Cargo.toml",
            "crates/fuzz/Cargo.lock": "/repo/crates/fuzz/Cargo.toml",
        }
        with patch.object(
            audit.subprocess,
            "run",
            side_effect=self.answers(
                workspaces,
                {"crates/fuzz/Cargo.lock": "error: failed to download `ahash v0.8.15`\n"},
            ),
        ):
            problems = audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces)))
        self.assertEqual(
            problems,
            [
                "crates/fuzz/Cargo.lock: it could not be checked against the manifests it "
                "resolves: error: failed to download `ahash v0.8.15`"
            ],
        )

    def test_where_cargo_cannot_place_a_lockfile_it_is_said(self):
        workspaces = {"Cargo.lock": "/repo/Cargo.toml", "odd/Cargo.lock": None}
        with patch.object(audit.subprocess, "run", side_effect=self.answers(workspaces, {})):
            problems = audit.lockfile_problems(Path("/repo"), list(map(Path, workspaces)))
        self.assertEqual(
            problems, ["odd/Cargo.lock: cargo cannot say which workspace it belongs to"]
        )


class MainTests(unittest.TestCase):
    def audits(self, calls: list[tuple], codes: list[int]):
        """In place of the script's `audit`: it notes what it was asked to
        audit, and answers with the next of `codes`."""

        def audit_one(lockfile, ids, arguments):
            named = None if lockfile is None else lockfile.as_posix()
            calls.append((named, list(ids), list(arguments)))
            return codes.pop(0)

        return audit_one

    def test_every_lockfile_is_audited_with_the_ignores_and_then_checked(self):
        calls: list[tuple] = []
        lockfiles = [Path("Cargo.lock"), Path("crates/fuzz/Cargo.lock")]
        with (
            patch.object(audit, "load_ignored_ids", return_value=["RUSTSEC-1"]),
            patch.object(audit.sys, "argv", ["cargo_audit.py"]),
            patch.object(audit, "tracked_lockfiles", return_value=lockfiles),
            patch.object(audit, "lockfile_problems", return_value=[]) as checked,
            patch.object(audit, "audit", side_effect=self.audits(calls, [0, 0])),
            redirect_stdout(io.StringIO()) as said,
        ):
            self.assertEqual(audit.main(), 0)
        self.assertEqual(
            calls,
            [
                (None, ["RUSTSEC-1"], []),
                ("crates/fuzz/Cargo.lock", ["RUSTSEC-1"], []),
            ],
        )
        # The root's audit says nothing of itself; each other says which it is.
        self.assertEqual(said.getvalue(), "auditing crates/fuzz/Cargo.lock\n")
        checked.assert_called_once_with(Path.cwd(), lockfiles)

    def test_a_vulnerable_lockfile_fails_the_run_and_stops_it(self):
        calls: list[tuple] = []
        lockfiles = [
            Path("Cargo.lock"),
            Path("crates/fuzz/Cargo.lock"),
            Path("vendor/s/Cargo.lock"),
        ]
        with (
            patch.object(audit, "load_ignored_ids", return_value=[]),
            patch.object(audit.sys, "argv", ["cargo_audit.py"]),
            patch.object(audit, "tracked_lockfiles", return_value=lockfiles),
            patch.object(audit, "lockfile_problems", return_value=[]) as checked,
            patch.object(audit, "audit", side_effect=self.audits(calls, [0, 1])),
            redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(audit.main(), 1)
        self.assertEqual(
            [lock for lock, _, _ in calls], [None, "crates/fuzz/Cargo.lock"]
        )
        checked.assert_not_called()

    def test_a_stray_or_stale_lockfile_fails_the_run_after_the_audits(self):
        calls: list[tuple] = []
        lockfiles = [Path("Cargo.lock"), Path("crates/server/Cargo.lock")]
        with (
            patch.object(audit, "load_ignored_ids", return_value=[]),
            patch.object(audit.sys, "argv", ["cargo_audit.py"]),
            patch.object(audit, "tracked_lockfiles", return_value=lockfiles),
            patch.object(
                audit,
                "lockfile_problems",
                return_value=["crates/server/Cargo.lock: a member of the root workspace"],
            ),
            patch.object(audit, "audit", side_effect=self.audits(calls, [0, 0])),
            redirect_stdout(io.StringIO()),
            redirect_stderr(io.StringIO()) as said,
        ):
            self.assertEqual(audit.main(), 1)
        self.assertEqual(
            said.getvalue(),
            "error: crates/server/Cargo.lock: a member of the root workspace\n",
        )

    def test_a_named_lockfile_is_audited_alone_as_before(self):
        for named in (
            ["--file", "x/Cargo.lock"],
            ["--file=x/Cargo.lock"],
            ["--file=x/Cargo.lock", "--json"],
        ):
            calls: list[tuple] = []
            with (
                patch.object(audit, "load_ignored_ids", return_value=["RUSTSEC-1"]),
                patch.object(audit.sys, "argv", ["cargo_audit.py", *named]),
                patch.object(audit, "tracked_lockfiles") as tracked,
                patch.object(audit, "audit", side_effect=self.audits(calls, [0])),
            ):
                self.assertEqual(audit.main(), 0)
            self.assertEqual(calls, [(None, ["RUSTSEC-1"], list(named))])
            tracked.assert_not_called()

    def test_other_arguments_reach_every_audit(self):
        calls: list[tuple] = []
        with (
            patch.object(audit, "load_ignored_ids", return_value=[]),
            patch.object(audit.sys, "argv", ["cargo_audit.py", "--deny", "warnings"]),
            patch.object(
                audit, "tracked_lockfiles", return_value=[Path("Cargo.lock"), Path("v/Cargo.lock")]
            ),
            patch.object(audit, "lockfile_problems", return_value=[]),
            patch.object(audit, "audit", side_effect=self.audits(calls, [0, 0])),
            redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(audit.main(), 0)
        self.assertEqual(
            [arguments for _, _, arguments in calls], [["--deny", "warnings"], ["--deny", "warnings"]]
        )


if __name__ == "__main__":
    unittest.main()
