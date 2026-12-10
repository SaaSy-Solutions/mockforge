"""Guard MockForge's Ashburn image supply inventory and demo command."""

from pathlib import Path
import json
import os
import re
import subprocess
import unittest
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
FILENAMES = ['ashburn-images.yml', 'docker-build.yml']


class AshburnImagesTest(unittest.TestCase):
    def test_runtime_examples_trigger_root_image_and_real_demo_smoke(self) -> None:
        publisher = (ROOT / ".github/workflows/docker-build.yml").read_text()
        smoke = (ROOT / ".github/workflows/ashburn-image-smoke.yml").read_text()
        # The publisher builds the root image for any change under `examples/`,
        # which it copies whole. The smoke runs for what an image builds from
        # or serves: the scenarios the root image bundles, the two members it
        # needs to resolve the workspace, and the manifest that lists them. It
        # used to run for all of `examples/`, and to hold a pool runner for
        # its whole limit each time (#1770, #1787, #1790 on 2026-11-30).
        trigger = smoke.split("concurrency:", 1)[0]
        self.assertIn("      - 'examples/**'", publisher.split("concurrency:", 1)[0])
        self.assertNotIn("      - 'examples/**'\n", trigger)
        for path in (
            "- 'Cargo.toml'",
            "- 'examples/scenarios/**'",
            "- 'examples/plugins/response-graphql/**'",
            "- 'examples/test-integration/**'",
            "- 'scripts/verify-bundled-demo.py'",
            "- 'scripts/tests/k6_egress_e2e.sh'",
        ):
            self.assertIn(f"      {path}\n", trigger)
        self.assertIn("test_bundled_demo.py", smoke)
        self.assertNotIn("--mount-specs", smoke)

    def test_the_smoke_builds_one_image_a_job_on_github_hosted_runners(self) -> None:
        smoke = (ROOT / ".github/workflows/ashburn-image-smoke.yml").read_text()
        build = smoke.split("\n  build:\n", 1)[1]
        # Each image the smoke covers, its Dockerfile, and whether it is
        # loaded into the daemon to be run. A comment may stand inside an
        # entry, between its keys.
        listed = build.split("        include:\n", 1)[1].split("\n    steps:", 1)[0]
        entries = [entry for entry in listed.split("          - image: ") if entry]
        self.assertEqual(len(entries), 4)
        images = []
        for entry in entries:
            found = re.match(r"(\w+)\n(?:            #[^\n]*\n)*            file: (\S+)\n            loads: (true|false)\n?$", entry)
            self.assertIsNotNone(found, entry)
            images.append(found.groups())
        self.assertEqual(
            images,
            [
                ("root", "Dockerfile", "true"),
                ("registry", "Dockerfile.registry", "false"),
                ("runner", "Dockerfile.runner", "false"),
                ("egress", "Dockerfile.egress", "true"),
            ],
        )
        for _, dockerfile, _ in images:
            self.assertTrue((ROOT / dockerfile).is_file(), dockerfile)
        self.assertIn("          file: ${{ matrix.file }}\n", build)
        self.assertIn("          load: ${{ matrix.loads }}\n", build)
        self.assertIn("          push: false\n", build)
        # What is run from an image is run only in that image's job.
        demo = build.split("name: Verify bundled demo responses\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("if: matrix.image == 'root'\n", demo)
        self.assertIn("python3 scripts/verify-bundled-demo.py\n", demo)
        self.assertIn("--image mockforge-root:smoke-", demo)
        egress = build.split("name: k6 egress containment\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("if: matrix.image == 'egress'\n", egress)
        self.assertIn("EGRESS_IMAGE: mockforge-egress:smoke-", egress)
        self.assertIn("bash scripts/tests/k6_egress_e2e.sh", egress)
        # Hosted, free on this public repository, so that nothing waits on the
        # pool: four cold builds in one job there never finished in 90 minutes.
        self.assertIn("    runs-on: ubuntu-latest\n", build)
        self.assertNotIn("self-hosted", smoke)
        self.assertRegex(build, r"(?m)^    timeout-minutes: [1-9][0-9]*$")
        # Its own concurrency group, by pull request: in the publishers' group
        # a smoke held every image publish back for its whole limit.
        self.assertIn(
            "  group: mockforge-image-smoke-${{ github.event.pull_request.number }}\n"
            "  cancel-in-progress: true\n",
            smoke,
        )
        self.assertNotIn("group: mockforge-image-builds", smoke)
        # The builder is named for the run, the attempt and the image, so that
        # no two jobs of a matrix share one, and the cap is checked on it.
        named = "mockforge-smoke-${{ github.run_id }}-${{ github.run_attempt }}-${{ matrix.image }}"
        self.assertIn(f"name: {named}\n", build)
        self.assertIn(f"buildx_buildkit_{named}0", build)
        self.assertIn("memory=20g\n            memory-swap=20g\n", smoke)
        self.assertIn("{{.HostConfig.Memory}}", smoke)

    def test_publishers_build_on_self_hosted_runners_with_private_state(self) -> None:
        smoke = (ROOT / ".github/workflows/ashburn-image-smoke.yml").read_text()
        self.assertNotIn("packages: write", smoke)
        for filename in FILENAMES:
            workflow = (ROOT / ".github/workflows" / filename).read_text()
            self.assertIn("runs-on: [self-hosted, linux, x64, rust]", workflow)
            self.assertNotIn("fly", workflow.lower())
            self.assertIn("persist-credentials: false", workflow)
            self.assertIn("packages: write", workflow)
            # GHCR credential and buildx state live in a private per-job dir.
            self.assertIn('mktemp -d "$RUNNER_TEMP/ghcr-auth-XXXXXXXX")', workflow)
            self.assertIn('>> "$GITHUB_ENV"', workflow)
            # A fresh builder per run, removed explicitly before the private
            # config dir it is registered in is deleted.
            self.assertIn("docker/setup-buildx-action", workflow)
            self.assertIn("cleanup: false", workflow)
            self.assertIn("${{ github.run_id }}-${{ github.run_attempt }}", workflow)
            self.assertIn('docker buildx rm --force "$BUILDER"', workflow)
            self.assertLess(workflow.index("docker buildx rm"), workflow.index('rm -rf -- "$DOCKER_CONFIG"'))
            self.assertIn("docker/build-push-action", workflow)
            self.assertIn("provenance: false", workflow)
            self.assertIn(":buildcache", workflow)

    def test_rust_build_stages_limit_cargo_parallelism(self) -> None:
        for name in ("Dockerfile", "Dockerfile.registry", "Dockerfile.runner", "Dockerfile.tunnel"):
            with self.subTest(dockerfile=name):
                source = (ROOT / name).read_text()
                builder = source.split("FROM ${RUST_IMAGE} AS builder", 1)[1].split("\nFROM ", 1)[0]
                self.assertRegex(builder, r"(?m)^ENV CARGO_BUILD_JOBS=2$")
                self.assertLess(builder.index("ENV CARGO_BUILD_JOBS=2"), builder.index("cargo build"))
                self.assertNotRegex(builder, r"cargo build[^\n]*(?:--jobs| -j)")
        for name in FILENAMES:
            source = (ROOT / ".github/workflows" / name).read_text()
            self.assertIn("memory=20g", source)
            self.assertIn("memory-swap=20g", source)
            self.assertIn("group: mockforge-image-builds", source)

    def test_fly_publisher_is_gone(self) -> None:
        for path in (
            "scripts/ci/fly_buildkit_publish.py",
            "scripts/verify-image-publisher.sh",
            ".github/workflows/fly-publisher-cleanup.yml",
            ".github/actions/setup-flyctl",
            # Every MockForge Fly app and bucket was destroyed on 2026-10-31 (#1452).
            ".github/workflows/fly-legacy-ashburn-cutover.yml",
            "scripts/ops/fly_legacy_cutover.py",
            "fly.demo.toml",
            "fly.registry.toml",
            "fly.runner.toml",
            "fly.server.toml",
            "fly.tunnel.toml",
        ):
            self.assertFalse((ROOT / path).exists(), path)

    def test_registry_and_tunnel_dockerfiles_are_published_serially(self) -> None:
        workflow = (ROOT / ".github/workflows/ashburn-images.yml").read_text()
        core_workflow = (ROOT / ".github/workflows/docker-build.yml").read_text()
        smoke = (ROOT / ".github/workflows/ashburn-image-smoke.yml").read_text()
        for dockerfile in ("Dockerfile.egress", "Dockerfile.registry", "Dockerfile.runner", "Dockerfile.tunnel"):
            self.assertTrue((ROOT / dockerfile).is_file())
            self.assertIn(dockerfile, workflow)
            # A Dockerfile-only change must still trigger the publisher.
            self.assertIn(f"      - '{dockerfile}'", workflow.split("workflow_dispatch:", 1)[0])
        self.assertIn("max-parallel: 1", workflow)
        self.assertIn("group: mockforge-image-builds", workflow)
        self.assertIn("group: mockforge-image-builds", core_workflow)
        self.assertIn("github.ref == 'refs/heads/main' && github.ref_protected", workflow)
        self.assertIn("github.ref == 'refs/heads/main'", core_workflow)
        self.assertIn("github.ref_protected", core_workflow)
        self.assertNotIn("refs/heads/develop", core_workflow)
        self.assertIn("startsWith(github.ref, 'refs/tags/v')", core_workflow)
        self.assertIn("github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'", core_workflow)
        isolation = (ROOT / "docs/IMAGE_PUBLISHER_ISOLATION.md").read_text()
        self.assertIn("[self-hosted, linux, x64, rust]", isolation)
        self.assertIn("Threat model", isolation)
        self.assertIn('protected `v*`', isolation)
        for publish in (workflow, core_workflow):
            self.assertNotIn("  pull_request:", publish)
            self.assertIn("packages: write", publish)
        self.assertIn("pull_request:", smoke)
        self.assertIn("contents: read", smoke)
        self.assertNotIn("packages: write", smoke)
        self.assertNotIn("docker/login-action", smoke)
        self.assertIn("push: false", smoke)
        self.assertIn("Dockerfile.registry", smoke)
        self.assertIn("Dockerfile.runner", smoke)
        self.assertIn("Dockerfile.egress", smoke)
        self.assertIn("bash scripts/tests/k6_egress_e2e.sh", smoke)
        self.assertIn("BUILD_DATE=${{ steps.build-date.outputs.value }}", core_workflow)
        self.assertIn("docker buildx imagetools create", core_workflow)
        self.assertIn("image_digest: ${{ steps.build-and-push.outputs.digest }}", core_workflow)
        self.assertIn("@${{ needs.build-and-push.outputs.image_digest }}", core_workflow)

    def test_no_write_planner_and_summary_run_on_hetzner_without_write(self) -> None:
        workflow = (ROOT / ".github/workflows/ashburn-images.yml").read_text()
        plan = workflow.split("\n  plan:\n", 1)[1].split("\n  build:\n", 1)[0]
        build = workflow.split("\n  build:\n", 1)[1].split("\n  images-built:\n", 1)[0]
        summary = workflow.split("\n  images-built:\n", 1)[1]
        for no_write_job in (plan, summary):
            self.assertIn("runs-on: [self-hosted, linux, x64, rust]", no_write_job)
            self.assertNotIn("packages: write", no_write_job)
            self.assertNotIn("docker/login-action", no_write_job)
        self.assertIn("runs-on: [self-hosted, linux, x64, rust]", build)
        self.assertIn("packages: write", build)

    def test_auto_publish_is_opt_in_without_blocking_manual_canary(self) -> None:
        ashburn = (ROOT / ".github/workflows/ashburn-images.yml").read_text()
        root_image = (ROOT / ".github/workflows/docker-build.yml").read_text()
        self.assertEqual(ashburn.count("vars.MOCKFORGE_AUTO_IMAGE_PUBLISH == 'true'"), 3)
        self.assertIn("vars.MOCKFORGE_AUTO_IMAGE_PUBLISH == 'true'", root_image)
        self.assertIn("github.event_name == 'workflow_dispatch'", ashburn)
        self.assertIn("github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'", root_image)

    def test_release_tags_publish_the_root_image_without_the_switch(self) -> None:
        # The publishing job's gate, read as GitHub reads it. A release tag
        # publishes on its own: each release moves the documented image tag to
        # the new version, and with the switch unset no image was tagged for
        # 0.3.225 to 0.3.252 (#1856). A push to main stays opt-in, and a manual
        # run on main always works (#1056).
        workflow = (ROOT / ".github/workflows/docker-build.yml").read_text()
        job = workflow.split("\n  build-and-push:\n", 1)[1]
        gate = job.split("    if: >-\n", 1)[1].split("\n    runs-on:", 1)[0]
        expression = " ".join(gate.split())
        expression = re.sub(r"startsWith\(([^,]+), ('[^']*')\)", r"(\1).startswith(\2)", expression)
        self.assertNotIn("startsWith", expression)
        self.assertIn("github.ref_protected", expression)
        expression = expression.replace("&&", " and ").replace("||", " or ")
        for event, ref, protected, switch, publishes in (
            ("push", "refs/tags/v0.3.255", True, "", True),
            ("push", "refs/tags/v0.3.255", False, "", False),
            ("push", "refs/heads/main", True, "", False),
            ("push", "refs/heads/main", True, "true", True),
            ("push", "refs/heads/main", True, "false", False),
            ("push", "refs/heads/main", False, "true", False),
            ("workflow_dispatch", "refs/heads/main", True, "", True),
            ("workflow_dispatch", "refs/heads/main", False, "", False),
            ("workflow_dispatch", "refs/tags/v0.3.255", True, "", False),
        ):
            with self.subTest(event=event, ref=ref, protected=protected, switch=switch):
                context = {
                    "github": SimpleNamespace(event_name=event, ref=ref, ref_protected=protected),
                    "vars": SimpleNamespace(MOCKFORGE_AUTO_IMAGE_PUBLISH=switch),
                }
                self.assertEqual(bool(eval(expression, {"__builtins__": {}}, context)), publishes)

    def test_manual_canary_selects_one_known_image(self) -> None:
        workflow = (ROOT / ".github/workflows/ashburn-images.yml").read_text()
        script = workflow.split("python3 - <<'PY' >> \"$GITHUB_OUTPUT\"\n", 1)[1].split("\n          PY", 1)[0]
        script = "\n".join(line.removeprefix("          ") for line in script.splitlines())
        env = {**os.environ, "WANTED_IMAGE": "mockforge-tunnel-relay"}
        result = subprocess.run(["python3", "-c", script], env=env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        matrix = json.loads(result.stdout.removeprefix("matrix="))
        self.assertEqual(matrix["include"], [{"app": "mockforge-tunnel-relay", "dockerfile": "Dockerfile.tunnel"}])
        env["WANTED_IMAGE"] = "mockforge-test-runner"
        runner = subprocess.run(["python3", "-c", script], env=env, text=True, capture_output=True)
        self.assertEqual(runner.returncode, 0, runner.stderr)
        self.assertEqual(
            json.loads(runner.stdout.removeprefix("matrix="))["include"],
            [{"app": "mockforge-test-runner", "dockerfile": "Dockerfile.runner"}],
        )
        env["WANTED_IMAGE"] = ""
        everything = subprocess.run(["python3", "-c", script], env=env, text=True, capture_output=True)
        self.assertEqual(everything.returncode, 0, everything.stderr)
        self.assertEqual(
            [entry["app"] for entry in json.loads(everything.stdout.removeprefix("matrix="))["include"]],
            ["mockforge-egress", "mockforge-registry", "mockforge-test-runner", "mockforge-tunnel-relay"],
        )
        env["WANTED_IMAGE"] = "not-an-image"
        invalid = subprocess.run(["python3", "-c", script], env=env, text=True, capture_output=True)
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("unknown image", invalid.stderr)

    def test_runner_env_docs_match_what_the_runner_reads(self) -> None:
        # fly.runner.toml once documented REDIS_URL, MOCKFORGE_RUNNER_REGISTRY_URL
        # and MOCKFORGE_RUNNER_CALLBACK_TOKEN, none of which the runner reads,
        # so a deploy following it would exit at startup on a missing variable.
        config = (ROOT / "crates/mockforge-test-runner/src/config.rs").read_text()
        read = set(re.findall(r'"(MOCKFORGE_RUNNER_[A-Z0-9_]+)"', config))
        required = set(re.findall(r'required_env\("(MOCKFORGE_RUNNER_[A-Z0-9_]+)"\)', config))
        self.assertEqual(
            required,
            {
                "MOCKFORGE_RUNNER_REDIS_URL",
                "MOCKFORGE_RUNNER_REGISTRY_INTERNAL_BASE_URL",
                "MOCKFORGE_RUNNER_REGISTRY_INTERNAL_TOKEN",
            },
        )
        guide = (ROOT / "docs/ASHBURN_IMAGE_SUPPLY.md").read_text()
        for name in read:
            self.assertIn(f"`{name}`", guide)
        # The registry hardcodes the queue key; the runner default must match it.
        run_queue = (ROOT / "crates/mockforge-registry-server/src/run_queue.rs").read_text()
        self.assertIn('DEFAULT_QUEUE_KEY: &str = "test_runs:queued"', run_queue)
        self.assertIn('"test_runs:queued"', config)

    def test_demo_command_is_documented_before_repointing_image(self) -> None:
        guide = (ROOT / "docs/ASHBURN_IMAGE_SUPPLY.md").read_text()
        for path in (
            "ecommerce-store/openapi.json",
            "weather-geo/openapi.json",
            "chat-api/openapi.json",
        ):
            self.assertIn(path, guide)
        self.assertIn("command:", guide)


if __name__ == "__main__":
    unittest.main()
