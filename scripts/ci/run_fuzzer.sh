#!/usr/bin/env bash
# Build one fuzz target, run it for a while, and fail unless it really ran (#1633).
#
# usage: run_fuzzer.sh <target> <seconds> [<build limit in seconds>]
#   Run from the crate that holds the fuzz targets.
#
# The build is not paid for out of the fuzzing's duration. Before, one timeout
# wrapped the build and the run together, and its expiry counted as success, so
# a compile that outlived the duration was killed part-way and the step was
# green with nothing fuzzed. Now the build has a limit of its own, which fails
# when it is reached; the fuzzing alone is bounded by the duration; and the
# step fails unless libFuzzer said INITED, which it says once it has started,
# and then stopped by itself when its time was up. A crash it found is left in
# fuzz/artifacts for the workflow to collect.
set -euo pipefail

target="${1:?a fuzz target}"
duration="${2:?seconds of fuzzing}"
build_limit="${3:-1500}"
# Seconds a run may take to stop after its time is up. libFuzzer stops within
# moments of -max_total_time, so a run still going this much later is stuck.
grace="${FUZZ_RUN_GRACE:-60}"

for number in "$duration" "$build_limit" "$grace"; do
  if ! [[ "$number" =~ ^[1-9][0-9]*$ ]]; then
    echo "::error::seconds must be a whole number greater than zero, not '$number'"
    exit 2
  fi
done

build_status=0
timeout "$build_limit" cargo +nightly fuzz build "$target" || build_status=$?
case "$build_status" in
  0) ;;
  124) echo "::error::$target was not built within $build_limit seconds"; exit "$build_status" ;;
  *) echo "::error::$target did not build (exit $build_status)"; exit "$build_status" ;;
esac

log="$(mktemp)"
trap 'rm -f "$log"' EXIT
status=0
timeout -k "$grace" "$((duration + grace))" cargo +nightly fuzz run "$target" -- -max_total_time="$duration" > "$log" 2>&1 || status=$?
cat "$log"
if ! grep -Eq '^#[0-9]+[[:space:]]+INITED' "$log"; then
  echo "::error::$target did not start fuzzing: no INITED line in libFuzzer's output"
  exit 1
fi
if [ "$status" != 0 ]; then
  echo "::error::$target started fuzzing but ended with exit $status instead of stopping when its time was up: libFuzzer found something, or the run was still going $grace seconds after its time"
  exit 1
fi
echo "$target fuzzed for up to $duration seconds"
