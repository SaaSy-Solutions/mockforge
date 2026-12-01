#!/usr/bin/env python3
"""Managed, pinned CVE labs. Python 3.11+ and a local Linux Docker/Podman engine."""

import argparse
import http.client
import ipaddress
import json
from pathlib import Path
import signal
import subprocess
import sys
import time
import uuid
from cve_lab_catalog import CATALOG, CVE, DETECT_PACKS, PACKS, validate_data_driven_pack
from cve_lab_detect import detect
from cve_lab_engine import (
    DEFAULT_ANSWER_SECONDS,
    DEFAULT_MEMORY,
    DEFAULT_READINESS_SECONDS,
    answer_seconds,
    cleanup,
    doctor,
    host_network_probe,
    host_network_refusal,
    lab,
    memory_limit,
    prepare,
    readiness_budget,
    verify_images,
)
from cve_lab_transport import target_url, receiver, control, unverified_context
from cve_lab_nuclei import probe
from cve_lab_authz import require_authorization
import cve_lab_sent as sent
import cve_lab_evidence as evidence
from cve_lab_evidence import BASELINE_GATES, CLASSIFIERS, describe
from cve_lab_exploits import (
    BASELINE_EXPLOITS,
    TARGET_EXPLOITS,
    variant_baseline_steps,
    variant_target_steps,
)


UNVERIFIED_MESSAGE = (
    "is an unverified lab pack (its trigger has not reproduced on a lab host); "
    "pass --include-unverified to run it for development"
)
PENDING_IMAGE_MESSAGE = (
    "is an unverified lab pack (its lab image is still pending review, so its "
    "trigger has not been reproduced through the runner); pass "
    "--include-unverified to run it for development"
)


def unverified_message(cve):
    """Why a pack is unverified, and how to run it anyway."""
    pending = (
        PACKS[cve].get("catalog", {}).get("image_status")
        == "pending-lab-host-review"
    )
    return f"{cve} {PENDING_IMAGE_MESSAGE if pending else UNVERIFIED_MESSAGE}"


def verified_cves(include_unverified=False):
    return tuple(
        cve
        for cve, pack in PACKS.items()
        if include_unverified or pack.get("verified", False)
    )


def require_verified(cve, include_unverified):
    if not PACKS[cve].get("verified", False) and not include_unverified:
        raise ValueError(unverified_message(cve))


def _pack_images_runnable(pack_catalog):
    """Whether a pack's images can carry a run end to end today: every image
    digest-pinned and no pending/unreviewed image status."""
    status = pack_catalog.get("image_status") or ""
    if "pending" in status or "unreviewed" in status:
        return False
    return all(
        "@sha256:" in pack_catalog.get(key, "")
        for key in ("application_image", "runner_image")
    )


def verified_runnable_cves():
    """Verified packs whose images are also runnable end to end."""
    return [
        cve
        for cve, pack in PACKS.items()
        if pack.get("verified", False) and _pack_images_runnable(pack["catalog"])
    ]


def unverified_baseline_note():
    """Plain-language suffix explaining an unverified pack's inconclusive run."""
    runnable = ", ".join(verified_runnable_cves()) or "none"
    return (
        "This pack is unverified: its reference baseline has not yet "
        "reproduced the bug on a MockForge lab host, so this result is a "
        "known state of the pack, not a problem with your target or setup. "
        f"Verified packs that run end to end: {runnable}."
    )


def run_plan_lines(args):
    """Human-readable plan printed before anything downloads or starts."""
    pack_catalog = PACKS[args.cve]["catalog"]
    lines = [
        f"Recorder endpoint: {args.listen_address}:{args.origin_port}",
    ]
    if args.target:
        lines.append(
            f"Target under test: {args.target}, configure its LB/WAAP upstream to "
            "forward to the recorder endpoint above before requests flow"
        )
        if args.listen_address == "127.0.0.1":
            lines.append(
                "Note: the recorder only accepts connections on 127.0.0.1. If your "
                "LB/WAAP runs on another machine, pass --listen-address <an isolated "
                "lab interface IP> so it can reach the recorder."
            )
    else:
        lines.append(
            "No --target: the lab reproduces the CVE directly and no LB/WAAP is tested"
        )
    lines.append(
        f"Images: pinned {pack_catalog['application_version']} lab and "
        f"{pack_catalog['runner_version']} runner (see `mockforge cve list`)"
    )
    app = PACKS[args.cve]["app"]
    memory = memory_limit(app)
    budget = readiness_budget(app)
    patience = answer_seconds(app)
    if (memory, budget) != (DEFAULT_MEMORY, DEFAULT_READINESS_SECONDS):
        lines.append(
            f"Reviewed allowances for this pack: {memory} of memory and up to "
            f"{budget} seconds to start (other packs: {DEFAULT_MEMORY}, "
            f"{DEFAULT_READINESS_SECONDS} seconds)"
        )
    if patience != DEFAULT_ANSWER_SECONDS:
        lines.append(
            f"Reviewed allowance for this pack: up to {patience} seconds to answer "
            f"one request (other packs: {DEFAULT_ANSWER_SECONDS} seconds)"
        )
    if pack_catalog.get("image_status") == "pending-lab-host-review":
        lines.append(
            "Lab image pending review: this pack refuses to run until the "
            "reviewed image digest is pinned (see `mockforge cve list`)"
        )
    if pack_catalog.get("verification_status") == "pending-lab-host-verification":
        lines.append(
            "Trigger pending lab-host verification: the pack runs only its "
            "reviewed advisory-derived choreography and reports inconclusive "
            "unless the documented corruption marker appears"
        )
    return lines


def run(args):
    require_verified(args.cve, args.include_unverified)
    pack = PACKS[args.cve]
    # A pack's reviewed allowances are checked before anything is downloaded.
    memory_limit(pack["app"])
    readiness_budget(pack["app"])
    patience = answer_seconds(pack["app"])
    if (
        pack["baseline_gate"] == "data-driven"
        or pack["classifier"] == "data-driven"
        or pack.get("signature_variants")
    ):
        validate_data_driven_pack(pack)
    target_url(args.target) if args.target else None
    authorization = (
        require_authorization(args.target, assume_yes=args.i_am_authorized)
        if args.target
        else None
    )
    ipaddress.IPv4Address(args.listen_address)
    if not 1 <= args.origin_port <= 65535 or not 400 <= args.block_status <= 599:
        raise ValueError("origin-port must be 1..65535; block-status must be 400..599")
    for line in run_plan_lines(args):
        print(line, flush=True)
    output = Path(args.output_dir).resolve()
    output.mkdir(parents=True, exist_ok=False)
    run_id = uuid.uuid4().hex
    direct_host = (
        "127.0.0.1" if args.listen_address == "0.0.0.0" else args.listen_address
    )
    sent.open_sink(
        output / "sent_requests.jsonl",
        origin=f"http://{direct_host}:{args.origin_port}",
        target=args.target,
    )
    report = {
        "schema_version": 1,
        "run_id": run_id,
        "pack": pack["catalog"],
        "target": args.target,
        "authorization": authorization,
        "tls_verify": not args.skip_tls_verify,
        "verdict": "inconclusive",
        "pack_verified": bool(pack.get("verified", False)),
        # What the run got to, so that a run that made no determination
        # can say which phase ran and which did not: whether the target was
        # ever contacted is the first thing asked of such a run.
        "phases": {
            "setup": "not finished",
            "baseline": "not run",
            "target": "not run" if args.target else "not requested",
        },
        "target_contacted": False,
        "runtime_patch_evidence": "unverified",
        # How long the recorder and the scanner waited for one answer.
        "answer_seconds": patience,
        "sent_requests": "sent_requests.jsonl",
        "scope": "Selected CVE lab reproduction and request-blocking regression, not comprehensive CVE coverage",
    }
    (output / "ownership.json").write_text(
        json.dumps({"run_id": run_id, "engine": args.engine})
    )
    tls_context = unverified_context() if args.skip_tls_verify else None
    if args.skip_tls_verify:
        print(
            "TLS VERIFICATION DISABLED: certificate errors on the target are "
            "ignored for this run (self-signed test certificates only). Never "
            "use this against an untrusted network.",
            flush=True,
        )
    # The lab is up and the direct baseline is running against it: a failure
    # from here until the target phase means the baseline did not reproduce.
    # For an unverified pack that is a known state of the pack, which the
    # report reason says plainly. Failures before this point (engine, image
    # pulls, ports) are setup problems and get no such note.
    direct_baseline_started = False
    direct_baseline_complete = False
    try:
        prepare(args.engine, pack)
        image_verification = verify_images(args.engine, pack)
        report["image_verification"] = image_verification
        present = sum(1 for entry in image_verification if entry["status"] == "present")
        print(
            f"Images verified on this machine: {present}/{len(image_verification)} "
            "pinned images present (details in report.json)",
            flush=True,
        )
        for name, content in pack.get("application_files", {}).items():
            # The reviewed lab application ships inside the pack and is
            # mounted read-only into the pinned image by lab().
            (output / name).write_text(content)
        app_script = pack.get("application_script")
        if app_script:
            # A single-file lab app shipped as application_script is written to
            # the host side of its {output} mount so the container sees a FILE.
            # Without this the engine mounts a nonexistent host path and the
            # runtime auto-creates an empty directory there, so `node
            # /app/server.js` fails with MODULE_NOT_FOUND and the app never
            # becomes ready.
            for mount in pack.get("app", {}).get("mounts", ()):
                if "{output}" in mount.get("host", ""):
                    (output / mount["host"].rsplit("/", 1)[-1]).write_text(app_script)
                    break
        # The scanner container runs with --network=host and reaches the
        # recorder listening in this process's network namespace. An engine
        # whose "host" network is another namespace (snap, VM, LXD, a systemd
        # unit with private networking) would only fail later inside Nuclei
        # with no reason, so probe for that first and refuse plainly.
        host_network = host_network_probe(
            args.engine, pack["catalog"]["runner_image"]
        )
        report["host_network"] = host_network
        if not host_network["shared"]:
            raise RuntimeError(
                host_network_refusal(
                    f"{args.listen_address}:{args.origin_port}", host_network
                )
            )
        with lab(args.engine, run_id, output, pack) as backend:
            with receiver(
                args.origin_port,
                args.listen_address,
                backend,
                signature_header=pack["probe"].get("signature_header"),
                max_body=(pack.get("exploit") or {}).get("max_forwarded_body"),
                answer_seconds=patience,
            ) as records:
                origin = f"http://{direct_host}:{args.origin_port}"
                print(
                    f"Lab ready. LB upstream: {args.listen_address}:{args.origin_port}",
                    flush=True,
                )
                direct_baseline_started = True
                report["phases"].update(setup="finished", baseline="ran")
                baseline_control = control(
                    pack,
                    origin,
                    run_id,
                    "baseline-control",
                    context=tls_context,
                    timeout=patience,
                )
                baseline = probe(
                    args.engine, origin, output, "baseline", run_id, pack,
                    insecure=args.skip_tls_verify,
                    patience=patience,
                )
                report.update(
                    baseline=baseline,
                    baseline_control=baseline_control,
                    unauthenticated_status=baseline_control["root_status"],
                )
                if pack.get("baseline_exploit"):
                    exploit_result = BASELINE_EXPLOITS[pack["baseline_exploit"]](
                        args.engine, origin, output, run_id, pack
                    )
                    report.update(baseline_exploit=exploit_result)
                    baseline = {**baseline, "crash_confirmed": exploit_result["crash_confirmed"]}
                    report["baseline"] = baseline
                BASELINE_GATES[pack["baseline_gate"]](pack, baseline_control, baseline)
                if pack.get("extra_cases"):
                    _entries, extras_ok, _tokens = evidence.extra_case_evidence(
                        pack, baseline_control, records
                    )
                    if not extras_ok:
                        raise RuntimeError(
                            "Direct baseline extra cases did not match their "
                            "expected statuses"
                        )
                if pack.get("signature_variants"):
                    baseline_variants, not_reproducing = variant_baseline_steps(
                        args.engine, origin, output, run_id, pack
                    )
                    report["baseline_variants"] = baseline_variants
                    if not_reproducing:
                        raise RuntimeError(
                            "Direct baseline signature variants did not "
                            "reproduce the reviewed corruption: "
                            + ", ".join(not_reproducing)
                        )
                direct_baseline_complete = True
                report["phases"]["baseline"] = "reproduced"
                if args.target:
                    target_start = len(records)
                    report["phases"]["target"] = "ran"
                    report["target_contacted"] = True
                    before = control(pack, args.target, run_id, "before", context=tls_context)
                    tested = TARGET_EXPLOITS[pack.get("target_exploit", "nuclei")](
                        args.engine,
                        args.target.rstrip("/"),
                        output,
                        run_id,
                        pack,
                        insecure=args.skip_tls_verify,
                    )
                    after = control(pack, args.target, run_id, "after", context=tls_context)
                    target_variants = {}
                    variant_tokens = frozenset()
                    if pack.get("signature_variants"):
                        target_variants = variant_target_steps(
                            args.target.rstrip("/"),
                            output,
                            run_id,
                            pack,
                            context=tls_context,
                        )
                        variant_tokens = frozenset(
                            outcome["token"] for outcome in target_variants.values()
                        )
                    time.sleep(0.5)
                    verdict, reason, checks = CLASSIFIERS[pack["classifier"]](
                        pack,
                        baseline,
                        tested,
                        before,
                        after,
                        records[target_start:],
                        args.block_status,
                        variant_tokens=variant_tokens,
                    )
                    if (
                        # control() is tolerant: a failed one has no body_sha256.
                        before.get("body_sha256") != baseline_control.get("body_sha256")
                        or after.get("body_sha256") != baseline_control.get("body_sha256")
                    ) and not (verdict == "fail" and pack["classifier"] == "decoder-crash"):
                        verdict, reason = (
                            "inconclusive",
                            "LB controls did not match this application's benign control responses",
                        )
                        checks = [
                            {
                                "check": "benign control responses match this application",
                                "outcome": "not satisfied",
                            }
                        ]
                    if pack.get("signature_variants"):
                        (
                            variant_entries,
                            variants_ok,
                            got_through,
                            variant_verdicts,
                        ) = evidence.signature_variant_evidence(
                            pack,
                            report.get("baseline_variants", {}),
                            target_variants,
                            records[:target_start],
                            records[target_start:],
                            args.block_status,
                        )
                        # Per-variant evidence can only downgrade the verdict:
                        # a variant that got through fails the run and is
                        # named, never averaged away.
                        checks.extend(variant_entries)
                        override, override_reason = evidence.variant_verdict(
                            variants_ok, got_through
                        )
                        verdict, reason = evidence.merge_variant_verdict(
                            verdict, reason, override, override_reason
                        )
                        report["signature_variants"] = {
                            variant_id: {
                                "direct": report.get("baseline_variants", {}).get(
                                    variant_id
                                ),
                                "target": target_variants.get(variant_id),
                                "verdict": label,
                            }
                            for variant_id, label in variant_verdicts.items()
                        }
                    # A pool whose upstream is HTTPS speaks TLS to the recorder,
                    # which listens on HTTP: the handshake is seen, and nothing
                    # the target answers arrives intact.
                    handshakes = sum(
                        1 for record in records[target_start:] if record.get("tls")
                    )
                    if handshakes:
                        report["recorder_tls_handshakes"] = handshakes
                        if verdict == "inconclusive":
                            if not reason.endswith((".", "!", "?")):
                                reason += "."
                            reason += (
                                f" The recorder saw {handshakes} TLS handshake(s) on its "
                                "endpoint, which listens on HTTP: the pool's upstream "
                                "speaks HTTPS to it. Point the LB/WAAP's upstream at "
                                f"http://{args.listen_address}:{args.origin_port}."
                            )
                    report["phases"]["target"] = "tested"
                    report.update(
                        verdict=verdict,
                        reason=reason,
                        evidence_checks=checks,
                        target_probe=tested,
                        control_before=before,
                        control_after=after,
                    )
                else:
                    report.update(
                        verdict="baseline-confirmed",
                        reason="Direct lab reproduction only; no LB tested",
                    )
                report["origin_observations"] = records
    except (
        RuntimeError,
        OSError,
        ValueError,
        http.client.HTTPException,
        subprocess.TimeoutExpired,
    ) as exc:
        reason = str(exc)
        where = evidence.stopped_where(report["phases"], report["target"])
        if where:
            if not reason.endswith((".", "!", "?")):
                reason += "."
            reason = f"{reason} {where}"
        if (
            direct_baseline_started
            and not direct_baseline_complete
            and not report["pack_verified"]
        ):
            if not reason.endswith("."):
                reason += "."
            reason += " " + unverified_baseline_note()
        report.update(verdict="inconclusive", reason=reason)
    finally:
        try:
            (output / "report.json").write_text(
                json.dumps(report, indent=2) + "\n"
            )
        finally:
            sent.close_sink()
    print(describe(report))
    print(f"Report: {output / 'report.json'}")
    print(f"Sent requests: {output / 'sent_requests.jsonl'}")
    return 0 if report["verdict"] in ("pass", "baseline-confirmed") else 1



def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    # Let argparse handle options and command shape, then validate CVE names
    # ourselves so an unverified CVE gets the actionable refusal message.
    parser = argparse.ArgumentParser(prog="mockforge cve", description=__doc__)
    parser.add_argument("--engine", choices=("docker", "podman"), default="docker")
    parser.add_argument(
        "--include-unverified",
        action="store_true",
        help="Include unverified CVE packs for development only",
    )
    valid_cves = verified_cves(False)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("doctor", help="Check local prerequisites without downloading")
    commands.add_parser("list", help="Show verified pack and pinned versions")
    prepare_parser = commands.add_parser(
        "prepare", help="Download and cache the reviewed images"
    )
    prepare_parser.add_argument("cve")
    runner = commands.add_parser(
        "run",
        help="Auto-prepare, reproduce directly, optionally compare through your LB, then stop",
    )
    runner.add_argument("cve")
    runner.add_argument(
        "--target",
        help="Your authorized LB HTTP(S) origin, configured to forward to origin-port",
    )
    runner.add_argument(
        "--origin-port",
        type=int,
        default=CATALOG["origin_port"],
        help="Port the recorder listens on; point your LB/WAAP upstream here",
    )
    runner.add_argument(
        "--listen-address",
        default="127.0.0.1",
        help="Recorder bind IPv4 address; 127.0.0.1 only accepts local connections, "
        "so pass an isolated lab interface IP when your LB/WAAP runs on another machine",
    )
    runner.add_argument("--block-status", type=int, default=403)
    runner.add_argument(
        "--skip-tls-verify",
        action="store_true",
        help="Accept self-signed or otherwise unverified certificates on --target "
        "(explicit opt-in for lab test targets; verification is on by default)",
    )
    runner.add_argument(
        "--i-am-authorized",
        action="store_true",
        help="Attest you are authorized to test --target (or set "
        "MOCKFORGE_CVE_AUTHORIZED=1); recorded in report.json",
    )
    runner.add_argument(
        "--output-dir", required=True, help="New report directory, never overwritten"
    )
    detector = commands.add_parser(
        "detect",
        help="Passive, detection-only version check of a target (one read-only GET /)",
    )
    detector.add_argument("cve", choices=sorted(DETECT_PACKS))
    detector.add_argument("--target", required=True, help="HTTP(S) origin to fingerprint")
    detector.add_argument("--skip-tls-verify", action="store_true")
    detector.add_argument(
        "--i-am-authorized",
        action="store_true",
        help="Attest you are authorized to test --target (or set "
        "MOCKFORGE_CVE_AUTHORIZED=1); recorded in report.json",
    )
    detector.add_argument("--output-dir", required=True, help="New report directory")
    down = commands.add_parser(
        "down", help="Recover owned containers after an interrupted run"
    )
    down.add_argument("--output-dir", required=True)
    images_parser = commands.add_parser(
        "images",
        help="Show each pinned pack image and whether it is present on this machine",
    )
    images_parser.add_argument(
        "cve",
        nargs="?",
        default=None,
        help="One pack, or omit for every verified pack",
    )
    args = parser.parse_args(argv)
    valid_cves = verified_cves(args.include_unverified)
    try:
        if args.action in ("prepare", "run", "images") and args.cve:
            if args.cve not in PACKS:
                parser.error(
                    f"argument cve: invalid choice: {args.cve!r} (choose from "
                    + ", ".join(repr(cve) for cve in verified_cves())
                    + ")"
                )
            if args.cve not in valid_cves:
                raise ValueError(unverified_message(args.cve))
            require_verified(args.cve, args.include_unverified)
        if args.action == "doctor":
            report = doctor(args.engine, {cve: PACKS[cve] for cve in valid_cves})
            print(json.dumps(report, indent=2))
            host_network = report.get("host_network") or {}
            if host_network.get("shared") is False:
                print(
                    host_network_refusal(
                        f"127.0.0.1:{CATALOG['origin_port']}", host_network
                    ),
                    file=sys.stderr,
                )
                return 1
        elif args.action == "list":
            cves = verified_cves(args.include_unverified)
            print(json.dumps({cve: PACKS[cve]["catalog"] for cve in cves}, indent=2))
        elif args.action == "prepare":
            prepare(args.engine, PACKS[args.cve])
            print(
                "Pinned lab and Nuclei images ready; updates ship with reviewed MockForge packs"
            )
        elif args.action == "run":
            return run(args)
        elif args.action == "detect":
            return detect(args)
        elif args.action == "down":
            cleanup(args)
        elif args.action == "images":
            doctor(args.engine)
            targets = [args.cve] if args.cve else list(valid_cves)
            listing = {
                cve: verify_images(args.engine, PACKS[cve]) for cve in targets
            }
            print(json.dumps(listing, indent=2))
            missing = [
                entry
                for entries in listing.values()
                for entry in entries
                # Unpinned (pending-review) images are listed, not counted.
                if entry["status"] == "missing"
            ]
            if missing:
                print(
                    f"{len(missing)} pinned image(s) missing on this machine; "
                    "run `mockforge cve prepare <CVE>` or load the exact digests "
                    "(see the managed CVE labs guide)",
                    file=sys.stderr,
                )
                return 1
    except (RuntimeError, ValueError, OSError, subprocess.TimeoutExpired) as exc:
        print(str(exc), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    raise SystemExit(main())
