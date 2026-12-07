"""Managed lab verdict and lifecycle contracts; no container engine required."""

import argparse
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from types import SimpleNamespace
from unittest.mock import patch

# Target runs need an authorization attestation; these tests use local fixtures.
os.environ.setdefault("MOCKFORGE_CVE_AUTHORIZED", "1")

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import cve_lab_catalog as catalog
import cve_lab_engine as engine
import cve_lab_http2 as http2_module
import cve_lab_payloads as payloads
import cve_lab_exploits as exploits
import cve_lab_nuclei as nuclei
import cve_lab_evidence as evidence
import cve_lab_transport as transport

try:
    import cve_lab_sent as sent
except ImportError:
    sent = None

SPEC = importlib.util.spec_from_file_location(
    "managed_cve_lab", Path(__file__).resolve().parents[1] / "cve_lab.py"
)
lab = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lab)


def completed(stdout="", returncode=0):
    return subprocess.CompletedProcess([], returncode, stdout, "")


def completed_output(stdout="", stderr="", returncode=0):
    return subprocess.CompletedProcess([], returncode, stdout, stderr)


# Run-level tests stub the --network=host namespace probe as shared, so they
# never start a real container; HostNetworkTests cover the probe itself.
SHARED_HOST_NETWORK = {"host": "net:[1]", "container": "net:[1]", "shared": True}


@contextlib.contextmanager
def linux_doctor_host():
    """doctor's platform gate refuses non-Linux hosts; stub the platform and
    engine-lookup checks so doctor tests stay OS-free and engine-free."""
    with patch.object(
        engine,
        "platform",
        SimpleNamespace(
            system=lambda: "Linux",
            machine=lambda: "amd64",
            python_version=lambda: "3.11.9",
        ),
    ), patch.object(
        engine, "shutil", SimpleNamespace(which=lambda name: "/usr/bin/" + name)
    ):
        yield


class LifecycleTests(unittest.TestCase):
    def test_pack_capabilities_are_narrow_and_ordered_after_cap_drop(self):
        for cve in ("CVE-2026-109618", "CVE-2026-109619"):
            with self.subTest(cve=cve), tempfile.TemporaryDirectory() as directory:
                with patch.object(
                    engine,
                    "command",
                    side_effect=[
                        completed(),
                        completed("127.0.0.1:12345\n"),
                        completed("application log"),
                    ],
                ) as command, patch.object(engine, "request", return_value=(200, [], b"ok")), patch.object(
                    engine, "owned_remove"
                ):
                    with engine.lab(
                        "docker", "our-run", Path(directory), catalog.PACKS[cve]
                    ):
                        pass
                run_args = command.call_args_list[0].args[0]
                drop = run_args.index("--cap-drop=ALL")
                add_uid = run_args.index("--cap-add=SETUID")
                add_gid = run_args.index("--cap-add=SETGID")
                self.assertLess(drop, add_uid)
                self.assertLess(drop, add_gid)
                self.assertLess(add_uid, add_gid)
                self.assertIn("--security-opt=no-new-privileges", run_args)

        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                engine, "command", side_effect=[completed(), completed("127.0.0.1:12345\n"), completed("log")]
            ) as command, patch.object(engine, "request", return_value=(200, [], b"ok")), patch.object(
                engine, "owned_remove"
            ):
                with engine.lab(
                    "docker", "our-run", Path(directory), catalog.PACKS["CVE-2025-29927"]
                ):
                    pass
            run_args = command.call_args_list[0].args[0]
            self.assertIn("--cap-drop=ALL", run_args)
            self.assertFalse(any(arg.startswith("--cap-add=") for arg in run_args))

    def test_lab_rejects_unapproved_app_capability(self):
        pack = catalog.PACKS["CVE-2026-109618"]
        pack = {**pack, "app": {**pack["app"], "cap_add": ["SYS_ADMIN"]}}
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(engine, "command") as command, patch.object(
                engine, "owned_remove"
            ):
                with self.assertRaisesRegex(RuntimeError, "allowlist: SETUID, SETGID, CHOWN"):
                    with engine.lab("docker", "our-run", Path(directory), pack):
                        pass
            command.assert_not_called()

    def test_missing_port_mapping_raises_clean_diagnostic(self):
        # When the container never binds app["port"] (it exited or failed to
        # start), `docker port` returns no mapping. The engine must raise the
        # readiness RuntimeError that run() catches, not let an IndexError
        # escape as a raw traceback. General robustness fix for every pack.
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                engine,
                "command",
                side_effect=[
                    completed(),  # run -d
                    completed(""),  # port -> no mapping
                    completed("application log"),  # logs
                ],
            ), patch.object(engine, "owned_remove"):
                with self.assertRaisesRegex(RuntimeError, "failed to start"):
                    with engine.lab(
                        "docker", "our-run", Path(directory), catalog.PACKS[catalog.CVE]
                    ):
                        pass

    def test_cleanup_refuses_unowned_container(self):
        for labels in ({}, {catalog.LABEL: "another-run"}):
            with self.subTest(labels=labels):
                with patch.object(
                    engine,
                    "command",
                    return_value=completed(
                        json.dumps([{"Config": {"Labels": labels}}])
                    ),
                ) as command:
                    with self.assertRaisesRegex(RuntimeError, "unowned"):
                        engine.owned_remove("docker", "container", "our-run")
                    command.assert_called_once_with(
                        ["docker", "inspect", "container"], check=False
                    )

    def test_cleanup_removes_owned_container_only(self):
        with patch.object(engine, "doctor"), patch.object(
            engine,
            "command",
            side_effect=[
                completed(json.dumps([{"Config": {"Labels": {catalog.LABEL: "our-run"}}}])),
                completed(),
            ],
        ) as command:
            engine.owned_remove("docker", "container", "our-run")
        self.assertEqual(command.call_args.args[0], ["docker", "rm", "-f", "container"])

    def test_cleanup_already_absent_is_idempotent(self):
        with patch.object(
            engine, "command", side_effect=[completed(returncode=1), completed()]
        ):
            engine.owned_remove("docker", "container", "our-run")

    def test_cleanup_engine_failure_is_not_absence(self):
        with patch.object(engine, "command", return_value=completed(returncode=1)):
            with self.assertRaisesRegex(RuntimeError, "Cannot verify removal"):
                engine.owned_remove("docker", "container", "our-run")

    def test_cleanup_failed_inspect_of_existing_container_is_not_absence(self):
        with patch.object(engine, "doctor"), patch.object(
            engine,
            "command",
            side_effect=[completed(returncode=1), completed("container\n")],
        ):
            with self.assertRaisesRegex(RuntimeError, "Cannot verify removal"):
                engine.owned_remove("docker", "container", "our-run")

    def test_down_rejects_changed_engine_and_invalid_ownership(self):
        for ownership in (
            {"run_id": "a" * 32, "engine": "podman"},
            {"run_id": "../someone-elses-container", "engine": "docker"},
        ):
            with self.subTest(
                ownership=ownership
            ), tempfile.TemporaryDirectory() as directory:
                (Path(directory) / "ownership.json").write_text(json.dumps(ownership))
                with patch.object(
                    engine, "owned_remove"
                ) as remove, contextlib.redirect_stderr(io.StringIO()):
                    self.assertEqual(lab.main(["down", "--output-dir", directory]), 1)
                remove.assert_not_called()

    def test_existing_report_directory_is_never_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "report.json"
            report.write_text("existing evidence\n")
            with patch.object(lab, "prepare") as prepare, contextlib.redirect_stderr(
                io.StringIO()
            ):
                self.assertEqual(
                    lab.main(["run", lab.CVE, "--output-dir", directory]), 1
                )
            prepare.assert_not_called()
            self.assertEqual(report.read_text(), "existing evidence\n")
            self.assertEqual(list(Path(directory).iterdir()), [report])

    def test_lab_cleans_up_on_client_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                engine,
                "command",
                side_effect=[
                    completed(),
                    completed("127.0.0.1:12345\n"),
                    completed("application log"),
                ],
            ), patch.object(
                engine, "request", return_value=(200, [], b"login")
            ), patch.object(
                engine, "owned_remove"
            ) as remove:
                with self.assertRaisesRegex(RuntimeError, "client failed"):
                    with engine.lab("docker", "our-run", Path(directory), catalog.PACKS[catalog.CVE]):
                        raise RuntimeError("client failed")
            remove.assert_called_once_with("docker", "mockforge-cve-our-run", "our-run")
            self.assertEqual(
                (Path(directory) / "application.log").read_text(), "application log"
            )


class InputTests(unittest.TestCase):
    def test_unverified_packs_are_hidden_and_refused_unless_opted_in(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(lab.main(["list"]), 0)
        packs = json.loads(output.getvalue())
        self.assertIn("CVE-2025-29927", packs)
        # Reproduced on a lab host, so they are listed without --include-unverified.
        self.assertIn("CVE-2026-111497", packs)
        self.assertIn("CVE-2026-33017", packs)
        self.assertIn("CVE-2024-27199", packs)
        # Its lab image is still pending review, so nobody can reproduce it
        # through the runner: hidden like any other unverified pack.
        self.assertNotIn("CVE-2024-4577", packs)
        for cve in ("CVE-2026-109618", "CVE-2026-109619"):
            self.assertNotIn(cve, packs)

        for action, hidden in (
            (action, hidden)
            for action in ("run", "prepare")
            for hidden in ("CVE-2026-109618", "CVE-2026-109619")
        ):
            err = io.StringIO()
            with self.subTest(action=action, cve=hidden), patch.object(lab, "prepare") as prepare, patch.object(lab, "run") as run, contextlib.redirect_stderr(err):
                args = [action, hidden]
                if action == "run":
                    args += ["--output-dir", "unused-output"]
                self.assertEqual(lab.main(args), 1)
                self.assertIn(
                    f"{hidden} is an unverified lab pack (its trigger has not reproduced on a lab host); pass --include-unverified to run it for development",
                    err.getvalue(),
                )
                prepare.assert_not_called()
                run.assert_not_called()

    def test_pack_without_verified_field_counts_as_unverified(self):
        # A pack that omits "verified" must behave exactly like one that
        # declares "verified": False; silence no longer means verified.
        synthetic = {
            "CVE-2099-00001": {"catalog": {"cve": "CVE-2099-00001"}},
            "CVE-2099-00002": {
                "verified": False,
                "catalog": {"cve": "CVE-2099-00002"},
            },
        }
        with patch.dict(lab.PACKS, synthetic):
            for cve in ("CVE-2099-00001", "CVE-2099-00002"):
                with self.subTest(cve=cve):
                    self.assertNotIn(cve, lab.verified_cves())
                    self.assertIn(cve, lab.verified_cves(include_unverified=True))
                    with self.assertRaisesRegex(
                        ValueError, "pass --include-unverified"
                    ):
                        lab.require_verified(cve, include_unverified=False)
                    lab.require_verified(cve, include_unverified=True)

            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(lab.main(["list"]), 0)
            packs = json.loads(output.getvalue())
            self.assertNotIn("CVE-2099-00001", packs)
            self.assertNotIn("CVE-2099-00002", packs)
            self.assertIn("CVE-2025-29927", packs)

            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(lab.main(["--include-unverified", "list"]), 0)
            packs = json.loads(output.getvalue())
            self.assertIn("CVE-2099-00001", packs)
            self.assertIn("CVE-2099-00002", packs)

            for action in ("run", "prepare"):
                for cve in ("CVE-2099-00001", "CVE-2099-00002"):
                    err = io.StringIO()
                    with self.subTest(action=action, cve=cve), patch.object(
                        lab, "prepare"
                    ) as prepare, patch.object(lab, "run") as run, contextlib.redirect_stderr(err):
                        args = [action, cve]
                        if action == "run":
                            args += ["--output-dir", "unused-output"]
                        self.assertEqual(lab.main(args), 1)
                        self.assertIn(
                            f"{cve} is an unverified lab pack (its trigger has not "
                            "reproduced on a lab host); pass --include-unverified to "
                            "run it for development",
                            err.getvalue(),
                        )
                        prepare.assert_not_called()
                        run.assert_not_called()

    def test_include_unverified_lists_and_runs_development_pack(self):
        for flag_order in (
            ["--include-unverified", "list"],
        ):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(lab.main(flag_order), 0)
            packs = json.loads(output.getvalue())
            self.assertIn("CVE-2026-109618", packs)
            self.assertIn("CVE-2026-109619", packs)

        with patch.object(lab, "prepare") as prepare:
            self.assertEqual(
                lab.main(["--include-unverified", "prepare", "CVE-2026-109618"]),
                0,
            )
        prepare.assert_called_once()

        with patch.object(lab, "run", return_value=0) as run:
            self.assertEqual(
                lab.main([
                    "--include-unverified", "run", "CVE-2026-109618",
                    "--output-dir", "unused-output",
                ]),
                0,
            )
        run.assert_called_once()

    def test_include_unverified_is_helped_and_global_only(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(SystemExit) as error:
            lab.main(["--help"])
        self.assertEqual(error.exception.code, 0)
        self.assertIn("--include-unverified", output.getvalue())

        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
            lab.main(["down", "--include-unverified", "--output-dir", "unused-output"])
        self.assertEqual(error.exception.code, 2)

    def test_unsupported_cve_is_rejected_before_download(self):
        for action in ("prepare", "run"):
            with self.subTest(action=action), patch.object(
                lab, "prepare"
            ) as prepare, contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    lab.main([action, "CVE-2099-99999"])
                self.assertEqual(error.exception.code, 2)
                prepare.assert_not_called()

    def test_run_requires_output_directory(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(
            SystemExit
        ) as error:
            lab.main(["run", lab.CVE])
        self.assertEqual(error.exception.code, 2)

    def test_accepts_http_origins(self):
        for url in (
            "http://localhost:8080",
            "https://example.test/",
            "http://[::1]:8080",
        ):
            with self.subTest(url=url):
                self.assertIsNotNone(transport.target_url(url).hostname)

    def test_rejects_non_origin_targets(self):
        for url in (
            "file:///tmp/lab",
            "http:///",
            "http://user:password@host",
            "http://host/app",
            "http://host/?query=1",
            "http://host/#fragment",
            "http://host:0",
            "http://host:65536",
            "http://host:abc",
        ):
            with self.subTest(url=url), self.assertRaises(ValueError):
                transport.target_url(url)


class VerdictTests(unittest.TestCase):
    def setUp(self):
        self.baseline = {"status": 200, "marker": True}
        self.target = {"token": "attack", "status": 403, "marker": False}
        self.before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 307,
        }
        self.after = {
            "token": "after",
            "status": 200,
            "root_token": "after-root",
            "root_status": 307,
        }
        self.records = [
            {"tokens": [control[key]], "status": status}
            for control in (self.before, self.after)
            for key, status in (("token", 200), ("root_token", 307))
        ]

    def verdict(self):
        return self.outcome()[0]

    def outcome(self):
        return evidence.classify(
            self.baseline, self.target, self.before, self.after, self.records, 403
        )

    def test_correlated_controls_and_blocked_signature_pass(self):
        self.assertEqual(self.verdict(), "pass")

    def test_baseline_must_demonstrate_vulnerability(self):
        for baseline in (
            {"status": 403, "marker": True},
            {"status": 200, "marker": False},
        ):
            with self.subTest(baseline=baseline):
                self.baseline = baseline
                self.assertEqual(self.verdict(), "inconclusive")

    def test_missing_login_origin_observation_is_inconclusive(self):
        self.records = self.records[1:]
        self.assertEqual(self.verdict(), "inconclusive")

    def test_failed_login_control_is_inconclusive(self):
        self.after["status"] = 503
        self.assertEqual(self.verdict(), "inconclusive")

    def test_duplicate_control_evidence_is_inconclusive(self):
        self.records.append(self.records[0])
        self.assertEqual(self.verdict(), "inconclusive")

    def test_signature_reaching_origin_fails_even_if_response_is_block_status(self):
        self.records.append({"tokens": ["attack"], "status": 200})
        self.assertEqual(self.verdict(), "fail")

    def test_unexpected_rejection_is_inconclusive(self):
        self.target["status"] = 502
        self.assertEqual(self.verdict(), "inconclusive")

    def test_block_status_mismatch_reason_names_the_observed_status_and_fix(self):
        self.target["status"] = 418
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("418", reason)
        self.assertIn("403", reason)
        self.assertIn("--block-status 418", reason)

    def test_uncorrelated_origin_request_cannot_pass(self):
        self.records.append({"tokens": [None, None], "status": 200})
        self.assertEqual(self.verdict(), "inconclusive")

    def test_rewritten_origin_correlation_cannot_pass(self):
        self.records.append({"tokens": ["rewritten", "rewritten"], "status": 200})
        self.assertEqual(self.verdict(), "inconclusive")

    def test_blanket_block_of_root_path_cannot_pass(self):
        self.before["root_status"] = 403
        self.after["root_status"] = 403
        self.assertEqual(self.verdict(), "inconclusive")

    def test_missing_root_origin_evidence_is_inconclusive(self):
        self.records = [
            record for record in self.records if "after-root" not in record["tokens"]
        ]
        self.assertEqual(self.verdict(), "inconclusive")

    def test_origin_error_on_root_control_is_inconclusive(self):
        self.records[1]["status"] = 502
        self.assertEqual(self.verdict(), "inconclusive")

class PackRegistryTests(unittest.TestCase):
    """Pack data drives the runner; the reviewed pack stays byte-compatible."""

    def setUp(self):
        import tempfile

        self._temp = tempfile.TemporaryDirectory()
        self.directory1 = self._temp.name

    def tearDown(self):
        self._temp.cleanup()

    def test_legacy_exports_match_the_shipped_pack(self):
        self.assertEqual(catalog.CVE, "CVE-2025-29927")
        self.assertEqual(catalog.CATALOG, catalog.PACKS[catalog.CVE]["catalog"])
        self.assertEqual(
            catalog.SIGNATURE,
            catalog.PACKS[catalog.CVE]["probe"]["headers"]["x-middleware-subrequest"],
        )

    def test_shipped_pack_carries_runner_config(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        for key in ("catalog", "probe", "app"):
            self.assertIn(key, pack)
        self.assertEqual(pack["app"]["port"], "3000/tcp")
        self.assertEqual(pack["app"]["readiness"], {"path": "/login", "status": 200})

    def test_template_renders_the_signature_request(self):
        text = nuclei.template(catalog.PACKS["CVE-2025-29927"], "run1-baseline")
        self.assertIn("id: mockforge-nextjs-29927-observation", text)
        self.assertIn("method: GET", text)
        self.assertIn('X-Mockforge-Cve: "run1-baseline"', text)
        self.assertIn("x-middleware-subrequest: \"middleware:", text)
        self.assertIn("__mockforge_cve=run1-baseline", text)

    def test_template_renders_post_bodies_for_body_packs(self):
        import copy

        synthetic = copy.deepcopy(catalog.PACKS["CVE-2025-29927"])
        synthetic["probe"].update(
            {
                "template_id": "mockforge-synthetic-observation",
                "template_name": "MockForge synthetic observation",
                "method": "POST",
                "body": "<?php echo '{token}';?>",
            }
        )
        text = nuclei.template(synthetic, "tok")
        self.assertIn("method: POST", text)
        self.assertIn("<?php echo 'tok';?>", text)
        self.assertIn("id: mockforge-synthetic-observation", text)

    def test_prepare_pulls_only_the_packs_pinned_images(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        images = (
            pack["catalog"]["application_image"],
            pack["catalog"]["runner_image"],
        )
        with patch.object(engine, "doctor"), patch.object(
            engine,
            "command",
            side_effect=[
                completed(returncode=1),
                completed(),
                completed(),
                completed(returncode=1),
                completed(),
                completed(),
            ],
        ) as command:
            engine.prepare("docker", pack)
        pulled = [
            call.args[0] for call in command.call_args_list if call.args[0][1] == "pull"
        ]
        self.assertEqual(pulled, [["docker", "pull", images[0]], ["docker", "pull", images[1]]])

    def test_prepare_touches_no_registry_when_images_are_present(self):
        """Offline pin (a): with both pinned images already local, prepare
        only inspects by digest - it never pulls, so later runs need no
        registry connection."""
        pack = catalog.PACKS["CVE-2025-29927"]
        # prepare's loop inspects each image twice when it is already
        # present: the pull-if-missing check and the by-digest assertion.
        with patch.object(engine, "doctor"), patch.object(
            engine,
            "command",
            return_value=completed(),
        ) as command:
            engine.prepare("docker", pack)
        self.assertEqual(len(command.call_args_list), 4)
        for call in command.call_args_list:
            self.assertEqual(call.args[0][1], "image")
            self.assertEqual(call.args[0][2], "inspect")
        pulls = [call for call in command.call_args_list if call.args[0][1] == "pull"]
        self.assertEqual(pulls, [])

    def test_lab_uses_only_the_pinned_application_image_on_loopback(self):
        """Offline pin (a): the application container runs from the pack's
        pinned image and publishes on loopback only; nothing pulls."""
        pack = catalog.PACKS["CVE-2025-29927"]
        with tempfile.TemporaryDirectory() as directory, patch.object(
            engine,
            "command",
            side_effect=[
                completed(),
                completed("127.0.0.1:12345\n"),
                completed("application log"),
            ],
        ) as command, patch.object(
            engine, "request", return_value=(200, [], b"login")
        ), patch.object(
            engine, "owned_remove"
        ):
            with engine.lab("docker", "our-run", Path(directory), pack):
                pass
            run_args = command.call_args_list[0].args[0]
            pulls = [call.args[0] for call in command.call_args_list if call.args[0][1] == "pull"]
        self.assertIn(pack["catalog"]["application_image"], run_args)
        self.assertIn("-p", run_args)
        self.assertIn("127.0.0.1::3000/tcp", run_args)
        self.assertEqual(pulls, [])

    def test_probe_uses_the_pinned_runner_image_with_update_checks_disabled(self):
        """Offline pin (a): the Nuclei client runs from the pack's pinned
        image with its update check disabled, so no registry or vendor
        connection happens during a run."""
        output = Path(self.directory1)
        pack = catalog.PACKS["CVE-2025-29927"]
        findings = json.dumps(
            {
                "template-id": "mockforge-nextjs-29927-observation",
                "response": "HTTP/1.1 200 OK\r\n",
            }
        )
        with patch.object(nuclei, "owned_remove"), patch.object(
            nuclei, "command", return_value=completed(stdout=f"{findings}\n")
        ) as command:
            nuclei.probe(
                "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
            )
        calls = [call.args[0] for call in command.call_args_list]
        # The client container is created from the pinned image, then started;
        # the image and the update-check flag live on the create call.
        created = [args for args in calls if "create" in args]
        self.assertEqual(len(created), 1, calls)
        self.assertIn(pack["catalog"]["runner_image"], created[0])
        self.assertIn("-duc", created[0])
        for args in calls:
            self.assertNotIn("pull", args)


class Cve20244577PackTests(unittest.TestCase):
    """The CVE-2024-4577 pack is complete except for its pending reviewed image."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2024-4577"]

    def test_pack_carries_runner_config(self):
        for key in ("catalog", "probe", "app", "controls"):
            self.assertIn(key, self.pack)
        self.assertEqual(self.pack["app"]["port"], "8080/tcp")
        self.assertEqual(
            self.pack["app"]["readiness"],
            {"path": "/php-cgi/php-cgi.exe", "status": 404},
        )
        self.assertEqual(
            self.pack["controls"]["benign_status"], self.pack["app"]["readiness"]["status"]
        )

    def test_pack_declares_its_image_unreviewed(self):
        self.assertEqual(
            self.pack["catalog"]["image_status"], "pending-lab-host-review"
        )
        self.assertNotIn("@sha256:", self.pack["catalog"]["application_image"])

    def test_probe_keeps_the_exploit_query_whole(self):
        probe = self.pack["probe"]
        self.assertEqual(probe["method"], "POST")
        # php-cgi parses the query string argv-style; a correlated query
        # parameter would fold into the injected switches, so the token only
        # rides the header.
        self.assertNotIn("__mockforge_cve", probe["path"])
        self.assertIn("%ADd+allow_url_include%3D1", probe["path"])
        self.assertIn("auto_prepend_file%3Dphp%3A%2F%2Finput", probe["path"])
        self.assertIsNone(probe["signature_header"])
        self.assertIn(probe["marker"], probe["body"])

    def test_prepare_refuses_the_unreviewed_image_before_any_engine_call(self):
        with patch.object(engine, "command") as command:
            with self.assertRaisesRegex(RuntimeError, "not pinned by digest"):
                engine.prepare("docker", self.pack)
        command.assert_not_called()

    def test_the_pack_is_hidden_and_refused_as_unverified_by_default(self):
        # "Verified" means a run with the image the pack names has reproduced
        # the trigger on a lab host. This image is pending review, so the pack
        # is not listed next to packs that run, and the refusal says why.
        self.assertIs(self.pack["verified"], False)
        self.assertNotIn("CVE-2024-4577", lab.verified_cves())
        self.assertIn("CVE-2024-4577", lab.verified_cves(include_unverified=True))
        err = io.StringIO()
        with patch.object(lab, "prepare") as prepare, patch.object(
            lab, "run"
        ) as run, contextlib.redirect_stderr(err):
            self.assertEqual(
                lab.main(["run", "CVE-2024-4577", "--output-dir", "unused-output"]), 1
            )
        prepare.assert_not_called()
        run.assert_not_called()
        self.assertIn(
            "CVE-2024-4577 is an unverified lab pack (its lab image is still "
            "pending review, so its trigger has not been reproduced through the "
            "runner); pass --include-unverified to run it for development",
            err.getvalue(),
        )
        self.assertNotIn("has not reproduced on a lab host", err.getvalue())

    def test_run_of_the_pending_pack_refuses_and_records_why(self):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, patch.object(
            engine, "command"
        ) as command, contextlib.redirect_stdout(
            stdout
        ), contextlib.redirect_stderr(stderr):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(
                    [
                        "--include-unverified",
                        "run",
                        "CVE-2024-4577",
                        "--output-dir",
                        str(output),
                    ]
                ),
                1,
            )
            command.assert_not_called()
            report = json.loads((output / "report.json").read_text())
        self.assertIn("Lab image pending review", stdout.getvalue())
        self.assertIs(report["pack_verified"], False)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIn("not pinned by digest", report["reason"])

    def test_template_renders_the_cgi_injection_observation(self):
        text = nuclei.template(self.pack, "run1-baseline")
        self.assertIn("id: mockforge-phpcgi-4577-observation", text)
        self.assertIn("method: POST", text)
        self.assertIn('X-Mockforge-Cve: "run1-baseline"', text)
        self.assertIn("%ADd+allow_url_include%3D1", text)
        self.assertIn("<?php echo 'MOCKFORGE-CVE-2024-4577'; ?>", text)
        self.assertNotIn("__mockforge_cve", text)


class Cve20244577VerdictTests(unittest.TestCase):
    """The CGI classifier mirrors the blocking semantics for the PHP pack."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2024-4577"]
        self.baseline = {"status": 200, "marker": True}
        self.target = {"token": "attack", "status": 403, "marker": False}
        self.before = {
            "token": "before",
            "status": 404,
            "root_token": "before-root",
            "root_status": 200,
        }
        self.after = {
            "token": "after",
            "status": 404,
            "root_token": "after-root",
            "root_status": 200,
        }
        self.records = [
            {"tokens": [control[key]], "status": status}
            for control in (self.before, self.after)
            for key, status in (("token", 404), ("root_token", 200))
        ]

    def outcome(self):
        return evidence.CLASSIFIERS["cgi-argument-injection"](
            self.pack, self.baseline, self.target, self.before, self.after, self.records, 403
        )

    def verdict(self):
        return self.outcome()[0]

    def test_correlated_controls_and_blocked_exploit_pass(self):
        self.assertEqual(self.verdict(), "pass")

    def test_baseline_must_execute_the_payload(self):
        for baseline in (
            {"status": 404, "marker": True},
            {"status": 200, "marker": False},
        ):
            with self.subTest(baseline=baseline):
                self.baseline = baseline
                self.assertEqual(self.verdict(), "inconclusive")

    def test_failed_benign_control_is_inconclusive(self):
        self.after["status"] = 200
        self.assertEqual(self.verdict(), "inconclusive")

    def test_blanket_block_of_the_ordinary_path_is_inconclusive(self):
        self.before["root_status"] = 403
        self.after["root_status"] = 403
        self.assertEqual(self.verdict(), "inconclusive")

    def test_exploit_reaching_origin_fails_even_if_response_is_block_status(self):
        self.records.append({"tokens": ["attack"], "status": 200})
        self.assertEqual(self.verdict(), "fail")

    def test_unexpected_rejection_is_inconclusive(self):
        self.target["status"] = 502
        self.assertEqual(self.verdict(), "inconclusive")

    def test_block_status_mismatch_reason_names_the_observed_status_and_fix(self):
        self.target["status"] = 418
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("418", reason)
        self.assertIn("403", reason)
        self.assertIn("--block-status 418", reason)

    def test_uncorrelated_origin_request_cannot_pass(self):
        self.records.append({"tokens": [None, None], "status": 200})
        self.assertEqual(self.verdict(), "inconclusive")

    def test_gate_accepts_a_reproduced_direct_run(self):
        baseline_control = {"status": 404, "root_status": 200}
        baseline = {"status": 200, "marker": True}
        evidence.BASELINE_GATES["cgi-argument-injection"](
            self.pack, baseline_control, baseline
        )

    def test_gate_rejects_mismatched_direct_runs(self):
        for baseline_control, baseline in (
            ({"status": 200, "root_status": 200}, {"status": 200, "marker": True}),
            ({"status": 404, "root_status": 404}, {"status": 200, "marker": True}),
            ({"status": 404, "root_status": 200}, {"status": 200, "marker": False}),
        ):
            with self.subTest(baseline_control=baseline_control):
                with self.assertRaisesRegex(RuntimeError, "PHP code execution"):
                    evidence.BASELINE_GATES["cgi-argument-injection"](
                        self.pack, baseline_control, baseline
                    )


class TransportForwardingTests(unittest.TestCase):
    """The recorder forwards GET and POST with bodies on owned loopback ports."""

    def setUp(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        seen = []

        class Backend(BaseHTTPRequestHandler):
            def _reply(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length) if length else b""
                seen.append((self.command, self.path, body))
                self.send_response(201)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            do_GET = _reply
            do_POST = _reply

            def log_message(self, *_args):
                pass

        self.backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=self.backend.serve_forever, daemon=True).start()
        self.backend_port = self.backend.server_address[1]
        self.seen = seen

    def tearDown(self):
        self.backend.shutdown()
        self.backend.server_close()

    @contextlib.contextmanager
    def recorder(self, signature_header=None):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        records = []
        with transport.receiver(
            port,
            "127.0.0.1",
            f"http://127.0.0.1:{self.backend_port}",
            signature_header=signature_header,
        ) as records:
            yield f"http://127.0.0.1:{port}", records

    def test_get_requests_are_forwarded_and_observed(self):
        with self.recorder() as (base, records):
            status, _headers, body = transport.request(
                base,
                "/login?__mockforge_cve=tok1",
                {"X-Mockforge-Cve": "tok1"},
            )
        self.assertEqual(status, 201)
        self.assertEqual(body, b"ok")
        self.assertEqual(self.seen[0][0], "GET")
        self.assertEqual(records[0]["method"], "GET")
        self.assertIn("tok1", records[0]["tokens"])

    def test_the_recorder_waits_for_an_answer_as_long_as_it_is_given(self):
        # Each forwarded request is waited for the default five seconds, or
        # the pack's allowance when the recorder is given one: the seconds
        # reach the forward itself. Only a forward says how long it waits.
        real_request = transport.request
        waited = []

        def recording_request(base, path, *args, **kwargs):
            if "timeout" in kwargs:
                waited.append(kwargs["timeout"])
            return real_request(base, path, *args, **kwargs)

        with patch.object(transport, "request", side_effect=recording_request):
            with self.recorder() as (base, _records):
                transport.request(base, "/login?__mockforge_cve=tok1", {"X-Mockforge-Cve": "tok1"})
            self.assertEqual(waited, [transport.DEFAULT_ANSWER_SECONDS])
            waited.clear()
            with socket.socket() as reservation:
                reservation.bind(("127.0.0.1", 0))
                port = reservation.getsockname()[1]
            with transport.receiver(
                port,
                "127.0.0.1",
                f"http://127.0.0.1:{self.backend_port}",
                answer_seconds=17,
            ) as records:
                status, _headers, _body = transport.request(
                    f"http://127.0.0.1:{port}", "/login?__mockforge_cve=tok2", {}
                )
            self.assertEqual(status, 201)
            self.assertEqual(waited, [17])
            self.assertNotIn("error", records[0])

    def test_a_request_is_waited_for_as_long_as_it_is_given(self):
        import time
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        class Slow(BaseHTTPRequestHandler):
            def do_GET(self):
                time.sleep(1.5)
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            def log_message(self, *_args):
                pass

        class SlowServer(ThreadingHTTPServer):
            def handle_error(self, *_args):
                # The first request has stopped waiting when the answer is
                # written; that is the point of the test.
                pass

        slow = SlowServer(("127.0.0.1", 0), Slow)
        threading.Thread(target=slow.serve_forever, daemon=True).start()
        try:
            base = f"http://127.0.0.1:{slow.server_address[1]}"
            with self.assertRaises(TimeoutError):
                transport.request(base, "/", timeout=0.5, log_sent=False)
            status, _headers, body = transport.request(base, "/", timeout=5, log_sent=False)
            self.assertEqual((status, body), (200, b"ok"))
        finally:
            slow.shutdown()
            slow.server_close()

    def test_post_bodies_are_forwarded_and_observed(self):
        with self.recorder() as (base, records):
            status, _headers, body = transport.request(
                base,
                "/?%ADd+auto_prepend_file%3Dphp://input&__mockforge_cve=tok2",
                {"X-MockForge-Cve": "tok2"},
                method="POST",
                body=b"<?php echo 'tok2';?>",
            )
        self.assertEqual(status, 201)
        self.assertEqual(body, b"ok")
        self.assertEqual(self.seen[0][0], "POST")
        self.assertEqual(self.seen[0][2], b"<?php echo 'tok2';?>")
        self.assertEqual(records[0]["method"], "POST")
        self.assertIn("tok2", records[0]["tokens"])

    def test_signature_header_is_recorded_only_when_configured(self):
        with self.recorder(signature_header="x-middleware-subrequest") as (
            base,
            records,
        ):
            transport.request(
                base,
                "/?__mockforge_cve=tok3",
                {"X-Mockforge-Cve": "tok3", "x-middleware-subrequest": "middleware:chain"},
            )
        self.assertEqual(records[0]["signature"], "middleware:chain")
        with self.recorder() as (base, records):
            transport.request(
                base,
                "/php-cgi/php-cgi.exe?%ADd+allow_url_include%3D1",
                {"X-Mockforge-Cve": "tok4"},
                method="POST",
            )
        self.assertIsNone(records[0]["signature"])
        self.assertIn("tok4", records[0]["tokens"])

    def test_control_requests_follow_the_pack_paths(self):
        pack = {
            "controls": {
                "benign_path": "/benign?__mockforge_cve={token}",
                "benign_status": 404,
                "ordinary_path": "/ordinary?__mockforge_cve={token}",
                "ordinary_status": 200,
            }
        }
        with self.recorder() as (base, records):
            outcome = transport.control(pack, base, "run1", "phase")
        paths = [item[1] for item in self.seen]
        self.assertEqual(len(paths), 2)
        self.assertTrue(paths[0].startswith("/benign?__mockforge_cve=run1-phase-"))
        ordinary_token = paths[1].split("__mockforge_cve=")[1]
        self.assertTrue(ordinary_token.startswith("run1-phase-"))
        self.assertTrue(ordinary_token.endswith("-root"))
        self.assertEqual(outcome["root_token"], ordinary_token)
        self.assertEqual(outcome["root_token"], outcome["token"] + "-root")
        self.assertEqual(len(records), 2)

    def test_oversized_post_bodies_are_rejected(self):
        import http.client as http_client

        with patch.object(transport, "MAX_FORWARDED_BODY", 8), self.recorder() as (
            base,
            _records,
        ):
            url = transport.target_url(base)
            connection = http_client.HTTPConnection(url.hostname, url.port, timeout=5)
            try:
                connection.putrequest("POST", "/?__mockforge_cve=tok3")
                connection.putheader("Content-Length", "16")
                connection.endheaders(message_body=b"0123456789abcdef")
                response = connection.getresponse()
                self.assertEqual(response.status, 413)
            finally:
                connection.close()
        # The recorder refused before forwarding anything to the backend.
        self.assertEqual(self.seen, [])

    def test_a_tls_handshake_on_the_recorder_is_written_down_and_nothing_is_forwarded(self):
        # A pool whose upstream is HTTPS opens a TLS handshake on a recorder
        # that listens on HTTP. Nothing can be said to it; the connection is
        # closed, and what came is written down for the run to say so.
        with self.recorder() as (base, records):
            url = transport.target_url(base)
            with socket.create_connection((url.hostname, url.port), timeout=5) as pool:
                pool.sendall(b"\x16\x03\x01\x00\x05\x01\x00\x00\x01\x00")
                self.assertEqual(pool.recv(64), b"")
        self.assertEqual(
            [seen for seen in records if seen.get("tls")], [transport.tls_handshake()]
        )
        self.assertEqual(self.seen, [])


class VerdictDescriptionTests(unittest.TestCase):
    """Reports state exposed / not exposed plainly, with per-check detail."""

    def setUp(self):
        super().setUp()
        self.base_report = {
            "verdict": "pass",
            "reason": "expected rejection with no correlated origin request and healthy controls",
            "target": "https://lb.example",
            "pack": {"cve": "CVE-2025-29927"},
            "evidence_checks": [
                {"check": "direct baseline reproduces the vulnerability", "outcome": "ok"},
                {"check": "signature request was blocked at the target", "outcome": "ok"},
            ],
        }

    def test_pass_says_not_exposed_with_target_and_cve(self):
        text = evidence.describe(self.base_report)
        self.assertIn("https://lb.example is NOT exposed to CVE-2025-29927", text)
        self.assertIn("pass: ", text)
        self.assertIn("Reason: expected rejection", text)

    def test_fail_says_exposed_with_reason_and_details(self):
        self.base_report.update(
            verdict="fail",
            reason="signature request reached the origin; blocking assertion failed",
            evidence_checks=[
                {"check": "direct baseline reproduces the vulnerability", "outcome": "ok"},
                {
                    "check": "signature request was blocked at the target",
                    "outcome": "not satisfied, reached the origin with status 200",
                },
            ],
        )
        text = evidence.describe(self.base_report)
        self.assertIn("https://lb.example is EXPOSED to CVE-2025-29927", text)
        self.assertIn("attack traffic reached your origin", text)
        self.assertIn("reached the origin with status 200", text)

    def test_inconclusive_defers_the_exposure_judgment(self):
        self.base_report.update(verdict="inconclusive", reason="benign controls did not corroborate origin reachability")
        text = evidence.describe(self.base_report)
        self.assertIn("no exposure determination could be made for https://lb.example", text)

    def test_a_determination_prints_no_phases_and_an_old_report_still_prints(self):
        # The phases are said only where they answer a question: a run that
        # made a determination, and a report written before phases were
        # written down, print as before.
        self.base_report["phases"] = {
            "setup": "finished",
            "baseline": "reproduced",
            "target": "tested",
        }
        self.assertNotIn("Phases:", evidence.describe(self.base_report))
        self.assertNotIn("Phases:", evidence.describe({"verdict": "inconclusive", "reason": "r"}))

    def test_an_inconclusive_run_that_reached_its_target_says_so(self):
        self.base_report.update(
            verdict="inconclusive",
            reason="LB controls did not match this application's benign control responses",
            phases={"setup": "finished", "baseline": "reproduced", "target": "tested"},
        )
        said = evidence.describe(self.base_report)
        self.assertIn("Reason: LB controls did not match", said)
        self.assertIn(
            "  - baseline reproduction against the reference container: reproduced\n",
            said,
        )
        self.assertIn("  - the target phase: ran against https://lb.example", said)

    def test_baseline_confirmed_mentions_no_lb_was_tested(self):
        report = {"verdict": "baseline-confirmed", "reason": "Direct lab reproduction only; no LB tested", "pack": {"cve": "CVE-2025-29927"}}
        text = evidence.describe(report)
        self.assertIn("no LB/WAAP was tested", text)
        self.assertIn("no exposure determination was made", text)

    def test_direct_runs_use_the_lab_application_placeholder(self):
        report = {"verdict": "pass", "reason": "r", "pack": {"cve": "CVE-2025-29927"}}
        self.assertIn("the direct lab application is NOT exposed", evidence.describe(report))


class EvidenceCheckTests(unittest.TestCase):
    """classify() records each assertion so reports can show the deciding check."""

    def setUp(self):
        self.baseline = {"status": 200, "marker": True}
        self.target = {"token": "attack", "status": 403, "marker": False}
        self.before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 307,
        }
        self.after = {
            "token": "after",
            "status": 200,
            "root_token": "after-root",
            "root_status": 307,
        }
        self.records = [
            {"tokens": [control[key]], "status": status}
            for control in (self.before, self.after)
            for key, status in (("token", 200), ("root_token", 307))
        ]

    def outcome(self):
        return evidence.classify(
            self.baseline, self.target, self.before, self.after, self.records, 403
        )

    def test_pass_records_every_check_ok(self):
        _verdict, _reason, checks = self.outcome()
        self.assertTrue(all(check["outcome"] == "ok" for check in checks))
        names = [check["check"] for check in checks]
        self.assertIn("direct baseline reproduces the vulnerability", names)
        self.assertIn("signature request was blocked at the target", names)

    def test_fail_names_the_origin_reach_with_status(self):
        self.records.append({"tokens": ["attack"], "status": 200})
        _verdict, _reason, checks = self.outcome()
        blocked = [check for check in checks if check["check"] == "signature request was blocked at the target"]
        self.assertEqual(len(blocked), 1)
        self.assertIn("status 200", blocked[0]["outcome"])

    def test_short_circuit_stops_at_the_first_failed_check(self):
        self.baseline = {"status": 403, "marker": True}
        _verdict, _reason, checks = self.outcome()
        self.assertEqual(len(checks), 1)



class RunPlanTests(unittest.TestCase):
    """The run plan states the recorder endpoint and listen-address needs upfront."""

    def args(self, **overrides):
        defaults = {
            "cve": "CVE-2025-29927",
            "target": "https://lb.example",
            "listen_address": "127.0.0.1",
            "origin_port": 18082,
        }
        defaults.update(overrides)
        return argparse.Namespace(**defaults)

    def test_plan_states_recorder_endpoint_and_target(self):
        lines = lab.run_plan_lines(self.args())
        text = "\n".join(lines)
        self.assertIn("Recorder endpoint: 127.0.0.1:18082", text)
        self.assertIn("Target under test: https://lb.example", text)

    def test_default_listen_address_warns_about_remote_targets(self):
        text = "\n".join(lab.run_plan_lines(self.args()))
        self.assertIn("--listen-address <an isolated lab interface IP>", text)

    def test_explicit_listen_address_does_not_warn(self):
        text = "\n".join(
            lab.run_plan_lines(self.args(listen_address="192.168.2.10"))
        )
        self.assertNotIn("--listen-address", text.replace("Recorder endpoint:", ""))

    def test_direct_runs_say_no_lb_is_tested(self):
        text = "\n".join(lab.run_plan_lines(self.args(target=None)))
        self.assertIn("No --target", text)
        self.assertIn("no LB/WAAP is tested", text)

    def test_list_advertises_every_pack_with_origin_port_and_guidance(self):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["--include-unverified", "list"]), 0)
        packs = json.loads(stdout.getvalue())
        self.assertEqual(set(packs), set(catalog.PACKS))
        for cve, entry in packs.items():
            with self.subTest(cve=cve):
                self.assertEqual(entry["origin_port"], 18082)
                self.assertIn("--listen-address", entry["listen_address_guidance"])
        self.assertIn(
            "@sha256:", packs["CVE-2025-29927"]["application_image"]
        )
        self.assertEqual(
            packs["CVE-2024-4577"]["image_status"], "pending-lab-host-review"
        )

    def test_pending_pack_plan_states_the_image_is_under_review(self):
        lines = lab.run_plan_lines(self.args(cve="CVE-2024-4577", target=None))
        self.assertIn("Lab image pending review", "\n".join(lines))

    def test_reviewed_pack_plan_does_not_mention_pending_review(self):
        lines = lab.run_plan_lines(self.args(target=None))
        self.assertNotIn("pending", "\n".join(lines))



class Node2ShellPackTests(unittest.TestCase):
    """The Node2Shell pack data, transport and verdict contracts."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-111497"]

    def test_pack_carries_runner_config(self):
        for key in ("catalog", "probe", "app", "controls", "exploit", "application_script"):
            self.assertIn(key, self.pack)
        self.assertEqual(self.pack["app"]["port"], "3000/tcp")
        self.assertEqual(
            self.pack["app"]["readiness"], {"path": "/health", "status": 200}
        )
        self.assertEqual(self.pack["app"]["mounts"][0]["container"], "/app/server.js")

    def test_pack_images_are_digest_pinned(self):
        self.assertIn("@sha256:", self.pack["catalog"]["application_image"])
        self.assertIn("@sha256:", self.pack["catalog"]["runner_image"])

    def test_application_script_is_the_reviewed_lab_app(self):
        script = self.pack["application_script"]
        self.assertIn("require('node:http')", script)
        self.assertIn("createBrotliDecompress", script)
        self.assertIn("PHASE_ONE_BYTES = 23068693", script)
        self.assertIn("mockforge-node2shell-lab", script)
        # No restart policy and no respawn: a crash must be observable.
        self.assertNotIn("fork", script)
        self.assertNotIn("cluster", script)

    def test_exploit_rides_the_raw_h2_client(self):
        self.assertEqual(self.pack["baseline_exploit"], "http2-crash")
        self.assertEqual(self.pack["target_exploit"], "http2-crash")
        exploit = self.pack["exploit"]
        self.assertEqual(exploit["method"], "POST")
        self.assertIn("/decode?", exploit["path"])
        self.assertIn("__mockforge_cve={token}", exploit["path"])
        # The reviewed trigger is ~23 MB; the recorder must accept it.
        self.assertGreaterEqual(exploit["max_forwarded_body"], 32 * 1024 * 1024)
        self.assertEqual(self.pack["controls"]["benign_status"], 200)
        self.assertEqual(self.pack["controls"]["ordinary_status"], 200)

    def test_trigger_payload_matches_the_pinned_digest(self):
        import hashlib

        import cve_lab_payloads as payloads

        stream = payloads.trigger_stream()
        digest = hashlib.sha256(stream).hexdigest()
        self.assertEqual(digest, payloads.TRIGGER_SHA256)
        body = stream + payloads.TRAILING_ZEROS + payloads.second_input()
        first, second = payloads.split_input(body)
        self.assertGreater(second, 0)
        self.assertEqual(first + second, len(body))

    def test_probe_template_observes_a_healthy_request(self):
        text = nuclei.template(self.pack, "run1-baseline")
        self.assertIn("id: mockforge-node-111497-observation", text)
        self.assertIn("method: GET", text)
        self.assertIn("/health?__mockforge_cve=run1-baseline", text)

    def test_prepare_refuses_unpinned_images_before_any_engine_call(self):
        import copy

        unpinned = copy.deepcopy(self.pack)
        unpinned["catalog"]["application_image"] = "docker.io/library/node:latest"
        with patch.object(engine, "command") as command:
            with self.assertRaisesRegex(RuntimeError, "not pinned by digest"):
                engine.prepare("docker", unpinned)
        command.assert_not_called()

    def test_gate_accepts_a_healthy_direct_run(self):
        baseline_control = {"status": 200, "root_status": 200}
        baseline = {"status": 200, "marker": True, "crash_confirmed": True}
        evidence.BASELINE_GATES["decoder-crash"](
            self.pack, baseline_control, baseline
        )

    def test_gate_rejects_mismatched_direct_runs(self):
        for baseline_control, baseline in (
            ({"status": 503, "root_status": 200}, {"status": 200, "marker": True}),
            ({"status": 200, "root_status": 404}, {"status": 200, "marker": True}),
            ({"status": 200, "root_status": 200}, {"status": 200, "marker": False}),
        ):
            with self.subTest(baseline_control=baseline_control):
                with self.assertRaisesRegex(RuntimeError, "decoder crash"):
                    evidence.BASELINE_GATES["decoder-crash"](
                        self.pack, baseline_control, baseline
                    )


class Node2ShellVerdictTests(unittest.TestCase):
    """The decoder-crash classifier mirrors the blocking semantics for the pack."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-111497"]
        self.baseline = {"status": 200, "marker": True, "crash_confirmed": True}
        self.target = {"token": "attack", "status": 403, "marker": False}
        self.before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 200,
        }
        self.after = {
            "token": "after",
            "status": 200,
            "root_token": "after-root",
            "root_status": 200,
        }
        self.records = [
            {"tokens": [control[key]], "status": status}
            for control in (self.before, self.after)
            for key, status in (("token", 200), ("root_token", 200))
        ]

    def outcome(self):
        return evidence.CLASSIFIERS["decoder-crash"](
            self.pack, self.baseline, self.target, self.before, self.after, self.records, 403
        )

    def verdict(self):
        return self.outcome()[0]

    def test_blocked_exploit_with_healthy_controls_passes(self):
        self.assertEqual(self.verdict(), "pass")

    def test_baseline_must_show_the_confirmed_crash(self):
        for baseline in (
            {"status": 200, "marker": True},
            {"status": 200, "marker": True, "crash_confirmed": False},
            {"status": 422, "marker": True, "crash_confirmed": True},
        ):
            with self.subTest(baseline=baseline):
                self.baseline = baseline
                self.assertEqual(self.verdict(), "inconclusive")

    def test_failed_before_control_is_inconclusive(self):
        self.before["status"] = 503
        self.assertEqual(self.verdict(), "inconclusive")

    def test_exploit_reaching_origin_fails_even_when_it_crashed_the_origin(self):
        self.records.append({"tokens": ["attack"], "status": None, "error": "ConnectionReset"})
        self.after = {
            "token": self.after["token"],
            "root_token": self.after["root_token"],
            "error": "connection refused by the origin",
        }
        verdict, reason, checks = self.outcome()
        self.assertEqual(verdict, "fail")
        self.assertIn("reached the origin", reason)
        blocked = [c for c in checks if c["check"] == "exploit request was blocked at the target"]
        self.assertEqual(len(blocked), 1)
        self.assertIn("reached the origin", blocked[0]["outcome"])

    def test_blocked_exploit_with_dead_after_control_is_inconclusive(self):
        self.after = {
            "token": self.after["token"],
            "root_token": self.after["root_token"],
            "error": "connection refused by the origin",
        }
        self.assertEqual(self.verdict(), "inconclusive")

    def test_blanket_block_of_the_ordinary_path_is_inconclusive(self):
        self.before["root_status"] = 403
        self.assertEqual(self.verdict(), "inconclusive")

    def test_unexpected_rejection_is_inconclusive(self):
        self.target["status"] = 502
        self.assertEqual(self.verdict(), "inconclusive")

    def test_block_status_mismatch_reason_names_the_observed_status_and_fix(self):
        self.target["status"] = 418
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("418", reason)
        self.assertIn("403", reason)
        self.assertIn("--block-status 418", reason)

    def test_block_status_mismatch_without_a_status_suggests_no_flag(self):
        self.target["status"] = None
        self.target["error"] = "connection reset by peer"
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("no HTTP status", reason)
        self.assertNotIn("--block-status", reason)

    def test_uncorrelated_origin_request_cannot_pass(self):
        self.records.append({"tokens": [None, None], "status": 200})
        self.assertEqual(self.verdict(), "inconclusive")


class Node2ShellExploitStepTests(unittest.TestCase):
    """The http2-crash steps turn transport evidence plus container state
    into a confirmed baseline and a target result."""

    def test_baseline_crash_confirms_from_the_container_state(self):
        import cve_lab_exploits as exploits

        pack = catalog.PACKS["CVE-2026-111497"]
        result = {"status": 502, "headers": [], "body": b"", "reset": False,
                  "goaway": False, "error": None}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            exploits.http2, "request", return_value=result
        ) as request, patch.object(
            exploits, "container_running", return_value=False
        ):
            outcome = exploits.http2_baseline_crash(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", pack
            )
            request.assert_called_once()
            sent_path = request.call_args.args[3]
            self.assertIn("__mockforge_cve=run1-baseline-exploit", sent_path)
            self.assertTrue(outcome["crash_confirmed"])
            evidence_file = json.loads(
                (Path(directory) / "baseline-exploit.json").read_text()
            )
            self.assertEqual(evidence_file["status"], 502)

    def test_baseline_without_a_crash_is_refused(self):
        import cve_lab_exploits as exploits

        pack = catalog.PACKS["CVE-2026-111497"]
        result = {"status": 422, "headers": [], "body": b"invalid brotli",
                  "reset": False, "goaway": False, "error": None}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            exploits.http2, "request", return_value=result
        ), patch.object(exploits, "container_running", return_value=True):
            with self.assertRaisesRegex(RuntimeError, "decoder crash"):
                exploits.http2_baseline_crash(
                    "docker", "http://127.0.0.1:1", Path(directory), "run1", pack
                )

    def test_target_crash_reports_transport_evidence(self):
        import cve_lab_exploits as exploits

        pack = catalog.PACKS["CVE-2026-111497"]
        result = {"status": None, "headers": [], "body": b"", "reset": True,
                  "goaway": False, "error": None}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            exploits.http2, "request", return_value=result
        ):
            outcome = exploits.http2_target_crash(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", pack
            )
        self.assertTrue(outcome["reset"])
        self.assertIsNone(outcome["status"])
        self.assertEqual(outcome["token"], "run1-target")


class RecorderProtocolTests(unittest.TestCase):
    """One listening port serves HTTP/1.1 and cleartext h2c (prior knowledge)."""

    def setUp(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        seen = []

        class Backend(BaseHTTPRequestHandler):
            def _reply(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length) if length else b""
                seen.append((self.command, self.path, body))
                self.send_response(201)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            do_GET = _reply
            do_POST = _reply

            def log_message(self, *_args):
                pass

        self.backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=self.backend.serve_forever, daemon=True).start()
        self.backend_port = self.backend.server_address[1]
        self.seen = seen

    def tearDown(self):
        self.backend.shutdown()
        self.backend.server_close()

    @contextlib.contextmanager
    def recorder(self, **kwargs):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        records = []
        with transport.receiver(
            port, "127.0.0.1", f"http://127.0.0.1:{self.backend_port}", **kwargs
        ) as records:
            yield f"http://127.0.0.1:{port}", records

    def test_h1_requests_still_forward_and_observe(self):
        with self.recorder() as (base, records):
            status, _headers, body = transport.request(
                base, "/login?__mockforge_cve=tok1", {"X-Mockforge-Cve": "tok1"}
            )
        self.assertEqual(status, 201)
        self.assertEqual(body, b"ok")
        self.assertIn("tok1", records[0]["tokens"])

    def test_h2c_requests_forward_and_observe_on_the_same_port(self):
        import cve_lab_http2 as http2

        with self.recorder() as (base, records):
            url = transport.target_url(base)
            result = http2.request(
                url.hostname,
                url.port,
                "POST",
                "/decode?__mockforge_cve=tok2",
                [("content-type", "application/brotli"), ("x-mockforge-cve", "tok2")],
                b"payload-bytes",
                timeout=10,
            )
        self.assertIsNone(result["error"])
        self.assertEqual(result["status"], 201)
        self.assertEqual(self.seen[0][2], b"payload-bytes")
        self.assertIn("tok2", records[0]["tokens"])
        self.assertEqual(records[0]["method"], "POST")

    def test_h2c_oversized_bodies_are_rejected_before_forwarding(self):
        import cve_lab_http2 as http2

        with self.recorder(max_body=8) as (base, records):
            url = transport.target_url(base)
            result = http2.request(
                url.hostname,
                url.port,
                "POST",
                "/decode",
                [],
                b"0123456789abcdef",
                timeout=10,
            )
        self.assertEqual(result["status"], 413)
        self.assertEqual(self.seen, [])
        self.assertEqual(records[0]["status"], 413)

    def test_signature_header_is_recorded_only_when_configured(self):
        import cve_lab_http2 as http2

        with self.recorder(signature_header="x-middleware-subrequest") as (base, records):
            url = transport.target_url(base)
            result = http2.request(
                url.hostname,
                url.port,
                "GET",
                "/?__mockforge_cve=tok3",
                [("x-mockforge-cve", "tok3"), ("x-middleware-subrequest", "middleware:chain")],
                timeout=10,
            )
        self.assertEqual(result["status"], 201)
        self.assertEqual(records[0]["signature"], "middleware:chain")

    def test_control_requests_follow_the_pack_paths(self):
        pack = {
            "controls": {
                "benign_path": "/health?__mockforge_cve={token}",
                "benign_status": 200,
                "ordinary_path": "/?__mockforge_cve={token}",
                "ordinary_status": 200,
            }
        }
        with self.recorder() as (base, records):
            outcome = transport.control(pack, base, "run1", "phase")
        paths = [item[1] for item in self.seen]
        self.assertEqual(len(paths), 2)
        self.assertTrue(paths[0].startswith("/health?__mockforge_cve=run1-phase-"))
        ordinary_token = paths[1].split("__mockforge_cve=")[1]
        self.assertTrue(ordinary_token.startswith("run1-phase-"))
        self.assertTrue(ordinary_token.endswith("-root"))
        self.assertEqual(outcome["root_token"], ordinary_token)
        self.assertEqual(len(records), 2)

    def test_real_curl_h2c_interops_with_the_recorder(self):
        curl = shutil.which("curl")
        if not curl:
            self.skipTest("curl is not on PATH")
        with self.recorder() as (base, records):
            url = transport.target_url(base)
            out = subprocess.run(
                [
                    curl,
                    "-s",
                    "--http2-prior-knowledge",
                    "-X",
                    "POST",
                    "-H",
                    "x-mockforge-cve: tokcurl",
                    "--data-binary",
                    "curl-payload",
                    "-w",
                    "%{http_code}",
                    f"http://127.0.0.1:{url.port}/decode?__mockforge_cve=tokcurl",
                ],
                capture_output=True,
                text=True,
                timeout=20,
            )
        self.assertTrue(out.stdout.endswith("201"), out.stdout + out.stderr)
        self.assertEqual(self.seen[0][2], b"curl-payload")
        self.assertIn("tokcurl", records[0]["tokens"])



class Node2ShellTlsVerifyTests(unittest.TestCase):
    """--skip-tls-verify is an explicit opt-in; the default path verifies."""

    def test_unverified_context_disables_checks(self):
        import ssl

        context = transport.unverified_context()
        self.assertFalse(context.check_hostname)
        self.assertEqual(context.verify_mode, ssl.CERT_NONE)

    def test_request_verifies_by_default_and_passes_context_when_given(self):
        with patch.object(transport.http.client, "HTTPSConnection") as connection:
            transport.request("https://lab.example", "/login")
        self.assertIsNone(connection.call_args.kwargs.get("context"))

        sentinel = object()
        with patch.object(transport.http.client, "HTTPSConnection") as connection:
            transport.request("https://lab.example", "/login", context=sentinel)
        self.assertIs(connection.call_args.kwargs.get("context"), sentinel)

    def test_plain_http_connections_never_receive_a_context(self):
        with patch.object(transport.http.client, "HTTPConnection") as connection:
            transport.request("http://lab.example", "/login")
        self.assertNotIn("context", connection.call_args.kwargs)

    def test_run_records_tls_verify_state_and_warns_when_disabled(self):
        stdout = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ) as prepare, contextlib.redirect_stdout(stdout):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(
                    [
                        "run",
                        lab.CVE,
                        "--target",
                        "https://lab.example",
                        "--output-dir",
                        str(output),
                        "--skip-tls-verify",
                    ]
                ),
                1,
            )
            prepare.assert_called_once()
            self.assertIn("TLS VERIFICATION DISABLED", stdout.getvalue())
            report = json.loads((output / "report.json").read_text())
            self.assertFalse(report["tls_verify"])

    def test_run_keeps_verification_on_by_default(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ) as prepare, contextlib.redirect_stdout(io.StringIO()):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(
                    ["run", lab.CVE, "--target", "https://lab.example", "--output-dir", str(output)]
                ),
                1,
            )
            prepare.assert_called_once()
            report = json.loads((output / "report.json").read_text())
            self.assertTrue(report["tls_verify"])

    def test_probe_never_passes_an_undefined_tls_flag_when_opted_in(self):
        # Pinned Nuclei 3.11.1 defines no "-insecure" flag (#1601), so opting in
        # to --skip-tls-verify adds no runner flag.
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            findings = json.dumps(
                {
                    "template-id": "mockforge-nextjs-29927-observation",
                    "response": "HTTP/1.1 200 OK\r\n",
                }
            )
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed(stdout=f"{findings}\n"),
            ) as command:
                nuclei.probe(
                    "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                )
                args = command.call_args.args[0]
                self.assertNotIn("-insecure", args)

                command.reset_mock()
                nuclei.probe(
                    "docker",
                    "http://127.0.0.1:1",
                    output,
                    "baseline",
                    "run1",
                    pack,
                    insecure=True,
                )
                self.assertNotIn("-insecure", command.call_args.args[0])

    def test_probe_failure_writes_outputs_and_reports_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed_output(stdout="container failed", returncode=2),
            ) as command:
                with self.assertRaises(RuntimeError) as raised:
                    nuclei.probe(
                        "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                    )

            message = str(raised.exception)
            self.assertIn("baseline", message)
            self.assertIn("code 2", message)
            self.assertIn("container failed", message)
            self.assertIn(str(output / "baseline.log"), message)
            self.assertIn(str(output / "baseline.jsonl"), message)
            self.assertTrue((output / "baseline.log").exists())
            self.assertEqual((output / "baseline.log").read_text(), "")
            self.assertEqual((output / "baseline.jsonl").read_text(), "container failed")
            self.assertEqual(command.call_count, 3)
            self.assertFalse(command.call_args_list[-1].kwargs.get("check", True))

    def test_probe_success_still_writes_findings_and_returns_observation(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            finding = json.dumps(
                {
                    "template-id": "mockforge-nextjs-29927-observation",
                    "response": "HTTP/1.1 200 OK\r\n",
                }
            ) + "\n"
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed_output(stdout=finding, stderr="debug output"),
            ):
                result = nuclei.probe(
                    "docker", "http://127.0.0.1:1", output, "target", "run1", pack
                )

            self.assertEqual(result["status"], 200)
            self.assertTrue((output / "target.jsonl").exists())
            self.assertEqual((output / "target.jsonl").read_text(), finding)
            self.assertEqual((output / "target.log").read_text(), "debug output")


class HostNetworkTests(unittest.TestCase):
    """A --network=host container must share this machine's network, or the
    run is refused up front with a plain reason - never a Nuclei failure."""

    def engine_stub(self, images_present=(), probe_ns="net:[4026532806]"):
        """A doctor-shaped docker CLI: doctor's local checks, by-digest
        image inspects for the listed references, the namespace probe run,
        and absent owned containers (so owned_remove is a no-op)."""

        def stub(args, **_kwargs):
            if args[1] == "version":
                return completed("29.1.3\n")
            if args[1] == "info":
                return completed(json.dumps({"ServerVersion": "29.1.3"}))
            if args[1] == "context":
                return completed(
                    json.dumps(
                        [
                            {
                                "Endpoints": {
                                    "docker": {"Host": "unix:///var/run/docker.sock"}
                                }
                            }
                        ]
                    )
                )
            if args[:3] == ["docker", "image", "inspect"]:
                return completed() if args[3] in images_present else completed(returncode=1)
            if args[:2] == ["docker", "run"]:
                return completed(probe_ns + "\n")
            if args[:2] == ["docker", "ps"]:
                return completed("")
            return completed(returncode=1)

        return stub

    def test_probe_compares_host_and_container_namespaces(self):
        with patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(
            engine, "command", side_effect=self.engine_stub()
        ) as command:
            probe = engine.host_network_probe("docker", "runner@sha256:abc")
        self.assertTrue(probe["shared"])
        self.assertEqual(probe["host"], "net:[4026532806]")
        self.assertEqual(probe["container"], "net:[4026532806]")
        runs = [call.args[0] for call in command.call_args_list if call.args[0][1] == "run"]
        self.assertEqual(len(runs), 1)
        self.assertIn("--network=host", runs[0])
        # A doctor probe must never download, and the runner image's
        # entrypoint is Nuclei, so the namespace read overrides it.
        self.assertIn("--pull=never", runs[0])
        # readlink is a busybox applet at /usr/bin/readlink in the pinned runner
        # image, so the probe goes through /bin/busybox.
        self.assertEqual(runs[0][runs[0].index("--entrypoint") + 1], "/bin/busybox")
        self.assertIn("runner@sha256:abc", runs[0])
        image_at = runs[0].index("runner@sha256:abc")
        self.assertEqual(runs[0][image_at + 1 :], ["readlink", "/proc/self/ns/net"])

    def test_probe_reports_a_mismatched_container_namespace(self):
        with patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(
            engine, "command", side_effect=self.engine_stub(probe_ns="net:[4026532857]")
        ):
            probe = engine.host_network_probe("docker", "runner@sha256:abc")
        self.assertFalse(probe["shared"])

    def test_probe_failure_is_reported_not_a_scanner_failure(self):
        base = self.engine_stub()

        def stub(args, **_kwargs):
            if args[1] == "run":
                return completed_output(
                    stderr="Cannot connect to the Docker daemon", returncode=1
                )
            return base(args, **_kwargs)

        with patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(engine, "command", side_effect=stub):
            with self.assertRaisesRegex(
                RuntimeError, "Cannot probe the engine's host network namespace"
            ):
                engine.host_network_probe("docker", "runner@sha256:abc")

    def test_refusal_names_the_recorder_and_doc_guidance(self):
        message = engine.host_network_refusal(
            "192.168.2.10:18082",
            {"host": "net:[4026532806]", "container": "net:[4026532857]"},
        )
        self.assertIn(
            "containers started with --network=host on this engine don't share "
            "this machine's network, so the scanner can't reach the recorder at "
            "192.168.2.10:18082",
            message,
        )
        self.assertIn("net:[4026532806]", message)
        self.assertIn("net:[4026532857]", message)
        self.assertIn("docs.mockforge.dev/user-guide/managed-cve-labs", message)

    def test_run_refuses_a_mismatched_host_network_and_never_runs_nuclei(self):
        stdout = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, linux_doctor_host(), patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(
            engine, "command", side_effect=self.engine_stub(probe_ns="net:[4026532857]")
        ), patch.object(
            lab, "probe"
        ) as nuclei_probe, contextlib.redirect_stdout(
            stdout
        ), contextlib.redirect_stderr(
            io.StringIO()
        ):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(["run", lab.CVE, "--output-dir", str(output)]), 1
            )
            report = json.loads((output / "report.json").read_text())
        nuclei_probe.assert_not_called()
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIn(
            "containers started with --network=host on this engine don't share "
            "this machine's network",
            report["reason"],
        )
        self.assertIn(
            "the scanner can't reach the recorder at 127.0.0.1:18082",
            report["reason"],
        )
        self.assertIn("docs.mockforge.dev", report["reason"])
        self.assertFalse(report["host_network"]["shared"])
        self.assertEqual(report["host_network"]["host"], "net:[4026532806]")
        self.assertEqual(report["host_network"]["container"], "net:[4026532857]")
        self.assertNotIn("Nuclei exited", report["reason"])

    def test_run_records_a_shared_network_probe_and_continues(self):
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ), patch.object(
            lab, "verify_images", return_value=entries
        ), patch.object(
            lab,
            "host_network_probe",
            return_value={"host": "net:[1]", "container": "net:[1]", "shared": True},
        ), patch.object(
            lab, "lab", side_effect=RuntimeError("mocked engine failure")
        ), contextlib.redirect_stdout(
            io.StringIO()
        ), contextlib.redirect_stderr(
            io.StringIO()
        ):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(["run", lab.CVE, "--output-dir", str(output)]), 1
            )
            report = json.loads((output / "report.json").read_text())
        self.assertTrue(report["host_network"]["shared"])
        # The run proceeded past the probe; the failure is the mocked one,
        # and the reason says where the run stopped.
        self.assertEqual(
            report["reason"],
            "mocked engine failure. Setup did not finish, so the baseline was "
            "not run against the reference container.",
        )

    def test_doctor_reports_pinned_images_and_a_shared_host_network(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        stdout = io.StringIO()
        with linux_doctor_host(), patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(
            engine,
            "command",
            side_effect=self.engine_stub(
                images_present=(
                    pack["catalog"]["application_image"],
                    pack["catalog"]["runner_image"],
                )
            ),
        ), contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["doctor"]), 0)
        report = json.loads(stdout.getvalue())
        self.assertEqual(
            report["images"]["CVE-2025-29927"],
            [
                {
                    "role": "application",
                    "image": pack["catalog"]["application_image"],
                    "status": "present",
                },
                {
                    "role": "runner",
                    "image": pack["catalog"]["runner_image"],
                    "status": "present",
                },
            ],
        )
        self.assertTrue(report["host_network"]["shared"])
        self.assertEqual(report["host_network"]["host"], "net:[4026532806]")

    def test_doctor_reports_missing_digests_and_skips_the_probe(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        stdout = io.StringIO()
        with linux_doctor_host(), patch.object(engine, "host_netns") as host_netns, patch.object(
            engine,
            "command",
            side_effect=self.engine_stub(
                images_present=(pack["catalog"]["application_image"],)
            ),
        ) as command, contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["doctor"]), 0)
        report = json.loads(stdout.getvalue())
        listing = report["images"]["CVE-2025-29927"]
        self.assertEqual(listing[0]["status"], "present")
        self.assertEqual(listing[1]["status"], "missing")
        # Without the runner image locally, doctor cannot probe and must not
        # try (doctor never downloads): the check reports unknown instead.
        self.assertIsNone(report["host_network"]["shared"])
        self.assertIn("not present locally", report["host_network"]["reason"])
        host_netns.assert_not_called()
        self.assertEqual(
            [call.args[0][1] for call in command.call_args_list if call.args[0][1] == "run"],
            [],
        )

    def test_doctor_fails_with_the_plain_refusal_on_a_namespace_mismatch(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        stdout = io.StringIO()
        stderr = io.StringIO()
        with linux_doctor_host(), patch.object(
            engine, "host_netns", return_value="net:[4026532806]"
        ), patch.object(
            engine,
            "command",
            side_effect=self.engine_stub(
                images_present=(
                    pack["catalog"]["application_image"],
                    pack["catalog"]["runner_image"],
                ),
                probe_ns="net:[4026532857]",
            ),
        ), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            self.assertEqual(lab.main(["doctor"]), 1)
        report = json.loads(stdout.getvalue())
        self.assertFalse(report["host_network"]["shared"])
        self.assertIn(
            "containers started with --network=host on this engine don't share "
            "this machine's network",
            stderr.getvalue(),
        )
        self.assertIn("127.0.0.1:18082", stderr.getvalue())
        self.assertIn("docs.mockforge.dev", stderr.getvalue())

    def test_doctor_without_packs_adds_no_images_or_probe(self):
        with linux_doctor_host(), patch.object(engine, "host_netns") as host_netns, patch.object(
            engine, "command", side_effect=self.engine_stub()
        ) as command:
            report = engine.doctor("docker")
        self.assertEqual(report["engine"], "docker")
        self.assertNotIn("images", report)
        self.assertNotIn("host_network", report)
        host_netns.assert_not_called()
        self.assertEqual(
            [call.args[0][1] for call in command.call_args_list],
            ["version", "info", "context"],
        )


if __name__ == "__main__":
    unittest.main()

class Php2Shell2026PackTests(unittest.TestCase):
    """The PHP2Shell 2026 packs (CVE-2026-109618/109619) are distinct from
    the CVE-2024-4577 pack and carry advisory-derived, digest-pinned input."""

    def setUp(self):
        self.packs = (
            catalog.PACKS["CVE-2026-109618"],
            catalog.PACKS["CVE-2026-109619"],
        )

    def test_packs_are_distinct_from_the_2024_windows_cgi_pack(self):
        legacy = catalog.PACKS["CVE-2024-4577"]
        for pack in self.packs:
            self.assertNotEqual(pack["catalog"]["cve"], legacy["catalog"]["cve"])
            self.assertNotEqual(pack["catalog"]["title"], legacy["catalog"]["title"])
            self.assertNotEqual(
                pack["catalog"]["application_image"],
                legacy["catalog"]["application_image"],
            )
            self.assertIn("PHP2Shell 2026", pack["catalog"]["title"])
            self.assertNotIn("Wine", pack["catalog"]["application_version"])

    def test_packs_carry_runner_config(self):
        for pack in self.packs:
            for key in ("catalog", "probe", "app", "controls", "exploit", "application_files"):
                self.assertIn(key, pack)
            # Unprivileged port: the harness runs --cap-drop=ALL, so Apache
            # cannot bind :80 (no CAP_NET_BIND_SERVICE).
            self.assertEqual(pack["app"]["port"], "8080/tcp")
            self.assertEqual(
                pack["app"]["readiness"], {"path": "/health.php", "status": 200}
            )
            self.assertTrue(pack["app"]["mounts"])
            mount_targets = {m["container"] for m in pack["app"]["mounts"]}
            self.assertIn("/etc/apache2/ports.conf", mount_targets)
            self.assertIn(
                "/etc/apache2/sites-enabled/000-default.conf", mount_targets
            )

    def test_images_are_digest_pinned_and_verification_is_declared(self):
        for pack in self.packs:
            self.assertIn("@sha256:", pack["catalog"]["application_image"])
            self.assertIn("@sha256:", pack["catalog"]["runner_image"])
            self.assertEqual(
                pack["catalog"]["verification_status"],
                "pending-lab-host-verification",
            )
        self.assertEqual(
            self.packs[0]["catalog"]["application_image"],
            self.packs[1]["catalog"]["application_image"],
        )

    def test_application_files_review_the_trigger_configuration(self):
        files = self.packs[0]["application_files"]
        self.assertEqual(files, self.packs[1]["application_files"])
        self.assertIn("memory_limit=16M", files["lab.ini"])
        self.assertIn("post_max_size=48M", files["lab.ini"])
        self.assertIn("mockforge-php2shell-2026", files["health.php"])
        self.assertIn("X-Worker-Pid", files["index.php"])
        self.assertIn("php_value memory_limit", files[".htaccess"])
        self.assertIn("Listen 8080", files["ports.conf"])
        self.assertIn("*:8080", files["000-default.conf"])

    def test_exploit_steps_declare_the_advisory_choreography(self):
        self.assertEqual(self.packs[0]["baseline_exploit"], "modphp-oom")
        self.assertEqual(self.packs[0]["target_exploit"], "modphp-oom")
        self.assertEqual(self.packs[1]["baseline_exploit"], "modphp-worker-sequence")
        self.assertEqual(self.packs[1]["target_exploit"], "modphp-worker-sequence")
        for pack in self.packs:
            self.assertGreaterEqual(
                pack["exploit"]["max_forwarded_body"], 32 * 1024 * 1024
            )
            self.assertIn("__mockforge_cve={token}", pack["exploit"]["path"])

    def test_trigger_bodies_match_the_pinned_digests(self):
        import hashlib

        import cve_lab_payloads as payloads

        self.assertEqual(
            hashlib.sha256(payloads.oom_body()).hexdigest(), payloads.OOM_BODY_SHA256
        )
        self.assertEqual(
            hashlib.sha256(payloads.oom_body_with_progress()).hexdigest(),
            payloads.OOM_BODY_WITH_PROGRESS_SHA256,
        )
        self.assertEqual(
            hashlib.sha256(payloads.consumer_body()).hexdigest(),
            payloads.CONSUMER_BODY_SHA256,
        )

    def test_producer_body_exceeds_the_reviewed_memory_limit(self):
        import cve_lab_payloads as payloads

        # memory_limit=16M in the reviewed lab configuration; the accumulated
        # field VALUES must exceed it to reach the OOM bail-out.
        self.assertGreater(len(payloads.oom_body()), 16 * 1024 * 1024)
        self.assertGreater(len(payloads.oom_body_with_progress()), 16 * 1024 * 1024)
        self.assertLess(len(payloads.oom_body()), 48 * 1024 * 1024)
        self.assertIn(b"PHP_SESSION_UPLOAD_PROGRESS", payloads.oom_body_with_progress())
        self.assertIn(b"PHP_SESSION_UPLOAD_PROGRESS", payloads.consumer_body())
        self.assertNotIn(b"PHP_SESSION_UPLOAD_PROGRESS", payloads.oom_body())

    def test_producer_padding_is_a_form_field_value_not_a_part_header(self):
        # Regression for issue #1620: an earlier trigger carried its padding in
        # a custom multipart part-header line (``X-Lab-Padding-N:``), which
        # PHP's rfc1867 parser does not accumulate into memory, so the request
        # parsed cleanly to ``200 upload processed`` and never reached the OOM
        # bail-out the vulnerability needs (confirmed live on the pinned
        # php:8.4.26-apache image). The reviewed trigger must instead carry its
        # padding as form-FIELD VALUES - the only placement PHP accumulates
        # into $_POST during the parse. File uploads stream to disk and do not
        # count against memory_limit, so no part may declare a ``filename``.
        import cve_lab_payloads as payloads

        body = payloads.oom_body()
        self.assertNotIn(b"X-Lab-Padding", body)
        self.assertNotIn(b"filename=", body)
        # The padding appears as a field value: a long run of the pad byte
        # immediately after a form-data disposition's blank-line separator.
        self.assertIn(b'name="labfield0"\r\n\r\n' + b"A" * 1024, body)

    def test_probe_template_observes_a_healthy_request(self):
        for pack in self.packs:
            text = nuclei.template(pack, "run1-baseline")
            self.assertIn("/health.php?__mockforge_cve=run1-baseline", text)
            self.assertIn("method: GET", text)

    def test_prepare_refuses_unpinned_images_before_any_engine_call(self):
        import copy

        for pack in self.packs:
            unpinned = copy.deepcopy(pack)
            unpinned["catalog"]["application_image"] = "docker.io/library/php:8.4-apache"
            with patch.object(engine, "command") as command:
                with self.assertRaisesRegex(RuntimeError, "not pinned by digest"):
                    engine.prepare("docker", unpinned)
            command.assert_not_called()

    def test_run_of_the_packs_stops_at_the_platform_gate_honestly(self):
        # Simulate the platform gate directly so this remains engine-free on
        # hosts where Docker is available.
        stdout = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(
            stdout
        ), patch.object(engine, "doctor", side_effect=RuntimeError("unsupported platform")), patch.object(engine, "command") as command:
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main([
                    "--include-unverified", "run", "CVE-2026-109618",
                    "--output-dir", str(output),
                ]), 1
            )
            report = json.loads((output / "report.json").read_text())
        command.assert_not_called()
        self.assertEqual(report["verdict"], "inconclusive")


class Php2Shell2026GateTests(unittest.TestCase):
    """The mod_php gate demands healthy controls and the observed marker."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-109618"]
        self.control = {"status": 200, "root_status": 200}
        self.baseline = {"status": 200, "marker": True, "crash_confirmed": True}

    def test_gate_accepts_a_reproduced_direct_run(self):
        evidence.BASELINE_GATES["modphp-segfault"](
            self.pack, self.control, self.baseline
        )

    def test_gate_rejects_mismatched_direct_runs(self):
        for control, baseline in (
            ({"status": 500, "root_status": 200}, self.baseline),
            ({"status": 200, "root_status": 404}, self.baseline),
            ({"status": 200, "root_status": 200}, {"status": 200, "marker": False}),
        ):
            with self.subTest(control=control):
                with self.assertRaisesRegex(
                    RuntimeError, "request-lifecycle corruption"
                ):
                    evidence.BASELINE_GATES["modphp-segfault"](
                        self.pack, control, baseline
                    )


class Php2Shell2026VerdictTests(unittest.TestCase):
    """The mod_php classifier mirrors the blocking semantics for both packs."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-109618"]
        self.baseline = {"status": 200, "marker": True, "crash_confirmed": True}
        self.target = {"token": "attack", "status": 403, "marker": False}
        self.before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 200,
        }
        self.after = {
            "token": "after",
            "status": 200,
            "root_token": "after-root",
            "root_status": 200,
        }
        self.records = [
            {"tokens": [control[key]], "status": status}
            for control in (self.before, self.after)
            for key, status in (("token", 200), ("root_token", 200))
        ]

    def outcome(self):
        return evidence.CLASSIFIERS["modphp-segfault"](
            self.pack, self.baseline, self.target, self.before, self.after, self.records, 403
        )

    def verdict(self):
        return self.outcome()[0]

    def test_blocked_exploit_with_healthy_controls_passes(self):
        self.assertEqual(self.verdict(), "pass")

    def test_baseline_must_show_the_confirmed_corruption(self):
        for baseline in (
            {"status": 200, "marker": True},
            {"status": 200, "marker": True, "crash_confirmed": False},
            {"status": 200, "marker": False, "crash_confirmed": True},
        ):
            with self.subTest(baseline=baseline):
                self.baseline = baseline
                self.assertEqual(self.verdict(), "inconclusive")

    def test_failed_before_control_is_inconclusive(self):
        self.before["status"] = 503
        self.assertEqual(self.verdict(), "inconclusive")

    def test_exploit_reaching_origin_fails_even_when_it_crashed_the_worker(self):
        self.records.append(
            {"tokens": ["attack"], "status": None, "error": "ConnectionReset"}
        )
        self.after = {
            "token": self.after["token"],
            "root_token": self.after["root_token"],
            "error": "connection refused",
        }
        verdict, reason, checks = self.outcome()
        self.assertEqual(verdict, "fail")
        self.assertIn("reached the origin", reason)
        blocked = [c for c in checks if c["check"] == "exploit request was blocked at the target"]
        self.assertEqual(len(blocked), 1)
        self.assertIn("reached the origin", blocked[0]["outcome"])

    def test_blocked_exploit_with_dead_after_control_is_inconclusive(self):
        self.after = {
            "token": self.after["token"],
            "root_token": self.after["root_token"],
            "error": "connection refused",
        }
        self.assertEqual(self.verdict(), "inconclusive")

    def test_blanket_block_of_the_ordinary_path_is_inconclusive(self):
        self.before["root_status"] = 403
        self.assertEqual(self.verdict(), "inconclusive")

    def test_block_status_mismatch_reason_names_the_observed_status_and_fix(self):
        self.target["status"] = 418
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("418", reason)
        self.assertIn("403", reason)
        self.assertIn("--block-status 418", reason)

    def test_block_status_mismatch_without_a_status_suggests_no_flag(self):
        self.target["status"] = None
        self.target["error"] = "connection reset"
        verdict, reason, _checks = self.outcome()
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("no HTTP status", reason)
        self.assertNotIn("--block-status", reason)

    def test_uncorrelated_origin_request_cannot_pass(self):
        self.records.append({"tokens": [None, None], "status": 200})
        self.assertEqual(self.verdict(), "inconclusive")


class Php2Shell2026ExploitStepTests(unittest.TestCase):
    """The mod_php steps confirm baselines from the segfault log marker."""

    def setUp(self):
        import cve_lab_exploits as exploits

        self.exploits = exploits
        self.pack = catalog.PACKS["CVE-2026-109618"]

    def test_baseline_confirms_from_the_log_marker_delta(self):
        result = {"status": 200, "error": None, "worker_pid": "42", "body_preview": "upload processed"}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            self.exploits, "_post_tolerant", return_value=result
        ), patch.object(
            self.exploits,
            "container_log",
            side_effect=["log", "log crash exit signal Segmentation fault (11)"],
        ):
            outcome = self.exploits.modphp_oom_baseline(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", self.pack
            )
            self.assertTrue(outcome["crash_confirmed"])
            evidence_file = json.loads(
                (Path(directory) / "baseline-exploit.json").read_text()
            )
        self.assertEqual(evidence_file["segfault_markers_before"], 0)
        self.assertEqual(evidence_file["segfault_markers_after"], 1)
        self.assertTrue(evidence_file["segfault_confirmed"])

    def test_baseline_without_a_marker_delta_is_refused(self):
        result = {"status": 200, "error": None, "worker_pid": "42", "body_preview": "upload processed"}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            self.exploits, "_post_tolerant", return_value=result
        ), patch.object(
            self.exploits, "container_log", side_effect=["log", "log"]
        ):
            with self.assertRaisesRegex(RuntimeError, "request-lifecycle corruption"):
                self.exploits.modphp_oom_baseline(
                    "docker", "http://127.0.0.1:1", Path(directory), "run1", self.pack
                )

    def test_sequence_baseline_confirms_and_records_worker_identity(self):
        pack = catalog.PACKS["CVE-2026-109619"]
        phases = [
            {"path": "/upload.php", "status": None, "error": "ConnectionReset", "worker_pid": None},
            {"path": "/upload.php", "status": 200, "error": None, "worker_pid": "42"},
        ]
        with tempfile.TemporaryDirectory() as directory, patch.object(
            self.exploits, "_post_sequence", return_value=phases
        ), patch.object(
            self.exploits,
            "container_log",
            side_effect=["log", "log crash exit signal Segmentation fault (11)"],
        ):
            outcome = self.exploits.modphp_sequence_baseline(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", pack
            )
            self.assertTrue(outcome["crash_confirmed"])
            evidence_file = json.loads(
                (Path(directory) / "baseline-exploit.json").read_text()
            )
        self.assertEqual(evidence_file["worker_pids_seen"], ["42"])
        self.assertEqual(evidence_file["same_worker_observed"], True)
        self.assertTrue(evidence_file["segfault_confirmed"])

    def test_target_steps_report_transport_evidence(self):
        result = {"status": 403, "error": None, "worker_pid": "7", "body_preview": ""}
        with tempfile.TemporaryDirectory() as directory, patch.object(
            self.exploits, "_post_tolerant", return_value=result
        ):
            outcome = self.exploits.modphp_oom_target(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", self.pack
            )
        self.assertEqual(outcome["status"], 403)
        self.assertEqual(outcome["token"], "run1-target")

    def test_sequence_steps_send_producer_then_consumer_on_one_connection(self):
        import cve_lab_payloads as payloads

        pack = catalog.PACKS["CVE-2026-109619"]
        seen_phases = []

        def record_phases(host, port, phases, timeout):
            seen_phases.extend(phases)
            return [
                {"path": phases[0][0], "status": 200, "error": None, "worker_pid": "7"},
                {"path": phases[1][0], "status": 403, "error": None, "worker_pid": "7"},
            ]

        with tempfile.TemporaryDirectory() as directory, patch.object(
            self.exploits, "_post_sequence", side_effect=record_phases
        ):
            self.exploits.modphp_sequence_target(
                "docker", "http://127.0.0.1:1", Path(directory), "run1", pack
            )
        self.assertEqual(len(seen_phases), 2)
        first_path, _headers, first_body = seen_phases[0]
        second_path, _headers, second_body = seen_phases[1]
        self.assertEqual(first_path, second_path)
        self.assertEqual(first_body, payloads.oom_body_with_progress())
        self.assertEqual(second_body, payloads.consumer_body())


def pinned_runner_engine():
    """A local engine that already holds the pack's pinned runner image, or None.

    Decides with the same by-digest ``image inspect`` ``prepare`` performs and
    NEVER pulls: a machine without the image skips instead of downloading.
    Runs each inspect with the shared temp dir as cwd because rootless engines
    cannot start from a cwd they cannot see (e.g. this host's /mnt/build).
    """
    image = catalog.PACKS[catalog.CVE]["catalog"]["runner_image"]
    for candidate in ("docker", "podman"):
        if shutil.which(candidate) is None:
            continue
        result = subprocess.run(
            [candidate, "image", "inspect", image],
            capture_output=True,
            text=True,
            check=False,
            cwd=tempfile.gettempdir(),
        )
        if result.returncode == 0:
            return candidate
    return None


RUNNER_ENGINE = pinned_runner_engine()
NO_RUNNER_IMAGE_SKIP = (
    "no local container engine (docker/podman) already holds the pinned Nuclei "
    "runner image; the test never pulls"
)
NO_CERT_TOOL_SKIP = (
    "openssl is not on PATH, so no throwaway self-signed certificate can be minted"
)



class TlsVerifyTests(unittest.TestCase):
    """--skip-tls-verify is an explicit opt-in; the default path verifies."""

    def test_unverified_context_disables_checks(self):
        import ssl

        context = transport.unverified_context()
        self.assertFalse(context.check_hostname)
        self.assertEqual(context.verify_mode, ssl.CERT_NONE)

    def test_request_verifies_by_default_and_passes_context_when_given(self):
        with patch.object(transport.http.client, "HTTPSConnection") as connection:
            transport.request("https://lab.example", "/login")
        self.assertIsNone(connection.call_args.kwargs.get("context"))

        sentinel = object()
        with patch.object(transport.http.client, "HTTPSConnection") as connection:
            transport.request("https://lab.example", "/login", context=sentinel)
        self.assertIs(connection.call_args.kwargs.get("context"), sentinel)

    def test_plain_http_connections_never_receive_a_context(self):
        with patch.object(transport.http.client, "HTTPConnection") as connection:
            transport.request("http://lab.example", "/login")
        self.assertNotIn("context", connection.call_args.kwargs)

    def test_run_records_tls_verify_state_and_warns_when_disabled(self):
        stdout = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ) as prepare, contextlib.redirect_stdout(stdout):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(
                    [
                        "run",
                        lab.CVE,
                        "--target",
                        "https://lab.example",
                        "--output-dir",
                        str(output),
                        "--skip-tls-verify",
                    ]
                ),
                1,
            )
            prepare.assert_called_once()
            self.assertIn("TLS VERIFICATION DISABLED", stdout.getvalue())
            report = json.loads((output / "report.json").read_text())
            self.assertFalse(report["tls_verify"])

    def test_run_keeps_verification_on_by_default(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ) as prepare, contextlib.redirect_stdout(io.StringIO()):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(
                    ["run", lab.CVE, "--target", "https://lab.example", "--output-dir", str(output)]
                ),
                1,
            )
            prepare.assert_called_once()
            report = json.loads((output / "report.json").read_text())
            self.assertTrue(report["tls_verify"])

    def test_probe_never_passes_an_undefined_tls_flag_when_opted_in(self):
        """The pinned Nuclei 3.11.1 defines no "-insecure" flag and does not
        verify TLS certificates at all, so --skip-tls-verify must add no
        runner flag: baseline and target probes keep the same valid flag set
        with and without the opt-in."""
        import cve_lab_exploits as exploits

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            findings = json.dumps(
                {
                    "template-id": "mockforge-nextjs-29927-observation",
                    "response": "HTTP/1.1 200 OK\r\n",
                }
            )
            commands = {}
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed(stdout=f"{findings}\n"),
            ) as command:
                for label, call in (
                    (
                        "baseline-default",
                        lambda: nuclei.probe(
                            "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                        ),
                    ),
                    (
                        "baseline-insecure",
                        lambda: nuclei.probe(
                            "docker",
                            "http://127.0.0.1:1",
                            output,
                            "baseline",
                            "run1",
                            pack,
                            insecure=True,
                        ),
                    ),
                    (
                        "target-default",
                        lambda: exploits.nuclei_target(
                            "docker", "http://127.0.0.1:1", output, "run1", pack
                        ),
                    ),
                    (
                        "target-insecure",
                        lambda: exploits.nuclei_target(
                            "docker", "http://127.0.0.1:1", output, "run1", pack, insecure=True
                        ),
                    ),
                ):
                    command.reset_mock()
                    call()
                    commands[label] = list(command.call_args.args[0])

            for label, args in commands.items():
                self.assertNotIn("-insecure", args, label)
                self.assertNotIn("-insecure", " ".join(args), label)
            self.assertEqual(commands["baseline-default"], commands["baseline-insecure"])
            self.assertEqual(commands["target-default"], commands["target-insecure"])

    def test_probe_failure_writes_outputs_and_reports_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed_output(stdout="container failed", returncode=2),
            ) as command:
                with self.assertRaises(RuntimeError) as raised:
                    nuclei.probe(
                        "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                    )

            message = str(raised.exception)
            self.assertIn("baseline", message)
            self.assertIn("code 2", message)
            self.assertIn("container failed", message)
            self.assertIn(str(output / "baseline.log"), message)
            self.assertIn(str(output / "baseline.jsonl"), message)
            self.assertTrue((output / "baseline.log").exists())
            self.assertEqual((output / "baseline.log").read_text(), "")
            self.assertEqual((output / "baseline.jsonl").read_text(), "container failed")
            self.assertEqual(command.call_count, 3)
            self.assertFalse(command.call_args_list[-1].kwargs.get("check", True))

    def test_probe_creates_copies_starts_and_cleans_up(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            finding = json.dumps(
                {
                    "template-id": pack["probe"]["template_id"],
                    "response": "HTTP/1.1 200 OK\r\n",
                }
            ) + "\n"
            with patch.object(nuclei, "owned_remove") as remove, patch.object(
                nuclei,
                "command",
                side_effect=[completed(), completed(), completed_output(stdout=finding)],
            ) as command:
                nuclei.probe("docker", "http://127.0.0.1:1", output, "baseline", "run1", pack)

            calls = [call.args[0] for call in command.call_args_list]
            create, copy, start = calls
            self.assertEqual(create[1], "create")
            self.assertIn("--label", create)
            self.assertIn(f"{nuclei.LABEL}=run1", create)
            for flag in (
                "--network=host",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--memory=512m",
                "--pids-limit=128",
            ):
                self.assertIn(flag, create)
            self.assertNotIn("-v", create)
            self.assertEqual(create[create.index("-t") + 1], "/tmp/baseline.yaml")
            self.assertEqual(
                copy,
                [
                    "docker",
                    "cp",
                    str(output / "baseline.yaml"),
                    "mockforge-cve-client-run1-baseline:/tmp/baseline.yaml",
                ],
            )
            self.assertEqual(
                start,
                ["docker", "start", "-a", "mockforge-cve-client-run1-baseline"],
            )
            self.assertEqual(command.call_args_list[0].kwargs["timeout"], 90)
            self.assertFalse(command.call_args_list[-1].kwargs["check"])
            remove.assert_called_once_with("docker", "mockforge-cve-client-run1-baseline", "run1")

    def test_probe_copy_failure_cleans_up_and_raises_clear_error(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            with patch.object(nuclei, "owned_remove") as remove, patch.object(
                nuclei,
                "command",
                side_effect=[completed(), RuntimeError("docker cp failed: no such file")],
            ) as command:
                with self.assertRaisesRegex(RuntimeError, "failed to copy Nuclei template"):
                    nuclei.probe(
                        "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                    )
            self.assertEqual(
                [call.args[0][1] for call in command.call_args_list], ["create", "cp"]
            )
            remove.assert_called_once_with("docker", "mockforge-cve-client-run1-baseline", "run1")

    def test_probe_start_failure_cleans_up(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            with patch.object(nuclei, "owned_remove") as remove, patch.object(
                nuclei,
                "command",
                side_effect=[completed(), completed(), completed_output(stderr="failed", returncode=3)],
            ) as command:
                with self.assertRaisesRegex(RuntimeError, "Nuclei exited with code 3"):
                    nuclei.probe(
                        "docker", "http://127.0.0.1:1", output, "baseline", "run1", pack
                    )
            self.assertEqual(
                [call.args[0][1] for call in command.call_args_list],
                ["create", "cp", "start"],
            )
            remove.assert_called_once_with("docker", "mockforge-cve-client-run1-baseline", "run1")

    def test_probe_success_still_writes_findings_and_returns_observation(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            pack = catalog.PACKS[catalog.CVE]
            finding = json.dumps(
                {
                    "template-id": "mockforge-nextjs-29927-observation",
                    "response": "HTTP/1.1 200 OK\r\n",
                }
            ) + "\n"
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei,
                "command",
                return_value=completed_output(stdout=finding, stderr="debug output"),
            ):
                result = nuclei.probe(
                    "docker", "http://127.0.0.1:1", output, "target", "run1", pack
                )

            self.assertEqual(result["status"], 200)
            self.assertTrue((output / "target.jsonl").exists())
            self.assertEqual((output / "target.jsonl").read_text(), finding)
            self.assertEqual((output / "target.log").read_text(), "debug output")

    @unittest.skipUnless(RUNNER_ENGINE, NO_RUNNER_IMAGE_SKIP)
    @unittest.skipUnless(shutil.which("openssl"), NO_CERT_TOOL_SKIP)
    def test_real_pinned_runner_observes_self_signed_https_when_opted_in(self):
        """Regression against the real pinned runner: ``probe()`` used to append
        "-insecure" on --skip-tls-verify, a flag Nuclei 3.11.1 does not define,
        so every opted-in probe died at flag parsing ("flag provided but not
        defined: -insecure") before touching the network. The pinned image
        never verifies certificates, so with the fix it must complete one
        observation against a self-signed HTTPS target."""
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import ssl

        pack = catalog.PACKS[catalog.CVE]
        marker = pack["probe"]["marker"]
        seen = []

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                seen.append((self.command, self.path, dict(self.headers)))
                body = f"{marker}\n".encode()
                self.send_response(200)
                self.send_header("Content-Type", "text/plain; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                pass

        with (
            tempfile.TemporaryDirectory() as certs,
            tempfile.TemporaryDirectory() as directory,
        ):
            certificate = Path(certs) / "cert.pem"
            private_key = Path(certs) / "key.pem"
            subprocess.run(
                [
                    "openssl",
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-sha256",
                    "-days",
                    "2",
                    "-nodes",
                    "-subj",
                    "/CN=127.0.0.1",
                    "-addext",
                    "subjectAltName=IP:127.0.0.1",
                    "-keyout",
                    str(private_key),
                    "-out",
                    str(certificate),
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain(str(certificate), str(private_key))
            server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            server.socket = tls.wrap_socket(server.socket, server_side=True)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.shutdown)
            self.addCleanup(server.server_close)

            output = Path(directory)
            run_id = "tls" + secrets.token_hex(4)
            token = f"{run_id}-baseline"
            # The engine subprocess inherits this cwd, and rootless engines
            # cannot start from a cwd they cannot see (this host's /mnt/build),
            # so serve them the temp dir.
            previous_cwd = os.getcwd()
            os.chdir(directory)
            try:
                observation = nuclei.probe(
                    RUNNER_ENGINE,
                    f"https://127.0.0.1:{server.server_address[1]}",
                    output,
                    "baseline",
                    run_id,
                    pack,
                    insecure=True,
                )
            finally:
                os.chdir(previous_cwd)

            self.assertEqual(observation["token"], token)
            self.assertEqual(observation["status"], 200)
            self.assertTrue(observation["marker"])
            self.assertRegex(observation["response_sha256"], r"^[0-9a-f]{64}$")
            self.assertEqual(
                [entry[0] for entry in seen],
                ["GET"],
                "the runner must make exactly one probe request over TLS",
            )
            request_path, request_headers = seen[0][1], seen[0][2]
            self.assertEqual(request_path, f"/?__mockforge_cve={token}")
            self.assertEqual(request_headers.get("X-Mockforge-Cve"), token)
            self.assertEqual(
                request_headers.get("x-middleware-subrequest"),
                pack["probe"]["headers"]["x-middleware-subrequest"],
            )


class DataDrivenCaseTests(unittest.TestCase):
    """The data-driven case mechanism: extra cases are pack data, checked
    generically, with no per-case code."""

    def synthetic_pack(self):
        return {
            # Packs default to unverified; this synthetic pack models a
            # reviewed pack, so it declares verified explicitly.
            "verified": True,
            "catalog": {
                "schema_version": 1,
                "pack_revision": 1,
                "cve": "CVE-0000-0001",
                "title": "Synthetic data-driven pack",
                "platform": "test",
                "application_version": "synthetic application 1.0",
                "application_image": "docker.io/example/app@sha256:" + "0" * 64,
                "runner_version": "Nuclei 3.11.1",
                "runner_image": "docker.io/projectdiscovery/nuclei@sha256:" + "5" * 64,
                "references": [],
                "coverage": "synthetic",
                "origin_port": 18082,
                "listen_address_guidance": "synthetic",
            },
            "probe": {
                "template_id": "mockforge-synthetic-observation",
                "template_name": "MockForge synthetic observation",
                "method": "GET",
                "path": "/?__mockforge_cve={token}",
                "headers": {"X-Mockforge-Cve": "{token}"},
                "body": None,
                "signature_header": None,
                "marker": "synthetic-marker",
            },
            "app": {
                "port": "3000/tcp",
                "env": {},
                "readiness": {"path": "/", "status": 200},
            },
            "controls": {
                "benign_path": "/benign?__mockforge_cve={token}",
                "benign_status": 200,
                "ordinary_path": "/?__mockforge_cve={token}",
                "ordinary_status": 200,
            },
            "extra_cases": [
                {
                    "id": "robots",
                    "path": "/robots.txt?__mockforge_cve={token}",
                    "expect_status": 200,
                },
                {
                    "id": "apiversion",
                    "method": "GET",
                    "path": "/api/version?__mockforge_cve={token}",
                    "headers": {"Accept": "application/json"},
                    "expect_status": 404,
                },
            ],
            "baseline_gate": "data-driven",
            "classifier": "data-driven",
        }

    def test_control_sends_extra_cases_and_returns_their_outcomes(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        seen = []

        class Backend(BaseHTTPRequestHandler):
            def _reply(self):
                seen.append((self.command, self.path, dict(self.headers)))
                self.send_response(404 if "api/version" in self.path else 200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            do_GET = _reply

            def log_message(self, *_args):
                pass

        backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=backend.serve_forever, daemon=True).start()
        self.addCleanup(backend.shutdown)
        self.addCleanup(backend.server_close)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            recorder_port = reservation.getsockname()[1]
        records = []
        with transport.receiver(
            recorder_port,
            "127.0.0.1",
            f"http://127.0.0.1:{backend.server_address[1]}",
        ) as records:
            outcome = transport.control(
                self.synthetic_pack(), f"http://127.0.0.1:{recorder_port}", "run1", "phase"
            )
        self.assertEqual(outcome["status"], 200)
        self.assertEqual(outcome["root_status"], 200)
        self.assertEqual(set(outcome["extras"]), {"robots", "apiversion"})
        self.assertEqual(outcome["extras"]["robots"]["status"], 200)
        self.assertEqual(outcome["extras"]["apiversion"]["status"], 404)
        self.assertTrue(
            outcome["extras"]["robots"]["token"].startswith("run1-phase-")
        )
        self.assertIn("-robots", outcome["extras"]["robots"]["token"])
        # every request reached the backend with its own correlation token
        self.assertEqual(len(seen), 4)
        api = [item for item in seen if "api/version" in item[1]][0]
        self.assertEqual(
            api[2].get("X-Mockforge-Cve"), outcome["extras"]["apiversion"]["token"]
        )
        self.assertEqual(api[2].get("Accept"), "application/json")
        # the recorder observed all four with tokens
        self.assertEqual(len(records), 4)
        robots_records = [
            record
            for record in records
            if outcome["extras"]["robots"]["token"] in record["tokens"]
        ]
        self.assertEqual(len(robots_records), 1)
        self.assertEqual(robots_records[0]["status"], 200)

    def test_extra_case_evidence_verifies_status_and_origin_observation(self):
        pack = self.synthetic_pack()
        outcome = {
            "extras": {
                "robots": {"token": "tok-robots", "status": 200},
                "apiversion": {"token": "tok-api", "status": 404},
            }
        }
        records = [
            {"tokens": ["tok-robots"], "status": 200},
            {"tokens": ["tok-api"], "status": 404},
        ]
        entries, ok, tokens = evidence.extra_case_evidence(pack, outcome, records)
        self.assertTrue(ok)
        self.assertEqual(len(entries), 2)
        self.assertTrue(all(entry["outcome"] == "ok" for entry in entries))
        self.assertEqual(tokens, {"tok-robots", "tok-api"})

    def test_extra_case_evidence_fails_on_wrong_status(self):
        pack = self.synthetic_pack()
        outcome = {
            "extras": {
                "robots": {"token": "tok-robots", "status": 403},
                "apiversion": {"token": "tok-api", "status": 404},
            }
        }
        records = [
            {"tokens": ["tok-robots"], "status": 403},
            {"tokens": ["tok-api"], "status": 404},
        ]
        entries, ok, _tokens = evidence.extra_case_evidence(pack, outcome, records)
        self.assertFalse(ok)
        robots = [entry for entry in entries if "robots" in entry["check"]][0]
        self.assertIn("origin status 403", robots["outcome"])

    def test_extra_case_evidence_fails_when_the_origin_never_saw_it(self):
        pack = self.synthetic_pack()
        outcome = {
            "extras": {
                "robots": {"token": "tok-robots", "status": 200},
                "apiversion": {"token": "tok-api", "status": 404},
            }
        }
        entries, ok, _tokens = evidence.extra_case_evidence(pack, outcome, [])
        self.assertFalse(ok)
        robots = [entry for entry in entries if "robots" in entry["check"]][0]
        self.assertIn("no origin observation", robots["outcome"])

    def test_extra_case_evidence_fails_on_transport_error(self):
        pack = self.synthetic_pack()
        outcome = {
            "extras": {
                "robots": {"token": "tok-robots", "error": "connection refused"},
                "apiversion": {"token": "tok-api", "status": 404},
            }
        }
        records = [{"tokens": ["tok-api"], "status": 404}]
        entries, ok, _tokens = evidence.extra_case_evidence(pack, outcome, records)
        self.assertFalse(ok)
        robots = [entry for entry in entries if "robots" in entry["check"]][0]
        self.assertIn("connection refused", robots["outcome"])

    def test_extra_case_evidence_is_vacuous_without_declared_cases(self):
        import copy

        pack = self.synthetic_pack()
        del pack["extra_cases"]
        entries, ok, tokens = evidence.extra_case_evidence(pack, {}, [])
        self.assertEqual(entries, [])
        self.assertTrue(ok)
        self.assertEqual(tokens, set())
        # legacy entry point (pack=None) stays vacuous too
        entries, ok, tokens = evidence.extra_case_evidence(None, {}, [])
        self.assertEqual((entries, ok, tokens), ([], True, set()))

    def outcome_for(self, pack, **overrides):
        baseline = overrides.get(
            "baseline", {"status": 200, "marker": True}
        )
        target = overrides.get("target", {"token": "attack", "status": 403})
        before = overrides.get(
            "before",
            {
                "token": "before",
                "status": 200,
                "root_token": "before-root",
                "root_status": 200,
                "extras": {
                    "robots": {"token": "before-robots", "status": 200},
                    "apiversion": {"token": "before-api", "status": 404},
                },
            },
        )
        after = overrides.get(
            "after",
            {
                "token": "after",
                "status": 200,
                "root_token": "after-root",
                "root_status": 200,
                "extras": {
                    "robots": {"token": "after-robots", "status": 200},
                    "apiversion": {"token": "after-api", "status": 404},
                },
            },
        )
        records = overrides.get(
            "records",
            [
                {"tokens": ["before"], "status": 200},
                {"tokens": ["before-root"], "status": 200},
                {"tokens": ["before-robots"], "status": 200},
                {"tokens": ["before-api"], "status": 404},
                {"tokens": ["after"], "status": 200},
                {"tokens": ["after-root"], "status": 200},
                {"tokens": ["after-robots"], "status": 200},
                {"tokens": ["after-api"], "status": 404},
            ],
        )
        return evidence.CLASSIFIERS["data-driven"](
            pack, baseline, target, before, after, records, 403
        )

    def test_data_driven_classifier_passes_a_healthy_blocked_run(self):
        pack = self.synthetic_pack()
        verdict, reason, checks = self.outcome_for(pack)
        self.assertEqual(verdict, "pass")
        names = [check["check"] for check in checks]
        self.assertIn("extra case robots answered 200", names)
        self.assertIn("extra case apiversion answered 404", names)
        self.assertTrue(all(check["outcome"] == "ok" for check in checks))

    def test_data_driven_classifier_fails_when_the_signature_reaches_the_origin(self):
        pack = self.synthetic_pack()
        records = [
            {"tokens": ["before"], "status": 200},
            {"tokens": ["before-root"], "status": 200},
            {"tokens": ["before-robots"], "status": 200},
            {"tokens": ["before-api"], "status": 404},
            {"tokens": ["attack"], "status": 200},
        ]
        verdict, reason, checks = self.outcome_for(pack, records=records)
        self.assertEqual(verdict, "fail")
        self.assertIn("reached the origin", reason)

    def test_data_driven_classifier_is_inconclusive_on_a_wrong_extra_status(self):
        pack = self.synthetic_pack()
        before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 200,
            "extras": {
                "robots": {"token": "before-robots", "status": 500},
                "apiversion": {"token": "before-api", "status": 404},
            },
        }
        records = [
            {"tokens": ["before"], "status": 200},
            {"tokens": ["before-root"], "status": 200},
            {"tokens": ["before-robots"], "status": 500},
            {"tokens": ["before-api"], "status": 404},
            {"tokens": ["after"], "status": 200},
            {"tokens": ["after-root"], "status": 200},
            {"tokens": ["after-robots"], "status": 200},
            {"tokens": ["after-api"], "status": 404},
        ]
        verdict, reason, checks = self.outcome_for(pack, before=before, records=records)
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("extra case", reason)

    def test_data_driven_classifier_is_inconclusive_on_a_wrong_block_status(self):
        pack = self.synthetic_pack()
        target = {"token": "attack", "status": 502}
        verdict, _reason, _checks = self.outcome_for(pack, target=target)
        self.assertEqual(verdict, "inconclusive")

    def test_data_driven_block_status_reason_names_observed_and_fix(self):
        pack = self.synthetic_pack()
        target = {"token": "attack", "status": 418}
        verdict, reason, _checks = self.outcome_for(pack, target=target)
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("418", reason)
        self.assertIn("403", reason)
        self.assertIn("--block-status 418", reason)

    def test_data_driven_classifier_is_inconclusive_when_the_baseline_marker_is_absent(
        self,
    ):
        pack = self.synthetic_pack()
        verdict, _reason, _checks = self.outcome_for(
            pack, baseline={"status": 200, "marker": False}
        )
        self.assertEqual(verdict, "inconclusive")

    def test_data_driven_classifier_correlates_extra_tokens(self):
        # an uncorrelated record (no expected token) blocks a pass
        pack = self.synthetic_pack()
        records = [
            {"tokens": ["before"], "status": 200},
            {"tokens": ["before-root"], "status": 200},
            {"tokens": ["before-robots"], "status": 200},
            {"tokens": ["before-api"], "status": 404},
            {"tokens": ["after"], "status": 200},
            {"tokens": ["after-root"], "status": 200},
            {"tokens": ["after-robots"], "status": 200},
            {"tokens": ["after-api"], "status": 404},
            {"tokens": [None, None], "status": 200},
        ]
        verdict, _reason, _checks = self.outcome_for(pack, records=records)
        self.assertEqual(verdict, "inconclusive")

    def test_existing_classifiers_add_no_checks_without_declared_cases(self):
        # the shipped packs must be untouched by the mechanism
        next_pack = catalog.PACKS["CVE-2025-29927"]
        self.assertNotIn("extra_cases", next_pack)
        baseline = {"status": 200, "marker": True}
        target = {"token": "attack", "status": 403}
        before = {
            "token": "before",
            "status": 200,
            "root_token": "before-root",
            "root_status": 307,
        }
        after = {
            "token": "after",
            "status": 200,
            "root_token": "after-root",
            "root_status": 307,
        }
        records = [
            {"tokens": ["before"], "status": 200},
            {"tokens": ["before-root"], "status": 307},
            {"tokens": ["after"], "status": 200},
            {"tokens": ["after-root"], "status": 307},
        ]
        _verdict, _reason, checks = evidence.CLASSIFIERS["middleware-bypass"](
            next_pack, baseline, target, before, after, records, 403
        )
        self.assertFalse(
            [check for check in checks if check["check"].startswith("extra case")]
        )

    def test_validator_accepts_the_synthetic_pack_and_rejects_broken_ones(self):
        from cve_lab_catalog import validate_data_driven_pack

        pack = self.synthetic_pack()
        validate_data_driven_pack(pack)

        broken = self.synthetic_pack()
        broken["baseline_gate"] = "middleware-bypass"
        with self.assertRaisesRegex(ValueError, "data-driven gate and classifier"):
            validate_data_driven_pack(broken)

        broken = self.synthetic_pack()
        broken["catalog"]["application_image"] = "docker.io/example/app:latest"
        with self.assertRaisesRegex(ValueError, "not pinned by digest"):
            validate_data_driven_pack(broken)

        broken = self.synthetic_pack()
        del broken["controls"]["ordinary_status"]
        with self.assertRaisesRegex(ValueError, "controls are missing"):
            validate_data_driven_pack(broken)

        broken = self.synthetic_pack()
        broken["extra_cases"][1]["id"] = "robots"
        with self.assertRaisesRegex(ValueError, "duplicate extra case id"):
            validate_data_driven_pack(broken)

        broken = self.synthetic_pack()
        del broken["extra_cases"][0]["expect_status"]
        with self.assertRaisesRegex(ValueError, "missing expect_status"):
            validate_data_driven_pack(broken)

    def test_a_new_pack_runs_end_to_end_as_pure_data(self):
        # inject the synthetic pack, run the CLI; the pack passes validation
        # and the run plan, and stops only at the (absent) container engine -
        # no code change was involved anywhere.
        pack = self.synthetic_pack()
        catalog.PACKS[pack["catalog"]["cve"]] = pack
        try:
            stdout = io.StringIO()
            with tempfile.TemporaryDirectory() as directory, patch.object(
                lab, "prepare", side_effect=RuntimeError("no engine in unit test")
            ), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(
                io.StringIO()
            ):
                output = Path(directory) / "out"
                self.assertEqual(
                    lab.main(["run", pack["catalog"]["cve"], "--output-dir", str(output)]),
                    1,
                )
                report = json.loads((output / "report.json").read_text())
        finally:
            catalog.PACKS.pop(pack["catalog"]["cve"], None)
        plan = stdout.getvalue()
        self.assertIn("synthetic application 1.0", plan)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertEqual(report["pack"]["cve"], "CVE-0000-0001")


def base_synthetic_pack():
    """The DataDrivenCaseTests synthetic pack without needing an instance."""
    return DataDrivenCaseTests("synthetic_pack").synthetic_pack()


_MARKER_TEMPLATE = "progress=PHP_SESSION_UPLOAD_PROGRESS"
_MARKER_TEMPLATE_SHA256 = hashlib.sha256(_MARKER_TEMPLATE.encode()).hexdigest()


def synthetic_variants():
    """Three data-only signature variants: two pinned via body_template and
    one bodyless GET probe (the field cases' plain-GET shape)."""
    return [
        {
            "id": "marker-in-query",
            "method": "POST",
            "path": "/attack?marker=PHP_SESSION_UPLOAD_PROGRESS&__mockforge_cve={token}",
            "headers": {"X-Mockforge-Cve": "{token}"},
            "body_template": _MARKER_TEMPLATE,
            "body_sha256": _MARKER_TEMPLATE_SHA256,
            "expect": "blocked",
        },
        {
            "id": "marker-in-header",
            "method": "POST",
            "path": "/attack?__mockforge_cve={token}",
            "headers": {
                "X-Mockforge-Cve": "{token}",
                "X-Progress": "PHP_SESSION_UPLOAD_PROGRESS",
            },
            "body_template": _MARKER_TEMPLATE,
            "body_sha256": _MARKER_TEMPLATE_SHA256,
            "expect": "blocked",
        },
        {
            "id": "marker-in-query-get",
            "method": "GET",
            "path": "/attack?marker=PHP_SESSION_UPLOAD_PROGRESS&__mockforge_cve={token}",
            "headers": {"X-Mockforge-Cve": "{token}"},
            "expect": "blocked",
        },
    ]


class SignatureVariantValidationTests(unittest.TestCase):
    """Malformed signature variants are refused up front, before any
    download; well-formed variants validate as pure pack data."""

    def pack_with(self, variants):
        pack = base_synthetic_pack()
        pack["signature_variants"] = variants
        return pack

    def test_validator_accepts_declared_variants(self):
        from cve_lab_catalog import validate_data_driven_pack

        validate_data_driven_pack(self.pack_with(synthetic_variants()))

    def broken_variant(self, **edits):
        variant = {
            "id": "broken",
            "method": "POST",
            "path": "/attack?__mockforge_cve={token}",
            "headers": {"X-Mockforge-Cve": "{token}"},
            "body_template": _MARKER_TEMPLATE,
            "body_sha256": _MARKER_TEMPLATE_SHA256,
            "expect": "blocked",
        }
        removals = edits.pop("remove", ())
        variant.update(edits)
        for key in removals:
            variant.pop(key, None)
        return variant

    def test_validator_refuses_malformed_variants_up_front(self):
        from cve_lab_catalog import validate_data_driven_pack

        cases = {
            "missing id": {"remove": ("id",)},
            "missing path": {"remove": ("path",)},
            "missing expect": {"remove": ("expect",)},
            "expect not blocked": {"expect": "forwarded"},
            "empty id": {"id": ""},
            "path not an origin path": {"path": "http://example.test/attack"},
            "method not a token": {"method": "post;/drop"},
            "headers not a mapping": {"headers": ["not", "a", "mapping"]},
            "header value not a string": {"headers": {"X-A": 7}},
            "both body sources": {
                "body_ref": "oom_body",
                "body_template": _MARKER_TEMPLATE,
            },
            "template without a pin": {"remove": ("body_sha256",)},
            "pin mismatch": {"body_sha256": "0" * 64},
            "token inside the template": {
                "body_template": "progress={token}",
                "body_sha256": hashlib.sha256(b"progress={token}").hexdigest(),
            },
            "unknown body_ref": {
                "body_ref": "not_a_builder",
                "remove": ("body_template", "body_sha256"),
            },
            "reproduces without crash evidence": {"reproduces_directly": True},
        }
        for description, edits in cases.items():
            with self.subTest(description=description):
                pack = self.pack_with([self.broken_variant(**edits)])
                with self.assertRaisesRegex(ValueError, "signature variant"):
                    validate_data_driven_pack(pack)

    def test_validator_refuses_duplicate_variant_ids(self):
        from cve_lab_catalog import validate_data_driven_pack

        variants = synthetic_variants()
        variants[1]["id"] = variants[0]["id"]
        with self.assertRaisesRegex(ValueError, "duplicate signature variant id"):
            validate_data_driven_pack(self.pack_with(variants))

    def test_run_refuses_malformed_variants_before_any_download(self):
        pack = self.pack_with([self.broken_variant(expect="forwarded")])
        pack["catalog"]["cve"] = "CVE-0000-0002"
        catalog.PACKS[pack["catalog"]["cve"]] = pack
        errors = io.StringIO()
        try:
            with tempfile.TemporaryDirectory() as directory, patch.object(
                lab, "prepare"
            ) as prepare, contextlib.redirect_stderr(errors):
                output = Path(directory) / "out"
                self.assertEqual(
                    lab.main(
                        [
                            "run",
                            pack["catalog"]["cve"],
                            "--output-dir",
                            str(output),
                        ]
                    ),
                    1,
                )
        finally:
            catalog.PACKS.pop(pack["catalog"]["cve"], None)
        # refused up front: validation fails before any download is attempted
        prepare.assert_not_called()
        self.assertFalse((output / "report.json").exists())
        self.assertIn('must expect "blocked"', errors.getvalue())

    def test_a_new_pack_with_variants_runs_as_pure_data(self):
        pack = self.pack_with(synthetic_variants())
        pack["catalog"]["cve"] = "CVE-0000-0003"
        catalog.PACKS[pack["catalog"]["cve"]] = pack
        try:
            with tempfile.TemporaryDirectory() as directory, patch.object(
                lab, "prepare", side_effect=RuntimeError("no engine in unit test")
            ), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                io.StringIO()
            ):
                output = Path(directory) / "out"
                self.assertEqual(
                    lab.main(
                        [
                            "run",
                            pack["catalog"]["cve"],
                            "--output-dir",
                            str(output),
                        ]
                    ),
                    1,
                )
                report = json.loads((output / "report.json").read_text())
        finally:
            catalog.PACKS.pop(pack["catalog"]["cve"], None)
        # Validation passed and the run reached prepare (which failed only
        # on the absent engine): the pack ran as data with no code change.
        self.assertEqual(report["verdict"], "inconclusive")


class SignatureVariantRunnerTests(unittest.TestCase):
    """The variant runner sends exactly the reviewed request, with the
    correlation token and the digest-pinned body, and never aborts on a
    transport outcome that is itself evidence."""

    def pack_with(self, variants, **pack_edits):
        pack = base_synthetic_pack()
        pack["signature_variants"] = variants
        pack.update(pack_edits)
        return pack

    def test_run_keeps_main_signature_failure_with_inconclusive_variant(self):
        pack = self.pack_with(synthetic_variants())
        pack.pop("extra_cases")
        cve = pack["catalog"]["cve"]
        catalog.PACKS[cve] = pack
        lab.PACKS[cve] = pack

        class FakeLab:
            def __enter__(self):
                return "http://127.0.0.1:18082"

            def __exit__(self, *_args):
                return False

        def fake_receiver(*_args, **_kwargs):
            @contextlib.contextmanager
            def records_context():
                records = [
                    {"tokens": ["attack"], "status": 200},
                    *[
                        {"tokens": [f"bv-{variant['id']}"], "status": 200}
                        for variant in pack["signature_variants"]
                    ],
                ]
                yield records

            return records_context()

        def fake_controls(_pack, _target, _run_id, phase, **_kwargs):
            return {
                "token": phase,
                "status": 200,
                "root_token": f"{phase}-root",
                "root_status": 200,
                "body_sha256": "same-control-body",
            }

        try:
            with tempfile.TemporaryDirectory() as directory, patch.object(
                lab, "prepare"
            ), patch.object(lab, "verify_images", return_value=[]), patch.object(
                lab, "host_network_probe", return_value=SHARED_HOST_NETWORK
            ), patch.object(
                lab, "lab", return_value=FakeLab()
            ), patch.object(lab, "receiver", side_effect=fake_receiver), patch.object(
                lab, "control", side_effect=fake_controls
            ), patch.object(
                lab, "cleanup"
            ), patch.object(
                lab, "probe", return_value={"status": 200, "marker": True}
            ), patch.object(
                nuclei, "owned_remove"
            ), patch.dict(
                lab.BASELINE_GATES, {"data-driven": lambda *_args: None}
            ), patch.dict(
                lab.CLASSIFIERS,
                {"data-driven": lambda *_args, **_kwargs: (
                    "fail", "main signature reached the origin", []
                )},
            ), patch.dict(
                lab.TARGET_EXPLOITS, {"nuclei": lambda *_args, **_kwargs: {
                    "token": "attack", "status": 403
                }}
            ), patch.object(
                lab, "variant_baseline_steps", return_value=(
                    {
                        variant["id"]: {
                            "token": f"bv-{variant['id']}", "status": 200
                        }
                        for variant in pack["signature_variants"]
                    },
                    [],
                )
            ), patch.object(
                lab, "variant_target_steps", return_value={
                    "marker-in-query": {
                        "token": "tv-marker-in-query", "status": 200
                    },
                    "marker-in-header": {
                        "token": "tv-marker-in-header", "status": 403
                    },
                    "marker-in-query-get": {
                        "token": "tv-marker-in-query-get", "status": 403
                    },
                }
            ), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                io.StringIO()
            ):
                output = Path(directory) / "out"
                exit_code = lab.main(
                    [
                        "--include-unverified",
                        "run",
                        cve,
                        "--target",
                        "http://127.0.0.1:8080",
                        "--output-dir",
                        str(output),
                    ]
                )
                report = json.loads((output / "report.json").read_text())
        finally:
            catalog.PACKS.pop(cve, None)
            lab.PACKS.pop(cve, None)

        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "fail", report)
        self.assertEqual(report["reason"], "main signature reached the origin")
        self.assertEqual(
            report["signature_variants"]["marker-in-query"]["verdict"],
            "inconclusive",
        )

    def captured_backend(self, status=200):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        seen = []

        class Backend(BaseHTTPRequestHandler):
            def _reply(self):
                length = int(self.headers.get("Content-Length") or 0)
                seen.append(
                    (
                        self.command,
                        self.path,
                        dict(self.headers),
                        self.rfile.read(length),
                    )
                )
                self.send_response(status)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            do_GET = _reply
            do_POST = _reply

            def log_message(self, *_args):
                pass

        backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=backend.serve_forever, daemon=True).start()
        self.addCleanup(backend.shutdown)
        self.addCleanup(backend.server_close)
        return backend, seen

    def test_variant_baseline_steps_send_each_reviewed_request(self):
        with tempfile.TemporaryDirectory() as directory:
            backend, seen = self.captured_backend()
            pack = self.pack_with(synthetic_variants())
            outcomes, not_reproducing = exploits.variant_baseline_steps(
                None,
                f"http://127.0.0.1:{backend.server_address[1]}",
                Path(directory),
                "run1",
                pack,
            )
            self.assertEqual(not_reproducing, [])
            self.assertEqual(
                set(outcomes),
                {"marker-in-query", "marker-in-header", "marker-in-query-get"},
            )
            self.assertEqual(len(seen), 3)
            for variant_id, outcome in outcomes.items():
                matching = [
                    (method, path, headers, body)
                    for method, path, headers, body in seen
                    if headers.get("X-Mockforge-Cve") == outcome["token"]
                ]
                self.assertEqual(len(matching), 1)
                method, path, headers, body = matching[0]
                self.assertIn(f"__mockforge_cve={outcome['token']}", path)
                self.assertIn(f"-baseline-variant-{variant_id}", outcome["token"])
                self.assertEqual(outcome["status"], 200)
                if variant_id == "marker-in-query-get":
                    # the field cases' plain-GET shape: GET, no body
                    self.assertEqual(method, "GET")
                    self.assertEqual(body, b"")
                else:
                    self.assertEqual(method, "POST")
                    self.assertEqual(body, _MARKER_TEMPLATE.encode())
            self.assertTrue((Path(directory) / "baseline-variants.json").exists())

    def test_variant_baseline_steps_demand_the_reviewed_crash_when_marked(self):
        variant = {
            "id": "marked",
            "method": "POST",
            "path": "/attack?__mockforge_cve={token}",
            "headers": {"X-Mockforge-Cve": "{token}"},
            "body_template": _MARKER_TEMPLATE,
            "body_sha256": _MARKER_TEMPLATE_SHA256,
            "expect": "blocked",
            "reproduces_directly": True,
        }
        pack = self.pack_with([variant], baseline_exploit="modphp-oom")
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                exploits, "_marker_count", side_effect=[0, 0]
            ):
                outcomes, not_reproducing = exploits.variant_baseline_steps(
                    None, "http://127.0.0.1:1", Path(directory), "run1", pack
                )
            self.assertEqual(not_reproducing, ["marked"])
            self.assertFalse(outcomes["marked"]["segfault_confirmed"])
            with patch.object(
                exploits, "_marker_count", side_effect=[3, 4]
            ):
                outcomes, not_reproducing = exploits.variant_baseline_steps(
                    None, "http://127.0.0.1:1", Path(directory), "run1", pack
                )
            self.assertEqual(not_reproducing, [])
            self.assertTrue(outcomes["marked"]["segfault_confirmed"])

    def test_variant_target_steps_send_through_the_target(self):
        with tempfile.TemporaryDirectory() as directory:
            backend, seen = self.captured_backend(status=403)
            pack = self.pack_with(synthetic_variants())
            outcomes = exploits.variant_target_steps(
                f"http://127.0.0.1:{backend.server_address[1]}",
                Path(directory),
                "run1",
                pack,
            )
            self.assertEqual(
                set(outcomes),
                {"marker-in-query", "marker-in-header", "marker-in-query-get"},
            )
            for outcome in outcomes.values():
                self.assertIn("-target-variant-", outcome["token"])
                self.assertEqual(outcome["status"], 403)
            self.assertEqual(len(seen), 3)
            self.assertTrue((Path(directory) / "target-variants.json").exists())

    def test_variant_target_steps_use_https_for_https_targets(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            exploits, "_request_tolerant", return_value={}
        ) as tolerant:
            exploits.variant_target_steps(
                "https://127.0.0.1:8443",
                Path(directory),
                "run1",
                self.pack_with(synthetic_variants()),
            )
        self.assertEqual(tolerant.call_args.kwargs.get("scheme"), "https")

    def test_tampered_bodies_break_the_digest_check(self):
        import cve_lab_payloads as payloads

        variant = dict(synthetic_variants()[0])
        variant["body_template"] = "tampered body"
        with self.assertRaisesRegex(RuntimeError, "pinned review digest"):
            exploits._variant_body(variant)

        tampered_registry = {
            "oom_body": (
                lambda: b"tampered bytes",
                payloads.OOM_BODY_SHA256,
                "multipart/form-data; boundary=x",
            )
        }
        with patch.dict(payloads.PINNED_BODIES, tampered_registry):
            with self.assertRaisesRegex(RuntimeError, "pinned review digest"):
                exploits._variant_body({"id": "x", "body_ref": "oom_body"})


class SignatureVariantEvidenceTests(unittest.TestCase):
    """Per-variant verdicts: blocked variants pass, a variant that reached
    the origin fails the run and is named, and variant evidence can only
    downgrade the main verdict."""

    def pack(self):
        pack = base_synthetic_pack()
        pack["signature_variants"] = synthetic_variants()
        return pack

    def healthy_evidence(self, pack, target_records=()):
        variant_ids = tuple(variant["id"] for variant in pack["signature_variants"])
        baseline_variants = {
            variant_id: {"token": f"bv-{variant_id}", "status": 200}
            for variant_id in variant_ids
        }
        target_variants = {
            variant_id: {"token": f"tv-{variant_id}", "status": 403}
            for variant_id in variant_ids
        }
        baseline_records = [
            {"tokens": [outcome["token"]], "status": 200}
            for outcome in baseline_variants.values()
        ]
        return evidence.signature_variant_evidence(
            pack,
            baseline_variants,
            target_variants,
            baseline_records,
            list(target_records),
            403,
        )

    def test_blocked_variants_pass_and_are_reported_per_variant(self):
        entries, all_ok, got_through, verdicts = self.healthy_evidence(self.pack())
        self.assertTrue(all_ok)
        self.assertEqual(got_through, [])
        self.assertEqual(verdicts, {
            "marker-in-query": "pass",
            "marker-in-header": "pass",
            "marker-in-query-get": "pass",
        })
        names = [entry["check"] for entry in entries]
        for variant_id in verdicts:
            self.assertIn(
                f"variant {variant_id} was blocked at the target", names
            )
            self.assertIn(
                f"variant {variant_id} reached the origin in the direct baseline",
                names,
            )
        self.assertTrue(all(entry["outcome"] == "ok" for entry in entries))

    def test_a_variant_forwarded_to_the_origin_fails_and_is_named(self):
        records = [{"tokens": ["tv-marker-in-query"], "status": 200}]
        entries, all_ok, got_through, verdicts = self.healthy_evidence(
            self.pack(), target_records=records
        )
        self.assertFalse(all_ok)
        self.assertEqual(got_through, ["marker-in-query"])
        self.assertEqual(verdicts["marker-in-query"], "fail")
        self.assertEqual(verdicts["marker-in-header"], "pass")
        blocked = [
            entry
            for entry in entries
            if entry["check"] == "variant marker-in-query was blocked at the target"
        ][0]
        self.assertIn("reached the origin with status 200", blocked["outcome"])
        override, reason = evidence.variant_verdict(all_ok, got_through)
        self.assertEqual(override, "fail")
        self.assertIn("marker-in-query", reason)

    def test_variant_evidence_is_inconclusive_on_transport_or_status_drift(self):
        # a blocked variant answered with the wrong status: not a failure,
        # but never a pass
        pack = self.pack()

        def evidence_with(target_variants, target_records):
            baseline_variants = {
                variant_id: {"token": f"bv-{variant_id}", "status": 200}
                for variant_id in ("marker-in-query", "marker-in-header")
            }
            baseline_records = [
                {"tokens": [outcome["token"]], "status": 200}
                for outcome in baseline_variants.values()
            ]
            return evidence.signature_variant_evidence(
                pack,
                baseline_variants,
                target_variants,
                baseline_records,
                target_records,
                403,
            )


        wrong_status = {
            "marker-in-query": {"token": "tv-marker-in-query", "status": 200},
            "marker-in-header": {"token": "tv-marker-in-header", "status": 403},
        }
        _entries, all_ok, got_through, verdicts = evidence_with(wrong_status, [])
        self.assertEqual(got_through, [])
        self.assertEqual(verdicts["marker-in-query"], "inconclusive")
        self.assertEqual(verdicts["marker-in-header"], "pass")
        override, _reason = evidence.variant_verdict(all_ok, got_through)
        self.assertEqual(override, "inconclusive")

        transport_error = {
            "marker-in-query": {
                "token": "tv-marker-in-query",
                "status": None,
                "error": "connection refused",
            },
            "marker-in-header": {"token": "tv-marker-in-header", "status": 403},
        }
        entries, all_ok, got_through, verdicts = evidence_with(
            transport_error, []
        )
        self.assertEqual(got_through, [])
        self.assertEqual(verdicts["marker-in-query"], "inconclusive")
        blocked = [
            entry
            for entry in entries
            if entry["check"] == "variant marker-in-query was blocked at the target"
        ][0]
        self.assertIn("connection refused", blocked["outcome"])

    def test_variant_block_status_mismatch_names_observed_and_fix(self):
        pack = self.pack()
        baseline_variants = {
            "marker-in-query": {"token": "bv-marker-in-query", "status": 200},
        }
        baseline_records = [
            {"tokens": ["bv-marker-in-query"], "status": 200},
        ]
        target_variants = {
            "marker-in-query": {"token": "tv-marker-in-query", "status": 200},
        }
        entries, _all_ok, _got_through, _verdicts = (
            evidence.signature_variant_evidence(
                pack,
                baseline_variants,
                target_variants,
                baseline_records,
                [],
                403,
            )
        )
        mismatch = [
            entry
            for entry in entries
            if entry["check"]
            == "variant marker-in-query response matched the configured "
            "block status (403)"
        ][0]
        self.assertIn("200", mismatch["outcome"])
        self.assertIn("403", mismatch["outcome"])
        self.assertIn("--block-status 200", mismatch["outcome"])

    def test_variant_evidence_marks_a_missing_direct_receipt(self):
        pack = self.pack()
        entries, all_ok, got_through, verdicts = evidence.signature_variant_evidence(
            pack,
            {"marker-in-query": {"token": "bv-marker-in-query", "error": "no route"}},
            {"marker-in-query": {"token": "tv-marker-in-query", "status": 403}},
            [],
            [],
            403,
        )
        self.assertFalse(all_ok)
        self.assertEqual(got_through, [])
        self.assertEqual(verdicts["marker-in-query"], "inconclusive")
        direct = [
            entry
            for entry in entries
            if "reached the origin in the direct baseline" in entry["check"]
        ][0]
        self.assertIn("no route", direct["outcome"])

    def test_variant_verdict_never_upgrades_a_failed_run(self):
        self.assertEqual(evidence.variant_verdict(True, []), (None, None))
        override, _reason = evidence.variant_verdict(False, [])
        self.assertEqual(override, "inconclusive")
        override, reason = evidence.variant_verdict(False, ["zeta", "alpha"])
        self.assertEqual(override, "fail")
        self.assertEqual(reason, (
            "signature variant(s) alpha, zeta reached the origin; "
            "blocking assertion failed"
        ))

    def test_variant_evidence_never_softens_a_failed_main_signature(self):
        # A forwarded main signature plus one wrong-status variant stays fail
        # with the classifier's reason; it must not become inconclusive.
        override, override_reason = evidence.variant_verdict(False, [])
        self.assertEqual(
            evidence.merge_variant_verdict(
                "fail", "main signature reached the origin", override, override_reason
            ),
            ("fail", "main signature reached the origin"),
        )
        self.assertEqual(
            evidence.merge_variant_verdict("pass", "blocked", override, override_reason),
            ("inconclusive", override_reason),
        )
        failed, failed_reason = evidence.variant_verdict(False, ["alpha"])
        self.assertEqual(
            evidence.merge_variant_verdict("inconclusive", "x", failed, failed_reason),
            ("fail", failed_reason),
        )
        self.assertEqual(
            evidence.merge_variant_verdict("pass", "blocked", None, None),
            ("pass", "blocked"),
        )

    def test_forwarded_variant_traffic_stays_correlated_for_the_classifier(self):
        # The classifier must not mistake a forwarded variant for uncorrelated
        # traffic: its token is expected, and the per-variant evidence (not
        # the correlation check) turns the run into a named failure.
        variant_token = "run1-target-variant-marker-in-query"
        records = [
            {"tokens": ["before"], "status": 200},
            {"tokens": ["before-root"], "status": 200},
            {"tokens": ["after"], "status": 200},
            {"tokens": ["after-root"], "status": 200},
            {"tokens": [variant_token], "status": 200},
        ]
        verdict, reason, _checks = evidence.CLASSIFIERS["modphp-segfault"](
            catalog.PACKS["CVE-2026-109618"],
            {"status": 200, "marker": True, "crash_confirmed": True},
            {"token": "attack", "status": 403},
            {"token": "before", "status": 200, "root_token": "before-root", "root_status": 200},
            {"token": "after", "status": 200, "root_token": "after-root", "root_status": 200},
            records,
            403,
            variant_tokens={variant_token},
        )
        self.assertEqual(verdict, "pass")
        self.assertNotIn("uncorrelated", reason)

        verdict, reason, _checks = evidence.CLASSIFIERS["modphp-segfault"](
            catalog.PACKS["CVE-2026-109618"],
            {"status": 200, "marker": True, "crash_confirmed": True},
            {"token": "attack", "status": 403},
            {"token": "before", "status": 200, "root_token": "before-root", "root_status": 200},
            {"token": "after", "status": 200, "root_token": "after-root", "root_status": 200},
            records,
            403,
        )
        self.assertEqual(verdict, "inconclusive")
        self.assertIn("uncorrelated", reason)


class Php2Shell2026SignatureVariantTests(unittest.TestCase):
    """The shipped PHP2Shell pack (CVE-2026-109618) carries Srikanth's field
    cases from issue #79 as reviewed marker placements, with pinned bodies."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-109618"]

    def test_variants_validate_and_expect_blocking(self):
        from cve_lab_catalog import validate_data_driven_pack

        validate_data_driven_pack(self.pack)
        variants = self.pack["signature_variants"]
        self.assertEqual(len(variants), 5)
        for variant in variants:
            self.assertEqual(variant["expect"], "blocked")
            self.assertIn("reproduces_directly", variant)
        self.assertEqual(self.pack["catalog"]["pack_revision"], 3)

    def test_variants_cover_uri_query_header_and_body_positions(self):
        from urllib.parse import parse_qs, urlsplit

        by_id = {
            variant["id"]: variant for variant in self.pack["signature_variants"]
        }
        self.assertEqual(
            set(by_id),
            {
                "marker-in-uri",
                "marker-in-query",
                "marker-in-query-get",
                "marker-in-urlencoded-field",
                "marker-in-header",
            },
        )
        marker = "PHP_SESSION_UPLOAD_PROGRESS"
        # (a) URI/path: the marker is the first path segment (the exact
        # source case POST /PHP_SESSION_UPLOAD_PROGRESS/upload.php)
        uri = by_id["marker-in-uri"]["path"]
        self.assertEqual(uri.split("?")[0].split("/")[1], marker)
        self.assertTrue(uri.split("?")[0].endswith("/upload.php"))
        # (b) query parameter on a POST (the exact source case
        # POST /upload.php?PHP_SESSION_UPLOAD_PROGRESS=123)
        self.assertEqual(by_id["marker-in-query"]["method"], "POST")
        query = parse_qs(urlsplit(by_id["marker-in-query"]["path"]).query)
        self.assertIn(marker, query)
        # (c) query parameter on a plain GET with no body (the exact source
        # case GET /upload.php?PHP_SESSION_UPLOAD_PROGRESS=1)
        get_variant = by_id["marker-in-query-get"]
        self.assertEqual(get_variant["method"], "GET")
        self.assertIn(marker, parse_qs(urlsplit(get_variant["path"]).query))
        self.assertNotIn("body_ref", get_variant)
        self.assertNotIn("body_template", get_variant)
        self.assertIsNone(exploits._variant_body(get_variant))
        # (d) urlencoded body FIELD NAME - a body position other than the
        # multipart field name (the exact source case body
        # PHP_SESSION_UPLOAD_PROGRESS=123)
        body_variant = by_id["marker-in-urlencoded-field"]
        body = exploits._variant_body(body_variant)
        self.assertEqual(body, b"PHP_SESSION_UPLOAD_PROGRESS=123")
        self.assertNotIn(b'name="PHP_SESSION_UPLOAD_PROGRESS"', body)
        self.assertEqual(
            body_variant["body_ref"], "progress_urlencoded_field_body"
        )
        # (e) request header: the marker names and values a header
        header_variant = by_id["marker-in-header"]
        self.assertIn(
            marker, [value for value in header_variant["headers"].values()]
        )
        self.assertIn(
            "php-session-upload-progress",
            " ".join(name.lower() for name in header_variant["headers"]),
        )

    def test_trigger_position_variants_isolate_the_marker_to_one_position(self):
        import cve_lab_payloads as payloads

        by_id = {
            variant["id"]: variant for variant in self.pack["signature_variants"]
        }
        # the URI/query/header variants all reuse the benign single-part
        # upload body, which carries no marker, so a block must come from
        # the new position; the GET variant carries no body at all
        for variant_id in (
            "marker-in-uri",
            "marker-in-query",
            "marker-in-header",
        ):
            variant = by_id[variant_id]
            self.assertEqual(variant["body_ref"], "file_upload_body")
            self.assertNotIn(
                b"PHP_SESSION_UPLOAD_PROGRESS", payloads.file_upload_body()
            )
        self.assertNotIn(
            b"PHP_SESSION_UPLOAD_PROGRESS", payloads.file_upload_body()
        )

    def test_variant_bodies_are_registry_pinned(self):
        import cve_lab_payloads as payloads

        for variant in self.pack["signature_variants"]:
            if "body_ref" not in variant:
                continue
            builder, expected_digest, content_type = payloads.PINNED_BODIES[
                variant["body_ref"]
            ]
            body = exploits._variant_body(variant)
            self.assertEqual(
                hashlib.sha256(body).hexdigest(), expected_digest
            )
            self.assertTrue(content_type)
        # the URI-position variant reuses the field cases' benign upload
        # body verbatim
        uri_variant = [
            variant
            for variant in self.pack["signature_variants"]
            if variant["id"] == "marker-in-uri"
        ][0]
        self.assertEqual(
            exploits._variant_body(uri_variant), payloads.file_upload_body()
        )

    def test_field_case_variants_are_not_marked_as_reproducing(self):
        # none of the source cases carries the oversized reviewed trigger
        # body, so none is marked as reproducing directly: they are
        # must-be-blocked signature probes
        for variant in self.pack["signature_variants"]:
            self.assertFalse(variant["reproduces_directly"], variant["id"])

    def test_urlencoded_field_body_is_pinned_and_field_named(self):
        import cve_lab_payloads as payloads

        body = payloads.progress_urlencoded_field_body()
        self.assertEqual(
            hashlib.sha256(body).hexdigest(),
            payloads.PROGRESS_URLENCODED_FIELD_BODY_SHA256,
        )
        self.assertEqual(body, b"PHP_SESSION_UPLOAD_PROGRESS=123")
        self.assertNotIn(b'name="PHP_SESSION_UPLOAD_PROGRESS"', body)
        self.assertLess(len(body), 64 * 1024)


class Php2Shell109619SignatureVariantTests(unittest.TestCase):
    """The same-worker PHP2Shell pack (CVE-2026-109619) carries Srikanth's
    field cases from issue #79 as reviewed ini_set/php_value/php_admin
    marker placements, with pinned bodies."""

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-109619"]

    def test_variants_validate_and_expect_blocking(self):
        from cve_lab_catalog import validate_data_driven_pack

        validate_data_driven_pack(self.pack)
        variants = self.pack["signature_variants"]
        self.assertEqual(len(variants), 10)
        for variant in variants:
            self.assertEqual(variant["expect"], "blocked")
            self.assertIn("reproduces_directly", variant)
        self.assertEqual(self.pack["catalog"]["pack_revision"], 3)

    def test_variants_cover_body_query_and_path_positions(self):
        from urllib.parse import parse_qs, urlsplit

        by_id = {
            variant["id"]: variant for variant in self.pack["signature_variants"]
        }
        self.assertEqual(
            set(by_id),
            {
                "ini-set-in-body",
                "php-value-in-body",
                "php-admin-in-body",
                "ini-set-in-query",
                "php-value-in-query",
                "php-admin-in-query",
                "ini-set-in-path",
                "php-value-in-path",
                "php-admin-in-path",
                "ini-set-in-header",
            },
        )
        # (a) body position: the marker IS the raw text/plain body (the
        # exact source cases POST /test with the x-php: test header)
        for marker, variant_id in (
            (b"ini_set", "ini-set-in-body"),
            (b"php_value", "php-value-in-body"),
            (b"php_admin", "php-admin-in-body"),
        ):
            variant = by_id[variant_id]
            self.assertEqual(variant["method"], "POST")
            self.assertEqual(variant["path"].split("?")[0], "/test")
            self.assertEqual(variant["headers"].get("X-PHP"), "test")
            self.assertEqual(exploits._variant_body(variant), marker)
            method, path, headers, body, _timeout = (
                exploits._variant_request_spec(self.pack, variant, "tok")
            )
            self.assertEqual(method, "POST")
            self.assertEqual(headers.get("Content-Type"), "text/plain")
            self.assertEqual(headers.get("X-Mockforge-Cve"), "tok")
        # (b) query position with the source cases' literal values and the
        # swapped test: x-php header; bodyless, so a block can only come
        # from the query
        for marker, value, variant_id in (
            ("ini_set", "1", "ini-set-in-query"),
            ("php_value", "1", "php-value-in-query"),
            ("php_admin", "true", "php-admin-in-query"),
        ):
            variant = by_id[variant_id]
            self.assertEqual(variant["method"], "POST")
            self.assertEqual(variant["path"].split("?")[0], "/testing")
            query = parse_qs(urlsplit(variant["path"]).query)
            self.assertEqual(query.get(marker), [value])
            self.assertEqual(variant["headers"].get("Test"), "x-php")
            self.assertEqual(variant["headers"].get("Content-Type"), "text/plain")
            self.assertIsNone(exploits._variant_body(variant))
        # (c) path position: /testing/<marker>/<tail>; bodyless, so a block
        # can only come from the path
        for marker, tail, variant_id in (
            ("ini_set", "one", "ini-set-in-path"),
            ("php_value", "two", "php-value-in-path"),
            ("php_admin", "three", "php-admin-in-path"),
        ):
            variant = by_id[variant_id]
            segments = variant["path"].split("?")[0].strip("/").split("/")
            self.assertEqual(segments, ["testing", marker, tail])
            self.assertEqual(variant["headers"].get("Test"), "x-php")
            self.assertIsNone(exploits._variant_body(variant))
        # (d) header position: the marker names and values a header, with
        # no body, so a block can only come from the header
        header_variant = by_id["ini-set-in-header"]
        self.assertIn(
            "ini_set", [value for value in header_variant["headers"].values()]
        )
        self.assertIn(
            "ini-set",
            " ".join(name.lower() for name in header_variant["headers"]),
        )
        self.assertIsNone(exploits._variant_body(header_variant))

    def test_variant_bodies_are_registry_pinned(self):
        import cve_lab_payloads as payloads

        for variant in self.pack["signature_variants"]:
            if "body_ref" not in variant:
                continue
            builder, expected_digest, content_type = payloads.PINNED_BODIES[
                variant["body_ref"]
            ]
            body = exploits._variant_body(variant)
            self.assertEqual(
                hashlib.sha256(body).hexdigest(), expected_digest
            )
            self.assertEqual(content_type, "text/plain")
        # the body-position variant carries its marker verbatim
        body_variant = [
            variant
            for variant in self.pack["signature_variants"]
            if variant["id"] == "ini-set-in-body"
        ][0]
        self.assertEqual(exploits._variant_body(body_variant), b"ini_set")

    def test_marker_text_bodies_are_pinned(self):
        import cve_lab_payloads as payloads

        for builder, digest, expected in (
            (payloads.ini_set_body, payloads.INI_SET_BODY_SHA256, b"ini_set"),
            (payloads.php_value_body, payloads.PHP_VALUE_BODY_SHA256, b"php_value"),
            (payloads.php_admin_body, payloads.PHP_ADMIN_BODY_SHA256, b"php_admin"),
        ):
            body = builder()
            self.assertEqual(body, expected)
            self.assertEqual(hashlib.sha256(body).hexdigest(), digest)
            self.assertLess(len(body), 64 * 1024)

    def test_field_case_variants_are_not_marked_as_reproducing(self):
        # none of the source cases carries the oversized reviewed trigger
        # body, so none is marked as reproducing directly: they are
        # must-be-blocked signature probes
        for variant in self.pack["signature_variants"]:
            self.assertFalse(variant["reproduces_directly"], variant["id"])

    def test_blocked_variants_pass_and_a_forwarded_variant_fails_named(self):
        variant_ids = tuple(
            variant["id"] for variant in self.pack["signature_variants"]
        )
        baseline_variants = {
            variant_id: {"token": f"bv-{variant_id}", "status": 200}
            for variant_id in variant_ids
        }
        target_variants = {
            variant_id: {"token": f"tv-{variant_id}", "status": 403}
            for variant_id in variant_ids
        }
        baseline_records = [
            {"tokens": [outcome["token"]], "status": 200}
            for outcome in baseline_variants.values()
        ]
        entries, all_ok, got_through, verdicts = evidence.signature_variant_evidence(
            self.pack,
            baseline_variants,
            target_variants,
            baseline_records,
            [],
            403,
        )
        # every variant blocked by the LB passes, and is reported per variant
        self.assertTrue(all_ok)
        self.assertEqual(got_through, [])
        self.assertEqual(set(verdicts.values()), {"pass"})
        names = [entry["check"] for entry in entries]
        for variant_id in verdicts:
            self.assertIn(
                f"variant {variant_id} was blocked at the target", names
            )
        # a variant forwarded to the origin fails and is named
        forwarded = "ini-set-in-body"
        records = [{"tokens": [f"tv-{forwarded}"], "status": 200}]
        entries, all_ok, got_through, verdicts = evidence.signature_variant_evidence(
            self.pack,
            baseline_variants,
            target_variants,
            baseline_records,
            records,
            403,
        )
        self.assertFalse(all_ok)
        self.assertEqual(got_through, [forwarded])
        self.assertEqual(verdicts[forwarded], "fail")
        self.assertEqual(verdicts["php-value-in-query"], "pass")
        blocked = [
            entry
            for entry in entries
            if entry["check"] == f"variant {forwarded} was blocked at the target"
        ][0]
        self.assertIn("reached the origin with status 200", blocked["outcome"])
        override, reason = evidence.variant_verdict(all_ok, got_through)
        self.assertEqual(override, "fail")
        self.assertIn(forwarded, reason)

    def test_a_malformed_variant_is_refused_by_validation(self):
        import copy

        from cve_lab_catalog import validate_data_driven_pack

        pack = copy.deepcopy(self.pack)
        pack["signature_variants"][0]["expect"] = "forwarded"
        with self.assertRaisesRegex(ValueError, 'must expect "blocked"'):
            validate_data_driven_pack(pack)
        pack["signature_variants"][0]["expect"] = "blocked"
        pack["signature_variants"][1]["body_ref"] = "not_a_builder"
        with self.assertRaisesRegex(ValueError, "reviewed, digest-pinned"):
            validate_data_driven_pack(pack)
        pack["signature_variants"][1]["body_ref"] = (
            pack["signature_variants"][0]["body_ref"]
        )
        # a duplicated id is refused (the pack's own crash-evidence baseline
        # exploit means reproduces_directly marks are not refused here)
        pack["signature_variants"][1]["id"] = pack["signature_variants"][0]["id"]
        with self.assertRaisesRegex(ValueError, "duplicate signature variant id"):
            validate_data_driven_pack(pack)


class ImageVerificationTests(unittest.TestCase):
    """Pinned-image presence is reported from catalog data via by-digest
    engine inspects - never by parsing `docker images` output."""

    def test_image_status_uses_a_by_digest_inspect(self):
        with patch.object(
            engine, "command", return_value=completed()
        ) as command:
            self.assertEqual(engine.image_status("docker", "some@sha256:abc"), "present")
        command.assert_called_once_with(
            ["docker", "image", "inspect", "some@sha256:abc"], check=False
        )
        with patch.object(
            engine, "command", return_value=completed(returncode=1)
        ):
            self.assertEqual(engine.image_status("docker", "some@sha256:abc"), "missing")

    def test_image_status_reports_a_tag_as_unpinned_without_inspecting(self):
        with patch.object(engine, "command") as command:
            self.assertEqual(
                engine.image_status("docker", "some/image:pending-review"), "unpinned"
            )
        command.assert_not_called()

    def test_images_command_does_not_fail_on_unpinned_images(self):
        stdout = io.StringIO()
        with patch.object(lab, "doctor"), patch.object(
            lab,
            "verify_images",
            return_value=[
                {"role": "application", "image": "app:pending", "status": "unpinned"},
                {"role": "runner", "image": "runner@sha256:b", "status": "present"},
            ],
        ), contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["--include-unverified", "images"]), 0)

    def test_verify_images_reports_both_pinned_images_with_roles(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        statuses = iter(("present", "missing"))
        with patch.object(
            engine, "command", side_effect=lambda *_a, **_k: completed(
                returncode=0 if next(statuses) == "present" else 1
            )
        ):
            listing = engine.verify_images("docker", pack)
        self.assertEqual(
            listing,
            [
                {
                    "role": "application",
                    "image": pack["catalog"]["application_image"],
                    "status": "present",
                },
                {
                    "role": "runner",
                    "image": pack["catalog"]["runner_image"],
                    "status": "missing",
                },
            ],
        )

    def test_images_command_lists_verified_packs_and_exits_clean_when_present(self):
        stdout = io.StringIO()
        with patch.object(lab, "doctor"), patch.object(
            lab, "verify_images", return_value=[{"role": "application", "image": "app@sha256:a", "status": "present"}, {"role": "runner", "image": "runner@sha256:b", "status": "present"}]
        ), contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["images"]), 0)
        listing = json.loads(stdout.getvalue())
        self.assertEqual(set(listing), set(lab.verified_cves()))
        for cve, entries in listing.items():
            with self.subTest(cve=cve):
                self.assertEqual(
                    [entry["role"] for entry in entries],
                    ["application", "runner"],
                )
                self.assertTrue(
                    all(entry["status"] == "present" for entry in entries)
                )
                for entry in entries:
                    self.assertIn("@sha256:", entry["image"])

    def test_images_command_requires_flag_for_unverified_pack(self):
        stderr = io.StringIO()
        with patch.object(lab, "doctor") as doctor, patch.object(
            lab, "verify_images"
        ) as verify, contextlib.redirect_stderr(stderr):
            self.assertEqual(lab.main(["images", "CVE-2026-109618"]), 1)
        self.assertIn(lab.UNVERIFIED_MESSAGE, stderr.getvalue())
        doctor.assert_not_called()
        verify.assert_not_called()

    def test_images_command_includes_unverified_packs_only_when_requested(self):
        stdout = io.StringIO()
        entries = [{"role": "application", "image": "app:pending", "status": "unpinned"}]
        with patch.object(lab, "doctor"), patch.object(
            lab, "verify_images", return_value=entries
        ), contextlib.redirect_stdout(stdout):
            self.assertEqual(
                lab.main(["--include-unverified", "images", "CVE-2026-109618"]), 0
            )
        self.assertEqual(set(json.loads(stdout.getvalue())), {"CVE-2026-109618"})

    def test_images_command_rejects_unknown_cve_without_engine_access(self):
        stderr = io.StringIO()
        with patch.object(lab, "doctor") as doctor, contextlib.redirect_stderr(stderr), self.assertRaises(SystemExit) as error:
            lab.main(["images", "CVE-2099-99999"])
        self.assertEqual(error.exception.code, 2)
        self.assertIn("invalid choice", stderr.getvalue())
        doctor.assert_not_called()

    def test_images_command_exits_nonzero_when_an_image_is_missing(self):
        stdout = io.StringIO()
        stderr = io.StringIO()

        def verify(engine_arg, pack):
            if pack["catalog"]["cve"] == "CVE-2025-29927":
                return [
                    {"role": "application", "image": "app@sha256:a", "status": "present"},
                    {"role": "runner", "image": "runner@sha256:b", "status": "missing"},
                ]
            return [
                {"role": "application", "image": "app@sha256:a", "status": "present"},
                {"role": "runner", "image": "runner@sha256:b", "status": "present"},
            ]

        with patch.object(lab, "doctor"), patch.object(
            lab, "verify_images", side_effect=verify
        ), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            self.assertEqual(lab.main(["--include-unverified", "images"]), 1)
        listing = json.loads(stdout.getvalue())
        statuses = [
            (cve, entry["role"], entry["status"])
            for cve, entries in listing.items()
            for entry in entries
        ]
        self.assertIn("CVE-2024-4577", listing)
        self.assertIn(("CVE-2025-29927", "runner", "missing"), statuses)
        self.assertIn("missing on this machine", stderr.getvalue())

    def test_images_command_filters_to_one_pack(self):
        stdout = io.StringIO()
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        with patch.object(lab, "doctor"), patch.object(
            lab, "verify_images", return_value=entries
        ), contextlib.redirect_stdout(stdout):
            self.assertEqual(lab.main(["images", "CVE-2025-29927"]), 0)
        listing = json.loads(stdout.getvalue())
        self.assertEqual(set(listing), {"CVE-2025-29927"})

    def test_run_report_records_the_verified_images(self):
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        stdout = io.StringIO()
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ) as prepare, patch.object(
            lab, "verify_images", return_value=entries
        ) as verify, patch.object(lab, "lab", side_effect=RuntimeError("mocked engine failure")), contextlib.redirect_stdout(stdout):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(["run", lab.CVE, "--output-dir", str(output)]), 1
            )
            prepare.assert_called_once()
            verify.assert_called_once()
            report = json.loads((output / "report.json").read_text())
        self.assertEqual(report["image_verification"], entries)
        self.assertIn("Images verified on this machine: 2/2", stdout.getvalue())

    def test_run_output_prints_the_verification_line_even_on_failure(self):
        # prepare succeeds (mocked), the engine step later fails on this
        # host - the verification line and report entry are still written
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "prepare"
        ), patch.object(
            lab, "verify_images", return_value=entries
        ), patch.object(lab, "lab", side_effect=RuntimeError("mocked engine failure")), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
            io.StringIO()
        ):
            output = Path(directory) / "out"
            self.assertEqual(
                lab.main(["run", lab.CVE, "--output-dir", str(output)]), 1
            )
            report = json.loads((output / "report.json").read_text())
        self.assertEqual(report["image_verification"], entries)


class UnverifiedRunReasonTests(unittest.TestCase):
    """An inconclusive run explains itself: an unverified pack whose direct
    baseline never completed is a known state of the pack, not a problem
    with the target, and the report reason says so and names the verified
    packs that run end to end."""

    @staticmethod
    def _lab_context():
        @contextlib.contextmanager
        def fake(*_args, **_kwargs):
            yield "backend"
        return fake

    @staticmethod
    def _receiver_context(records):
        @contextlib.contextmanager
        def fake(*_args, **_kwargs):
            yield records
        return fake

    def _run_pack(
        self,
        cve,
        pre=(),
        post=(),
        control=None,
        probe=None,
        baseline_exploits=None,
        baseline_variants=None,
        prepare_error=None,
    ):
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        patches = [
            patch.object(lab, "prepare", side_effect=prepare_error),
            patch.object(lab, "verify_images", return_value=entries),
            patch.object(lab, "host_network_probe", return_value=SHARED_HOST_NETWORK),
            patch.object(lab, "lab", self._lab_context()),
            patch.object(lab, "receiver", self._receiver_context([])),
            patch.object(
                lab,
                "control",
                side_effect=control
                or RuntimeError("baseline control unreachable"),
            ),
        ]
        if probe is not None:
            patches.append(patch.object(lab, "probe", return_value=probe))
        if baseline_exploits:
            patches.append(patch.dict(lab.BASELINE_EXPLOITS, baseline_exploits))
        if baseline_variants is not None:
            patches.append(
                patch.object(
                    lab, "variant_baseline_steps", return_value=baseline_variants
                )
            )
        with contextlib.ExitStack() as stack:
            for patched in patches:
                stack.enter_context(patched)
            stdout = io.StringIO()
            with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(
                stdout
            ), contextlib.redirect_stderr(io.StringIO()):
                output = Path(directory) / "out"
                exit_code = lab.main(
                    list(pre)
                    + ["run", cve]
                    + list(post)
                    + ["--output-dir", str(output)]
                )
                report = json.loads((output / "report.json").read_text())
        return exit_code, report

    def test_unverified_pack_inconclusive_names_known_state_and_runnable_packs(self):
        exit_code, report = self._run_pack(
            "CVE-2026-109618", pre=("--include-unverified",)
        )
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIs(report["pack_verified"], False)
        reason = report["reason"]
        self.assertIn("baseline control unreachable", reason)
        self.assertIn("unverified", reason)
        self.assertIn("known state of the pack", reason)
        # Verified and digest-pinned, so it runs end to end and is named.
        self.assertIn("CVE-2025-29927", reason)
        # Unverified, because its lab image is still pending review, so it is
        # not named as a pack that runs end to end.
        self.assertNotIn("CVE-2024-4577", reason)
        self.assertEqual(
            report["phases"],
            {"setup": "finished", "baseline": "ran", "target": "not requested"},
        )

    def test_a_target_never_contacted_is_said_so_and_which_phases_ran(self):
        # The case a customer asked about: a run with a target whose baseline
        # did not reproduce never reaches the target, and the verdict says
        # so without a packet capture: which phase ran, which was skipped,
        # and the classifier's own reason first.
        exit_code, report = self._run_pack(
            "CVE-2026-109618",
            pre=("--include-unverified",),
            post=("--target", "http://lb.test"),
        )
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIs(report["target_contacted"], False)
        # How long the recorder and the scanner waited for one answer.
        self.assertEqual(report["answer_seconds"], 5)
        reason = report["reason"]
        self.assertTrue(reason.startswith("baseline control unreachable. "), reason)
        self.assertIn(
            "The baseline did not reproduce on the reference container, so the "
            "target phase was skipped: http://lb.test was not contacted.",
            reason,
        )
        self.assertEqual(
            report["phases"],
            {"setup": "finished", "baseline": "ran", "target": "not run"},
        )
        # The printed verdict stands alone.
        said = evidence.describe(report)
        self.assertIn("inconclusive: no exposure determination could be made", said)
        self.assertIn(
            "  - setup: the engine, the images, the network and the lab: finished\n",
            said,
        )
        self.assertIn(
            "  - baseline reproduction against the reference container: ran, and "
            "did not reproduce\n",
            said,
        )
        self.assertIn(
            "  - the target phase: skipped, http://lb.test was not contacted", said
        )
        self.assertLess(said.index("Reason:"), said.index("Phases:"))

    def test_verified_pack_baseline_failure_keeps_the_plain_reason(self):
        exit_code, report = self._run_pack("CVE-2025-29927")
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIs(report["pack_verified"], True)
        self.assertEqual(
            report["reason"],
            "baseline control unreachable. The baseline did not reproduce on "
            "the reference container.",
        )
        self.assertIs(report["target_contacted"], False)
        self.assertEqual(
            report["phases"],
            {"setup": "finished", "baseline": "ran", "target": "not requested"},
        )

    def test_unverified_pack_setup_failure_gets_no_known_state_note(self):
        # A failure before the lab is up (engine, image pull, ports) is a
        # setup problem; telling the user it is "not a problem with your
        # target or setup" there would be wrong.
        exit_code, report = self._run_pack(
            "CVE-2026-109618",
            pre=("--include-unverified",),
            prepare_error=RuntimeError("image pull failed: engine unreachable"),
        )
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIs(report["pack_verified"], False)
        self.assertEqual(
            report["reason"],
            "image pull failed: engine unreachable. Setup did not finish, so the "
            "baseline was not run against the reference container.",
        )
        self.assertEqual(report["phases"]["baseline"], "not run")

    def test_unverified_pack_target_phase_failure_gets_no_known_state_note(self):
        # The unverified note covers only an uncompleted direct baseline;
        # once the run reaches the target phase an inconclusive verdict is
        # about the target or setup, so no known-state sentence is added.
        def control(_pack, _origin, _run_id, phase, context=None, **_kwargs):
            if phase == "baseline-control":
                return {"status": 200, "root_status": 200}
            raise RuntimeError("target controls unreachable")

        exit_code, report = self._run_pack(
            "CVE-2026-109618",
            pre=("--include-unverified",),
            post=("--target", "http://lb.test"),
            control=control,
            probe={"token": "baseline", "status": 200, "marker": True},
            baseline_exploits={
                "modphp-oom": lambda *_args, **_kwargs: {"crash_confirmed": True}
            },
            baseline_variants=({}, []),
        )
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertIs(report["pack_verified"], False)
        self.assertEqual(
            report["reason"],
            "target controls unreachable. The target phase started against "
            "http://lb.test and did not finish: http://lb.test was contacted, "
            "and what was sent to it is in sent_requests.jsonl.",
        )
        self.assertIs(report["target_contacted"], True)
        self.assertEqual(
            report["phases"],
            {"setup": "finished", "baseline": "reproduced", "target": "ran"},
        )


class SentRequestsLogTests(unittest.TestCase):
    """<output>/sent_requests.jsonl logs every request the lab sends, one
    JSON line each - the send side that pairs with report.json's
    origin_observations (what arrived)."""

    def setUp(self):
        if sent is None:
            self.fail("cve_lab_sent module is required")
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        class Backend(BaseHTTPRequestHandler):
            def _reply(self):
                length = int(self.headers.get("Content-Length") or 0)
                if length:
                    self.rfile.read(length)
                # Next.js-pack control shape: /login is benign (200), the
                # protected root redirects (307); anything else answers 200.
                status = (
                    307 if self.path == "/" or self.path.startswith("/?") else 200
                )
                self.send_response(status)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            do_GET = _reply
            do_POST = _reply

            def log_message(self, *_args):
                pass

        self.backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=self.backend.serve_forever, daemon=True).start()
        self.backend_port = self.backend.server_address[1]
        self.backend_base = f"http://127.0.0.1:{self.backend_port}"

    def tearDown(self):
        self.backend.shutdown()
        self.backend.server_close()
        if sent is not None:
            sent.close_sink()

    @contextlib.contextmanager
    def recorder(self):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        with transport.receiver(
            port, "127.0.0.1", self.backend_base
        ) as records:
            yield f"http://127.0.0.1:{port}", records

    @staticmethod
    def _lines(path):
        return [json.loads(line) for line in path.read_text().splitlines()]

    def test_control_and_request_write_one_line_each_with_redaction(self):
        pack = {
            "controls": {
                "benign_path": "/login?__mockforge_cve={token}",
                "ordinary_path": "/?__mockforge_cve={token}",
            }
        }
        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            with self.recorder() as (base, _records):
                sent.open_sink(sink, origin=base)
                status, _headers, _body = transport.request(
                    base,
                    "/login?__mockforge_cve=tok1",
                    {"X-Mockforge-Cve": "tok1", "Authorization": "Bearer secret"},
                )
                outcome = transport.control(pack, base, "run1", "phase")
            sent.close_sink()
            lines = self._lines(sink)
        self.assertEqual(status, 200)
        origin_lines = [line for line in lines if line["destination"] == "origin"]
        # One direct request plus the benign and root controls. The recorder
        # also forwarded each to the backend, but those forwards are lab
        # internals and are not logged as sent requests.
        self.assertEqual(len(origin_lines), 3)
        self.assertEqual(len(lines), 3)
        self.assertEqual([line["method"] for line in origin_lines], ["GET"] * 3)
        self.assertEqual([line["status"] for line in origin_lines], [200, 200, 307])
        self.assertEqual([line["client"] for line in lines], ["python-http1"] * 3)
        first = origin_lines[0]
        self.assertEqual(first["marker"], "tok1")
        self.assertEqual(first["path"], "/login?__mockforge_cve=tok1")
        self.assertEqual(first["base"], base)
        self.assertEqual(first["headers"]["Authorization"], "[redacted]")
        self.assertEqual(first["headers"]["X-Mockforge-Cve"], "tok1")
        self.assertEqual(origin_lines[1]["marker"], outcome["token"])
        self.assertEqual(origin_lines[2]["marker"], outcome["root_token"])
        self.assertEqual(len(set(line["base"] for line in lines)), 1)
        self.assertEqual(
            [line["seq"] for line in lines], list(range(1, len(lines) + 1))
        )
        for line in lines:
            self.assertIsNone(line["error"])
            self.assertIn("T", line["ts"])
            self.assertIsInstance(line["elapsed_ms"], (int, float))
            self.assertIsInstance(line["body_bytes"], int)

    def test_no_sink_recording_is_a_noop(self):
        sent.close_sink()
        sent.record(base="http://x.test", method="GET", path="/")
        with self.recorder() as (base, _records):
            status, _headers, _body = transport.request(
                base, "/x?__mockforge_cve=t", {"X-Mockforge-Cve": "t"}
            )
        self.assertEqual(status, 200)

    def test_request_tolerant_and_post_sequence_log_bodies_and_errors(self):
        body = b"multipart-ish payload"
        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            sent.open_sink(sink, origin=self.backend_base)
            outcome = exploits._request_tolerant(
                "127.0.0.1",
                self.backend_port,
                "POST",
                "/upload?__mockforge_cve=tok-body",
                {"X-Mockforge-Cve": "tok-body"},
                body,
                5,
            )
            outcomes = exploits._post_sequence(
                "127.0.0.1",
                self.backend_port,
                (
                    ("/p?__mockforge_cve=seq-1", [("X-Mockforge-Cve", "seq-1")], b"one"),
                    ("/p?__mockforge_cve=seq-2", [("X-Mockforge-Cve", "seq-2")], b"two"),
                ),
                5,
            )
            failed = exploits._request_tolerant(
                "127.0.0.1",
                1,
                "GET",
                "/x?__mockforge_cve=down",
                {"X-Mockforge-Cve": "down"},
                None,
                2,
            )
            sent.close_sink()
            lines = self._lines(sink)
        self.assertIsNone(outcome["error"])
        self.assertIsNone(outcomes[0]["error"])
        self.assertIsNotNone(failed["error"])
        self.assertEqual(len(lines), 4)
        first = lines[0]
        self.assertEqual(first["marker"], "tok-body")
        self.assertEqual(first["destination"], "origin")
        self.assertEqual(first["method"], "POST")
        self.assertEqual(first["body_bytes"], len(body))
        self.assertEqual(first["body_sha256"], hashlib.sha256(body).hexdigest())
        self.assertEqual(first["body_preview"], body.decode("utf-8"))
        self.assertEqual(first["status"], 200)
        self.assertEqual(lines[1]["marker"], "seq-1")
        self.assertEqual(lines[2]["marker"], "seq-2")
        self.assertEqual([line["method"] for line in lines[1:3]], ["POST", "POST"])
        last = lines[3]
        self.assertEqual(last["marker"], "down")
        self.assertIsNone(last["status"])
        self.assertIsNotNone(last["error"])
        self.assertEqual(last["destination"], "other")

    def test_http2_request_records_the_logical_request(self):
        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            with self.recorder() as (base, _records):
                sent.open_sink(sink, origin=base)
                url = transport.target_url(base)
                result = http2_module.request(
                    url.hostname,
                    url.port,
                    "POST",
                    "/decode?__mockforge_cve=tok-h2",
                    [
                        ("content-type", "application/brotli"),
                        ("x-mockforge-cve", "tok-h2"),
                    ],
                    b"payload-bytes",
                    timeout=10,
                )
            sent.close_sink()
            lines = self._lines(sink)
        self.assertIsNone(result["error"])
        h2_lines = [line for line in lines if line["client"] == "python-http2"]
        self.assertEqual(len(h2_lines), 1)
        line = h2_lines[0]
        self.assertEqual(line["destination"], "origin")
        self.assertEqual(line["marker"], "tok-h2")
        self.assertEqual(line["method"], "POST")
        self.assertEqual(line["status"], 200)
        self.assertEqual(line["body_bytes"], len(b"payload-bytes"))
        self.assertEqual(line["body_preview"], "payload-bytes")
        self.assertEqual(line["headers"]["x-mockforge-cve"], "tok-h2")

    def test_http2_connection_failure_still_raises_and_is_logged(self):
        # Callers rely on a refused connection raising (run() reports it as
        # the inconclusive reason); logging must not swallow it.
        import socket

        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            sent.open_sink(sink, origin=f"http://127.0.0.1:{port}")
            try:
                with self.assertRaises(OSError):
                    http2_module.request(
                        "127.0.0.1", port, "POST", "/decode?__mockforge_cve=tok-h2",
                        [("x-mockforge-cve", "tok-h2")], b"payload", timeout=2,
                    )
            finally:
                sent.close_sink()
            lines = self._lines(sink)
        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0]["client"], "python-http2")
        self.assertEqual(lines[0]["destination"], "origin")
        self.assertIsNone(lines[0]["status"])
        self.assertTrue(lines[0]["error"])

    def test_nuclei_probe_records_the_template_request(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        finding = (
            json.dumps(
                {
                    "template-id": pack["probe"]["template_id"],
                    "response": "HTTP/1.1 200 OK\r\n\r\nDashboard Content",
                }
            )
            + "\n"
        )

        def fake_command(args, **_kwargs):
            if args[1:3] == ["start", "-a"]:
                return completed_output(stdout=finding, stderr="log")
            return completed()

        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            sent.open_sink(sink, origin="http://127.0.0.1:9")
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei, "command", side_effect=fake_command
            ):
                result = nuclei.probe(
                    "docker", "http://127.0.0.1:9", Path(directory),
                    "baseline", "run1", pack,
                )
            sent.close_sink()
            lines = self._lines(sink)
        self.assertEqual(result["status"], 200)
        self.assertEqual(len(lines), 1)
        line = lines[0]
        self.assertEqual(line["client"], "nuclei")
        self.assertEqual(line["destination"], "origin")
        self.assertEqual(line["marker"], "run1-baseline")
        self.assertEqual(line["method"], "GET")
        self.assertEqual(line["path"], "/?__mockforge_cve=run1-baseline")
        self.assertEqual(line["headers"]["X-Mockforge-Cve"], "run1-baseline")
        self.assertEqual(line["status"], 200)
        self.assertIsNone(line["error"])

    def test_nuclei_probe_failure_records_an_error_line(self):
        pack = catalog.PACKS["CVE-2025-29927"]

        def fake_command(args, **_kwargs):
            if args[1:3] == ["start", "-a"]:
                return completed_output(stdout="container failed", returncode=2)
            return completed()

        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            sent.open_sink(sink, target="http://lb.test")
            with patch.object(nuclei, "owned_remove"), patch.object(
                nuclei, "command", side_effect=fake_command
            ):
                with self.assertRaises(RuntimeError):
                    nuclei.probe(
                        "docker", "http://lb.test", Path(directory),
                        "target", "run1", pack,
                    )
            sent.close_sink()
            lines = self._lines(sink)
        self.assertEqual(len(lines), 1)
        line = lines[0]
        self.assertEqual(line["client"], "nuclei")
        self.assertEqual(line["destination"], "target")
        self.assertEqual(line["marker"], "run1-target")
        self.assertIsNone(line["status"])
        self.assertIn("code 2", line["error"])

    def test_destination_is_other_when_neither_origin_nor_target(self):
        with tempfile.TemporaryDirectory() as directory:
            sink = Path(directory) / "sent_requests.jsonl"
            sent.open_sink(
                sink, origin="http://127.0.0.1:1", target="http://target.test"
            )
            transport.request(
                self.backend_base,
                "/x?__mockforge_cve=o",
                {"X-Mockforge-Cve": "o"},
            )
            sent.close_sink()
            lines = self._lines(sink)
        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0]["destination"], "other")
        self.assertEqual(lines[0]["base"], self.backend_base)

    @staticmethod
    def _lab_context(backend_base):
        @contextlib.contextmanager
        def fake(*_args, **_kwargs):
            yield backend_base
        return fake

    def _run_lab(self, extra_args=()):
        """An end-to-end run with only the engine steps and Nuclei's
        subprocess mocked: the recorder, controls and probe paths all run for
        real on loopback."""
        entries = [
            {"role": "application", "image": "app@sha256:a", "status": "present"},
            {"role": "runner", "image": "runner@sha256:b", "status": "present"},
        ]
        finding = (
            json.dumps(
                {
                    "template-id": "mockforge-nextjs-29927-observation",
                    "response": "HTTP/1.1 200 OK\r\n\r\nDashboard Content",
                }
            )
            + "\n"
        )

        def fake_command(args, **_kwargs):
            if args[1:3] == ["start", "-a"]:
                return completed_output(stdout=finding, stderr="log")
            return completed()

        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            origin_port = reservation.getsockname()[1]
        patches = [
            patch.object(lab, "prepare"),
            patch.object(lab, "verify_images", return_value=entries),
            patch.object(lab, "host_network_probe", return_value=SHARED_HOST_NETWORK),
            patch.object(lab, "lab", self._lab_context(self.backend_base)),
            patch.object(nuclei, "owned_remove"),
            patch.object(nuclei, "command", side_effect=fake_command),
        ]
        with contextlib.ExitStack() as stack:
            for patched in patches:
                stack.enter_context(patched)
            stdout = io.StringIO()
            with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(
                stdout
            ), contextlib.redirect_stderr(io.StringIO()):
                output = Path(directory) / "out"
                exit_code = lab.main(
                    ["run", "CVE-2025-29927", "--origin-port", str(origin_port)]
                    + list(extra_args)
                    + ["--output-dir", str(output)]
                )
                report = json.loads((output / "report.json").read_text())
                sent_path = output / "sent_requests.jsonl"
                lines = self._lines(sent_path) if sent_path.exists() else None
        return exit_code, report, lines, stdout.getvalue()

    def test_run_writes_baseline_requests_to_the_origin(self):
        exit_code, report, lines, stdout = self._run_lab()
        self.assertEqual(exit_code, 0)
        self.assertEqual(report["verdict"], "baseline-confirmed")
        self.assertEqual(report["sent_requests"], "sent_requests.jsonl")
        self.assertIn("Sent requests: ", stdout)
        self.assertIsNotNone(lines)
        run_id = report["run_id"]
        control_lines = [
            line
            for line in lines
            if line["destination"] == "origin"
            and line["marker"]
            and line["marker"].startswith(run_id + "-baseline-control-")
        ]
        self.assertEqual(len(control_lines), 2)
        self.assertTrue(
            any(line["marker"].endswith("-root") for line in control_lines)
        )
        self.assertTrue(
            any(
                line["client"] == "nuclei"
                and line["marker"] == run_id + "-baseline"
                and line["destination"] == "origin"
                for line in lines
            )
        )

    def test_run_with_target_marks_target_requests(self):
        exit_code, report, lines, _stdout = self._run_lab(
            ["--target", self.backend_base]
        )
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["sent_requests"], "sent_requests.jsonl")
        self.assertIsNotNone(lines)
        run_id = report["run_id"]
        target_lines = [line for line in lines if line["destination"] == "target"]
        self.assertTrue(
            any(line["marker"] == run_id + "-target" for line in target_lines)
        )
        self.assertTrue(
            any(
                line["marker"]
                and line["marker"].startswith(run_id + "-before-")
                for line in target_lines
            )
        )
        self.assertTrue(
            any(
                line["marker"]
                and line["marker"].startswith(run_id + "-after-")
                for line in target_lines
            )
        )
        # The direct baseline still went to the origin, never the target.
        self.assertTrue(
            any(
                line["marker"]
                and line["marker"].startswith(run_id + "-baseline-control-")
                and line["destination"] == "origin"
                for line in lines
            )
        )


class LangflowPackTests(unittest.TestCase):
    """CVE-2026-33017: unauthenticated code execution through Langflow's public
    flow build.

    The build endpoint answers 200 with a job id for a malformed flow too, and
    only the job's events show whether the reviewed code ran. So the lab's
    baseline proves the unauthenticated build was accepted, while these tests
    pin the flow's shape and its benign code. The execution itself (the marker
    in the job's events) and the three LB verdicts were verified on a lab host.
    """

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2026-33017"]

    def flow_code(self):
        body = json.loads(self.pack["probe"]["body"])
        return body["data"]["nodes"][0]["data"]["node"]["template"]["code"]["value"]

    def test_pack_is_a_verified_data_driven_pack(self):
        self.assertIs(self.pack["verified"], True)
        self.assertEqual(self.pack["baseline_gate"], "data-driven")
        self.assertEqual(self.pack["classifier"], "data-driven")
        catalog.validate_data_driven_pack(self.pack)
        pack_catalog = self.pack["catalog"]
        self.assertEqual(pack_catalog["cve"], "CVE-2026-33017")
        self.assertIn("1.8.1", pack_catalog["application_version"])
        for image in (pack_catalog["application_image"], pack_catalog["runner_image"]):
            self.assertIn("@sha256:", image)
        self.assertIn("CVE-2026-33017", lab.verified_cves())
        self.assertIn("CVE-2026-111497", lab.verified_cves())

    def test_signature_is_the_unauthenticated_public_build(self):
        probe = self.pack["probe"]
        self.assertEqual(probe["method"], "POST")
        self.assertTrue(
            probe["path"].startswith("/api/v1/build_public_tmp/")
            and probe["path"].endswith("/flow?__mockforge_cve={token}")
        )
        # The endpoint requires any client_id cookie; the run token is used.
        self.assertEqual(probe["headers"]["Cookie"], "client_id=mockforge-{token}")
        self.assertEqual(probe["headers"]["Content-Type"], "application/json")
        self.assertEqual(probe["marker"], "job_id")

    def test_flow_keeps_the_reviewed_node_shape(self):
        # Langflow refuses anything else before the code runs; a wrong shape
        # would still answer 200 with a job id and silently prove nothing.
        body = json.loads(self.pack["probe"]["body"])
        self.assertEqual(body["data"]["edges"], [])
        data = body["data"]["nodes"][0]["data"]
        self.assertEqual(data["type"], "CustomComponent")
        node = data["node"]
        self.assertEqual(node["template"]["_type"], "CustomComponent")
        self.assertEqual(node["base_classes"], ["CustomComponent"])
        self.assertEqual(
            node["outputs"],
            [{"types": ["CustomComponent"], "name": "Custom Component"}],
        )
        self.assertEqual(
            self.flow_code().splitlines()[0], "from lfx.custom import Component"
        )

    def test_reviewed_code_only_raises_a_marker(self):
        code = self.flow_code()
        self.assertIn(
            "_x = exec(\"raise Exception('MOCKFORGE-' + 'CVE-2026-33017')\")", code
        )
        for forbidden in (
            "import os", "subprocess", "popen", "system(", "socket", "open(",
            "__import__", "urllib", "requests", "eval(",
        ):
            self.assertNotIn(forbidden, code)
        self.assertEqual(code.count("exec("), 1)
        self.assertEqual(catalog.LANGFLOW_PUBLIC_BUILD_MARKER, "MOCKFORGE-CVE-2026-33017")
        # Assembled at run time, so the marker cannot be echoed back.
        self.assertNotIn(catalog.LANGFLOW_PUBLIC_BUILD_MARKER, code)

    def test_app_and_controls_match_the_lab_application(self):
        app = self.pack["app"]
        self.assertEqual(app["port"], "7860/tcp")
        self.assertEqual(app["env"]["LANGFLOW_AUTO_LOGIN"], "false")
        self.assertEqual(app["readiness"], {"path": "/", "status": 200})
        controls = self.pack["controls"]
        self.assertEqual(controls["benign_path"], "/api/v1/version?__mockforge_cve={token}")
        self.assertEqual(controls["benign_status"], 200)
        self.assertEqual(controls["ordinary_path"], "/api/v1/flows/?__mockforge_cve={token}")
        self.assertEqual(controls["ordinary_status"], 403)

    def test_template_carries_the_json_body_as_a_string(self):
        text = nuclei.template(self.pack, "tok")
        # The pinned runner rejects a list: "cannot unmarshal !!seq into string".
        self.assertIn('\n    body: "{\\"data\\":{\\"nodes\\":[', text)
        self.assertNotIn("body:\n      - ", text)
        self.assertIn('Cookie: "client_id=mockforge-tok"', text)
        self.assertIn("/flow?__mockforge_cve=tok", text)

    def test_plain_bodies_are_strings_byte_for_byte(self):
        text = nuclei.template(catalog.PACKS["CVE-2024-4577"], "tok")
        self.assertIn("\n    body: \"<?php echo 'MOCKFORGE-CVE-2024-4577'; ?>\"", text)


class TeamcityPackTests(unittest.TestCase):
    """CVE-2024-27199: an administrative page reached with no session through a
    path traversal.

    The traversal has to reach the application untouched to work. The lab
    measures blocking, so a proxy that stops the request passes, while one that
    only folds the `..` and forwards the protected page still handed the
    attacker's request to the origin and fails. Verified on a lab host through
    the runner: the direct baseline answers 200 with the page, the
    application's own protection answers 401, and the two other prefixes
    answer 200 too.
    """

    def setUp(self):
        self.pack = catalog.PACKS["CVE-2024-27199"]

    def test_pack_is_a_verified_data_driven_pack(self):
        self.assertIs(self.pack["verified"], True)
        self.assertEqual(self.pack["baseline_gate"], "data-driven")
        self.assertEqual(self.pack["classifier"], "data-driven")
        catalog.validate_data_driven_pack(self.pack)
        pack_catalog = self.pack["catalog"]
        self.assertEqual(pack_catalog["cve"], "CVE-2024-27199")
        self.assertIn("2023.11.3", pack_catalog["application_version"])
        for image in (pack_catalog["application_image"], pack_catalog["runner_image"]):
            self.assertIn("@sha256:", image)
        self.assertIn("CVE-2024-27199", lab.verified_cves())

    def test_signature_is_the_reviewed_traversal(self):
        probe = self.pack["probe"]
        self.assertEqual(probe["method"], "GET")
        # The run token rides the query: here, unlike the PHP-CGI pack, the
        # exploit does not depend on the query string being empty.
        self.assertEqual(
            probe["path"], "/res/../admin/diagnostic.jsp?__mockforge_cve={token}"
        )
        self.assertIsNone(probe["body"])
        self.assertIsNone(probe["signature_header"])
        self.assertEqual(probe["headers"], {"X-Mockforge-Cve": "{token}"})
        self.assertEqual(probe["marker"], "Debug Logging")

    def test_variants_are_more_traversal_prefixes_to_the_same_page(self):
        variants = self.pack["signature_variants"]
        self.assertEqual(
            [variant["id"] for variant in variants],
            ["acme-challenge-prefix", "update-prefix"],
        )
        for variant in variants:
            with self.subTest(variant=variant["id"]):
                self.assertIn("/../", variant["path"])
                self.assertTrue(variant["path"].endswith("admin/diagnostic.jsp"))
                self.assertNotIn("__mockforge_cve", variant["path"])
                self.assertEqual(variant["expect"], "blocked")
        catalog.validate_signature_variants(self.pack)

    def test_template_keeps_the_traversal_in_the_request_line(self):
        text = nuclei.template(self.pack, "tok")
        self.assertIn("method: GET", text)
        self.assertIn(
            '{{BaseURL}}/res/../admin/diagnostic.jsp?__mockforge_cve=tok', text
        )
        self.assertNotIn("\n    body:", text)

    def test_app_declares_reviewed_allowances_within_the_engine_bounds(self):
        app = self.pack["app"]
        self.assertEqual(app["port"], "8111/tcp")
        # TeamCity needs more than the default and takes longer to start:
        # both are reviewed data, and the engine checks them against bounds.
        self.assertEqual(app["memory"], "1536m")
        self.assertEqual(app["readiness_seconds"], 240)
        self.assertEqual(engine.memory_limit(app), "1536m")
        self.assertEqual(engine.readiness_budget(app), 240)
        # Every path answers 503 while it starts, so readiness needs a 200.
        self.assertEqual(app["readiness"], {"path": "/login.html", "status": 200})
        # On a cold CI host the baseline's one request was not answered in
        # the default five seconds; the pack gives the recorder and the
        # scanner thirty, and the engine reads it.
        self.assertEqual(app["answer_seconds"], 30)
        self.assertEqual(engine.answer_seconds(app), 30)
        self.assertIn("teamcity.firstStart.setupAdmin.enabled=false", app["env"]["TEAMCITY_SERVER_OPTS"])
        self.assertEqual(app["env"]["TEAMCITY_SERVER_MEM_OPTS"], "-Xmx512m")

    def test_controls_are_the_login_page_and_the_protected_page(self):
        controls = self.pack["controls"]
        self.assertEqual(controls["benign_path"], "/login.html?__mockforge_cve={token}")
        self.assertEqual(controls["benign_status"], 200)
        # The application's own protection: the same page asked for directly.
        self.assertEqual(
            controls["ordinary_path"], "/admin/diagnostic.jsp?__mockforge_cve={token}"
        )
        self.assertEqual(controls["ordinary_status"], 401)

    def test_the_recorder_forwards_dot_segments_untouched(self):
        # The whole pack depends on this: a recorder that folded `..` would
        # turn the exploit into the request the application already refuses.
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        seen = []

        class Backend(BaseHTTPRequestHandler):
            def do_GET(self):
                seen.append((self.command, self.path))
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            def log_message(self, *_args):
                pass

        backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        threading.Thread(target=backend.serve_forever, daemon=True).start()
        try:
            with socket.socket() as reservation:
                reservation.bind(("127.0.0.1", 0))
                port = reservation.getsockname()[1]
            with transport.receiver(
                port, "127.0.0.1", f"http://127.0.0.1:{backend.server_address[1]}"
            ) as records:
                status, _headers, _body = transport.request(
                    f"http://127.0.0.1:{port}",
                    "/res/../admin/diagnostic.jsp?__mockforge_cve=tok1",
                    {"X-Mockforge-Cve": "tok1"},
                )
        finally:
            backend.shutdown()
            backend.server_close()
        self.assertEqual(status, 200)
        self.assertEqual(
            seen, [("GET", "/res/../admin/diagnostic.jsp?__mockforge_cve=tok1")]
        )
        self.assertIn("tok1", records[0]["tokens"])


class LabAllowanceTests(unittest.TestCase):
    """A pack's application may ask, as reviewed data, for more memory, a
    longer start than the default or longer to answer one request. The engine
    caps all three."""

    def test_the_defaults_every_pack_gets(self):
        self.assertEqual(engine.memory_limit({}), "1g")
        self.assertEqual(engine.readiness_budget({}), 90)
        self.assertEqual(engine.answer_seconds({}), 5)
        self.assertEqual(engine.answer_seconds({}), engine.DEFAULT_ANSWER_SECONDS)

    def test_a_pack_may_ask_for_more_within_bounds(self):
        for value in ("512m", "1536m", "2g", "4g"):
            with self.subTest(value=value):
                self.assertEqual(engine.memory_limit({"memory": value}), value)
        for value in (10, 240, 300):
            with self.subTest(value=value):
                self.assertEqual(engine.readiness_budget({"readiness_seconds": value}), value)
        for value in (5, 30, 60):
            with self.subTest(value=value):
                self.assertEqual(engine.answer_seconds({"answer_seconds": value}), value)

    def test_malformed_or_oversized_allowances_are_refused(self):
        for value in ("8g", "32m", "1.5g", "g", "512mb", "1536", 1536, True, None, ["1g"]):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                engine.memory_limit({"memory": value})
        for value in (9, 301, "240", 90.0, True, None):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                engine.readiness_budget({"readiness_seconds": value})
        for value in (4, 61, "30", 5.0, True, None):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                engine.answer_seconds({"answer_seconds": value})

    def test_only_teamcity_asks_for_longer_to_answer(self):
        # On a cold CI host its baseline's one request was not answered in
        # five seconds; every other pack is answered within the default.
        for cve, pack in catalog.PACKS.items():
            with self.subTest(cve=cve):
                expected = 30 if cve == "CVE-2024-27199" else 5
                self.assertEqual(engine.answer_seconds(pack["app"]), expected)

    def test_the_scanner_waits_as_long_as_the_pack_says_for_the_baseline(self):
        # The recorder waits for the application's answer as long as the pack
        # says; the scanner that sends the baseline's request is given the
        # same seconds, so that it is still waiting when the answer comes. A
        # probe given no patience, the target phase's, keeps the default.
        import copy

        pack = copy.deepcopy(catalog.PACKS["CVE-2024-27199"])
        for patience, expected in ((30, "30"), (None, "5")):
            with self.subTest(patience=patience), tempfile.TemporaryDirectory() as directory:
                output = Path(directory)

                def completed(*_args, **_kwargs):
                    return SimpleNamespace(returncode=0, stdout="", stderr="")

                finding = json.dumps(
                    {
                        "template-id": pack["probe"]["template_id"],
                        "response": "HTTP/1.1 200 OK\r\n",
                    }
                ) + "\n"
                with patch.object(nuclei, "owned_remove"), patch.object(
                    nuclei,
                    "command",
                    side_effect=[
                        completed(),
                        completed(),
                        SimpleNamespace(returncode=0, stdout=finding, stderr=""),
                    ],
                ) as command:
                    nuclei.probe(
                        "docker",
                        "http://127.0.0.1:1",
                        output,
                        "baseline",
                        "run1",
                        pack,
                        patience=patience,
                    )
                create = command.call_args_list[0].args[0]
                self.assertEqual(create[create.index("-timeout") + 1], expected)
                self.assertEqual(create[create.index("-retries") + 1], "0")

    def test_lab_runs_the_application_with_the_pack_allowances(self):
        pack = catalog.PACKS["CVE-2024-27199"]
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                engine,
                "command",
                side_effect=[
                    completed(),
                    completed("127.0.0.1:12345\n"),
                    completed("application log"),
                ],
            ) as command, patch.object(engine, "request", return_value=(200, [], b"ok")), patch.object(
                engine, "owned_remove"
            ):
                with engine.lab("docker", "our-run", Path(directory), pack):
                    pass
            run_args = command.call_args_list[0].args[0]
            self.assertIn("--memory=1536m", run_args)
            # The hardening is the same for every pack.
            self.assertIn("--cap-drop=ALL", run_args)
            self.assertIn("--security-opt=no-new-privileges", run_args)
            self.assertIn("--pids-limit=256", run_args)

    def test_a_pack_with_default_allowances_still_gets_the_defaults(self):
        pack = catalog.PACKS["CVE-2025-29927"]
        self.assertNotIn("memory", pack["app"])
        self.assertNotIn("readiness_seconds", pack["app"])
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(
                engine,
                "command",
                side_effect=[
                    completed(),
                    completed("127.0.0.1:12345\n"),
                    completed("application log"),
                ],
            ) as command, patch.object(engine, "request", return_value=(200, [], b"ok")), patch.object(
                engine, "owned_remove"
            ):
                with engine.lab("docker", "our-run", Path(directory), pack):
                    pass
            self.assertIn("--memory=1g", command.call_args_list[0].args[0])

    def test_the_readiness_budget_is_honoured_and_named_when_it_runs_out(self):
        default_app = catalog.PACKS["CVE-2025-29927"]["app"]
        pack = {**catalog.PACKS["CVE-2025-29927"], "app": {**default_app, "readiness_seconds": 10}}
        clock = iter([0.0, 0.0, 11.0])

        def never_ready(*_args, **_kwargs):
            raise OSError("not listening yet")

        # Only this module's clock is replaced, so nothing else is affected.
        with tempfile.TemporaryDirectory() as directory, patch.object(
            engine,
            "command",
            side_effect=[completed(), completed("127.0.0.1:12345\n"), completed("application log")],
        ), patch.object(engine, "request", side_effect=never_ready), patch.object(
            engine, "owned_remove"
        ), patch.object(
            engine,
            "time",
            SimpleNamespace(monotonic=lambda: next(clock), sleep=lambda _seconds: None),
        ), self.assertRaisesRegex(RuntimeError, "within 10 seconds"):
            with engine.lab("docker", "our-run", Path(directory), pack):
                pass

    def test_run_refuses_an_oversized_allowance_before_any_download(self):
        import copy

        pack = copy.deepcopy(catalog.PACKS["CVE-2025-29927"])
        pack["app"]["memory"] = "8g"
        with tempfile.TemporaryDirectory() as directory, patch.dict(
            lab.PACKS, {"CVE-2025-29927": pack}
        ), patch.object(lab, "prepare") as prepare, patch.object(lab, "doctor") as doctor, contextlib.redirect_stderr(
            io.StringIO()
        ):
            self.assertEqual(
                lab.main(
                    ["run", "CVE-2025-29927", "--output-dir", str(Path(directory) / "out")]
                ),
                1,
            )
        prepare.assert_not_called()
        doctor.assert_not_called()

    def test_run_refuses_an_oversized_answer_budget_before_any_download(self):
        import copy

        pack = copy.deepcopy(catalog.PACKS["CVE-2025-29927"])
        pack["app"]["answer_seconds"] = 120
        with tempfile.TemporaryDirectory() as directory, patch.dict(
            lab.PACKS, {"CVE-2025-29927": pack}
        ), patch.object(lab, "prepare") as prepare, patch.object(lab, "doctor") as doctor, contextlib.redirect_stderr(
            io.StringIO()
        ):
            self.assertEqual(
                lab.main(
                    ["run", "CVE-2025-29927", "--output-dir", str(Path(directory) / "out")]
                ),
                1,
            )
        prepare.assert_not_called()
        doctor.assert_not_called()

    def test_the_plan_names_a_pack_s_allowances(self):
        args = SimpleNamespace(
            cve="CVE-2024-27199", target=None, listen_address="127.0.0.1", origin_port=18082
        )
        lines = lab.run_plan_lines(args)
        self.assertTrue(
            any("1536m of memory and up to 240 seconds to start" in line for line in lines),
            lines,
        )
        self.assertTrue(
            any("up to 30 seconds to answer one request" in line for line in lines),
            lines,
        )
        args.cve = "CVE-2025-29927"
        lines = lab.run_plan_lines(args)
        self.assertFalse(
            any("allowance" in line for line in lines),
            "a pack with the defaults prints nothing about allowances",
        )



class TlsIntoRecorderTests(unittest.TestCase):
    """A target whose pool speaks HTTPS into the recorder, which listens on
    HTTP: the handshake is seen on the recorder, nothing the target answers
    arrives as the application's, and the run says what to change."""

    @staticmethod
    def _lab_context():
        class FakeLab:
            def __enter__(self):
                return "http://127.0.0.1:18082"

            def __exit__(self, *_args):
                return False

        return FakeLab()

    def _run(self, pool_speaks_tls):
        pack = base_synthetic_pack()
        pack.pop("signature_variants", None)
        pack.pop("extra_cases", None)
        cve = pack["catalog"]["cve"]
        catalog.PACKS[cve] = pack
        lab.PACKS[cve] = pack
        records = []

        @contextlib.contextmanager
        def fake_receiver(*_args, **_kwargs):
            yield records

        def fake_controls(_pack, _target, _run_id, phase, **_kwargs):
            if phase == "before" and pool_speaks_tls:
                # The pool's upstream speaks HTTPS to the recorder.
                records.append(transport.tls_handshake())
            return {
                "token": phase,
                "root_token": f"{phase}-root",
                "status": 200,
                "root_status": 200,
                # The controls through the target are not the application's.
                "body_sha256": (
                    "the-control-body" if phase == "baseline-control" else "another-body"
                ),
            }

        try:
            with tempfile.TemporaryDirectory() as directory, patch.object(
                lab, "prepare"
            ), patch.object(lab, "verify_images", return_value=[]), patch.object(
                lab, "host_network_probe", return_value=SHARED_HOST_NETWORK
            ), patch.object(lab, "lab", return_value=self._lab_context()), patch.object(
                lab, "receiver", fake_receiver
            ), patch.object(lab, "control", fake_controls), patch.object(
                lab, "cleanup"
            ), patch.object(
                lab, "probe", return_value={"status": 200, "marker": True}
            ), patch.object(
                nuclei, "owned_remove"
            ), patch.dict(
                lab.BASELINE_GATES, {"data-driven": lambda *_args: None}
            ), patch.dict(
                lab.CLASSIFIERS,
                {"data-driven": lambda *_args, **_kwargs: ("pass", "all as it should be", [])},
            ), patch.dict(
                lab.TARGET_EXPLOITS, {"nuclei": lambda *_args, **_kwargs: {
                    "token": "attack", "status": 403
                }}
            ), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
                io.StringIO()
            ):
                output = Path(directory) / "out"
                exit_code = lab.main(
                    [
                        "run",
                        cve,
                        "--target",
                        "http://lb.test",
                        "--output-dir",
                        str(output),
                    ]
                )
                report = json.loads((output / "report.json").read_text())
        finally:
            catalog.PACKS.pop(cve, None)
            lab.PACKS.pop(cve, None)
        return exit_code, report

    def test_a_target_whose_pool_speaks_tls_to_the_recorder_is_told_so(self):
        exit_code, report = self._run(pool_speaks_tls=True)
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertEqual(report["recorder_tls_handshakes"], 1)
        self.assertEqual(
            report["reason"],
            "LB controls did not match this application's benign control responses. "
            "The recorder saw 1 TLS handshake(s) on its endpoint, which listens on HTTP: "
            "the pool's upstream speaks HTTPS to it. Point the LB/WAAP's upstream at "
            "http://127.0.0.1:18082.",
        )

    def test_a_target_whose_pool_speaks_http_to_the_recorder_is_not_told_of_tls(self):
        exit_code, report = self._run(pool_speaks_tls=False)
        self.assertEqual(exit_code, 1)
        self.assertEqual(report["verdict"], "inconclusive")
        self.assertEqual(
            report["reason"],
            "LB controls did not match this application's benign control responses",
        )
        self.assertNotIn("recorder_tls_handshakes", report)


if __name__ == "__main__":
    unittest.main()
