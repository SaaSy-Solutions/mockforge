# Bench capacity sizing

Size a k6 client from the time each iteration takes, then measure memory on
your workload. Spec size and target count alone do not predict how many VUs
you need or how much RAM k6 will use.

## VUs, `--rps` and `--iterations-per-sec`

Starting with the release that ships issue #1948, `--rps` (alias
`--requests-per-sec`) means HTTP requests per second. k6's
`constant-arrival-rate` executor schedules iterations, and each iteration sends
every operation in the spec one after another, so MockForge sets
`rate: <rps>` with `timeUnit: '<operations>s'`. That holds the request rate
exactly, whatever the operation count.

To set the iteration rate instead, pass `--iterations-per-sec N` (alias
`--ips`, #1986). MockForge sets `rate: N` with `timeUnit: '1s'`, so k6 starts N
iterations per second and sends N × operations requests per second. The two
flags are mutually exclusive, and the pre-flight summary prints both rates for
either one.

Each VU has one request in flight at a time, so:

```text
VUs needed ≈ requests/second × latency_seconds
```

The operation count does not change this: more operations per iteration means
fewer iterations per second, not more VUs. Use measured average latency for the
target and add 1.5 to 2 times headroom for latency spikes and client-side work.
Watch k6's dropped iterations and `Insufficient VUs` warnings during the run.

The pre-flight check probes the target with up to 3 requests and uses the
average successful latency. It computes iterations/s as `ceil(rps /
operations)` (or takes `--iterations-per-sec` as given), then `ceil(iterations/s × operations × latency_seconds) + 1` VUs,
with latency floored at 1 ms. If the probe fails it assumes 100 ms. It warns
when `--vus` is below that, suggests filtering operations when the estimate is
above 1,000 VUs, and confirms when `--vus` is enough.

## Memory

Do not budget a fixed 50 MB per VU. k6 VU memory varies with script size,
response sizes, and workload, so measure resident memory with your generated
script and representative responses. Large responses or scripts can use
substantially more memory.
Use `--discard-response-bodies` for load runs that do not need response
bodies; it reduces buffering but does not replace measuring.

## Worked example

One target, a 17 KB spec with 19 operations, 7 ms measured latency, and a
target of 12,000 requests/second:

```text
12,000 requests/s × 0.007 s = 84 VUs busy on average
with 1.5 to 2× headroom     = about 130 to 170 VUs
k6 runs 12,000 / 19 ≈ 632 iterations/s to send those requests
```

The same load as an iteration rate is `--iterations-per-sec 632`, which sends
632 × 19 = 12,008 requests/s and needs the same VUs.

That matches a measured run of 160 VUs on an 8 GB client sustaining about
21,800 requests/s at 7 ms (21,800 × 0.007 ≈ 153 VUs busy). Measure client RAM
with your real script and response sizes rather than using a per-VU constant.

## Tooling requirements

`mockforge bench --use-k6` depends on `constant-arrival-rate` executor
semantics and JSON-summary keys that stabilised in k6 1.x (it failed on
k6 v0.49.0, #79).

| Tool | Minimum | Notes |
|------|---------|-------|
| k6 | **>= 1.0.0** | required for `--use-k6`; recommended: latest stable |
| Rust | **>= 1.96.0** | MSRV for source builds and `cargo install mockforge-cli`; upgrade older toolchains first |
| C/C++ compiler | cc + C++17 | aws-lc-rs and the vendored OpenSSL build (`apt install build-essential cmake`) |
| protoc | not needed | bundled via `protoc-bin-vendored` since round 32 (#828) |
| Build RAM | ~4 GB minimum | smaller VMs: `RUSTFLAGS="-C codegen-units=16" CARGO_BUILD_JOBS=1` or add swap |

`mockforge bench --use-k6` parses `k6 version` before launching and warns
when it detects a version below 1.0.0.
