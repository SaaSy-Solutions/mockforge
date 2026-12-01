"""The coverage job runs when it cannot fill the pool, reports what it measured, and says what it sent.

It ran for every push to main and filled the disk of the pool twice on
2026-12-01; it runs once a night now and stops before it builds where the
disk is short.

Codecov takes no upload without a token, and from 2026-10-12 every upload of
the coverage job and of the UI tests was refused while its step passed: it
was told not to fail. These guards keep a step from reporting an upload that
did not happen, and keep the numbers of a run where they can be read.
"""

from pathlib import Path
import os
import re
import shutil
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / '.github/workflows'
# Forward slashes: under Git for Windows bash reads a path of the other kind.
SCRIPT = (ROOT / 'scripts/ci/coverage-summary.sh').as_posix()
ROOM = (ROOT / 'scripts/ci/require-disk-room.sh').as_posix()
WITH_TOKEN = "if: env.CODECOV_TOKEN != ''"
WITHOUT_TOKEN = "if: env.CODECOV_TOKEN == ''"
TOKEN = 'CODECOV_TOKEN: ${{ secrets.CODECOV_TOKEN }}'
REPORT = textwrap.dedent('''\
    TN:
    SF:/w/mockforge/crates/mockforge-core/src/lib.rs
    LF:10
    LH:8
    end_of_record
    TN:
    SF:/w/mockforge/crates/mockforge-core/src/other.rs
    LF:5
    LH:5
    end_of_record
    TN:
    SF:/w/mockforge/xtask/src/main.rs
    LF:2
    LH:0
    end_of_record
    TN:
    SF:crates/mockforge-empty/src/lib.rs
    LF:0
    LH:0
    end_of_record
    ''')


def step(text, name):
    for block in re.split(r'(?=^ *- (?:name|uses):)', text, flags=re.M):
        if re.match(r' *- name: ' + re.escape(name) + r'\s*$', block, flags=re.M):
            return block
    raise AssertionError('missing step ' + name)


class CoverageWorkflow(unittest.TestCase):

    def setUp(self):
        self.text = (WORKFLOWS / 'coverage.yml').read_text()

    def test_runs_once_a_night_and_by_hand(self):
        # It ran for every push, and filled the disk of the pool twice on
        # 2026-12-01: the largest build of the pool, from a reclaimed target
        # directory, while the other runners built.
        header = re.search(r'^on:\n(.*?)(?=^\w|\Z)', self.text, flags=re.M | re.S).group(1)
        self.assertEqual(set(re.findall(r'^  ([\w_]+):', header, flags=re.M)),
                         {'schedule', 'workflow_dispatch'})
        self.assertEqual(re.findall(r"cron: '([^']+)'", header), ['17 2 * * *'])

    def test_stops_where_the_disk_cannot_hold_the_build(self):
        stop = step(self.text, 'Stop where the disk cannot hold the build')
        self.assertIn("COVERAGE_MIN_FREE_GB: ${{ vars.MOCKFORGE_COVERAGE_MIN_FREE_GB || '25' }}", stop)
        self.assertIn('bash scripts/ci/require-disk-room.sh "${CARGO_TARGET_DIR:-.}" "$COVERAGE_MIN_FREE_GB"',
                      stop)
        # After the target directory is chosen, before anything is built.
        self.assertLess(self.text.index('- name: Use runner-persistent cargo target on Hetzner'),
                        self.text.index('- name: Stop where the disk cannot hold the build'))
        self.assertLess(self.text.index('- name: Stop where the disk cannot hold the build'),
                        self.text.index('- name: Install cargo-llvm-cov'))

    def test_has_the_time_a_run_from_an_empty_target_directory_takes(self):
        self.assertEqual(re.findall(r'^    timeout-minutes: (\d+)$', self.text, flags=re.M), ['75'])

    def test_uploads_only_with_a_token_and_fails_when_the_upload_does(self):
        upload = step(self.text, 'Upload coverage to Codecov')
        self.assertIn(WITH_TOKEN, upload)
        self.assertIn(TOKEN, upload)
        self.assertIn('files: lcov.info', upload)
        # A search of the checkout sends source files named with "coverage"
        # as reports.
        self.assertIn('disable_search: true', upload)
        self.assertIn('fail_ci_if_error: true', upload)
        notice = step(self.text, 'Say when Codecov has no token')
        self.assertIn(WITHOUT_TOKEN, notice)
        self.assertIn(TOKEN, notice)
        self.assertIn('::notice::', notice)

    def test_puts_its_numbers_in_the_summary_of_the_run(self):
        summary = step(self.text, 'Put the numbers in the summary of the run')
        self.assertIn('scripts/ci/coverage-summary.sh lcov.info "$GITHUB_STEP_SUMMARY"', summary)
        self.assertLess(self.text.index('- name: Generate coverage report'),
                        self.text.index('- name: Put the numbers in the summary of the run'))

    def test_no_step_removes_a_build_where_none_is(self):
        # The instrumented build is in the target namespace of the runner,
        # not under the checkout: the step that removed the second removed
        # nothing, and said it had.
        self.assertNotIn('rm -rf target/llvm-cov-target', self.text)
        self.assertIn('guard-runner-cargo-targets.sh', self.text)

    def test_the_ui_tests_upload_only_with_a_token(self):
        upload = step((WORKFLOWS / 'ci.yml').read_text(), 'Upload coverage')
        self.assertIn(WITH_TOKEN, upload)
        self.assertIn(TOKEN, upload)
        self.assertIn('fail_ci_if_error: true', upload)
        self.assertNotIn('fail_ci_if_error: false', upload)


# Under Windows `bash` may be the launcher of a Linux subsystem, which reads
# the paths of the other kind.
@unittest.skipUnless(os.name != 'nt' and shutil.which('bash') and shutil.which('awk'),
                     'needs bash and awk of the host')
class CoverageSummary(unittest.TestCase):

    def summarize(self, report):
        with tempfile.TemporaryDirectory() as tmp:
            lcov, summary = Path(tmp) / 'lcov.info', Path(tmp) / 'summary.md'
            lcov.write_text(report)
            summary.write_text('## Already here\n')
            result = subprocess.run(
                ['bash', SCRIPT, lcov.as_posix(), summary.as_posix()],
                capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            return summary.read_text()

    def test_a_table_by_crate_and_in_all(self):
        text = self.summarize(REPORT)
        # Appended to what the summary holds already.
        self.assertTrue(text.startswith('## Already here\n## Coverage of main\n'), text)
        self.assertIn('| Crate | Lines | Covered |\n| --- | ---: | ---: |\n', text)
        self.assertIn('| `mockforge-core` | 15 | 86.7% |\n', text)
        # A file outside crates/ is one row; a crate with no lines is none.
        self.assertIn('| `other sources` | 2 | 0.0% |\n', text)
        self.assertNotIn('mockforge-empty', text)
        self.assertEqual(text.count('| **all**'), 1)
        self.assertTrue(text.endswith('| **all** | **17** | **76.5%** |\n'), text)

    def test_a_report_without_lines_is_a_table_with_no_rows(self):
        text = self.summarize('TN:\n')
        self.assertEqual(text, '## Already here\n## Coverage of main\n\n'
                               '| Crate | Lines | Covered |\n| --- | ---: | ---: |\n')

    def test_names_the_two_files_it_needs(self):
        result = subprocess.run(
            ['bash', SCRIPT], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn('usage:', result.stderr)


# Under Windows `bash` may be the launcher of a Linux subsystem, which reads
# the paths of the other kind.
@unittest.skipUnless(os.name != 'nt' and shutil.which('bash'), 'needs bash of the host')
class DiskRoom(unittest.TestCase):

    def ask(self, where, wanted):
        return subprocess.run(['bash', ROOM, where, wanted], capture_output=True, text=True)

    def test_stops_before_it_builds_where_there_is_no_room(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = self.ask(tmp, '999999999')
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('::error::Not enough room:', result.stdout)
        self.assertIn('999999999 wanted', result.stdout)

    def test_goes_on_where_there_is_room_and_says_how_much(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = self.ask(tmp, '0')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('GiB; this job wants 0.', result.stdout)
        self.assertNotIn('::error::', result.stdout + result.stderr)

    def test_says_so_when_it_cannot_read_the_free_space(self):
        result = self.ask('/a-directory-that-is-not-' + 'x' * 40, '1')
        self.assertEqual(result.returncode, 1)
        self.assertIn('could not read the free space', result.stderr)

    def test_refuses_what_is_not_a_whole_number(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = self.ask(tmp, 'twenty')
        self.assertEqual(result.returncode, 2)


if __name__ == '__main__':
    unittest.main()
