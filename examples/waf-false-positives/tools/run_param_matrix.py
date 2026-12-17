#!/usr/bin/env python3
"""Stream bounded clean/attack parameter-matrix requests to a WAF."""
import argparse
import concurrent.futures
import json
import ssl
import urllib.error
import urllib.parse
import urllib.request

# Pack-confirmed benign values, selected to exercise distinct CRS rule groups.
ATTACK_VALUES = (
    "Union Station: select a seat from the map",  # 942 SQLi
    "<%= user.name.toUpperCase() %>",  # 934 template
    "https://example.invalid/search?q=ordinary+words",  # 931 protocol
    "../../public/images/logo.png",  # 930 traversal
    "normal user's profile and settings",  # 942 quote handling
)


def requests(uri_start, uri_end, param_start, param_end, phase, location):
    """Yield request descriptions lazily; all ranges are inclusive."""
    for uri_number in range(uri_start, uri_end + 1):
        # One request per URI; each contains the selected parameter range.
        pairs = [
            (
                f"p{n}",
                "ordinary account status"
                if phase == "clean"
                else ATTACK_VALUES[(uri_number - uri_start + n - param_start) % len(ATTACK_VALUES)],
            )
            for n in range(param_start, param_end + 1)
        ]
        encoded = urllib.parse.urlencode(pairs)
        query = encoded if location in ("query", "both") else ""
        body = encoded.encode() if location in ("body", "both") else None
        url = f"/waf-fp/uri{uri_number}" + (f"?{query}" if query else "")
        yield uri_number, url, body


def send(target, item, phase, location, timeout, context):
    uri_number, path, body = item
    request = urllib.request.Request(target.rstrip("/") + path, data=body, method="POST")
    request.add_header("Content-Type", "application/x-www-form-urlencoded")
    request.add_header("X-Waf-Fp-Case", f"param-matrix-{phase}-{uri_number}")
    try:
        with urllib.request.urlopen(request, timeout=timeout, context=context) as response:
            return {"uri": uri_number, "phase": phase, "location": location, "status": response.status, "error": None}
    except urllib.error.HTTPError as error:
        return {"uri": uri_number, "phase": phase, "location": location, "status": error.code, "error": str(error)}
    except Exception as error:  # Network/TLS/timeouts are results, not a reason to stop.
        return {"uri": uri_number, "phase": phase, "location": location, "status": None, "error": str(error)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument("--phase", required=True, choices=("clean", "attack"))
    parser.add_argument("--uri-start", type=int, required=True)
    parser.add_argument("--uri-end", type=int, required=True)
    parser.add_argument("--param-start", type=int, default=1)
    parser.add_argument("--param-end", type=int, default=1)
    parser.add_argument("--param-location", choices=("query", "body", "both"), default="query")
    parser.add_argument("--insecure", action="store_true", help="Skip TLS verification for test environments")
    parser.add_argument("--concurrency", type=int, default=8)
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--output", default="param-matrix.jsonl")
    args = parser.parse_args()
    if min(args.uri_start, args.param_start) < 0 or args.uri_end < args.uri_start or args.param_end < args.param_start:
        parser.error("ranges must be non-negative and ordered")
    if args.concurrency < 1 or args.timeout <= 0:
        parser.error("concurrency and timeout must be positive")
    context = ssl._create_unverified_context() if args.insecure else ssl.create_default_context()
    work = requests(args.uri_start, args.uri_end, args.param_start, args.param_end, args.phase, args.param_location)
    passed = failed = errors = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as pool, open(args.output, "w", encoding="utf-8") as out:
        pending = set()
        for item in work:
            pending.add(pool.submit(send, args.target, item, args.phase, args.param_location, args.timeout, context))
            if len(pending) >= args.concurrency:
                done, pending = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
                for future in done:
                    result = future.result(); out.write(json.dumps(result) + "\n"); out.flush()
                    errors += result["error"] is not None; passed += result["status"] is not None and result["status"] < 400; failed += result["status"] is not None and result["status"] >= 400
        for future in concurrent.futures.as_completed(pending):
            result = future.result(); out.write(json.dumps(result) + "\n")
            errors += result["error"] is not None; passed += result["status"] is not None and result["status"] < 400; failed += result["status"] is not None and result["status"] >= 400
    print(f"phase={args.phase} location={args.param_location} passed={passed} blocked={failed} errors={errors}")


if __name__ == "__main__":
    main()
