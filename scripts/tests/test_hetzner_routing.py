"""Static routing guards; never dispatch jobs or contact a runner."""

from pathlib import Path
import json
import os
import re
import subprocess
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / '.github/workflows'
LABELS = ['self-hosted', 'linux', 'x64', 'rust']
ROUTE = '${{ (github.event_name != \'pull_request\' || github.event.pull_request.head.repo.full_name == github.repository) && fromJSON(\'["self-hosted","linux","x64","rust"]\') || \'ubuntu-latest\' }}'
HETZNER = '[self-hosted, linux, x64, rust]'
# The Rust jobs of the CI workflow take their runners from one step of its
# scope job: GitHub-hosted runners, for every event and for a fork's pull
# request whatever it is labelled; the Hetzner pool for a pull request of
# this repository labelled `ci:pool`. They were the other way round until
# 2026-11-30, when the pool was the wait: over five pull requests the lane
# waited 1 to 2 minutes and ran 34 to 43 hosted, and waited up to 93 minutes
# and ran 48 to 55 on the pool.
FROM_SCOPE = '${{ fromJSON(needs.changes.outputs.runners) }}'
SCOPE_ROUTE = {'ci.yml': ['test', 'ui-test', 'warning-gate', 'msrv']}
POOL_LABEL = 'ci:pool'
POOLED = ("${{ github.event_name == 'pull_request' && "
          "contains(github.event.pull_request.labels.*.name, 'ci:pool') }}")
TRUSTED = ("${{ github.event_name != 'pull_request' || "
           "github.event.pull_request.head.repo.full_name == github.repository }}")
# The integration tests left the pool on the same day and on the same terms,
# as the last job of a pull request that still waited for it: over five pull
# requests the job waited from 10 to 42 minutes and then ran from 21 to 36;
# hosted, its first run started within seconds and took 33.
# Its workflow has no scope job to say the runner for it, so the job says it
# itself. The source install smoke left the pool an hour later, on the same
# terms: its last two green runs there took 72 minutes each, two cold release
# builds at two cargo jobs, after the wait.
POOLED_ROUTE = ("${{ (github.event_name == 'pull_request' && "
                "github.event.pull_request.head.repo.full_name == github.repository && "
                "contains(github.event.pull_request.labels.*.name, 'ci:pool')) && "
                "fromJSON('[\"self-hosted\",\"linux\",\"x64\",\"rust\"]') || 'ubuntu-latest' }}")
RELEASE_BINARIES_ROUTE = '${{ matrix.os }}'
RELEASE_HETZNER = "[self-hosted, linux, x64, \"${{ vars.MOCKFORGE_RELEASE_RUNNER_LABEL || 'rust' }}\"]"
PLUGIN_MATRIX_ROUTE = '${{ matrix.os == \'ubuntu-latest\' && fromJSON(\'["self-hosted","linux","x64","rust"]\') || matrix.os }}'
# Jobs on the trusted route: the shared Hetzner pool for trusted events,
# GitHub-hosted for forks.
TARGETS = {
    'ci.yml': ['test', 'ui-test', 'warning-gate', 'msrv'],
    'registry-e2e.yml': [],
}
# Jobs that left the trusted route for the pooled one on 2026-12-01: hosted
# for every event and every pull request but one of this repository labelled
# `ci:pool`. The registry suite has steps for a hosted runner since a fork's
# pull request ran it there (#1191); only the route changes. It was the last
# check a merge needs that waited for the pool.
POOLED_RUST_JOBS = {'registry-e2e.yml': ['registry-e2e', 'registry-e2e-rls']}
# Every job that runs the Rust toolchain on the pool or hosted.
RUST_JOBS = {**TARGETS, **POOLED_RUST_JOBS}
# Jobs that took a slot in the shared pool to do seconds of work which every
# pull request waits for. They run GitHub-hosted on every event, which is free
# on this public repository, so that the two required checks and the
# `Test (1.96.0)` aggregate stop queueing behind builds. On 2026-11-25 the
# audit did 39 seconds of work after two hours in that queue, and the
# aggregate waited 21 minutes after the tests had finished. The spell check
# and the changelog validation waited 34 minutes each, for ten seconds.
# On 2026-11-30 four more, Python alone, left the trusted route for the same
# reason: Per-CVE Rule Packs did 70 seconds of work after from 16 to 96
# minutes in that queue, in its eight runs before. A fork's pull request never
# reached the pool; one of this repository no longer waits for it. On
# 2026-11-30 Deploy Documentation left it too: it had waited in that queue
# for over an hour, behind image builds, to publish a book that builds in
# seconds and compiles no Rust. And the image smoke: four cold builds in one
# job on the pool never finished in 90 minutes, so no smoke completed on
# 2026-11-30 while each held a runner for the whole limit; one image a job on
# a GitHub-hosted runner, nothing waits on it and it takes nothing from the
# pool. scripts/tests/test_ashburn_images.py says what it builds.
HOSTED = {
    'ci.yml': ['changes', 'security-audit', 'test-complete',
               'typos', 'changelog-validation'],
    'registry-e2e.yml': ['changes'],
    'cve-packs.yml': ['offline'],
    'cve-monitor.yml': ['offline'],
    'issue-reference.yml': ['offline'],
    'migration-guard.yml': ['check'],
    'deploy-docs.yml': ['deploy', 'indexnow'],
    'ashburn-image-smoke.yml': ['build'],
    # Node and wrangler only, on 2026-12-01: nothing it does needs the pool.
    'deploy-ui.yml': ['deploy'],
}


def jobs(filename):
    text = (WORKFLOWS / filename).read_text().split('\njobs:\n', 1)[1]
    matches = list(re.finditer(r'^  ([\w-]+):\n', text, flags=re.M))
    return {match.group(1): text[match.end():matches[i+1].start() if i+1 < len(matches) else len(text)]
            for i, match in enumerate(matches)}


def route(block):
    return re.search(r'^    runs-on: (.+)$', block, flags=re.M).group(1)


def select_runner(expression, event_name, head_repository, repository):
    # Evaluate only the deliberately narrow, audited expression grammar.
    # Reject any grammar expansion rather than treating an unknown expression
    # as a trusted route. Metadata comes from the event, never the PR text.
    pattern = (r"\$\{\{ \(github.event_name != '(?P<event>[^']+)' \|\| "
               r"github.event.pull_request.head.repo.full_name == github.repository\) "
               r"&& fromJSON\('(?P<labels>[^']+)'\) \|\| '(?P<fallback>[^']+)' \}\}")
    match = re.fullmatch(pattern, expression)
    if not match:
        raise ValueError('unrecognized routing expression')
    trusted = event_name != match['event'] or head_repository == repository
    return json.loads(match['labels']) if trusted else match['fallback']


def pooled_runner(expression, event_name, head_repository, repository, labelled=()):
    # The pool only for a pull request of this repository that carries the
    # label; hosted for everything else. The grammar is audited as narrowly
    # as the one above, and the label comes from the event alone.
    pattern = (r"\$\{\{ \(github.event_name == '(?P<event>[^']+)' && "
               r"github.event.pull_request.head.repo.full_name == github.repository && "
               r"contains\(github.event.pull_request.labels.\*.name, '(?P<label>[^']+)'\)\) "
               r"&& fromJSON\('(?P<labels>[^']+)'\) \|\| '(?P<fallback>[^']+)' \}\}")
    match = re.fullmatch(pattern, expression)
    if not match:
        raise ValueError('unrecognized routing expression')
    pooled = (event_name == match['event'] and head_repository == repository
              and match['label'] in labelled)
    return json.loads(match['labels']) if pooled else match['fallback']


def scope_runners(event_name, head_repository, repository, pooled=False):
    # What the CI scope job says its Rust jobs run on, for an event: the step's
    # own script, with its two answers computed here from the event alone. The
    # two expressions are pinned: any other is not a route this test knows.
    steps = re.split(r'(?=^\s+- (?:name|uses):)', jobs('ci.yml')['changes'], flags=re.M)
    step = [step for step in steps if 'id: runners' in step][0]
    if POOLED not in step or TRUSTED not in step:
        raise ValueError('unrecognized routing step')
    script = textwrap.dedent(step.split('run: |\n', 1)[1]).strip()
    is_pooled = 'true' if event_name == 'pull_request' and pooled else 'false'
    is_trusted = 'true' if event_name != 'pull_request' or head_repository == repository else 'false'
    with tempfile.TemporaryDirectory() as directory:
        output = str(Path(directory) / 'output')
        done = subprocess.run(['bash', '-e', '-o', 'pipefail', '-c', script],
                              env={'PATH': os.environ.get('PATH', ''),
                                   'POOLED': is_pooled, 'TRUSTED': is_trusted,
                                   'GITHUB_OUTPUT': output},
                              capture_output=True, text=True)
        if done.returncode != 0:
            raise AssertionError(done.stderr)
        labels = json.loads(Path(output).read_text().strip().removeprefix('runners='))
        # One label is said as the one name, as the other routes say it.
        return labels[0] if len(labels) == 1 else labels


def trusted_route(filename):
    return FROM_SCOPE if filename in SCOPE_ROUTE else ROUTE



# The supported run grammar is pinned to rust-lang/rustup
# 61271d00a979e8fcc13a366d9515f4bf69b88ac2 (Cargo.toml 1.30.0):
# src/cli/rustup_mode.rs:234-245,1237-1246; src/config.rs:478-488.
# This strict fixture implements only the four read-only probes below. It
# rejects every option in the toolchain slot, including the real --install
# option, because preflights must never request installation.
RUSTUP_CLI_STUB = r'''#!/bin/sh
[ "$#" -ge 4 ] && [ "$1" = run ] || exit 77
case "$2" in ''|-*) exit 77 ;; esac
toolchain=$2
shift 2
case "$*" in
  'rustc --version'|'cargo --version'|'rustfmt --version')
    [ "$#" -eq 2 ] || exit 77
    probe=$1 ;;
  'cargo clippy --version')
    [ "$#" -eq 3 ] || exit 77
    probe=clippy ;;
  *) exit 77 ;;
esac
[ "${RUSTUP_AUTO_INSTALL-unset}" = 0 ] || exit 78
if [ -n "${FIXTURE_TRACE-}" ]; then
  printf '%s %s %s\n' "$toolchain" "$probe" "$RUSTUP_AUTO_INSTALL" >> "$FIXTURE_TRACE"
fi
[ "${FIXTURE_FAILURE-}" != missing_toolchain ] || exit 1
[ "${FIXTURE_FAILURE-}" != "missing_$probe" ] || exit 1
version=$toolchain
[ "${FIXTURE_FAILURE-}" != "wrong_$probe" ] || version=1.95.0
printf '%s %s (fixture)\n' "$probe" "$version"
'''


def rust_preflights():
    for filename, ids in RUST_JOBS.items():
        # The audit keeps its Hetzner preflight beside the hosted steps.
        for job_id in ids + HOSTED[filename]:
            block = jobs(filename)[job_id]
            marker = 'name: Verify provisioned Rust toolchain on Hetzner'
            if marker not in block:
                continue
            step = block.split(marker, 1)[1].split('- name:', 1)[0]
            yield filename, job_id, textwrap.dedent(step.split('run: |\n', 1)[1]).strip()


class HetznerRoutingTest(unittest.TestCase):
    def test_only_existing_labels_are_selected(self):
        for filename, ids in TARGETS.items():
            for job_id in ids:
                with self.subTest(workflow=filename, job=job_id):
                    self.assertEqual(route(jobs(filename)[job_id]), trusted_route(filename))

    def test_event_truth_table_gives_each_route_its_runner(self):
        # The scope's Rust jobs are hosted for every event and every head;
        # the other trusted routes keep the pool for trusted events and
        # give a fork's pull request a hosted runner (#1191).
        repository = 'SaaSy-Solutions/mockforge'
        scope_cases = [('pull_request', repository), ('pull_request', 'someone/mockforge'),
                       ('pull_request', None), ('push', None), ('workflow_dispatch', None)]
        trusted_cases = [
            ('pull_request', repository, LABELS),
            ('pull_request', 'someone/mockforge', 'ubuntu-latest'),
            ('pull_request', None, 'ubuntu-latest'),
            ('push', None, LABELS),
            ('workflow_dispatch', None, LABELS),
        ]
        for filename, ids in TARGETS.items():
            for job_id in ids:
                expression = route(jobs(filename)[job_id])
                with self.subTest(workflow=filename, job=job_id):
                    if expression == FROM_SCOPE:
                        for event, head in scope_cases:
                            self.assertEqual(scope_runners(event, head, repository), 'ubuntu-latest')
                    else:
                        for event, head, expected in trusted_cases:
                            self.assertEqual(select_runner(expression, event, head, repository), expected)

    def test_a_pull_request_labelled_for_the_pool_sends_the_rust_jobs_there(self):
        # The label is read from the event's labels alone, and only of a pull
        # request of this repository: a fork's pull request is hosted with or
        # without it, and a push never reads one.
        repository = 'SaaSy-Solutions/mockforge'
        for job_id in SCOPE_ROUTE['ci.yml']:
            self.assertEqual(route(jobs('ci.yml')[job_id]), FROM_SCOPE, job_id)
            # A job that takes the scope's answer waits for the scope job.
            self.assertRegex(jobs('ci.yml')[job_id], r'(?m)^    needs: changes$', job_id)
        self.assertEqual(scope_runners('pull_request', repository, repository, pooled=True), LABELS)
        self.assertEqual(scope_runners('pull_request', repository, repository), 'ubuntu-latest')
        self.assertEqual(scope_runners('pull_request', 'someone/mockforge', repository, pooled=True),
                         'ubuntu-latest')
        self.assertEqual(scope_runners('push', None, repository, pooled=True), 'ubuntu-latest')
        self.assertEqual(scope_runners('workflow_dispatch', None, repository, pooled=True), 'ubuntu-latest')

    def test_the_integration_tests_run_hosted_unless_a_pull_request_is_labelled_for_the_pool(self):
        # The same terms as the Rust jobs. The label is read from the event
        # alone, and only for a pull request of this repository: a fork's is
        # hosted with it or without it, and a push never reads one.
        repository = 'SaaSy-Solutions/mockforge'
        self.assertEqual(route(jobs('integration-tests.yml')['integration-tests']), POOLED_ROUTE)
        self.assertEqual(route(jobs('source-install-smoke.yml')['smoke']), POOLED_ROUTE)
        for job_id in POOLED_RUST_JOBS['registry-e2e.yml']:
            self.assertEqual(route(jobs('registry-e2e.yml')[job_id]), POOLED_ROUTE)
        cases = [('pull_request', repository, [POOL_LABEL], LABELS),
                 ('pull_request', repository, [], 'ubuntu-latest'),
                 ('pull_request', 'someone/mockforge', [POOL_LABEL], 'ubuntu-latest'),
                 ('pull_request', None, [POOL_LABEL], 'ubuntu-latest'),
                 ('push', None, [POOL_LABEL], 'ubuntu-latest'),
                 ('workflow_dispatch', None, [POOL_LABEL], 'ubuntu-latest')]
        for event, head, labelled, expected in cases:
            with self.subTest(event=event, head=head, labelled=labelled):
                self.assertEqual(pooled_runner(POOLED_ROUTE, event, head, repository, labelled), expected)

    def test_integration_tests_touch_only_what_their_runner_has(self):
        # What the pool keeps between jobs, only the pool's job handles: its
        # per-runner cargo home, its warm build directory and the disk under
        # them. What a hosted runner lacks, only the hosted job installs or
        # removes; and nothing else in the job reaches for sudo.
        block = jobs('integration-tests.yml')['integration-tests']
        steps = re.split(r'(?=^\s+- (?:name|uses):)', block, flags=re.M)
        named = {re.search(r'- name: (.+)\n', step).group(1): step for step in steps if '- name: ' in step}
        pool_only = ('Set per-runner CARGO_HOME', 'Ensure rustup default = stable',
                     'Verify native build dependencies on Hetzner', 'Use runner-persistent cargo target',
                     'Check disk headroom before cache restore', 'Check warm Rust target and disk headroom',
                     'Check disk headroom before E2E execution')
        for name in pool_only:
            self.assertIn("runner.environment == 'self-hosted'", named[name], name)
        hosted_only = ('Free runner disk space', 'Install native build dependencies',
                       "Keep the build in the job's own directory")
        for name in hosted_only:
            self.assertIn("if: runner.environment == 'github-hosted'", named[name], name)
        self.assertIn('CARGO_TARGET_DIR=$GITHUB_WORKSPACE/target',
                      named["Keep the build in the job's own directory"])
        # The pool's preflight checks and stops. It names the command the host
        # needs in what it says, and runs none of it.
        preflight = named['Verify native build dependencies on Hetzner']
        command, message = preflight.split('echo "::error::', 1)
        self.assertIn("run: 'dpkg -s ", command)
        self.assertIn('exit 1', preflight)
        self.assertNotIn('sudo', command)
        self.assertNotIn('apt-get', command)
        for step in steps:
            if re.search(r'^\s*(?:run: )?(?:sudo (?:apt-get|rm)|rustup default)', step, flags=re.M):
                self.assertRegex(step, r"(?m)^        if: .*runner.environment == '(?:github|self)-hosted'", step)
        # The build directory is named before the build, on both routes, and
        # the job stays bounded wherever it runs.
        build = list(named).index('Build MockForge binary (needed for integration tests)')
        self.assertLess(list(named).index('Use runner-persistent cargo target'), build)
        self.assertLess(list(named).index("Keep the build in the job's own directory"), build)
        self.assertRegex(block, r'(?m)^    timeout-minutes: [1-9][0-9]*$')

    def test_the_install_smoke_builds_once_and_lets_the_install_reuse_it(self):
        steps = jobs('source-install-smoke.yml')['smoke']
        width = steps.split("- name: Build at the runner's width", 1)[1].split('- name:', 1)[0]
        self.assertIn('"$RUNNER_ENVIRONMENT" = "github-hosted"', width)
        self.assertIn('echo "CARGO_BUILD_JOBS=4" >> "$GITHUB_ENV"', width)
        self.assertIn('echo "SMOKE_INSTALL_TARGET_DIR=${CARGO_TARGET_DIR:-target}" >> "$GITHUB_ENV"', width)
        # The pool's cap stays, and the install's directory is named before
        # the build on both routes.
        self.assertIn('CARGO_BUILD_JOBS: "2"', steps)
        self.assertLess(steps.index("Build at the runner's width"),
                        steps.index('Verify default-feature source build and fresh install'))
        # What a hosted runner lacks, only the hosted job installs or removes.
        for step in re.split(r'(?=^\s+- (?:name|uses):)', steps, flags=re.M):
            if re.search(r'^\s*(?:run: )?sudo', step, flags=re.M):
                self.assertIn("if: runner.environment == 'github-hosted'", step)

    def test_no_pull_request_target_or_other_new_event(self):
        expected = {
            'ci.yml': {'push', 'pull_request', 'workflow_dispatch'},
            'source-install-smoke.yml': {'pull_request'},
            'registry-e2e.yml': {'push', 'pull_request', 'workflow_dispatch'},
            'coverage.yml': {'schedule', 'workflow_dispatch'},
            'ashburn-images.yml': {'push', 'workflow_dispatch'},
            'go-publish-sdk.yml': {'push', 'workflow_dispatch'},
        }
        for filename, events in expected.items():
            text = (WORKFLOWS / filename).read_text()
            header = re.search(r'^on:\n(.*?)(?=^\w|\Z)', text, flags=re.M | re.S).group(1)
            found = set(re.findall(r'^  ([\w_]+):', header, flags=re.M))
            self.assertEqual(found, events, filename)

    def test_native_bootstrap_and_system_deletion_are_hosted_only(self):
        for filename in ('ci.yml', 'registry-e2e.yml'):
            for job_id in RUST_JOBS[filename] + HOSTED[filename]:
                block = jobs(filename)[job_id]
                steps = re.split(r'(?=^\s+- (?:name|uses):)', block, flags=re.M)
                for step in steps:
                    if re.search(r'^\s*(?:run: )?(?:sudo (?:apt-get|rm)|rustup default)', step, flags=re.M):
                        self.assertIn("if: runner.environment == 'github-hosted'", step,
                                      f'{filename}:{job_id}')

    def test_native_preflight_is_read_only_and_fails_closed(self):
        expected = {'ci.yml': ['test', 'warning-gate', 'msrv']}
        for filename, ids in expected.items():
            for job_id in ids:
                block = jobs(filename)[job_id]
                preflight = block.split('name: Verify native build dependencies on Hetzner', 1)[1].split('- name:', 1)[0]
                self.assertIn("if: runner.environment == 'self-hosted'", preflight)
                self.assertIn('dpkg -s ', preflight)
                self.assertIn('exit 1', preflight)
                self.assertNotIn('sudo', preflight)
                self.assertNotIn('apt-get', preflight)

    def test_rust_jobs_isolate_cargo_home_by_existing_runner_identity(self):
        for filename in ('ci.yml', 'registry-e2e.yml'):
            for job_id in RUST_JOBS[filename] + HOSTED[filename]:
                block = jobs(filename)[job_id]
                if 'uses: ./.github/actions/rust-toolchain' in block:
                    step = block.split('name: Set per-runner CARGO_HOME on Hetzner', 1)[1].split('- name:', 1)[0]
                    self.assertIn("if: runner.environment == 'self-hosted'", step)
                    self.assertIn('CARGO_HOME=/tmp/cargo-mockforge-${{ runner.name }}', step)

    def test_new_self_hosted_jobs_have_bounded_timeouts(self):
        for filename in TARGETS:
            for job_id, block in jobs(filename).items():
                # A job that takes the scope's answer lands on the pool too.
                if 'self-hosted' in route(block) or route(block) == FROM_SCOPE:
                    self.assertRegex(block, r'(?m)^    timeout-minutes: [1-9][0-9]*$', f'{filename}:{job_id}')

    def test_release_and_publish_jobs_run_on_hetzner_except_other_os(self):
        self.assertEqual(route(jobs('release.yml')['release-windows']), 'windows-latest')
        for job_id in ('release', 'publish', 'helm'):
            self.assertEqual(route(jobs('release.yml')[job_id]), RELEASE_HETZNER, job_id)
        release = (WORKFLOWS / 'release.yml').read_text()
        self.assertNotIn('  pull_request:', release)
        self.assertIn("      - 'v*.*.*'", release)
        plugin = jobs('plugin-publish.yml')
        self.assertEqual(route(plugin['build']), PLUGIN_MATRIX_ROUTE)
        self.assertIn('os: [ubuntu-latest, macos-latest, windows-latest]', plugin['build'])
        for name in ['go', 'npm', 'python', 'maven', 'nuget']:
            self.assertEqual(route(jobs(f'{name}-publish-sdk.yml')['publish']), HETZNER, name)

    def test_pull_request_light_jobs_use_trusted_route(self):
        # Fork PRs must never reach the shared Hetzner host (#1191). The spell
        # check and the changelog validation left this list for HOSTED, and
        # the migration guard did on 2026-11-30: Python alone. The source
        # install smoke left it on 2026-12-01, with the integration tests.
        for filename, job_id in [('k8s-tests.yml', 'validate-manifests'),
                                 ('k8s-tests.yml', 'lint-helm-charts'),
                                 ('k8s-tests.yml', 'cost-estimation'),
                                 ('benchmarks.yml', 'benchmark')]:
            with self.subTest(workflow=filename, job=job_id):
                self.assertEqual(route(jobs(filename)[job_id]), ROUTE)

    def test_only_runner_health_monitor_stays_hosted(self):
        self.assertEqual(route(jobs('runner-health.yml')['check']), 'ubuntu-latest')
        # Production smoke is curl/jq/github-script against the public API; it
        # runs GitHub-hosted (free on this public repo) so monitoring never
        # queues behind the shared Rust pool.
        self.assertEqual(route(jobs('production-smoke.yml')['smoke']), 'ubuntu-latest')
        smoke = (WORKFLOWS / 'production-smoke.yml').read_text()
        self.assertIn('group: production-smoke\n  cancel-in-progress: false', smoke)
        # Docs verification does not compile Rust. It used to take a rust-pool
        # slot on every book edit. It stays GitHub-hosted, like runner-health.
        self.assertEqual(route(jobs('docs-check.yml')['docs']), 'ubuntu-latest')

    def test_docs_smoke_and_runner_health_stay_off_pull_request_flood(self):
        docs = (WORKFLOWS / 'docs-check.yml').read_text()
        paths = re.search(r'^    paths:\n(?P<body>(?:      - .*\n)+)', docs, flags=re.M).group('body')
        for required in ("- 'book/**'", "- 'docs/**'", "- '*.md'", "- '*.markdown'",
                         "- '**/*.md'", "- '**/*.markdown'"):
            self.assertIn(required, paths)
        # CLI-only edits must still trigger the snapshot/drift guards.
        self.assertIn("- 'crates/mockforge-cli/src/**'", paths)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", docs)
        smoke = (WORKFLOWS / 'production-smoke.yml').read_text()
        header = re.search(r'^on:\n(.*?)(?=^[A-Za-z#])', smoke, flags=re.M | re.S).group(1)
        events = set(re.findall(r'^  ([\w_]+):', header, flags=re.M))
        self.assertEqual(events, {'push', 'schedule', 'workflow_dispatch'})
        self.assertIn('branches: [main]', header)
        self.assertEqual(re.findall(r"cron: '([^']+)'", header), ['17 * * * *'])
        health = (WORKFLOWS / 'runner-health.yml').read_text()
        health_header = re.search(r'^on:\n(.*?)(?=^[A-Za-z#])', health, flags=re.M | re.S).group(1)
        health_events = set(re.findall(r'^  ([\w_]+):', health_header, flags=re.M))
        self.assertEqual(health_events, {'schedule', 'workflow_dispatch'})
        self.assertEqual(re.findall(r"cron: '([^']+)'", health_header), ['47 * * * *'])

    def test_the_setup_action_runs_the_published_image_and_proves_itself(self):
        # The roadmap's `mockforge/setup` action, as far as this repository can
        # ship it: no Linux binary is published to download, so the action
        # runs the published image, and the pull request that changes it
        # proves it on a hosted runner, which has Docker.
        action = (WORKFLOWS.parent / 'actions/setup/action.yml').read_text()
        self.assertIn('runs:\n  using: composite\n', action)
        self.assertIn('default: ghcr.io/saasy-solutions/mockforge', action)
        self.assertIn('--volume "$spec:/mockforge/$name:ro"', action)
        self.assertNotIn('--privileged', action)
        # What a workflow passes reaches the shell as a variable, and is
        # never part of a command.
        for number, line in enumerate(action.splitlines(), 1):
            if '${{ inputs.' in line:
                self.assertRegex(line, r'^\s+[A-Z_]+: \$\{\{ inputs\.[a-z]+ \}\}$', f'line {number}')
        smoke = (WORKFLOWS / 'setup-action-smoke.yml').read_text()
        self.assertEqual(route(jobs('setup-action-smoke.yml')['smoke']), 'ubuntu-latest')
        self.assertIn('uses: ./.github/actions/setup', smoke)
        self.assertIn('if: always()', smoke)  # the container is stopped, however the job ends

    def test_the_advisory_watch_audits_main_as_ci_does_and_needs_no_runner(self):
        # RUSTSEC-2026-0600 was published on 2026-11-24 and first seen the next
        # day, when the audit of every open pull request failed on it. The
        # watch runs that audit on main daily, and opens an issue as the
        # runner health check does for a stuck pool.
        watch = (WORKFLOWS / 'advisory-watch.yml').read_text()
        self.assertEqual(route(jobs('advisory-watch.yml')['audit']), 'ubuntu-latest')
        header = re.search(r'^on:\n(.*?)(?=^[A-Za-z#])', watch, flags=re.M | re.S).group(1)
        self.assertEqual(set(re.findall(r'^  ([\w_]+):', header, flags=re.M)),
                         {'schedule', 'workflow_dispatch'})
        self.assertEqual(re.findall(r"cron: '([^']+)'", header), ['37 6 * * *'])
        # It reads the repository and opens issues. It writes nothing else:
        # no branch, no pull request, no dependency change.
        self.assertIn('permissions:\n  contents: read\n  issues: write\n', watch)
        # The toolchain action, the pinned installer with no source fallback,
        # and the script that applies audit.toml: the ones the audit in CI
        # uses, so the two cannot disagree. The installer is at the release
        # CI is at, whichever Dependabot brings: naming one, v2.90.6, failed
        # the bump of it (#1783) a second time.
        self.assertIn('uses: ./.github/actions/rust-toolchain', watch)
        installer = re.search(r'uses: (taiki-e/install-action@v\d+\.\d+\.\d+)\n',
                              (WORKFLOWS / 'ci.yml').read_text())
        self.assertIsNotNone(installer, 'the audit of CI names no release of the installer')
        self.assertIn('uses: ' + installer.group(1), watch)
        self.assertIn('fallback: none', watch)
        self.assertIn('python3 scripts/precommit/cargo_audit.py', watch)
        for forbidden in ('self-hosted', 'pull_request', 'contents: write', 'cargo update'):
            self.assertNotIn(forbidden, watch)

    def test_the_lab_end_to_end_runs_hosted_and_takes_nothing_from_the_pool(self):
        # A lab runs against its pinned image through a Docker engine, and
        # builds no Rust. A hosted runner has what the two jobs need, and the
        # pool keeps its slots for builds.
        workflow = (WORKFLOWS / 'cve-lab-e2e.yml').read_text()
        for job_id in ('packs', 'lab'):
            self.assertEqual(route(jobs('cve-lab-e2e.yml')[job_id]), 'ubuntu-latest')
            self.assertNotIn('runner-cargo-target.sh', jobs('cve-lab-e2e.yml')[job_id])
        # It reads the repository and keeps evidence. It writes nothing.
        for forbidden in ('self-hosted', 'contents: write', 'cargo '):
            self.assertNotIn(forbidden, workflow)

    def test_fuzzing_runs_hosted_one_job_a_target(self):
        # Nine targets were three in one job on the pool, behind every pull
        # request, and the schedule was off for it. One job a target on a
        # hosted runner, all nine at once, and nothing from the pool.
        workflow = (WORKFLOWS / 'fuzz.yml').read_text()
        self.assertEqual(route(jobs('fuzz.yml')['fuzz']), 'ubuntu-latest')
        self.assertNotIn('self-hosted', workflow)
        self.assertIn("- cron: '17 3 * * *'", workflow)
        listed = re.findall(r'(?m)^          - (fuzz_\w+)$', workflow)
        shipped = sorted(path.stem for path in
                         (ROOT / 'crates/mockforge-core/fuzz/fuzz_targets').glob('*.rs'))
        self.assertEqual(sorted(listed), shipped)
        self.assertEqual(len(listed), 9)

    def test_every_job_selects_hetzner_or_an_audited_exception(self):
        allowed = {HETZNER, ROUTE, FROM_SCOPE}
        exceptions = {('runner-health.yml', 'check'): 'ubuntu-latest',
                      ('integration-tests.yml', 'integration-tests'): POOLED_ROUTE,
                      ('source-install-smoke.yml', 'smoke'): POOLED_ROUTE,
                      ('registry-e2e.yml', 'registry-e2e'): POOLED_ROUTE,
                      ('registry-e2e.yml', 'registry-e2e-rls'): POOLED_ROUTE,
                      ('setup-action-smoke.yml', 'smoke'): 'ubuntu-latest',
                      ('advisory-watch.yml', 'audit'): 'ubuntu-latest',
                      ('docs-check.yml', 'docs'): 'ubuntu-latest',
                      ('fuzz.yml', 'fuzz'): 'ubuntu-latest',
                      ('production-smoke.yml', 'smoke'): 'ubuntu-latest',
                      ('cve-lab-e2e.yml', 'packs'): 'ubuntu-latest',
                      ('cve-lab-e2e.yml', 'lab'): 'ubuntu-latest',
                      ('release.yml', 'release-windows'): 'windows-latest',
                      ('release.yml', 'release'): RELEASE_HETZNER,
                      ('release.yml', 'publish'): RELEASE_HETZNER,
                      ('release.yml', 'helm'): RELEASE_HETZNER,
                      ('plugin-publish.yml', 'build'): PLUGIN_MATRIX_ROUTE,
                      ('release-binaries.yml', 'binaries'): RELEASE_BINARIES_ROUTE}
        # See HOSTED: the prompt verdicts a merge waits for never queue
        # behind the shared Rust pool.
        exceptions.update({(filename, job_id): 'ubuntu-latest'
                          for filename, ids in HOSTED.items() for job_id in ids})
        for wf in sorted(WORKFLOWS.glob('*.yml')):
            for job_id, block in jobs(wf.name).items():
                selector = re.search(r'^    runs-on: (.+)$', block, flags=re.M)
                if selector is None:
                    continue  # reusable-workflow caller
                with self.subTest(workflow=wf.name, job=job_id):
                    expected = exceptions.get((wf.name, job_id))
                    if expected is not None:
                        self.assertEqual(selector.group(1), expected)
                    else:
                        self.assertIn(selector.group(1), allowed)

    def test_release_binaries_build_on_free_hosted_runners(self):
        # Until 2026-12 a release shipped a Windows zip and nothing for Linux
        # or macOS. Each target now builds on the GitHub-hosted runner of its
        # own OS and architecture: free on this public repository, and nothing
        # from the pool. A manual run without a tag only builds, so a change
        # to the workflow is tried before a release.
        job = jobs('release-binaries.yml')['binaries']
        self.assertEqual(
            re.findall(r'- os: (\S+)\n\s+target: (\S+)', job),
            [('ubuntu-22.04', 'x86_64-unknown-linux-gnu'),
             ('ubuntu-22.04-arm', 'aarch64-unknown-linux-gnu'),
             ('macos-15-intel', 'x86_64-apple-darwin'),
             ('macos-15', 'aarch64-apple-darwin')])
        self.assertIn("if: env.RELEASE_TAG != ''", job)
        self.assertIn("if: env.RELEASE_TAG == ''", job)
        # The Linux binaries are linked for glibc 2.17 and not for the glibc
        # of the runner. Linked for that (2.35), they did not start on RHEL 9
        # or Amazon Linux 2023. The check step fails a build that needs more.
        self.assertIn('GLIBC: "2.17"', job)
        self.assertIn('cargo zigbuild --release --bin mockforge --target "${TARGET}.${GLIBC}"', job)
        self.assertIn('dpkg --compare-versions "${needed}" le "${GLIBC}"', job)
        release = jobs('release.yml')['release-binaries']
        self.assertNotIn('runs-on:', release)
        self.assertIn('uses: ./.github/workflows/release-binaries.yml', release)
        self.assertIn('needs: release\n', release)

    def test_moved_rust_jobs_isolate_cargo_home_and_never_apt_install(self):
        moved = {'benchmarks.yml': ['benchmark'],
                 'plugin-publish.yml': ['validate', 'security-scan', 'build', 'publish', 'dry-run'],
                 'release.yml': ['release', 'publish'], 'source-install-smoke.yml': ['smoke']}
        for filename, ids in moved.items():
            for job_id in ids:
                block = jobs(filename)[job_id]
                with self.subTest(workflow=filename, job=job_id):
                    first = re.split(r'(?=^\s+- (?:name|uses):)', block.split('steps:\n', 1)[1], flags=re.M)[1]
                    self.assertIn('Set per-runner CARGO_HOME on Hetzner', first)
                    self.assertIn("if: runner.environment == 'self-hosted'", first)
                    self.assertIn('CARGO_HOME=/tmp/cargo-mockforge-${{ runner.name }}', first)
                    steps = re.split(r'(?=^\s+- (?:name|uses):)', block, flags=re.M)
                    for step in steps:
                        if re.search(r'^\s*(?:run: )?sudo (?:apt-get|rm)', step, flags=re.M):
                            self.assertIn("if: runner.environment == 'github-hosted'", step)

    def test_prompt_verdicts_run_hosted_and_need_nothing_from_the_pool(self):
        for filename, ids in HOSTED.items():
            for job_id in ids:
                with self.subTest(workflow=filename, job=job_id):
                    self.assertEqual(route(jobs(filename)[job_id]), 'ubuntu-latest')
                    # None of them uses the pool's persistent build directory.
                    self.assertNotIn('scripts/ci/runner-cargo-target.sh', jobs(filename)[job_id])
        # The heavy lanes keep the warm pool and its build cache.
        for filename, ids in TARGETS.items():
            for job_id in ids:
                with self.subTest(workflow=filename, job=job_id):
                    self.assertEqual(route(jobs(filename)[job_id]), trusted_route(filename))

    def test_registry_service_jobs_use_the_pooled_route_and_read_only_preflight(self):
        for job_id in POOLED_RUST_JOBS['registry-e2e.yml']:
            block = jobs('registry-e2e.yml')[job_id]
            self.assertEqual(route(block), POOLED_ROUTE)
            preflight = block.split('name: Verify registry fixture capabilities on Hetzner', 1)[1].split('- name:', 1)[0]
            self.assertIn('docker info', preflight)
            self.assertIn('docker compose version', preflight)
            self.assertIn('timeout', preflight)
            self.assertIn('pidfd_open', preflight)
            self.assertIn('GNU coreutils', preflight)
            self.assertIn('libc.prctl', preflight)
            self.assertNotIn('sudo', preflight)
            self.assertNotIn('apt-get', preflight)
            # A hosted runner builds with its four jobs, the pool with its two,
            # and a cold build on a hosted runner has two hours.
            width = block.split("name: Build at the runner's width", 1)[1].split('- name:', 1)[0]
            self.assertIn("if: runner.environment == 'github-hosted'", width)
            self.assertIn('echo "CARGO_BUILD_JOBS=4" >> "$GITHUB_ENV"', width)
            self.assertLess(block.index('name: Use runner-persistent cargo target on Hetzner'),
                            block.index("name: Build at the runner's width"))
            self.assertRegex(block, r'(?m)^    timeout-minutes: 120$')
        self.assertRegex(WORKFLOWS.joinpath('registry-e2e.yml').read_text(), r'(?m)^  CARGO_BUILD_JOBS: "2"$')

    def test_newly_moved_rust_actions_cannot_change_shared_defaults(self):
        for filename, ids in RUST_JOBS.items():
            for job_id in ids + HOSTED[filename]:
                block = jobs(filename)[job_id]
                if 'uses: ./.github/actions/rust-toolchain' not in block:
                    continue
                steps = re.split(r'(?=^\s+- (?:name|uses):)', block, flags=re.M)
                for step in steps:
                    if 'uses: ./.github/actions/rust-toolchain' in step:
                        self.assertIn("if: runner.environment == 'github-hosted'", step)
                preflight = block.split('name: Verify provisioned Rust toolchain on Hetzner', 1)[1].split('- name:', 1)[0]
                self.assertIn("if: runner.environment == 'self-hosted'", preflight)
                self.assertNotIn('--no-auto-install', preflight)
                self.assertNotIn('--install', preflight)
                self.assertNotIn('export RUSTUP_AUTO_INSTALL', preflight)
                calls = re.findall(r'([^\n]*rustup run[^\n]*)', preflight)
                self.assertGreater(len(calls), 0)
                for call in calls:
                    self.assertIn('RUSTUP_AUTO_INSTALL=0 rustup run "$EXPECTED_TOOLCHAIN" ', call)
                self.assertNotIn('rustup default', preflight)
                self.assertNotIn('toolchain install', preflight)

    def test_rustup_cli_fixture_rejects_unknown_flags_and_auto_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / 'rustup'
            stub.write_text(RUSTUP_CLI_STUB)
            stub.chmod(0o755)
            for flag in ('--no-auto-install', '--install', '--unknown'):
                result = subprocess.run([str(stub), 'run', flag, '1.96.0', 'rustc', '--version'],
                                        env={'RUSTUP_AUTO_INSTALL': '0'}, capture_output=True)
                self.assertEqual(result.returncode, 77, flag)
            for value in (None, '1'):
                env = {} if value is None else {'RUSTUP_AUTO_INSTALL': value}
                result = subprocess.run([str(stub), 'run', '1.96.0', 'rustc', '--version'],
                                        env=env, capture_output=True)
                self.assertEqual(result.returncode, 78, value)
            result = subprocess.run([str(stub), 'run', '1.96.0', 'rustc', '--unsupported'],
                                    env={'RUSTUP_AUTO_INSTALL': '0'}, capture_output=True)
            self.assertEqual(result.returncode, 77)

    def test_rust_preflights_use_supported_command_scoped_cli(self):
        count = 0
        for filename, job_id, script in rust_preflights():
            count += 1
            probes = ['rustc', 'cargo']
            if 'rustfmt --version' in script:
                probes += ['rustfmt', 'clippy']
            with self.subTest(workflow=filename, job=job_id), tempfile.TemporaryDirectory() as tmp:
                stub = Path(tmp) / 'rustup'
                stub.write_text(RUSTUP_CLI_STUB)
                stub.chmod(0o755)
                trace = Path(tmp) / 'calls'
                for inherited in (None, '1'):
                    trace.unlink(missing_ok=True)
                    env = {'PATH': tmp, 'EXPECTED_TOOLCHAIN': '1.96.0', 'FIXTURE_TRACE': str(trace)}
                    if inherited is not None:
                        env['RUSTUP_AUTO_INSTALL'] = inherited
                    original = 'unset' if inherited is None else inherited
                    result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c',
                                             script + '\n[ "${RUSTUP_AUTO_INSTALL-unset}" = "' + original + '" ]'],
                                            env=env, text=True, capture_output=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(trace.read_text().splitlines(),
                                     [f'1.96.0 {probe} 0' for probe in probes])
        self.assertGreater(count, 0)

    def test_missing_toolchains_components_and_wrong_versions_fail_closed(self):
        for filename, job_id, script in rust_preflights():
            failures = ['missing_toolchain', 'wrong_rustc', 'wrong_cargo']
            if 'rustfmt --version' in script:
                failures += ['missing_rustfmt', 'missing_clippy']
            for failure in failures:
                with self.subTest(workflow=filename, job=job_id, failure=failure), tempfile.TemporaryDirectory() as tmp:
                    stub = Path(tmp) / 'rustup'
                    stub.write_text(RUSTUP_CLI_STUB)
                    stub.chmod(0o755)
                    result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', script],
                                            env={'PATH': tmp, 'EXPECTED_TOOLCHAIN': '1.96.0',
                                                 'FIXTURE_FAILURE': failure}, text=True, capture_output=True)
                    self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_security_installer_cannot_provision_shared_host_packages(self):
        block = jobs('ci.yml')['security-audit']
        installer = block.split('name: Install pinned security audit tools', 1)[1].split('- name:', 1)[0]
        self.assertIn("if: runner.environment == 'github-hosted'", installer)
        preflight = block.split('name: Verify provisioned security audit tools on Hetzner', 1)[1].split('- name:', 1)[0]
        self.assertIn("if: runner.environment == 'self-hosted'", preflight)
        self.assertIn('cargo-audit 0.22.2', preflight)
        self.assertIn('cargo-deny 0.20.2', preflight)
        self.assertNotIn('install', preflight)



if __name__ == '__main__':
    unittest.main()
