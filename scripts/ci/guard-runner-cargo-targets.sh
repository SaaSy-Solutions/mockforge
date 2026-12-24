#!/usr/bin/env bash
# Reclaim disk from oversized runner-persistent cargo target namespaces.
# Without a cap these grow without bound (one runner reached 86G and filled
# its disk to 99% within 3 hours, killing every product's CI on that host;
# saas-platform#14178). runner-cargo-target.sh only ever selects a target
# dir and never deletes; this guard is the separate, explicitly authorized
# reclamation operation. Run it at job start, in the same workflow step and
# immediately before the selector.
# A runner executes one job at a time and the target namespace is private
# to that runner (keyed by RUNNER_NAME on the /tmp fallback; per-runner bind
# storage plus an owner marker on the managed root, see
# runner-target-namespace.sh), so at job start no concurrent job holds these
# directories; reclaiming the whole namespace is safe.
set -euo pipefail
# shellcheck source=scripts/ci/runner-target-namespace.sh
. "$(dirname -- "${BASH_SOURCE[0]}")/runner-target-namespace.sh"

valid_name() {
  case "$1" in
    '' | . | .. | *[!A-Za-z0-9._-]*) return 1 ;;
  esac
}

runner="${RUNNER_NAME:-}"
if ! valid_name "$runner"; then
  echo "::error::RUNNER_NAME is missing or has unexpected characters" >&2
  exit 2
fi

# ${param-default} (no colon): an empty value is a set-but-invalid setting,
# not the default; only a fully unset variable falls back.
max_gb="${MOCKFORGE_RUNNER_TARGET_MAX_GB-25}"
case "$max_gb" in
  '' | *[!0-9]*) echo "::error::MOCKFORGE_RUNNER_TARGET_MAX_GB must be a non-negative integer" >&2; exit 2 ;;
esac
# Disk-pressure limits: the size cap alone lets every runner on a shared host
# keep up to the cap, so the filesystem can run out while each runner is
# under it (saasy-ci-fsn-01, 2026-12-24: ENOSPC at 19G and 17G namespaces, all
# under the cap). Above MOCKFORGE_RUNNER_MAX_USED_PCT (default 88) percent
# used, or below MOCKFORGE_RUNNER_MIN_FREE_GB (default 20) free, this runner
# reclaims its own namespace even under the cap: a cold build instead of a
# failed one. The floor sits above check_rust_cache.py's 10 GiB headroom gate.
min_free_gb="${MOCKFORGE_RUNNER_MIN_FREE_GB-20}"
case "$min_free_gb" in
  '' | *[!0-9]*) echo "::error::MOCKFORGE_RUNNER_MIN_FREE_GB must be a non-negative integer" >&2; exit 2 ;;
esac
max_used_pct="${MOCKFORGE_RUNNER_MAX_USED_PCT-88}"
case "$max_used_pct" in
  '' | *[!0-9]*) echo "::error::MOCKFORGE_RUNNER_MAX_USED_PCT must be an integer from 0 to 100" >&2; exit 2 ;;
esac
if [ "$max_used_pct" -gt 100 ]; then
  echo "::error::MOCKFORGE_RUNNER_MAX_USED_PCT must be an integer from 0 to 100" >&2
  exit 2
fi
max_kb=$((max_gb * 1024 * 1024))
min_free_kb=$((min_free_gb * 1024 * 1024))

# Remove immediate children only, enumerated explicitly: never a glob in
# rm, never the namespace itself, never its parent or the filesystem root.
# Anything whose basename is not a valid class name, or that is not a plain
# directory, is skipped with a warning; the owner marker is kept silently.
remove_class_dirs() { # <namespace>
  local ns="$1" child name
  while IFS= read -r -d '' child; do
    name="${child##*/}"
    [ "$name" = "$RUNNER_TARGET_OWNER_MARKER" ] && continue
    if ! valid_name "$name"; then
      echo "::warning::skipping $child: basename is not a valid class name" >&2
      continue
    fi
    if [ -L "$child" ] || [ ! -d "$child" ]; then
      echo "::warning::skipping $child: not a plain directory" >&2
      continue
    fi
    rm -rf -- "${child:?}" || echo "::warning::failed to remove $child" >&2
  done < <(find "$ns" -mindepth 1 -maxdepth 1 -print0)
}

resolve_runner_target_namespace "$runner" 0
root="$RUNNER_TARGET_ROOT"
runner_dir="$RUNNER_TARGET_NS"

# On the managed root this runner no longer builds in its /tmp namespace, so
# whatever an earlier job left there is dead weight on the host disk.
legacy="$RUNNER_TARGET_LEGACY_NS"
if [ -n "$legacy" ] && { [ -e "$legacy" ] || [ -L "$legacy" ]; }; then
  legacy_root="${legacy%/*}"
  if [ -L "$legacy_root" ] || [ -L "$legacy" ] || [ ! -d "$legacy" ]; then
    echo "::warning::$legacy or its parent is not a plain directory; not reclaiming it" >&2
  else
    echo "Reclaiming the unused per-runner target namespace $legacy (this runner uses $runner_dir)."
    remove_class_dirs "$legacy"
  fi
fi

# Fresh runner (or first job after a boot): nothing to reclaim.
if [ ! -e "$runner_dir" ] && [ ! -L "$runner_dir" ]; then
  exit 0
fi
# A symlinked root or namespace would redirect the delete into another
# directory tree; refuse rather than remove anything.
if [ -L "$root" ] || { [ -e "$root" ] && [ ! -d "$root" ]; }; then
  echo "::error::$root is a symlink or not a plain directory; refusing to reclaim" >&2
  exit 1
fi
if [ -L "$runner_dir" ] || [ ! -d "$runner_dir" ]; then
  echo "::error::$runner_dir is a symlink or not a plain directory; refusing to reclaim" >&2
  exit 1
fi
# Never reclaim a managed namespace this runner has not claimed: without the
# marker there is no evidence the storage is private to this runner.
if [ "$RUNNER_TARGET_CLAIMED" != 1 ]; then
  echo "::warning::$runner_dir has no owner marker for $runner; not reclaiming it" >&2
  exit 0
fi

# Measurement problems must never fail the job; only the unsafe-path
# refusals above exit non-zero.
if ! size_kb=$(du -sk -- "$runner_dir" | awk '{print $1}'); then
  echo "::warning::could not measure $runner_dir; skipping reclamation" >&2
  exit 0
fi
# MOCKFORGE_RUNNER_FREE_KB_OVERRIDE and MOCKFORGE_RUNNER_USED_PCT_OVERRIDE
# exist for tests only. A failed df means unknown pressure, which never
# triggers reclamation.
df_line=$(df -Pk -- "$root" 2>/dev/null | awk 'NR == 2 {print $3, $4}') || df_line=""
read -r df_used_kb df_free_kb <<<"$df_line" || true
free_kb="${MOCKFORGE_RUNNER_FREE_KB_OVERRIDE:-${df_free_kb:-}}"
case "$free_kb" in
  '' | *[!0-9]*)
    echo "::warning::could not measure free space under $root; ignoring the free-space floor" >&2
    free_kb=""
    ;;
esac
used_pct="${MOCKFORGE_RUNNER_USED_PCT_OVERRIDE:-}"
if [ -z "$used_pct" ]; then
  case "${df_used_kb:-}:${df_free_kb:-}" in
    *[!0-9:]* | :* | *:) used_pct="" ;;
    *)
      # Rounded up, as df's Use% column is.
      total_kb=$((df_used_kb + df_free_kb))
      if [ "$total_kb" -gt 0 ]; then
        used_pct=$(((df_used_kb * 100 + total_kb - 1) / total_kb))
      fi
      ;;
  esac
fi
case "$used_pct" in
  '' | *[!0-9]*)
    echo "::warning::could not measure filesystem usage under $root; ignoring the usage limit" >&2
    used_pct=""
    ;;
esac

echo "Runner target namespace $runner_dir size before guard: ${size_kb} KiB (cap: ${max_gb} GiB); filesystem free: ${free_kb:-unknown} KiB (floor: ${min_free_gb} GiB), used: ${used_pct:-unknown}% (limit: ${max_used_pct}%)"
if [ "$size_kb" -gt "$max_kb" ]; then
  echo "Reclaiming: namespace is over the ${max_gb} GiB cap."
elif [ -n "$used_pct" ] && [ "$used_pct" -gt "$max_used_pct" ]; then
  echo "Reclaiming: filesystem is ${used_pct}% used, above the ${max_used_pct}% limit."
elif [ -n "$free_kb" ] && [ "$free_kb" -lt "$min_free_kb" ]; then
  echo "Reclaiming: only ${free_kb} KiB free, below the ${min_free_gb} GiB floor."
else
  echo "Runner target namespace is under cap and the disk is under its limits; keeping it."
  exit 0
fi

remove_class_dirs "$runner_dir"

if ! after_kb=$(du -sk -- "$runner_dir" | awk '{print $1}'); then
  echo "::warning::could not re-measure $runner_dir after reclamation" >&2
else
  echo "Runner target namespace size after guard: ${after_kb} KiB"
fi
