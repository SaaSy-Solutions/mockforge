#!/usr/bin/env python3
"""Run the pack through a real OWASP CRS WAF and check that every case is flagged.

A case is flagged when the WAF blocks it (any status other than the check's
expected 200). Controls (names containing "control") must NOT be blocked.

    python3 tools/crs_verify.py --mockforge mockforge --start-crs
    python3 tools/crs_verify.py --mockforge mockforge --target http://localhost:8080

--start-crs starts, and afterwards removes, two containers from the official
owasp/modsecurity-crs:3.3.5 image (paranoia level 1, blocking threshold 5,
PUT/PATCH/DELETE allowed) plus a local origin that answers 200 to anything:

  * the default WAF, which must block every case outside ENCODING_CASES;
  * the same WAF with UTF-8 validation on (tx.crs_validate_utf8_encoding=1),
    reached by IP address, which must block ENCODING_CASES as well. A UTF-8 hit
    (920250) scores 3 and a numeric Host header (920350) scores 3, so the
    pair reaches the threshold of 5. That is the setup in #79: CRS 3.3.5 with
    the target given as an IP address.

Without --start-crs, --target is checked for the non-encoding cases only
(add --utf8-target for the encoding ones).

Needs Docker for --start-crs, and k6 on PATH for --use-k6 (pass --k6).
Exits non-zero when a case is not flagged or a control is blocked.
"""

import argparse
import json
import os
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

PACK = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
IMAGE = "owasp/modsecurity-crs:3.3.5-nginx-202402140602"

# Cases whose only WAF-visible property is invalid UTF-8. CRS flags them only
# with UTF-8 validation on (off by default up to CRS 4.27; see the README).
ENCODING_CASES = {
    "custom:get-latin1-e9", "custom:get-latin1-key-and-value", "custom:get-overlong-slash",
    "custom:get-overlong-dot", "custom:get-surrogate", "custom:get-above-max",
    "custom:get-invalid-lead-ff", "custom:get-truncated",
    "custom:put-latin1-and-overlong", "custom:patch-latin1-and-overlong",
    "custom:delete-latin1-and-overlong", "custom:head-latin1-and-overlong",
    "custom:options-latin1-and-overlong",
    "custom:raw-latin1-byte", "custom:raw-overlong-slash", "custom:raw-latin1-key", "custom:raw-latin1-path",
}

# The cases reported as not flagged in #79 (mockforge 0.3.251, CRS 3.3.5).
REPORTED_UNFLAGGED = {
    "02": ["form-256-pairs"],
    "04": ["multipart-part-nested_json", "multipart-part-xml", "multipart-part-urlencoded",
           "multipart-part-multipart", "multipart-part-yaml", "multipart-part-graphql",
           "multipart-all-six-post", "multipart-all-six-put", "multipart-all-six-patch",
           "multipart-all-six-delete"],
    "08": ["two-content-type-lines-multipart"],
    "10": ["custom-ct-multipart-part-abc.xyz_xyz.abc", "custom-ct-multipart-part-foo_test.abc.xyz"],
    "12": ["get-many-keyword-params", "get-postgrest-select", "get-keyword-values", "get-keyword-keys"],
    "14": ["get-base64-json-param", "put-json-param", "patch-json-param", "delete-json-param",
           "head-json-param", "options-json-param"],
    "15": ["options-keyword-query", "head-keyword-query", "delete-keyword-query",
           "patch-keyword-query", "put-keyword-query"],
    "16": ["options-multipart", "options-form", "delete-multipart", "delete-form",
           "patch-multipart", "patch-form", "put-multipart", "put-form"],
    "17": ["many-json-keys", "charset-variants", "referer-with-keywords", "cookie-with-json",
           "math-and-logic-homework", "relative-links-in-markdown"],
    "18": ["dup-ct-multipart", "dup-ct-yaml", "dup-ct-xml-then-form"],
    "19": ["raw-latin1-path"],
}


class _Origin(socketserver.StreamRequestHandler):
    """200 to any request; reads and discards the body."""

    def handle(self):
        while True:
            line = self.rfile.readline()
            if not line:
                return
            hdrs = {}
            while True:
                h = self.rfile.readline()
                if h in (b"\r\n", b"\n", b""):
                    break
                k, _, v = h.partition(b":")
                hdrs[k.strip().lower()] = v.strip()
            n = int(hdrs.get(b"content-length", b"0") or 0)
            if n:
                self.rfile.read(n)
            elif hdrs.get(b"transfer-encoding", b"").lower() == b"chunked":
                while True:
                    size = int(self.rfile.readline().split(b";")[0], 16)
                    self.rfile.read(size + 2)
                    if size == 0:
                        break
            self.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")


def start_origin():
    srv = socketserver.ThreadingTCPServer(("127.0.0.1", 0), _Origin)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, srv.server_address[1]


def start_crs(name, port, origin_port, utf8):
    env = ["-e", f"PORT={port}", "-e", f"SSL_PORT={port + 1}", "-e", f"BACKEND=http://127.0.0.1:{origin_port}",
           "-e", "PARANOIA=1", "-e", "ANOMALY_INBOUND=5", "-e", "MODSEC_RULE_ENGINE=On",
           "-e", "ALLOWED_METHODS=GET HEAD POST OPTIONS PUT PATCH DELETE", "-e", "SERVER_NAME=localhost"]
    if utf8:
        env += ["-e", "VALIDATE_UTF8_ENCODING=1"]
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "--network", "host", *env, IMAGE],
                   check=True, stdout=subprocess.DEVNULL)
    for _ in range(60):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/waf-fp/ready", timeout=2)
            return
        except (urllib.error.URLError, ConnectionError, OSError):
            time.sleep(1)
    raise SystemExit(f"{name} did not come up on port {port}")


def run_file(mockforge, path, target, use_k6, out_root):
    stem = os.path.basename(path).rsplit(".", 2)[0] + ("-k6" if use_k6 else "")
    out = os.path.join(out_root, stem)
    cmd = [mockforge, "bench", "--conformance", "--conformance-custom", path, "--target", target, "--output", out]
    if use_k6:
        cmd.append("--use-k6")
    proc = subprocess.run(cmd, capture_output=True, text=True, errors="replace")
    report = os.path.join(out, "conformance-report.json")
    if not os.path.exists(report):
        raise SystemExit(f"{stem}: no report (exit {proc.returncode})\n{proc.stdout[-2000:]}\n{proc.stderr[-2000:]}")
    checks = json.load(open(report)).get("checks", {})
    # blocked = the check did not get its expected 200
    return stem, {name: v.get("fails", 0) > 0 for name, v in checks.items()}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--mockforge", default="mockforge")
    ap.add_argument("--target", help="a CRS WAF in blocking mode, in front of an origin that answers 200")
    ap.add_argument("--utf8-target", help="the same WAF with UTF-8 validation on, reached by IP address")
    ap.add_argument("--start-crs", action="store_true", help="start CRS 3.3.5 containers and an origin")
    ap.add_argument("--port", type=int, default=18490, help="first host port for --start-crs (uses 4)")
    ap.add_argument("--k6", action="store_true", help="also run the *.k6.yaml files with --use-k6")
    ap.add_argument("--pack", default=PACK)
    args = ap.parse_args()

    names = []
    if args.start_crs:
        _, origin_port = start_origin()
        names = [f"mf-crs-verify-{os.getpid()}", f"mf-crs-verify-utf8-{os.getpid()}"]
        start_crs(names[0], args.port, origin_port, utf8=False)
        start_crs(names[1], args.port + 2, origin_port, utf8=True)
        args.target = f"http://localhost:{args.port}"
        args.utf8_target = f"http://127.0.0.1:{args.port + 2}"
    if not args.target:
        ap.error("give --target or --start-crs")

    problems, flagged_total, cases_total = [], 0, 0
    try:
        with tempfile.TemporaryDirectory() as out_root:
            checks_dir = os.path.join(args.pack, "checks")
            for fname in sorted(os.listdir(checks_dir)):
                path = os.path.join(checks_dir, fname)
                modes = [False, True] if (args.k6 and fname.endswith(".k6.yaml")) else [False]
                for use_k6 in modes:
                    stem, blocked = run_file(args.mockforge, path, args.target, use_k6, out_root)
                    utf8_blocked = {}
                    if args.utf8_target and any(n in ENCODING_CASES for n in blocked):
                        _, utf8_blocked = run_file(args.mockforge, path, args.utf8_target, use_k6, out_root + "/utf8")
                    missed = []
                    for name, was_blocked in blocked.items():
                        if "control" in name:
                            if was_blocked:
                                problems.append(f"{stem}: control {name} was blocked")
                            continue
                        cases_total += 1
                        if name in ENCODING_CASES:
                            if not args.utf8_target:
                                cases_total -= 1
                                continue
                            was_blocked = utf8_blocked.get(name, False)
                        if was_blocked:
                            flagged_total += 1
                        else:
                            missed.append(name)
                    n = len([k for k in blocked if "control" not in k])
                    print(f"{stem:40s} cases={n:3d} flagged={n - len(missed):3d} not_flagged={len(missed)}")
                    for name in missed:
                        problems.append(f"{stem}: {name} was not flagged")
                    for name in REPORTED_UNFLAGGED.get(fname[:2], []):
                        if f"custom:{name}" not in blocked:
                            problems.append(f"{stem}: reported case {name} is missing from the file")
    finally:
        for name in names:
            subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    print(f"\nflagged {flagged_total} of {cases_total} cases")
    if problems:
        print(f"{len(problems)} problem(s):")
        for p in problems:
            print("  " + p)
        sys.exit(1)
    print("OK: every case was flagged and no control was blocked.")


if __name__ == "__main__":
    main()
