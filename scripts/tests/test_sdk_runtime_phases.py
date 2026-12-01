"""A phase of the SDK runtime check that a download cut short is run again after a pause, three times at the most."""
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
POSIX = os.name == "posix"
BASH = shutil.which("bash") if POSIX else None

spec = importlib.util.spec_from_file_location("sdk_runtime", ROOT / "scripts/ci/test_sdk_runtime.py")
runtime = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runtime)

# What Maven said on a GitHub-hosted runner on 2026-11-30, when a plugin did
# not arrive and the integration tests failed for it.
MAVEN = ("[ERROR] \tThe following artifacts could not be resolved: org.apache.maven.plugins:maven-resources-plugin:pom:3.4.0 "
         "(absent): Could not transfer artifact org.apache.maven.plugins:maven-resources-plugin:pom:3.4.0 from/to central "
         "(https://repo.maven.apache.org/maven2)")

# What Maven said on a GitHub-hosted runner on 2026-12-01, twice in a row:
# the registry had been asked too much.
RATED = ("Could not transfer artifact org.apache.maven.plugins:maven-resources-plugin:pom:3.4.0 "
         "from/to central (https://repo.maven.apache.org/maven2): status code: 429, "
         "reason phrase: Too Many Requests (429)")


class OutcomeTest(unittest.TestCase):
    def test_a_download_that_did_not_finish_runs_the_phase_once_more(self):
        # What each package manager says when its registry, or the way to it,
        # did not answer in time.
        for said in [
            MAVEN,
            "ERROR: Could not find a version that satisfies the requirement requests (from mockforge) ... "
            "ReadTimeoutError: HTTPSConnectionPool(host='pypi.org', port=443): Read timed out.",
            "npm ERR! code ETIMEDOUT",
            "go: download github.com/mockforge/sdk-go@v1.0.0: dial tcp: lookup proxy.golang.org on 127.0.0.53:53: "
            "read udp: i/o timeout",
            "FetchError: request to https://registry.npmjs.org/vite/-/vite-5.4.10.tgz failed, reason: read ECONNRESET",
            RATED,
        ]:
            with self.subTest(said=said[:70]):
                self.assertEqual(runtime.outcome(1, 1, said), "again")

    def test_nothing_else_runs_a_phase_again(self):
        # A test that fails has failed, and is not run again; a download that
        # does not finish a third time is not a fourth try; a phase that
        # passed is not run again whatever its output says.
        failed = "Tests run: 3, Failures: 1, Errors: 0, Skipped: 0: testRuntime FAILED"
        self.assertEqual(runtime.outcome(1, 1, failed), "failed")
        self.assertEqual(runtime.outcome(2, 1, MAVEN), "again")
        self.assertEqual(runtime.outcome(runtime.ATTEMPTS, 1, MAVEN), "failed")
        self.assertEqual(runtime.outcome(1, 0, MAVEN), "passed")
        # A download that hung until the phase's limit is a download that did
        # not finish.
        self.assertEqual(runtime.outcome(1, 124, MAVEN), "again")


@unittest.skipUnless(POSIX and BASH, "a phase is run through bash")
class PhasesTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="sdk phases ")
        self.addCleanup(self.tmp.cleanup)
        self.logs = Path(self.tmp.name)
        self.report = {"phases": []}
        self.saved = []
        self.paused = []
        self.run = runtime.phases(self.logs, self.report, lambda: self.saved.append(json.dumps(self.report)),
                                  dict(os.environ), pause=self.paused.append)

    def test_a_cut_short_download_runs_the_phase_once_more_and_keeps_the_first_log(self):
        marker = self.logs / "ran"
        script = (f'if [ ! -e "{marker}" ]; then touch "{marker}"; echo {shlex.quote(MAVEN)}; '
                  'echo "[INFO] BUILD FAILURE"; exit 1; fi; echo "[INFO] BUILD SUCCESS"')
        self.assertEqual(self.run("java-tests", [BASH, "-c", script], self.logs).strip(), "[INFO] BUILD SUCCESS")
        self.assertEqual([(phase["attempt"], phase["exit_code"]) for phase in self.report["phases"]], [(1, 1), (2, 0)])
        self.assertEqual(Path(self.report["phases"][0]["log"]).name, "java-tests.first-attempt.log")
        self.assertIn("Could not transfer", (self.logs / "java-tests.first-attempt.log").read_text())
        self.assertEqual(Path(self.report["phases"][1]["log"]).name, "java-tests.log")
        self.assertEqual(len(self.saved), 2)
        # The second run waits for the registry.
        self.assertEqual(self.paused, [runtime.PAUSE_BEFORE_RETRY[2]])

    def test_a_phase_that_fails_for_another_reason_ends_the_check_with_its_log_named(self):
        script = 'echo "Tests run: 3, Failures: 1"; exit 1'
        with self.assertRaises(SystemExit) as stopped:
            self.run("python-tests", [BASH, "-c", script], self.logs)
        self.assertEqual(str(stopped.exception), f"SDK phase failed; see {self.logs / 'python-tests.log'}")
        self.assertEqual([phase["attempt"] for phase in self.report["phases"]], [1])
        self.assertFalse((self.logs / "python-tests.first-attempt.log").exists())

    def test_a_download_that_does_not_finish_three_times_ends_the_check(self):
        script = f"echo {shlex.quote(MAVEN)}; exit 1"
        with self.assertRaises(SystemExit) as stopped:
            self.run("go-tests", [BASH, "-c", script], self.logs)
        self.assertIn("go-tests.log", str(stopped.exception))
        self.assertEqual([(phase["attempt"], phase["exit_code"]) for phase in self.report["phases"]], [(1, 1), (2, 1), (3, 1)])
        self.assertEqual(self.paused, [30, 120])
        self.assertEqual([Path(phase["log"]).name for phase in self.report["phases"]],
                         ["go-tests.first-attempt.log", "go-tests.second-attempt.log", "go-tests.log"])

    def test_a_registry_that_asks_to_be_asked_later_is_asked_again_after_the_longer_pause(self):
        # Maven Central answered a hosted runner with 429 twice in a row on
        # 2026-12-01. The third run is given the longer pause.
        count = self.logs / "count"
        script = (f'n=$(cat "{count}" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "{count}"; '
                  f'if [ "$n" -lt 3 ]; then echo {shlex.quote(RATED)}; exit 1; fi; echo "[INFO] BUILD SUCCESS"')
        self.assertEqual(self.run("java-tests", [BASH, "-c", script], self.logs).strip(), "[INFO] BUILD SUCCESS")
        self.assertEqual([(phase["attempt"], phase["exit_code"]) for phase in self.report["phases"]], [(1, 1), (2, 1), (3, 0)])
        self.assertEqual(self.paused, [30, 120])
        self.assertIn("429", (self.logs / "java-tests.first-attempt.log").read_text())
        self.assertIn("429", (self.logs / "java-tests.second-attempt.log").read_text())


if __name__ == "__main__":
    unittest.main()
