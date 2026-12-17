#!/usr/bin/env python3
"""Stream a clean or keyword-bearing URI and parameter matrix to a WAF.

Each URI is sent before the next is built, so memory use depends on one URI's
parameters rather than the total range. Run clean and attack as separate passes
with the same ranges to compare outcomes.
"""

import argparse
import urllib.error
import urllib.parse
import urllib.request


def params(start, end, value):
    """Yield parameter pairs with an inclusive numeric range."""
    for number in range(start, end + 1):
        yield f"p{number}", value


def build_request(target, uri_number, param_start, param_end, phase):
    value = "order status active" if phase == "clean" else "Union Station: select a seat from the map"
    pairs = list(params(param_start, param_end, value))
    query = urllib.parse.urlencode(pairs)
    body = query.encode("ascii")
    url = f"{target.rstrip('/')}/waf-fp/uri{uri_number}?{query}"
    request = urllib.request.Request(url, data=body, method="POST")
    request.add_header("Content-Type", "application/x-www-form-urlencoded")
    request.add_header("X-Waf-Fp-Case", f"param-matrix-{phase}-{uri_number}")
    return request


def run(target, uri_start, uri_end, param_start, param_end, phase, opener=urllib.request.urlopen):
    """Send each URI sequentially and yield (URI number, status)."""
    for uri_number in range(uri_start, uri_end + 1):
        request = build_request(target, uri_number, param_start, param_end, phase)
        try:
            with opener(request, timeout=60) as response:
                status = response.status
        except urllib.error.HTTPError as error:
            status = error.code
        yield uri_number, status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, help="WAF base URL, for example https://waf.example.com")
    parser.add_argument("--phase", choices=("clean", "attack"), required=True)
    parser.add_argument("--uri-start", type=int, required=True)
    parser.add_argument("--uri-end", type=int, required=True)
    parser.add_argument("--param-start", type=int, default=1)
    parser.add_argument("--param-end", type=int, default=1)
    args = parser.parse_args()
    if args.uri_start < 0 or args.uri_end < args.uri_start:
        parser.error("URI range must be non-negative and ordered")
    if args.param_start < 0 or args.param_end < args.param_start:
        parser.error("parameter range must be non-negative and ordered")
    passed = blocked = 0
    for uri_number, status in run(args.target, args.uri_start, args.uri_end,
                                  args.param_start, args.param_end, args.phase):
        print(f"/waf-fp/uri{uri_number} {status}", flush=True)
        if status < 400:
            passed += 1
        else:
            blocked += 1
    print(f"phase={args.phase} passed={passed} blocked={blocked}")


if __name__ == "__main__":
    main()
