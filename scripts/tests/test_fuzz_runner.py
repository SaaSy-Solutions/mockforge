"""The fuzz runner builds before it times a run, and is green only if the fuzzer ran."""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
RUNNER = ROOT / 'scripts/ci/run_fuzzer.sh'
WORKFLOW = (ROOT / '.github/workflows/fuzz.yml').read_text()
CI = (ROOT / '.github/workflows/ci.yml').read_text()
# Every target the fuzz directory holds, as the workflow runs them.
TARGETS = tuple(sorted(path.stem for path in
                       (ROOT / 'crates/mockforge-core/fuzz/fuzz_targets').glob('*.rs')))
POSIX = os.name == 'posix'
BASH = shutil.which('bash') if POSIX else None

# A stand-in for cargo that answers `fuzz build` and `fuzz run` as a test
# needs and writes down every call. It proves the runner's behaviour, not
# cargo-fuzz's or libFuzzer's; the lines it prints are libFuzzer's own.
FAKE_CARGO = r'''import json, os, sys, time
args = sys.argv[1:]
with open(os.environ['FAKE_CARGO_LOG'], 'a') as log:
    log.write(json.dumps(args) + '\n')
if args[:3] == ['+nightly', 'fuzz', 'build']:
    time.sleep(float(os.environ.get('FAKE_BUILD_SECONDS', '0')))
    sys.exit(int(os.environ.get('FAKE_BUILD_EXIT', '0')))
if args[:3] == ['+nightly', 'fuzz', 'run']:
    # Flush as libFuzzer does: a run stopped in its tracks must have said
    # that it started.
    if os.environ.get('FAKE_INITED', '1') == '1':
        print('#7\tINITED cov: 10 ft: 20 corp: 3/300b lim: 4096 exec/s: 1000 rss: 50Mb', flush=True)
    time.sleep(float(os.environ.get('FAKE_RUN_SECONDS', '0')))
    if os.environ.get('FAKE_INITED', '1') == '1':
        print('Done 1000 runs in 2 second(s)', flush=True)
    sys.exit(int(os.environ.get('FAKE_RUN_EXIT', '0')))
sys.exit(64)
'''


def said(result):
    return result.stdout + result.stderr


@unittest.skipUnless(POSIX and BASH and shutil.which('timeout'),
                     'the runner is a bash script that calls timeout')
class FuzzRunnerBehaviourTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='fuzz runner '); self.root = Path(self.tmp.name)
        self.bin = self.root / 'bin'; self.bin.mkdir()
        self.log = self.root / 'cargo.log'; self.log.touch()
        cargo = self.bin / 'cargo'
        cargo.write_text('#!' + sys.executable + '\n' + FAKE_CARGO, newline=''); cargo.chmod(0o755)

    def tearDown(self): self.tmp.cleanup()

    def fuzz(self, *args, grace='1', **behaviour):
        # One second of grace: the default is sixty, and no test waits that long.
        env = {**os.environ, 'PATH': str(self.bin) + os.pathsep + os.environ['PATH'],
               'FAKE_CARGO_LOG': str(self.log), 'FUZZ_RUN_GRACE': grace,
               **{'FAKE_' + name.upper(): str(value) for name, value in behaviour.items()}}
        started = time.monotonic()
        result = subprocess.run([BASH, str(RUNNER), *args], env=env, cwd=self.root, text=True,
                                capture_output=True, timeout=60)
        return result, time.monotonic() - started

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_the_build_comes_first_and_a_run_that_started_passes(self):
        result, _ = self.fuzz('fuzz_a', '2')
        self.assertEqual(result.returncode, 0, said(result))
        self.assertEqual(self.calls(), [['+nightly', 'fuzz', 'build', 'fuzz_a'],
                                        ['+nightly', 'fuzz', 'run', 'fuzz_a', '--', '-max_total_time=2']])
        self.assertIn('#7\tINITED cov: 10', result.stdout)
        self.assertIn('fuzz_a fuzzed for up to 2 seconds', result.stdout)

    def test_a_build_that_outlives_its_own_limit_fails_and_is_never_fuzzed(self):
        result, _ = self.fuzz('fuzz_a', '1', '1', BUILD_SECONDS=3)
        self.assertEqual(result.returncode, 124)
        self.assertIn('::error::fuzz_a was not built within 1 seconds', said(result))
        self.assertEqual(self.calls(), [['+nightly', 'fuzz', 'build', 'fuzz_a']])

    def test_a_build_that_fails_fails_the_step_with_its_exit_code(self):
        result, _ = self.fuzz('fuzz_a', '1', BUILD_EXIT=101)
        self.assertEqual(result.returncode, 101)
        self.assertIn('::error::fuzz_a did not build (exit 101)', said(result))
        self.assertEqual(len(self.calls()), 1)

    def test_the_duration_cuts_short_the_fuzzing_and_not_the_build(self):
        # Two seconds of building for one second of fuzzing: the build ends.
        result, elapsed = self.fuzz('fuzz_a', '1', BUILD_SECONDS=2)
        self.assertEqual(result.returncode, 0, said(result))
        self.assertEqual(len(self.calls()), 2)
        self.assertGreaterEqual(elapsed, 2)

    def test_a_run_that_never_started_fails_though_its_time_ran_out(self):
        # What #1633 looked like from outside: the time ran out, and nothing
        # had been fuzzed.
        result, elapsed = self.fuzz('fuzz_a', '1', INITED=0, RUN_SECONDS=4)
        self.assertEqual(result.returncode, 1, said(result))
        self.assertIn('::error::fuzz_a did not start fuzzing: no INITED line', said(result))
        self.assertLess(elapsed, 4)

    def test_a_run_that_found_something_fails_the_step(self):
        result, _ = self.fuzz('fuzz_a', '1', RUN_EXIT=1)
        self.assertEqual(result.returncode, 1)
        self.assertIn('::error::fuzz_a started fuzzing but ended with exit 1', said(result))

    def test_a_run_still_going_after_its_time_is_stopped_and_fails_the_step(self):
        result, elapsed = self.fuzz('fuzz_a', '1', RUN_SECONDS=4)
        self.assertEqual(result.returncode, 1, said(result))
        self.assertIn('ended with exit 124 instead of stopping when its time was up', said(result))
        self.assertLess(elapsed, 4)

    def test_a_duration_that_is_not_a_number_of_seconds_is_refused(self):
        for args in (('fuzz_a', '300; echo no'), ('fuzz_a', '0'), ('fuzz_a', '-5', '10'), ('fuzz_a', '10', 'soon')):
            with self.subTest(args=args):
                result, _ = self.fuzz(*args)
                self.assertEqual(result.returncode, 2, said(result))
                self.assertIn('::error::seconds must be a whole number greater than zero', said(result))
        self.assertEqual(self.calls(), [])

    def test_no_duration_is_a_usage_error(self):
        result, _ = self.fuzz('fuzz_a')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('seconds of fuzzing', said(result))
        self.assertEqual(self.calls(), [])


class FuzzRunnerWorkflowTest(unittest.TestCase):
    def test_every_target_of_the_directory_is_fuzzed_through_the_runner(self):
        # One job a target, the target named through the environment, as the
        # duration is, and every target of the directory in the matrix.
        listed = re.findall(r'(?m)^          - (fuzz_\w+)$', WORKFLOW)
        self.assertEqual(sorted(listed), sorted(TARGETS))
        self.assertTrue("run: ../../scripts/ci/run_fuzzer.sh \"$TARGET\" \"$FUZZ_SECONDS\"\n" in WORKFLOW,
                        'fuzz.yml must run each target through scripts/ci/run_fuzzer.sh')
        self.assertTrue('TARGET: ${{ matrix.target }}' in WORKFLOW, 'the target reaches the runner through the environment')
        self.assertTrue("FUZZ_SECONDS: ${{ github.event.inputs.duration || '300' }}" in WORKFLOW,
                        'the duration reaches the runner through the environment')

    def test_the_job_runs_hosted_and_every_night(self):
        # The schedule was switched off while the job waited behind every pull
        # request on the pool. A hosted runner queues behind nothing.
        self.assertIn('\n    runs-on: ubuntu-latest\n', WORKFLOW)
        self.assertNotIn('self-hosted', WORKFLOW)
        self.assertIn("- cron: '17 3 * * *'", WORKFLOW)
        self.assertIn('fail-fast: false', WORKFLOW, 'a target that finds a crash stops no other')

    def test_nothing_wraps_a_build_and_a_run_in_one_timeout_again(self):
        self.assertTrue('cargo +nightly fuzz run' not in WORKFLOW, 'fuzz.yml must not time a build and a run together')
        self.assertTrue('[ $? -eq 124 ]' not in WORKFLOW, 'a run whose time ran out must not count as success by itself')

    def test_the_runner_is_executable_and_ci_proves_it(self):
        if POSIX:
            self.assertTrue(os.access(RUNNER, os.X_OK), 'scripts/ci/run_fuzzer.sh must be committed executable')
        self.assertTrue('python3 scripts/tests/test_fuzz_runner.py' in CI,
                        'the changes job must run this suite')

    def steps(self):
        job = WORKFLOW.split('\njobs:\n', 1)[1].split('    steps:\n', 1)[1]
        found = [step for step in re.split(r'(?=^      - name: )', job, flags=re.M) if step.strip()]
        return {re.match(r'      - name: (.+)\n', step).group(1): step for step in found}

    def test_a_crash_is_counted_kept_and_reported(self):
        # A fuzzer that finds something fails its step, and a step after a
        # failure runs only if its condition says it may. From the fuzzer on,
        # every step says so for all but a cancelled job; until 2026-11-30 none
        # did, so a crash stopped the job at the fuzzer that found it, with
        # nothing uploaded and no issue.
        steps = self.steps()
        names = list(steps)
        for name in names[names.index('Run fuzzer'):]:
            with self.subTest(step=name):
                self.assertIn('if: ${{ !cancelled()', steps[name])
        # The crash files and the issue are for a crash, not for a job that
        # failed another way.
        for name in ('Upload crash artifacts', 'Create issue on crash'):
            self.assertEqual(steps[name].splitlines()[1],
                             "        if: ${{ !cancelled() && steps.check_crashes.outputs.crashes != '0' }}", name)

    def test_the_issue_step_runs_and_opens_one_issue_a_target(self):
        # The action provides `core`; the script that declared it again was a
        # syntax error, and the crash of 2026-12-01 on main got no issue.
        script = self.steps()['Create issue on crash']
        self.assertNotIn("require('@actions/core')", script)
        self.assertIn('search.issuesAndPullRequests', script)
        self.assertIn('is:issue is:open in:title "Fuzz testing discovered" in:title "${target}"', script)
        self.assertIn('if (open.data.total_count > 0)', script)
        self.assertIn('github.rest.issues.create({', script)

    def test_the_job_outlives_its_fuzzers_at_their_own_limits(self):
        # A job cut by its own limit is cancelled, and a cancelled job
        # reports nothing. The limit covers its one target at the limits the
        # runner holds it to, for the default duration, and ten minutes more
        # for the toolchain, cargo-fuzz and the dependencies.
        runner = RUNNER.read_text()
        build = int(re.search(r'build_limit="\$\{3:-(\d+)\}"', runner).group(1))
        grace = int(re.search(r'grace="\$\{FUZZ_RUN_GRACE:-(\d+)\}"', runner).group(1))
        duration = int(re.search(r"github\.event\.inputs\.duration \|\| '(\d+)'", WORKFLOW).group(1))
        limit = int(re.search(r'(?m)^    timeout-minutes: (\d+)$', WORKFLOW).group(1))
        self.assertGreaterEqual(limit * 60, build + duration + grace + 600)


if __name__ == '__main__':
    unittest.main()
