# Bench capacity sizing

Size a k6 client from the time each iteration takes, then measure memory on
your workload. Spec size and target count alone do not predict how many VUs
you need or how much RAM k6 will use.

## VUs and `--rps`

Starting with the release that ships issue #1948, `--rps` means requests per
second. k6's `constant-arrival-rate` executor schedules iterations per second,
so MockForge converts the requested request rate to an iteration rate using
the number of operations in each iteration. Operations run sequentially.

Estimate the VUs needed as:

```text
VU estimate = target requests/second × operations/iteration × latency/operation
```

Use measured average latency for the target. Add 1.5 to 2 times the estimate
as headroom for latency variation and client-side work. This is a starting
point, not a guarantee: watch k6's dropped iterations and `Insufficient VUs`
warnings during the run.

The pre-flight check probes the target with up to 3 requests and uses average
successful-request latency. Its calculation is `ceil(rps × operations ×
latency_seconds) + 1`, with latency floored at 1 ms and operation count floored
at 1. If the probe fails, it assumes 100 ms latency and estimates
`ceil(rps × operations / 10)` VUs. When configured VUs are below the estimate,
it warns; recommendations above 1,000 VUs instead warn that the workload is
very large and suggest filtering operations or running without `--rps`. If a
probe succeeds and configured VUs are sufficient, it reports that in
pre-flight.

## Memory

Do not budget a fixed 50 MB per VU. k6 VU memory varies with script size,
response sizes, and workload, so measure resident memory with your generated
script and representative responses. Large responses or scripts can use
substantially more memory.
Use `--discard-response-bodies` for load runs that do not need response
bodies; it reduces buffering but does not replace measuring.

## Worked example

For one target, a 17 KB spec that generates 19 operations, 7 ms measured
latency per operation, and a target of 12,000 requests/second:

```text
12,000 requests/s × 19 operations/iteration × 0.007 s/operation
  = 1,596 VUs estimated
  = about 2,394 to 3,192 VUs with 1.5 to 2× headroom
```

This is the pre-flight model's iteration-rate interpretation: each iteration
completes all 19 operations, so request rate is iteration rate multiplied by
19. The estimate is about driving the requested load, not a prediction of
target capacity. Measure RAM on the client with the actual script and response
sizes; 160 VUs on an 8 GB client achieving about 21.8k requests/s at 7 ms
latency is a useful workload measurement, not a universal per-VU memory rule.
