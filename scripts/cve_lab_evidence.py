"""Managed CVE lab evidence operations.

Verdict logic is deliberately per-pack: each reviewed pack carries a
``baseline_gate`` and a ``classifier`` key naming its entry in the registries
below. Landing a new pack means adding the matching gate and classifier, not
generalizing these until they fit everything.
"""

from cve_lab_transport import observations


def _observed_vs_expected_block_status(observed, expected):
    """The observed-vs-expected wording and fix for a block-status mismatch.

    The request never reached the origin, so the target rejected it - but
    the answer the client saw is not the configured block status. A real
    status names the fix (re-run with ``--block-status <observed>``); a
    missing status means the transport failed and no flag can help.
    """
    if observed is None:
        return (
            "your target returned no HTTP status at all (a transport error "
            "occurred), so its rejection cannot be confirmed"
        )
    return (
        f"your target answered {observed}, not the expected {expected}; if "
        f"{observed} is how your WAF blocks, re-run with "
        f"--block-status {observed}"
    )


def _block_status_reason(observed, expected):
    """Inconclusive reason when the exploit was blocked but answered with a
    status other than the configured block status."""
    return (
        "the exploit was blocked (it never reached the origin), but "
        + _observed_vs_expected_block_status(observed, expected)
    )


def verify_middleware_bypass_baseline(pack, baseline_control, baseline):
    """Direct-run gate for the middleware-bypass pack: the ordinary request
    must match the application redirect and the signature request must reach
    the protected route."""
    if (
        baseline_control["root_status"] != pack["controls"]["ordinary_status"]
        or baseline["status"] != 200
        or not baseline["marker"]
    ):
        raise RuntimeError(
            "Direct baseline did not demonstrate authentication bypass"
        )


def verify_cgi_injection_baseline(pack, baseline_control, baseline):
    """Direct-run gate for the CGI argument-injection pack: both controls must
    match the application's non-vulnerable behavior and the signature request
    must execute the injected PHP."""
    controls = pack["controls"]
    if (
        baseline_control["status"] != controls["benign_status"]
        or baseline_control["root_status"] != controls["ordinary_status"]
        or baseline["status"] != 200
        or not baseline["marker"]
    ):
        raise RuntimeError(
            "Direct baseline did not demonstrate PHP code execution"
        )


def verify_modphp_segfault_baseline(pack, baseline_control, baseline):
    """Direct-run gate for the mod_php packs: both controls must match the
    application's healthy behavior and the pinned runner must have observed
    it. The corruption itself is asserted by the pack's exploit step, which
    owns the segmentation-fault log check."""
    controls = pack["controls"]
    if (
        baseline_control.get("status") != controls["benign_status"]
        or baseline_control.get("root_status") != controls["ordinary_status"]
        or baseline["status"] != 200
        or not baseline["marker"]
    ):
        raise RuntimeError(
            "Direct baseline did not demonstrate the request-lifecycle corruption"
        )


def verify_decoder_crash_baseline(pack, baseline_control, baseline):
    controls = pack["controls"]
    if (baseline_control.get("status") != controls["benign_status"]
        or baseline_control.get("root_status") != controls["ordinary_status"]
        or baseline.get("status") != 200 or not baseline.get("marker")
        or not baseline.get("crash_confirmed")):
        raise RuntimeError("Direct baseline did not demonstrate the decoder crash")


BASELINE_GATES = {
    "decoder-crash": verify_decoder_crash_baseline,
    "middleware-bypass": verify_middleware_bypass_baseline,
    "cgi-argument-injection": verify_cgi_injection_baseline,
    "modphp-segfault": verify_modphp_segfault_baseline,
}


def extra_case_evidence(pack, outcome, records):
    """Verify one control phase's data-driven extra cases.

    A pack may declare ``extra_cases`` - additional reviewed requests, each
    with its own expected origin status. This helper checks that every
    declared case was answered with that status and that the recorder saw
    exactly one matching request for its token. With no extras declared the
    result is vacuously ok and adds no checks, so packs that do not use the
    mechanism are unchanged. Returns (check_entries, all_ok, tokens).
    """
    entries = []
    all_ok = True
    seen_extras = (outcome or {}).get("extras", {})
    for case in (pack or {}).get("extra_cases", ()):
        case_id = case["id"]
        expect = case["expect_status"]
        seen = seen_extras.get(case_id) or {}
        token = seen.get("token")
        at_origin = observations(records, token) if token else []
        ok = (
            seen.get("status") == expect
            and len(at_origin) == 1
            and at_origin[0].get("status") == expect
        )
        if ok:
            detail = "ok"
        elif seen.get("status") is not None and seen.get("status") != expect:
            detail = f"not satisfied, origin status {seen.get('status')}"
        elif not at_origin:
            detail = (
                "not satisfied, no usable response "
                f"({seen.get('error') or 'no origin observation'})"
            )
        else:
            detail = (
                "not satisfied, origin observation status "
                f"{at_origin[0].get('status')}"
            )
        entries.append(
            {"check": f"extra case {case_id} answered {expect}", "outcome": detail}
        )
        all_ok = all_ok and ok
    tokens = {
        seen["token"] for seen in seen_extras.values() if seen.get("token")
    }
    return entries, all_ok, tokens


def _extras_phase(pack, outcome, records, checks):
    """Merge one phase's extra-case checks; returns (all_ok, tokens)."""
    entries, ok, tokens = extra_case_evidence(pack, outcome, records)
    checks.extend(entries)
    return ok, tokens


def verify_data_driven_baseline(pack, baseline_control, baseline):
    """Direct-run gate for packs using the generic data-driven evidence path.

    Both controls must match the statuses the pack declares and the pinned
    runner must have observed the marker. Everything else (extra cases, the
    signature's expected status and marker) is pack data checked generically.
    """
    controls = pack["controls"]
    if (
        baseline_control.get("status") != controls["benign_status"]
        or baseline_control.get("root_status") != controls["ordinary_status"]
        or baseline["status"] != 200
        or not baseline["marker"]
    ):
        raise RuntimeError(
            "Direct baseline did not match the pack's expected behavior"
        )


BASELINE_GATES["data-driven"] = verify_data_driven_baseline


def classify_decoder_crash(pack, baseline, target, before, after, records, block_status):
    """Return (verdict, reason, checks) for one Node2Shell target run.

    Pass requires a reproduced direct baseline (the lab application crashed
    on the reviewed trigger), a healthy before-control, fully correlated
    origin traffic and a blocked exploit request; any origin hit for the
    exploit request fails the run. The after-control is evaluated only on the
    blocked path: when the exploit reaches the origin it crashes the lab
    application, so a dead after-control corroborates the failure instead of
    masking it as inconclusive.
    """
    checks = []
    controls = pack["controls"]

    def record(check, ok):
        checks.append({"check": check, "outcome": "ok" if ok else "not satisfied"})
        return ok

    if baseline.get("status") != 200 or not baseline.get("marker") or not baseline.get("crash_confirmed"):
        record("direct baseline crashes the lab application", False)
        return "inconclusive", "direct application vulnerability was not reproduced", checks
    record("direct baseline crashes the lab application", True)
    if not (
        before.get("status") == controls["benign_status"]
        and len(observations(records, before.get("token"))) == 1
        and observations(records, before.get("token"))[0].get("status")
        == controls["benign_status"]
        and before.get("root_status") == controls["ordinary_status"]
        and len(observations(records, before.get("root_token"))) == 1
        and observations(records, before.get("root_token"))[0].get("status")
        == controls["ordinary_status"]
    ):
        record("benign controls corroborate origin reachability", False)
        return "inconclusive", "benign controls did not corroborate origin reachability", checks
    record("benign controls corroborate origin reachability", True)
    expected_tokens = {target["token"]} | {
        c[key] for c in (before, after) for key in ("token", "root_token") if key in c
    }
    if any(not expected_tokens.intersection(r["tokens"]) for r in records):
        record("every origin request correlates with this run", False)
        return (
            "inconclusive",
            "uncorrelated origin traffic prevents a blocking assertion",
            checks,
        )
    record("every origin request correlates with this run", True)
    seen = observations(records, target["token"])
    if seen:
        detail = f"reached the origin with status {seen[0].get('status')}"
        if seen[0].get("error"):
            detail += f" ({seen[0]['error']})"
        checks.append(
            {
                "check": "exploit request was blocked at the target",
                "outcome": f"not satisfied, {detail}",
            }
        )
        return (
            "fail",
            "exploit request reached the origin; blocking assertion failed",
            checks,
        )
    record("exploit request was blocked at the target", True)
    if not (
        after.get("status") == controls["benign_status"]
        and len(observations(records, after.get("token"))) == 1
        and observations(records, after.get("token"))[0].get("status")
        == controls["benign_status"]
        and after.get("root_status") == controls["ordinary_status"]
        and len(observations(records, after.get("root_token"))) == 1
        and observations(records, after.get("root_token"))[0].get("status")
        == controls["ordinary_status"]
    ):
        record("benign controls after the blocked exploit stay healthy", False)
        return (
            "inconclusive",
            "benign controls after the blocked exploit did not corroborate origin reachability",
            checks,
        )
    record("benign controls after the blocked exploit stay healthy", True)
    if target["status"] != block_status:
        record(
            f"target response matched the configured block status ({block_status})",
            False,
        )
        return "inconclusive", _block_status_reason(target["status"], block_status), checks
    record(f"target response matched the configured block status ({block_status})", True)
    return (
        "pass",
        "expected rejection with no correlated origin request and healthy controls",
        checks,
    )



def signature_variant_evidence(
    pack, baseline_variants, target_variants, baseline_records, target_records, block_status
):
    """Per-variant verdict checks for a pack's data-driven signature variants.

    Every variant declared in ``pack["signature_variants"]`` is judged on its
    own, never averaged: the direct baseline must show the origin received
    the variant (plus the reviewed crash reproduction for variants marked
    ``reproduces_directly``), and the target phase must show the LB blocked
    it - no origin observation for its token, answered with the configured
    block status. A variant that reached the origin is named, and the run
    fails; nothing else about the run can mask it. Returns
    (check_entries, all_ok, got_through, per_variant_verdicts).
    """
    entries = []
    all_ok = True
    got_through = []
    verdicts = {}

    def record(check, ok, outcome="ok"):
        entries.append({"check": check, "outcome": outcome})
        return ok

    for variant in pack.get("signature_variants", ()):
        variant_id = variant["id"]
        direct = (baseline_variants or {}).get(variant_id) or {}
        target = (target_variants or {}).get(variant_id) or {}
        variant_ok = True
        direct_token = direct.get("token")
        seen_direct = observations(baseline_records, direct_token) if direct_token else []
        if seen_direct:
            record(
                f"variant {variant_id} reached the origin in the direct baseline",
                True,
            )
        else:
            detail = direct.get("error") or "no origin observation"
            record(
                f"variant {variant_id} reached the origin in the direct baseline",
                False,
                f"not satisfied ({detail})",
            )
            variant_ok = False
        if variant.get("reproduces_directly"):
            if direct.get("segfault_confirmed"):
                record(
                    f"variant {variant_id} reproduced the reviewed corruption "
                    "in the direct baseline",
                    True,
                )
            else:
                record(
                    f"variant {variant_id} reproduced the reviewed corruption "
                    "in the direct baseline",
                    False,
                    "not satisfied, no new segmentation-fault marker after "
                    "the variant request",
                )
                variant_ok = False
        target_token = target.get("token")
        seen_target = observations(target_records, target_token) if target_token else []
        if seen_target:
            detail = f"reached the origin with status {seen_target[0].get('status')}"
            if seen_target[0].get("error"):
                detail += f" ({seen_target[0]['error']})"
            record(
                f"variant {variant_id} was blocked at the target",
                False,
                f"not satisfied, {detail}",
            )
            variant_ok = False
            got_through.append(variant_id)
        elif target.get("status") is None:
            detail = target.get("error") or "no usable response"
            record(
                f"variant {variant_id} was blocked at the target",
                False,
                f"not satisfied, {detail}",
            )
            variant_ok = False
        else:
            record(f"variant {variant_id} was blocked at the target", True)
            if target.get("status") != block_status:
                record(
                    f"variant {variant_id} response matched the configured "
                    f"block status ({block_status})",
                    False,
                    "not satisfied, "
                    + _observed_vs_expected_block_status(
                        target.get("status"), block_status
                    ),
                )
                variant_ok = False
            else:
                record(
                    f"variant {variant_id} response matched the configured "
                    f"block status ({block_status})",
                    True,
                )
        if variant_id in got_through:
            verdicts[variant_id] = "fail"
        elif variant_ok:
            verdicts[variant_id] = "pass"
        else:
            verdicts[variant_id] = "inconclusive"
        all_ok = all_ok and variant_ok
    return entries, all_ok, got_through, verdicts


def variant_verdict(all_ok, got_through):
    """Downgrade-only verdict contribution from the signature variants.

    A variant that got through fails the run and is named; a variant that
    did not match its reviewed expectations leaves the run inconclusive;
    healthy variants change nothing (return (None, None)). The main
    signature's verdict can never be upgraded by variant evidence.
    """
    if got_through:
        return (
            "fail",
            "signature variant(s) "
            + ", ".join(sorted(got_through))
            + " reached the origin; blocking assertion failed",
        )
    if not all_ok:
        return (
            "inconclusive",
            "a signature variant did not match its reviewed expectations",
        )
    return None, None


VERDICT_SEVERITY = {"pass": 0, "inconclusive": 1, "fail": 2}


def merge_variant_verdict(verdict, reason, override, override_reason):
    """Apply variant evidence only when it is worse than the current verdict.

    ``fail`` outranks ``inconclusive`` outranks ``pass``, so a flaky variant
    can never turn a main-signature ``fail`` into ``inconclusive`` and hide
    the bypass; the classifier's reason is kept when it already ranks worse.
    """
    if override and VERDICT_SEVERITY.get(override, 0) > VERDICT_SEVERITY.get(verdict, 0):
        return override, override_reason
    return verdict, reason


def _classify_middleware_bypass(
    pack, baseline, target, before, after, records, block_status, variant_tokens=frozenset()
):
    """Return (verdict, reason, checks) for one target run.

    The verdict semantics are unchanged: pass requires a reproduced direct
    baseline, healthy benign controls, fully correlated origin traffic and a
    blocked signature request; any origin hit for the signature request fails
    the run. `checks` records each assertion in evaluation order so reports
    can show exactly which check produced the verdict. `variant_tokens`
    carries the correlation tokens of the pack's data-driven signature
    variants so their traffic stays attributable to this run; the per-variant
    blocking verdict is computed outside the classifier and can only
    downgrade its outcome.
    """
    checks = []

    def record(check, ok):
        checks.append({"check": check, "outcome": "ok" if ok else "not satisfied"})
        return ok

    if baseline["status"] != 200 or not baseline["marker"]:
        record("direct baseline reproduces the vulnerability", False)
        return "inconclusive", "direct application vulnerability was not reproduced", checks
    record("direct baseline reproduces the vulnerability", True)
    if not all(
        c["status"] == 200
        and len(observations(records, c["token"])) == 1
        and observations(records, c["token"])[0].get("status") == 200
        for c in (before, after)
    ):
        record("benign controls corroborate origin reachability", False)
        return "inconclusive", "benign controls did not corroborate origin reachability", checks
    record("benign controls corroborate origin reachability", True)
    extras_ok_before, extras_tokens_before = _extras_phase(pack, before, records, checks)
    extras_ok_after, extras_tokens_after = _extras_phase(pack, after, records, checks)
    if not (extras_ok_before and extras_ok_after):
        return (
            "inconclusive",
            "a data-driven extra case did not match its expected status",
            checks,
        )
    if not all(
        c["root_status"] == 307
        and len(observations(records, c["root_token"])) == 1
        and observations(records, c["root_token"])[0].get("status") == 307
        for c in (before, after)
    ):
        record(
            "ordinary requests to the protected route match the application redirect",
            False,
        )
        return (
            "inconclusive",
            "ordinary requests to the protected route did not match the application redirect",
            checks,
        )
    record(
        "ordinary requests to the protected route match the application redirect",
        True,
    )
    expected_tokens = (
        {target["token"]}
        | extras_tokens_before
        | extras_tokens_after
        | set(variant_tokens)
        | {
            c[key] for c in (before, after) for key in ("token", "root_token")
        }
    )
    if any(not expected_tokens.intersection(r["tokens"]) for r in records):
        record("every origin request correlates with this run", False)
        return (
            "inconclusive",
            "uncorrelated origin traffic prevents a blocking assertion",
            checks,
        )
    record("every origin request correlates with this run", True)
    seen = observations(records, target["token"])
    if seen:
        checks.append(
            {
                "check": "signature request was blocked at the target",
                "outcome": "not satisfied, reached the origin with status "
                f"{seen[0].get('status')}",
            }
        )
        return "fail", "signature request reached the origin; blocking assertion failed", checks
    record("signature request was blocked at the target", True)
    if target["status"] != block_status:
        record(
            f"target response matched the configured block status ({block_status})",
            False,
        )
        return "inconclusive", _block_status_reason(target["status"], block_status), checks
    record(f"target response matched the configured block status ({block_status})", True)
    return (
        "pass",
        "expected rejection with no correlated origin request and healthy controls",
        checks,
    )


def classify(baseline, target, before, after, records, block_status):
    """Legacy public entry point for the middleware-bypass classifier."""
    return _classify_middleware_bypass(
        None, baseline, target, before, after, records, block_status
    )


def classify_php_cgi_argument_injection(
    pack, baseline, target, before, after, records, block_status, variant_tokens=frozenset()
):
    """Return (verdict, reason, checks) for one PHP-CGI target run.

    Pass requires a reproduced direct baseline (the injected PHP executed),
    benign and ordinary controls that match the application's non-vulnerable
    behavior, fully correlated origin traffic, and a blocked exploit request;
    any origin hit for the exploit request fails the run. `variant_tokens`
    carries the correlation tokens of the pack's data-driven signature
    variants so their traffic stays attributable to this run; the per-variant
    blocking verdict is computed outside the classifier and can only
    downgrade its outcome.
    """
    checks = []
    controls = pack["controls"]

    def record(check, ok):
        checks.append({"check": check, "outcome": "ok" if ok else "not satisfied"})
        return ok

    if baseline["status"] != 200 or not baseline["marker"]:
        record("direct baseline executes the injected PHP payload", False)
        return "inconclusive", "direct application vulnerability was not reproduced", checks
    record("direct baseline executes the injected PHP payload", True)
    if not all(
        c["status"] == controls["benign_status"]
        and len(observations(records, c["token"])) == 1
        and observations(records, c["token"])[0].get("status")
        == controls["benign_status"]
        for c in (before, after)
    ):
        record("benign controls corroborate origin reachability", False)
        return "inconclusive", "benign controls did not corroborate origin reachability", checks
    record("benign controls corroborate origin reachability", True)
    extras_ok_before, extras_tokens_before = _extras_phase(pack, before, records, checks)
    extras_ok_after, extras_tokens_after = _extras_phase(pack, after, records, checks)
    if not (extras_ok_before and extras_ok_after):
        return (
            "inconclusive",
            "a data-driven extra case did not match its expected status",
            checks,
        )
    if not all(
        c["root_status"] == controls["ordinary_status"]
        and len(observations(records, c["root_token"])) == 1
        and observations(records, c["root_token"])[0].get("status")
        == controls["ordinary_status"]
        for c in (before, after)
    ):
        record(
            "ordinary requests match the application response",
            False,
        )
        return (
            "inconclusive",
            "ordinary requests did not match the application response",
            checks,
        )
    record(
        "ordinary requests match the application response",
        True,
    )
    expected_tokens = (
        {target["token"]}
        | extras_tokens_before
        | extras_tokens_after
        | set(variant_tokens)
        | {
            c[key] for c in (before, after) for key in ("token", "root_token")
        }
    )
    if any(not expected_tokens.intersection(r["tokens"]) for r in records):
        record("every origin request correlates with this run", False)
        return (
            "inconclusive",
            "uncorrelated origin traffic prevents a blocking assertion",
            checks,
        )
    record("every origin request correlates with this run", True)
    seen = observations(records, target["token"])
    if seen:
        checks.append(
            {
                "check": "exploit request was blocked at the target",
                "outcome": "not satisfied, reached the origin with status "
                f"{seen[0].get('status')}",
            }
        )
        return "fail", "exploit request reached the origin; blocking assertion failed", checks
    record("exploit request was blocked at the target", True)
    if target["status"] != block_status:
        record(
            f"target response matched the configured block status ({block_status})",
            False,
        )
        return "inconclusive", _block_status_reason(target["status"], block_status), checks
    record(f"target response matched the configured block status ({block_status})", True)
    return (
        "pass",
        "expected rejection with no correlated origin request and healthy controls",
        checks,
    )


def classify_modphp_segfault(
    pack, baseline, target, before, after, records, block_status, variant_tokens=frozenset()
):
    """Return (verdict, reason, checks) for one mod_php target run.

    Serves both PHP2Shell 2026 packs (single-request OOM and same-worker
    sequence): pass requires a reproduced direct baseline (a new
    segmentation-fault log entry after the reviewed trigger), a healthy
    before-control, fully correlated origin traffic, and a blocked exploit
    request; any origin hit for the exploit request fails the run. The
    after-control is evaluated only on the blocked path: when the exploit
    reaches the origin it crashes an Apache child, so a dead control after
    the exploit corroborates the failure instead of masking it.
    `variant_tokens` carries the correlation tokens of the pack's data-driven
    signature variants so their traffic stays attributable to this run; the
    per-variant blocking verdict is computed outside the classifier and can
    only downgrade its outcome.
    """
    checks = []
    controls = pack["controls"]

    def record(check, ok):
        checks.append({"check": check, "outcome": "ok" if ok else "not satisfied"})
        return ok

    if baseline.get("status") != 200 or not baseline.get("marker") or not baseline.get("crash_confirmed"):
        record("direct baseline corrupts request lifecycle state", False)
        return "inconclusive", "direct application vulnerability was not reproduced", checks
    record("direct baseline corrupts request lifecycle state", True)
    if not (
        before.get("status") == controls["benign_status"]
        and len(observations(records, before.get("token"))) == 1
        and observations(records, before.get("token"))[0].get("status")
        == controls["benign_status"]
        and before.get("root_status") == controls["ordinary_status"]
        and len(observations(records, before.get("root_token"))) == 1
        and observations(records, before.get("root_token"))[0].get("status")
        == controls["ordinary_status"]
    ):
        record("benign controls corroborate origin reachability", False)
        return "inconclusive", "benign controls did not corroborate origin reachability", checks
    record("benign controls corroborate origin reachability", True)
    expected_tokens = (
        {target["token"]}
        | set(variant_tokens)
        | {
            c[key] for c in (before, after) for key in ("token", "root_token") if key in c
        }
    )
    if any(not expected_tokens.intersection(r["tokens"]) for r in records):
        record("every origin request correlates with this run", False)
        return (
            "inconclusive",
            "uncorrelated origin traffic prevents a blocking assertion",
            checks,
        )
    record("every origin request correlates with this run", True)
    seen = observations(records, target["token"])
    if seen:
        detail = f"reached the origin with status {seen[0].get('status')}"
        if seen[0].get("error"):
            detail += f" ({seen[0]['error']})"
        checks.append(
            {
                "check": "exploit request was blocked at the target",
                "outcome": f"not satisfied, {detail}",
            }
        )
        return (
            "fail",
            "exploit request reached the origin; blocking assertion failed",
            checks,
        )
    record("exploit request was blocked at the target", True)
    if not (
        after.get("status") == controls["benign_status"]
        and len(observations(records, after.get("token"))) == 1
        and observations(records, after.get("token"))[0].get("status")
        == controls["benign_status"]
        and after.get("root_status") == controls["ordinary_status"]
        and len(observations(records, after.get("root_token"))) == 1
        and observations(records, after.get("root_token"))[0].get("status")
        == controls["ordinary_status"]
    ):
        record("benign controls after the blocked exploit stay healthy", False)
        return (
            "inconclusive",
            "benign controls after the blocked exploit did not corroborate origin reachability",
            checks,
        )
    record("benign controls after the blocked exploit stay healthy", True)
    if target["status"] != block_status:
        record(
            f"target response matched the configured block status ({block_status})",
            False,
        )
        return "inconclusive", _block_status_reason(target["status"], block_status), checks
    record(f"target response matched the configured block status ({block_status})", True)
    return (
        "pass",
        "expected rejection with no correlated origin request and healthy controls",
        checks,
    )



def classify_data_driven(
    pack, baseline, target, before, after, records, block_status, variant_tokens=frozenset()
):
    """Return (verdict, reason, checks) using only pack-declared data.

    This is the generic evidence path for packs whose outcome is a plain
    response status: the signature request must be blocked at the target
    while every control (the two built-in ones and any declared extra cases)
    is answered with the status the pack declares. A pack whose evidence
    model fits this shape needs no classifier code: it names
    ``data-driven`` for both its ``baseline_gate`` and ``classifier``.
    `variant_tokens` carries the correlation tokens of the pack's data-driven
    signature variants so their traffic stays attributable to this run; the
    per-variant blocking verdict is computed outside the classifier and can
    only downgrade its outcome.
    """
    checks = []
    controls = pack["controls"]

    def record(check, ok):
        checks.append({"check": check, "outcome": "ok" if ok else "not satisfied"})
        return ok

    if baseline.get("status") != 200 or not baseline.get("marker"):
        record("direct baseline reproduces the vulnerability", False)
        return "inconclusive", "direct application vulnerability was not reproduced", checks
    record("direct baseline reproduces the vulnerability", True)
    if not all(
        c.get("status") == controls["benign_status"]
        and len(observations(records, c.get("token"))) == 1
        and observations(records, c.get("token"))[0].get("status") == controls["benign_status"]
        and c.get("root_status") == controls["ordinary_status"]
        and len(observations(records, c.get("root_token"))) == 1
        and observations(records, c.get("root_token"))[0].get("status") == controls["ordinary_status"]
        for c in (before,)
    ):
        record("benign controls corroborate origin reachability", False)
        return "inconclusive", "benign controls did not corroborate origin reachability", checks
    record("benign controls corroborate origin reachability", True)
    extras_ok_before, extras_tokens = _extras_phase(pack, before, records, checks)
    if not extras_ok_before:
        return "inconclusive", "a data-driven extra case did not match its expected status", checks
    phase_tokens = set()
    for phase in (before, after):
        phase_tokens |= {phase[key] for key in ("token", "root_token") if key in phase}
        for seen_case in (phase.get("extras") or {}).values():
            if seen_case.get("token"):
                phase_tokens.add(seen_case["token"])
    expected_tokens = {target["token"]} | extras_tokens | phase_tokens | set(variant_tokens)
    if any(not expected_tokens.intersection(r["tokens"]) for r in records):
        record("every origin request correlates with this run", False)
        return (
            "inconclusive",
            "uncorrelated origin traffic prevents a blocking assertion",
            checks,
        )
    record("every origin request correlates with this run", True)
    seen = observations(records, target["token"])
    if seen:
        detail = f"reached the origin with status {seen[0].get('status')}"
        if seen[0].get("error"):
            detail += f" ({seen[0]['error']})"
        checks.append(
            {
                "check": "exploit request was blocked at the target",
                "outcome": f"not satisfied, {detail}",
            }
        )
        return (
            "fail",
            "exploit request reached the origin; blocking assertion failed",
            checks,
        )
    record("exploit request was blocked at the target", True)
    if not (
        after.get("status") == controls["benign_status"]
        and len(observations(records, after.get("token"))) == 1
        and observations(records, after.get("token"))[0].get("status")
        == controls["benign_status"]
        and after.get("root_status") == controls["ordinary_status"]
        and len(observations(records, after.get("root_token"))) == 1
        and observations(records, after.get("root_token"))[0].get("status")
        == controls["ordinary_status"]
    ):
        record("benign controls after the blocked exploit stay healthy", False)
        return (
            "inconclusive",
            "benign controls after the blocked exploit did not corroborate origin reachability",
            checks,
        )
    record("benign controls after the blocked exploit stay healthy", True)
    extras_ok_after, _tokens = _extras_phase(pack, after, records, checks)
    if not extras_ok_after:
        return "inconclusive", "a data-driven extra case did not match its expected status", checks
    if target["status"] != block_status:
        record(
            f"target response matched the configured block status ({block_status})",
            False,
        )
        return "inconclusive", _block_status_reason(target["status"], block_status), checks
    record(f"target response matched the configured block status ({block_status})", True)
    return (
        "pass",
        "expected rejection with no correlated origin request and healthy controls",
        checks,
    )


# --- Passive version fingerprint (detection only) --------------------------
#
# Nothing below sends or builds an attack. The verdict comes only from the
# version a target announces about itself in ordinary response headers.

import re

_PHP_VERSION = re.compile(r"\bPHP/(\d+)\.(\d+)\.(\d+)", re.IGNORECASE)
_NODE_VERSION = re.compile(r"\bnode(?:\.js)?[/ ]v?(\d+)\.(\d+)\.(\d+)", re.IGNORECASE)
_DISTRO_BUILD = re.compile(
    r"\((debian|ubuntu|red hat|centos|rocky|almalinux|fedora|suse|alpine|amazon)",
    re.IGNORECASE,
)


def _tuple(text):
    return tuple(int(part) for part in text.split("."))


def extract_version(product, headers):
    """Return ((major, minor, patch), source_header) or (None, None).

    Only headers the target chose to send are read: ``x-powered-by`` and
    ``server`` for both products, plus ``x-node-version`` for Node.js.
    """
    pattern = _PHP_VERSION if product == "php" else _NODE_VERSION
    names = ["x-powered-by", "server"]
    if product == "node":
        names.append("x-node-version")
    for name in names:
        value = headers.get(name) or ""
        if name == "x-node-version":
            bare = re.fullmatch(r"v?(\d+)\.(\d+)\.(\d+)", value.strip())
            if bare:
                return tuple(int(g) for g in bare.groups()), name
        match = pattern.search(value)
        if match:
            return tuple(int(g) for g in match.groups()), name
    return None, None


def compare_version(fingerprint, version):
    """Compare a version with the published fixed releases.

    Returns (verdict, note). Verdicts are ``likely-affected``,
    ``not-affected`` and ``unknown``.
    """
    major, minor, _patch = version
    fixed = fingerprint["fixed"]
    shown = ".".join(str(p) for p in version)
    if fingerprint["product"] == "php":
        line = f"{major}.{minor}"
        if line in fixed:
            if version >= _tuple(fixed[line]):
                return "not-affected", f"PHP {shown} is at or above the fixed release {fixed[line]}"
            return "likely-affected", f"PHP {shown} is below the fixed release {fixed[line]}"
        newest = max(_tuple(v) for v in fixed.values())
        if (major, minor) > newest[:2]:
            return "not-affected", f"PHP {shown} is newer than every fixed release line"
        return (
            "unknown",
            f"PHP {shown} is on a release line with no fixed release listed here "
            "(an older end-of-life line); its affected range is not asserted",
        )
    # Node.js
    line = str(major)
    if line in fixed:
        if version >= _tuple(fixed[line]):
            return "not-affected", f"Node.js {shown} is at or above the fixed release {fixed[line]}"
        return "likely-affected", f"Node.js {shown} is below the fixed release {fixed[line]}"
    if major < fingerprint["unfixed_below_major"]:
        return (
            "likely-affected",
            f"Node.js {shown} is on an end-of-life line (25, 23, 20 and earlier) "
            "that has no fix",
        )
    return "not-affected", f"Node.js {shown} is newer than every fixed release line"


def classify_version_fingerprint(pack, observation):
    """Reach a verdict purely from version signals. Returns (verdict, reason, checks).

    ``observation`` is the result of ``cve_lab_transport.version_probe``.
    Limits stated plainly: a version header can be absent, spoofed or
    stripped, and distribution packages backport fixes without changing the
    version, so ``likely-affected`` is a prompt to check, not proof. For Node.js
    the usual outcome is ``unknown`` because it rarely announces its version.
    """
    fingerprint = pack["fingerprint"]
    product = fingerprint["product"]
    label = "PHP" if product == "php" else "Node.js"
    checks = []
    if observation.get("error") or "headers" not in observation:
        checks.append({"check": "target answered a plain GET /", "outcome": "not satisfied"})
        return "unknown", f"the target could not be reached: {observation.get('error', 'no response')}", checks
    checks.append({"check": "target answered a plain GET /", "outcome": "ok"})
    headers = observation["headers"]
    version, source = extract_version(product, headers)
    if version is None:
        hint = (
            " Node.js rarely announces its version to remote clients, so this is the usual result."
            if product == "node"
            else " The header may be hidden (expose_php=Off or ServerTokens Prod)."
        )
        checks.append({"check": f"{label} version announced in response headers", "outcome": "not found"})
        return "unknown", f"the target does not announce a {label} version.{hint} No confidence is implied.", checks
    shown = ".".join(str(p) for p in version)
    checks.append({"check": f"{label} version announced in response headers", "outcome": f"{shown} (from {source})"})
    verdict, note = compare_version(fingerprint, version)
    notes = [note]
    if product == "php":
        server = headers.get("server") or ""
        if re.search(r"apache", server, re.IGNORECASE):
            sapi = "Apache, so mod_php is possible (not confirmed)"
        elif server:
            sapi = "not Apache, so PHP is probably FPM or CGI rather than mod_php (not confirmed)"
        else:
            sapi = "server software not announced, SAPI cannot be inferred"
        checks.append({"check": "SAPI hint from the Server header", "outcome": sapi})
        if verdict == "likely-affected" and "apache" not in server.lower():
            notes.append("the advisory concerns mod_php, so exposure may be lower than the version suggests")
    if verdict == "likely-affected" and _DISTRO_BUILD.search(headers.get("server") or ""):
        notes.append(
            "this looks like a distribution build, which may have backported the fix without "
            "changing the version"
        )
    return verdict, "; ".join(notes), checks


CLASSIFIERS = {
    "decoder-crash": classify_decoder_crash,
    "middleware-bypass": _classify_middleware_bypass,
    "cgi-argument-injection": classify_php_cgi_argument_injection,
    "modphp-segfault": classify_modphp_segfault,
    "data-driven": classify_data_driven,
    # Detection only; called as (pack, observation) by the detect subcommand.
    "version-fingerprint": classify_version_fingerprint,
}


PHASES = (
    ("setup", "setup: the engine, the images, the network and the lab"),
    ("baseline", "baseline reproduction against the reference container"),
    ("target", "the target phase"),
)

# How each way a phase ended is said, as a report's lines write it.
SAID = {
    "setup": {"not finished": "did not finish", "finished": "finished"},
    "baseline": {
        "not run": "did not run",
        "ran": "ran, and did not reproduce",
        "reproduced": "reproduced",
    },
    "target": {
        "not requested": "not requested: no --target was given",
        "not run": "skipped",
        "ran": "started, and did not finish",
        "tested": "ran",
    },
}


def phase_lines(report):
    """What the run got to, a line for each phase, as a report that made no
    determination says under its reason. Nothing for a report written before
    phases were written down."""
    phases = report.get("phases")
    if not isinstance(phases, dict) or any(name not in phases for name, _ in PHASES):
        return []
    target = report.get("target")
    lines = ["Phases:"]
    for name, label in PHASES:
        said = SAID[name][phases[name]]
        if target:
            if said == "skipped":
                said = f"skipped, {target} was not contacted"
            elif name == "target" and said.startswith(("started", "ran")):
                said = f"{said} against {target}"
        lines.append(f"  - {label}: {said}")
    return lines


def stopped_where(phases, target):
    """The sentence the reason of a run that stopped early ends with: which
    phase did not finish, and whether the target was contacted."""
    if phases["baseline"] == "not run":
        return (
            "Setup did not finish, so the baseline was not run against the "
            "reference container"
            + (f", and {target} was not contacted." if target else ".")
        )
    if phases["baseline"] == "ran":
        return "The baseline did not reproduce on the reference container" + (
            f", so the target phase was skipped: {target} was not contacted."
            if target
            else "."
        )
    if phases["target"] == "ran":
        return (
            f"The target phase started against {target} and did not finish: "
            f"{target} was contacted, and what was sent to it is in "
            "sent_requests.jsonl."
        )
    return ""


def describe(report):
    """Render the human verdict line: exposed, not exposed, or undetermined,
    and for an undetermined one what the run got to."""
    verdict = report["verdict"]
    reason = report.get("reason", "")
    host = report.get("target") or "the direct lab application"
    cve = report.get("pack", {}).get("cve", "the CVE")
    if verdict == "pass":
        headline = (
            f"{host} is NOT exposed to {cve}: the signature request was rejected "
            "by your LB/WAAP"
        )
    elif verdict == "fail":
        headline = (
            f"{host} is EXPOSED to {cve}: attack traffic reached your origin past "
            "the LB/WAAP"
        )
    elif verdict == "baseline-confirmed":
        headline = (
            f"direct lab reproduction of {cve} confirmed; no LB/WAAP was tested, "
            "so no exposure determination was made"
        )
    else:
        headline = f"no exposure determination could be made for {host}"
    lines = [f"{verdict}: {headline}", f"Reason: {reason}"]
    if verdict == "inconclusive":
        lines.extend(phase_lines(report))
    checks = report.get("evidence_checks") or []
    if checks:
        lines.append("Details:")
        lines.extend(f"  - {check['check']}: {check['outcome']}" for check in checks)
    return "\n".join(lines)
