"""Verify the version-reference gate follows the workspace version."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/check_version_refs.py"

CURRENT = "0.3.252"
STALE = "0.3.116"


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text if isinstance(text, bytes) else text.encode("utf-8"))


def make_repo(root, *, version=CURRENT):
    write(root / "Cargo.toml", f'[workspace.package]\nversion = "{version}"\n')
    write(root / "README.md", "# MockForge\n\ndocker pull ghcr.io/saasy-solutions/mockforge:0.3.116\n")
    write(root / "health.md", "image: mockforge:0.3.116\n")
    write(root / "history.md", "Version 0.3.116 moved the admin port.\n")


def run(root, *args):
    # UTF-8 on both sides, so the gate's ✅/❌ survive a Windows pipe.
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root), *args],
        encoding="utf-8",
        env={**os.environ, "PYTHONUTF8": "1"},
        capture_output=True,
        check=False,
    )


class VersionReferenceGateTest(unittest.TestCase):
    def test_matching_references_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            make_repo(root)
            result = run(root, "--version", STALE)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("✅", result.stdout)
            self.assertIn(STALE, result.stdout)

    def test_stale_reference_fails_and_names_the_line(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            make_repo(root)
            before = (root / "README.md").read_bytes()
            result = run(root)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("README.md:3: container tag 0.3.116", result.stdout)
            self.assertIn("health.md:1: container tag 0.3.116", result.stdout)
            self.assertIn("--write", result.stdout)
            self.assertEqual((root / "README.md").read_bytes(), before)

    def test_prose_can_cite_an_older_release(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            make_repo(root)
            result = run(root)
            self.assertNotIn("history.md", result.stdout)

    def test_write_rewrites_every_pin_and_preserves_line_endings(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            make_repo(root)
            write(root / "k8s.md", '    image: mockforge:0.3.116\r\n    name: mockforge\r\n')
            write(root / "docs/KUBERNETES_HEALTH_CHECKS.md", '{"version": "0.2.6"}\n')
            write(root / "README.md", 'mockforge-cli = "0.3.116"\n')

            result = run(root, "--write")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("rewrote 4 reference(s) to 0.3.252", result.stdout)
            self.assertEqual(
                (root / "k8s.md").read_bytes(),
                f'    image: mockforge:{CURRENT}\r\n    name: mockforge\r\n'.encode("utf-8"),
            )
            self.assertEqual(
                (root / "docs/KUBERNETES_HEALTH_CHECKS.md").read_bytes(),
                f'{{"version": "{CURRENT}"}}\n'.encode("utf-8"),
            )
            self.assertEqual((root / "README.md").read_bytes(), f'mockforge-cli = "{CURRENT}"\n'.encode("utf-8"))
            self.assertEqual(run(root).returncode, 0)

    def test_release_history_and_binaries_are_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            make_repo(root)
            write(root / "CHANGELOG.md", "## 0.3.116\n- docker pull ghcr.io/saasy-solutions/mockforge:0.3.116\n")
            write(root / "docs/archive/old.md", "docker pull ghcr.io/saasy-solutions/mockforge:0.3.116\n")
            write(root / "book/book/index.html", "ghcr.io/saasy-solutions/mockforge:0.3.116")
            write(root / "blob.bin", b"ghcr.io/saasy-solutions/mockforge:0.3.116\x00")
            # The gate's fixtures hold stale pins on purpose; in CI the gate
            # scans them too, as tracked files.
            write(
                root / "scripts/tests/test_check_version_refs.py",
                'docker pull ghcr.io/saasy-solutions/mockforge:0.3.116\n',
            )
            write(root / "README.md", f"docker pull ghcr.io/saasy-solutions/mockforge:{CURRENT}\n")
            write(root / "health.md", f"image: mockforge:{CURRENT}\n")

            result = run(root, "--write")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("rewrote 0 reference(s)", result.stdout)
            self.assertIn("0.3.116", (root / "CHANGELOG.md").read_text(encoding="utf-8"))

    def test_missing_workspace_version_is_an_error(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            write(root / "README.md", "no Cargo.toml here\n")
            result = run(root)
            self.assertEqual(result.returncode, 2)
            self.assertIn("cannot read the workspace version", result.stdout)


if __name__ == "__main__":
    unittest.main()
