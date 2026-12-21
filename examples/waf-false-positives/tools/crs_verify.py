#!/usr/bin/env python3
"""Run the pack through a real OWASP CRS WAF and compare every case with the reference.

For comparison of an existing bench run, `mockforge bench --crs` supersedes this script.

    python3 tools/crs_verify.py --mockforge mockforge --start-crs                # CRS 3.3.5
    python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs 3.3.10
    python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs 4.31.0
    python3 tools/crs_verify.py --mockforge mockforge --start-crs --crs all --k6
    python3 tools/crs_verify.py --mockforge mockforge --target http://localhost:8080  # your own WAF
    python3 tools/crs_verify.py --mockforge mockforge --target https://203.0.113.10 --insecure

--start-crs starts, and afterwards removes, one container per requested CRS version
from the official owasp/modsecurity-crs image (paranoia level 1, inbound blocking
threshold 5, outbound 4, PUT/PATCH/DELETE allowed), with this pack's origin
(tools/origin.py) behind it. For 3.3.5 it also starts a second container with UTF-8
validation on, reached by IP address (the setup in #79): a UTF-8 hit (920250) and a
numeric Host header (920350) each score 3, so the pair reaches the threshold. CRS
4.28 and later validate UTF-8 by default.

A case is BLOCKED when the WAF answers anything other than the status the check
expects (200, or 206 for the Range checks). Controls (names containing "control")
must never be blocked.

One exception, for the response rules (file 24). A WAF judges a RESPONSE in phase
4, after nginx has already sent the status line and the headers, so against the
stock image a response-side block never reaches the client: the page arrives,
complete, with a 200, and nginx records the request as a 500 with "Access denied
with code 403 (phase 4)" and "header already sent" in its log. So for a stock
container the WAF's own decision, from that log line, is what is compared and
recorded (the reference says with "delivered": "intact" that the page still
arrived). The 3.3.5 image writes no audit entry for a response it denies, so
those entries carry the outbound score from the log line instead of rule IDs.

The proxy closes the connection after a denied response, and a request that
reuses that connection (keep-alive) then gets no answer without ever reaching
the WAF: the native executor reports it as "error sending request". The run
sends those again, each on a connection of its own.

Against your own WAF there is no such log to read: a page that comes back 200
there may still have been blocked in the WAF's log, so check it before calling
the case a pass.

In the chunked-requests file (22) every chunked body has a twin sent whole. A
chunked case that passes while its whole twin is blocked is reported as a
BYPASS: the WAF is not looking at chunked bodies.

tools/crs-reference.json holds what the stock CRS versions did for every case the
last time the pack changed: blocked or not, the status, and the rule IDs that
fired. --record rewrites it; commit the result. Without --record the run fails
when a case's outcome differs from the reference, so a change to a payload, to
CRS, or to the requests MockForge sends shows up here.

Against your own WAF (--target) nothing passes or fails: the run prints, per
file, which cases were blocked, and how that differs from stock CRS
(--baseline, default 3.3.5). A case that stock CRS blocks but yours passes is one
your rules do not see; one yours blocks but stock CRS passes is a false positive
your WAF adds. A WAF reached over HTTPS with a certificate that is self-signed or
issued for another name is accepted with --insecure, as `mockforge bench --insecure`
accepts it.

--timing replays each request of the large-payload file (23) a few times, one at
a time, with a plain HTTP client and prints the median time per case: how long
the WAF takes on a body, which is what a slow regular expression would show.
--pcre-limit lowers SecPcreMatchLimit of the stock containers (100000 as shipped). The run
then counts the requests denied because a regular expression ran out: ModSecurity counts
such a rule as matched and flags an internal error, which its own rule 200005 turns into a
403 ("ModSecurity internal error flagged: TX:MSC_PCRE_LIMITS_EXCEEDED") on the 4.31.0
image; on 3.3.5 the flag is raised after rule 200005 has run, and the request passes with
the rule in the audit log.

Needs Docker for --start-crs, k6 on PATH for --k6, and PyYAML.
"""

import argparse
import http.client
import json
import os
import re
import ssl
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from collections import Counter
from urllib.parse import urlsplit

import yaml

PACK = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
REFERENCE = os.path.join(PACK, "tools", "crs-reference.json")
COLUMNS = ("3.3.5", "3.3.5+utf8", "3.3.10", "4.31.0")

IMAGES = {
    "3.3.5": "owasp/modsecurity-crs:3.3.5-nginx-202402140602",
    "3.3.10": "owasp/modsecurity-crs:3.3.10-nginx-202612100312-lts",
    "4.31.0": "owasp/modsecurity-crs:4.31.0-nginx-202612090212",
}
# How each reference column was measured.
SETUPS = {
    "3.3.5": "stock image, defaults (UTF-8 validation off), reached as http://localhost:PORT",
    "3.3.5+utf8": "same image with VALIDATE_UTF8_ENCODING=1, reached by IP address (the setup in #79)",
    "3.3.10": "stock image, defaults (UTF-8 validation off), reached as http://localhost:PORT",
    "4.31.0": "stock image, defaults (UTF-8 validation on since 4.28), reached as http://localhost:PORT",
}
SETTINGS = ("paranoia level 1, inbound threshold 5, outbound 4, all methods allowed, "
            "default body, argument and PCRE limits, audit log on")
# How a regular expression that ran out of its limit shows in a ModSecurity error log. The rule
# it belongs to is counted as matched, and ModSecurity flags an internal error that its own
# rule 200005 acts on: "ModSecurity internal error flagged: TX:MSC_PCRE_LIMITS_EXCEEDED". The
# other alternatives are what other connectors write. Not "Parsing depth limit exceeded",
# which is the JSON and XML parser's own.
LIMIT_MESSAGES = re.compile(r"MSC_PCRE_LIMITS_EXCEEDED|regex error 'MATCH_LIMIT'|returned -1|"
                            r"[Mm]atch limit|MATCHLIMIT|RECURSIONLIMIT|PCRE[^\n]{0,80}(?:limit|error|fail)")
# The nginx connector's line for a response the WAF decided to block (phase 4), with the
# outbound anomaly score it reached.
RESPONSE_DENIAL = re.compile(r"Access denied with code (\d+) \(phase 4\).*?\(Value: `(\d+)' \).*?\[uri \"([^\"]*)\"\]")
# A sub-check the k6 executor reports for `expected_headers` / `expected_body_fields`.
SUB_CHECK = re.compile(r":(?:header|body):")


def start_origin():
    import origin  # tools/origin.py
    return origin.serve()


def start_crs(name, port, origin_port, version, utf8=False, pcre_limit=None):
    env = ["-e", f"PORT={port}", "-e", f"SSL_PORT={port + 1}",
           "-e", f"BACKEND=http://127.0.0.1:{origin_port}", "-e", "PARANOIA=1",
           "-e", "ANOMALY_INBOUND=5", "-e", "MODSEC_RULE_ENGINE=On",
           "-e", "ALLOWED_METHODS=GET HEAD POST OPTIONS PUT PATCH DELETE", "-e", "SERVER_NAME=localhost"]
    if utf8:
        env += ["-e", "VALIDATE_UTF8_ENCODING=1"]
    if pcre_limit:
        env += ["-e", f"MODSEC_PCRE_MATCH_LIMIT={pcre_limit}",
                "-e", f"MODSEC_PCRE_MATCH_LIMIT_RECURSION={pcre_limit}"]
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "--network", "host", *env, IMAGES[version]],
                   check=True, stdout=subprocess.DEVNULL)
    for _ in range(60):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/waf-fp/ready", timeout=2)
            return
        except urllib.error.HTTPError:
            return  # nginx answers; with a very low --pcre-limit even this probe is denied
        except (urllib.error.URLError, ConnectionError, OSError):
            time.sleep(1)
    raise SystemExit(f"{name} did not come up on port {port}")


def container_log(name):
    proc = subprocess.run(["docker", "logs", name], capture_output=True, text=True, errors="replace")
    return proc.stdout + "\n" + proc.stderr


def check_paths(check_file):
    """{check name: (request path, expected status)} of one check file."""
    return {c["name"]: (c.get("path") or "", c.get("expected_status", 200))
            for c in yaml.safe_load(open(check_file, encoding="utf-8")).get("custom_checks", [])}


def run_file(mockforge, path, target, use_k6, out, insecure=False):
    """{check name: {"blocked", "status", "path", "expected"}} for one check file. The k6
    executor reports each `expected_headers` assertion as a sub-check (`name:header:...`);
    those are folded into their check, as the native executor already has them."""
    cmd = [mockforge, "bench", "--conformance", "--conformance-custom", path, "--target", target,
           "--output", out, "--export-requests"]
    if use_k6:
        cmd.append("--use-k6")
    if insecure:
        cmd.append("--insecure")
    proc = subprocess.run(cmd, capture_output=True, text=True, errors="replace")
    report = os.path.join(out, "conformance-report.json")
    if not os.path.exists(report):
        raise SystemExit(f"{os.path.basename(path)}{' with k6' if use_k6 else ''}: no report "
                         f"(exit {proc.returncode})\n{proc.stdout[-1500:]}\n{proc.stderr[-1500:]}")
    checks = check_paths(path)
    results = {}
    for name, v in json.load(open(report, encoding="utf-8")).get("checks", {}).items():
        base = SUB_CHECK.split(name, maxsplit=1)[0]
        request_path, expected = checks.get(base, ("", 200))
        entry = results.setdefault(base, {"fails": 0, "status": None, "path": request_path, "expected": expected})
        entry["fails"] += v.get("fails", 0)
    export = os.path.join(out, "conformance-requests.json")
    if os.path.exists(export):
        try:
            for item in json.load(open(export, encoding="utf-8")):
                status = (item.get("response") or {}).get("status")
                if isinstance(status, int) and item["check"] in results:
                    results[item["check"]]["status"] = status
        except (OSError, ValueError, KeyError):
            pass
    return {name: {"blocked": e["fails"] > 0, "status": e["status"], "path": e["path"], "expected": e["expected"]}
            for name, e in results.items()}


def measure(mockforge, checks_dir, target, use_k6, out_root, only, insecure=False):
    """{(file stem, k6): {check: outcome}} for the check files of the pack."""
    results = {}
    for fname in sorted(os.listdir(checks_dir)):
        if not fname.endswith(".yaml") or (only and only not in fname):
            continue
        modes = [False, True] if (use_k6 and fname.endswith(".k6.yaml")) else [False]
        for k6 in modes:
            stem = fname[:-len(".yaml")]
            results[(stem, k6)] = run_file(mockforge, os.path.join(checks_dir, fname), target, k6,
                                           os.path.join(out_root, stem + ("-k6" if k6 else "")), insecure)
    return results


def audit_rows(name):
    """{unique_id: {"case", "status", "rules"}} from one container's audit log."""
    text = container_log(name)
    rows, decoder, pos = {}, json.JSONDecoder(), 0
    while True:
        start = text.find("{", pos)
        if start < 0:
            break
        try:
            obj, end = decoder.raw_decode(text, start)
        except ValueError:
            pos = start + 1
            continue
        pos = end
        tx = obj.get("transaction") or {}
        uid = tx.get("unique_id")
        if uid in rows or not tx.get("request"):
            continue
        case = next((v for k, v in (tx["request"].get("headers") or {}).items()
                     if k.lower() == "x-waf-fp-case"), None)
        if case is None:
            continue  # the readiness probe, or a request from somewhere else
        rules = Counter(str(m.get("details", {}).get("ruleId")) for m in tx.get("messages", [])
                        if str(m.get("details", {}).get("ruleId", "")).isdigit())
        rows[uid] = {"case": case, "status": (tx.get("response") or {}).get("http_code"),
                     "rules": dict(rules)}
    return rows


def rules_by_case(rows):
    """{case: {rule id: how often it fired}} (the highest count over a case's requests)."""
    out = {}
    for row in rows.values():
        entry = out.setdefault(row["case"], {})
        for rid, count in row["rules"].items():
            entry[rid] = max(entry.get(rid, 0), count)
    return {case: dict(sorted(rules.items())) for case, rules in out.items()}


def plain_requests(check_file):
    """[(case, method, target, headers, body)] of the checks of one file that a plain
    HTTP client can send exactly: no chunked framing, no raw_path, a header map."""
    base = os.path.dirname(check_file)
    out = []
    for c in yaml.safe_load(open(check_file, encoding="utf-8")).get("custom_checks", []):
        if c.get("chunked") is not None or c.get("raw_path") is not None or isinstance(c.get("headers"), list):
            continue
        if not c["path"].isascii():
            continue
        body = b""
        if c.get("body") is not None:
            body = c["body"].encode()
        elif c.get("body_file"):
            body = open(os.path.normpath(os.path.join(base, c["body_file"])), "rb").read()
        headers = [(k, str(v)) for k, v in (c.get("headers") or {}).items()]
        out.append((c["name"], c["method"], c["path"], headers, body))
    return out


def send_alone(target, method, path, headers, body, insecure=False):
    """(status, seconds) of one request sent on a connection of its own, closed afterwards;
    the status is None when no complete answer arrived."""
    u = urlsplit(target)
    if u.scheme == "https":
        context = ssl.create_default_context()
        if insecure:
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
        conn = http.client.HTTPSConnection(u.hostname, u.port or 443, timeout=60, context=context)
    else:
        conn = http.client.HTTPConnection(u.hostname, u.port or 80, timeout=60)
    started = time.perf_counter()
    try:
        conn.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
        if not any(k.lower() == "host" for k, _ in headers):
            conn.putheader("Host", u.hostname)
        for name, value in headers:
            conn.putheader(name, value)
        conn.putheader("Content-Length", str(len(body)))
        conn.putheader("Connection", "close")
        conn.endheaders(body)
        response = conn.getresponse()
        response.read()
        return response.status, time.perf_counter() - started
    except (OSError, http.client.HTTPException):
        return None, time.perf_counter() - started
    finally:
        conn.close()


def time_requests(target, requests, repeats, insecure=False):
    """{case: median milliseconds} over `repeats` replays of each request, one at a time."""
    out = {}
    for case, method, path, headers, body in requests:
        samples = []
        for _ in range(repeats):
            status, seconds = send_alone(target, method, path, headers, body, insecure)
            if status is not None:
                samples.append(seconds * 1000)
        if samples:
            out[case] = statistics.median(samples)
    return out


def resends(target, requests, cases, insecure=False):
    """{case: status}: the requests named in `cases`, each sent on a connection of its own."""
    return {case: status for case, method, path, headers, body in requests if case in cases
            for status in (send_alone(target, method, path, headers, body, insecure)[0],)}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--mockforge", default="mockforge")
    ap.add_argument("--target", help="a WAF in blocking mode, in front of tools/origin.py "
                    "(or any backend that answers 200)")
    ap.add_argument("--start-crs", action="store_true", help="start stock CRS containers and the pack's origin")
    ap.add_argument("--crs", default="3.3.5", help="with --start-crs: 3.3.5, 3.3.10, 4.31.0 or all (default 3.3.5)")
    ap.add_argument("--port", type=int, default=18490, help="first host port for --start-crs (2 per container)")
    ap.add_argument("--k6", action="store_true", help="also run the *.k6.yaml files with --use-k6")
    ap.add_argument("--pcre-limit", type=int, help="SecPcreMatchLimit (and its recursion limit) of the CRS containers")
    ap.add_argument("--timing", nargs="?", const="23-", metavar="FILES",
                    help="replay the requests of the files whose name contains this text (default 23-) "
                         "and print the median time per case")
    ap.add_argument("--timing-repeats", type=int, default=3)
    ap.add_argument("--files", help="only run the check files whose name contains this text")
    ap.add_argument("--record", nargs="?", const=REFERENCE,
                    help="write the measured outcomes to this file (default tools/crs-reference.json) "
                         "instead of comparing with it")
    ap.add_argument("--baseline", default="3.3.5", choices=list(IMAGES),
                    help="with --target: the stock CRS column to compare against (default 3.3.5)")
    ap.add_argument("--insecure", action="store_true",
                    help="with --target: accept the WAF's certificate whatever it says (self-signed, issued for "
                         "another name, an IP address), as mockforge bench --insecure does")
    ap.add_argument("-v", "--verbose", action="store_true", help="print every case with its status and rules")
    ap.add_argument("--pack", default=PACK)
    args = ap.parse_args()

    versions = list(IMAGES) if args.crs == "all" else [args.crs]
    if any(v not in IMAGES for v in versions):
        ap.error(f"--crs must be {', '.join(IMAGES)} or all")

    old = json.load(open(REFERENCE, encoding="utf-8"))["cases"] if os.path.exists(REFERENCE) else {}
    checks_dir = os.path.join(args.pack, "checks")

    containers, container_of, origin_server, targets = [], {}, None, {}
    measured, timings, limit_lines, resent, lost = {}, {}, {}, {}, {}
    try:
        if args.start_crs:
            origin_server, origin_port = start_origin()
            port = args.port
            for version in versions:
                for utf8 in (False, True):
                    if utf8 and version != "3.3.5":
                        continue
                    column = version + ("+utf8" if utf8 else "")
                    name = f"mf-crs-verify-{column.replace('+', '-')}-{os.getpid()}"
                    start_crs(name, port, origin_port, version, utf8=utf8, pcre_limit=args.pcre_limit)
                    containers.append((name, version, utf8))
                    container_of[column] = name
                    targets[(version, utf8)] = f"http://{'127.0.0.1' if utf8 else 'localhost'}:{port}"
                    port += 2
        elif args.target:
            targets[(args.baseline, False)] = args.target
        else:
            ap.error("give --target or --start-crs")

        with tempfile.TemporaryDirectory() as out_root:
            for (version, utf8), target in targets.items():
                column = version + ("+utf8" if utf8 else "")
                for key, value in measure(args.mockforge, checks_dir, target, args.k6,
                                          os.path.join(out_root, column), args.files, args.insecure).items():
                    measured[(key[0], key[1], column)] = value
                if args.timing:
                    for fname in sorted(os.listdir(checks_dir)):
                        if fname.endswith(".yaml") and args.timing in fname and not (args.files and args.files not in fname):
                            timings[(fname[:-len(".yaml")], column)] = time_requests(
                                target, plain_requests(os.path.join(checks_dir, fname)), args.timing_repeats,
                                args.insecure)
                if column not in container_of:
                    continue
                # The proxy closes the connection after denying a response, and a request that
                # reuses that connection gets no answer without reaching the WAF. Send those
                # again, each on a connection of its own.
                decided = {uri for _, _, uri in RESPONSE_DENIAL.findall(container_log(container_of[column]))}
                for (stem, k6, col), cases in sorted(measured.items()):
                    if col != column or not any(o["path"] in decided for o in cases.values()):
                        continue
                    again = {check for check, o in cases.items() if o["blocked"] and o["status"] is None}
                    if again:
                        lost[(stem, k6, column)] = sorted(again)
                        resent.setdefault((stem, column), {}).update(
                            resends(target, plain_requests(os.path.join(checks_dir, stem + ".yaml")), again,
                                    args.insecure))
        time.sleep(1)
        audits, limit_lines, denied = {}, {}, {}
        for name, version, utf8 in containers:
            column = version + ("+utf8" if utf8 else "")
            log = container_log(name)
            audits[column] = rules_by_case(audit_rows(name))
            # nginx's error log, one line per denied request (the audit log repeats the text in JSON).
            limit_lines[column] = [line[:200] for line in log.split("\n")
                                   if line and not line.startswith("{") and LIMIT_MESSAGES.search(line)]
            # The responses the WAF decided to block, with the outbound score each reached,
            # whether or not anything of the block reached the client.
            denied[column] = {uri: int(score) for _, score, uri in RESPONSE_DENIAL.findall(log)}
    finally:
        for name, _, _ in containers:
            subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if origin_server:
            origin_server.shutdown()

    # One entry per case: blocked, the status the WAF answered, the rule IDs that fired.
    # The reference holds the native executor's outcome; k6 is compared with it.
    # `recorded` starts as a copy of the reference and takes the measured entries. The copy is
    # per case: a case's columns are replaced one by one, and the reference the report compares
    # with must stay as it was read.
    rows, recorded, executor_gaps = [], {case: dict(rec) for case, rec in old.items()}, []
    for (stem, k6, column), cases in sorted(measured.items()):
        audit = audits.get(column, {})
        for check, outcome in cases.items():
            case = check.split(":", 1)[-1]
            status = resent.get((stem, column), {}).get(check, outcome["status"])
            blocked = outcome["blocked"]
            if check in resent.get((stem, column), {}):
                blocked = status != outcome["expected"]  # the answer it got on its own connection
            entry = {"blocked": blocked, "status": status, "rules": audit.get(case, {})}
            if outcome["path"] in denied.get(column, {}):
                # A response the WAF decided to block. nginx had sent the status line by
                # then, so what the client received says nothing about the decision.
                entry["blocked"] = True
                if entry["status"] == outcome["expected"]:
                    entry["delivered"] = "intact"
                if not entry["rules"]:
                    entry["outbound_score"] = denied[column][outcome["path"]]
            rows.append((stem, k6, column, case, entry))
            if k6:
                native = recorded.get(case, {}).get(column)
                if native and native["blocked"] != entry["blocked"]:
                    executor_gaps.append(f"{case} [{column}]: native answers {native['status']}, k6 answers {entry['status']}")
                continue
            recorded.setdefault(case, {})["file"] = stem
            recorded[case][column] = entry
    seen = {r[3] for r in rows}

    if args.record:
        if not args.files:  # a full run: cases that are no longer in the pack go
            recorded = {case: rec for case, rec in recorded.items() if case in seen}
        ordered = {}
        for case in sorted(recorded):
            ordered[case] = {"file": recorded[case]["file"]}
            for column in COLUMNS:
                if column in recorded[case]:
                    ordered[case][column] = recorded[case][column]
        with open(args.record, "w", encoding="utf-8", newline="\n") as f:
            json.dump({"images": IMAGES, "settings": SETTINGS, "setups": SETUPS, "cases": ordered}, f, indent=1)
            f.write("\n")
        print(f"recorded {len(ordered)} cases into {args.record}")

    # ------------------------------------------------------------------ report
    own_waf = bool(args.target) and not args.start_crs
    problems = []
    if executor_gaps:
        problems += ["the two executors disagree: " + line for line in executor_gaps]
    for stem in sorted({r[0] for r in rows}):
        for k6 in sorted({r[1] for r in rows}):
            for column in sorted({r[2] for r in rows}):
                sel = [r for r in rows if r[:3] == (stem, k6, column)]
                blocked = sum(1 for r in sel if r[4]["blocked"])
                tag = f"{stem}{' (k6)' if k6 else ''}"
                print(f"{tag:46s} [{column:10s}] cases={len(sel):3d} blocked={blocked:3d} passed={len(sel) - blocked:3d}")
                again = {c.split(":", 1)[-1] for c in lost.get((stem, k6, column), ())}
                for _, _, _, case, entry in sel:
                    if args.verbose:
                        if entry["rules"]:
                            how = ", ".join(entry["rules"])
                        elif "outbound_score" in entry:
                            how = f"outbound score {entry['outbound_score']}"
                        else:
                            how = "no rule"
                        extra = "  (WAF denied the response; the page still arrived, complete)" if entry.get("delivered") == "intact" else ""
                        if case in again:
                            extra += "  [got no answer on a reused connection; the status is from a send on its own connection]"
                        print(f"    {'BLOCKED' if entry['blocked'] else 'passed '} {entry['status']}   {case:46s} {how}{extra}")
                    elif not entry["blocked"] and "control" not in case:
                        print(f"    passes (not flagged): {case}")
                intact = sum(1 for r in sel if r[4].get("delivered") == "intact")
                if intact and not args.verbose:
                    print(f"    {intact} response(s) the WAF denied still arrived, complete, with the expected status: "
                          "the WAF's decision is counted, not the status")
                if again and not args.verbose:
                    print(f"    {len(again)} request(s) got no answer: sent on a connection the proxy had closed after "
                          "denying an earlier response. Sent again, each on a connection of its own")
                # Every chunked body has a twin sent whole: the two must be judged alike.
                flags = {r[3]: r[4]["blocked"] for r in sel}
                for case, was_blocked in sorted(flags.items()):
                    if case.startswith("chunked-") and "control" not in case:
                        twin = "whole-" + case.split("-")[1]
                        if flags.get(twin) is False and was_blocked:
                            print(f"    flagged only when chunked: {case} ({twin} passes)")
                        elif flags.get(twin) is True and not was_blocked:
                            print(f"    BYPASS: {case} passes while {twin} is blocked")
                for case, ms in sorted(timings.get((stem, column), {}).items(), key=lambda kv: -kv[1]):
                    if not k6:
                        print(f"    {ms:9.0f} ms  {case}")
                if args.record or own_waf:
                    continue
                for _, _, _, case, entry in sel:
                    ref = old.get(case, {}).get(column)
                    if ref is None:
                        problems.append(f"{tag} [{column}]: {case} has no reference entry (run with --record)")
                        continue
                    if entry["blocked"] != ref["blocked"]:
                        problems.append(f"{tag} [{column}]: {case} is {'blocked' if entry['blocked'] else 'not blocked'}, "
                                        f"the reference says {'blocked' if ref['blocked'] else 'not blocked'}")
                    # The +utf8 column is reached by IP address, which adds 3 points to
                    # every request; only the plain columns hold controls to "never blocked".
                    if "control" in case and entry["blocked"] and not column.endswith("+utf8"):
                        problems.append(f"{tag} [{column}]: control {case} was blocked "
                                        f"({entry['status']}, rules {entry['rules']})")

    if limit_lines:
        print("\nRegular expressions that ran out of the PCRE match limit (ModSecurity's rule 200005 denied the request)"
              f"{' with SecPcreMatchLimit ' + str(args.pcre_limit) if args.pcre_limit else ''}:")
        for column, lines in limit_lines.items():
            print(f"  {column}: {len(lines)}")
            for line in lines[:5]:
                print("    " + line)

    if own_waf:
        column = args.baseline
        print(f"\nDifference from stock CRS {column} ({SETUPS[column]}):")
        compared, softer, stricter = set(), [], []
        for stem, k6, col, case, entry in rows:
            if col != column or (case, k6) in compared:
                continue
            compared.add((case, k6))
            ref = old.get(case, {}).get(column)
            if not ref:
                continue
            if ref["blocked"] and not entry["blocked"] and "control" not in case:
                softer.append(f"{case}: stock CRS blocks it ({', '.join(ref['rules'])}), this WAF passes it")
            elif entry["blocked"] and not ref["blocked"]:
                stricter.append(f"{case}: stock CRS passes it, this WAF blocks it "
                                f"({entry['status']}, {', '.join(entry['rules']) or 'no rule id in the log'})")
        for line in stricter:
            print("  false positive here: " + line)
        for line in softer:
            print("  not flagged here:     " + line)
        if any(case.startswith("resp-") for _, _, _, case, _ in rows):
            print("  response rules: a 200 here does not prove the WAF passed the page. A WAF that judges "
                  "the response after the status line is gone lets the page arrive; check the WAF's "
                  "own log for the resp-* cases.")
        print(f"  {len(stricter)} false positive(s), {len(softer)} not flagged, {len(compared)} cases compared")

    if problems:
        print(f"\n{len(problems)} problem(s):")
        for p in problems:
            print("  " + p)
        sys.exit(1)
    if not args.record and not own_waf:
        print("\nOK: every case matches the reference and no control was blocked.")


if __name__ == "__main__":
    main()
