# shellcheck shell=bash
# shellcheck disable=SC2034  # RUNNER_TARGET_* are outputs read by the sourcing script.
# Sourced, not executed. Decides which directory holds this runner's cargo
# target dirs, so runner-cargo-target.sh (selects), guard-runner-cargo-targets.sh
# (reclaims) and trim-runner-cargo-target.sh (trims release) always agree.
#
#   resolve_runner_target_namespace <runner> <claim: 0|1>
#
# Sets:
#   RUNNER_TARGET_ROOT       filesystem root the namespace lives under
#   RUNNER_TARGET_NS         the namespace; class dirs are its children
#   RUNNER_TARGET_CLAIMED    1 when the managed namespace carries this runner's
#                            owner marker (always 1 on the fallback)
#   RUNNER_TARGET_LEGACY_NS  on the managed root, the per-runner fallback
#                            namespace this runner no longer uses; else empty
#
# Managed root: the same contract as saas-platform
# scripts/ci/resolve-cargo-target-dir.sh. A runner migrated with
# infrastructure/github-runners/host-shared/ci-stable-paths.sh exports
# CI_STABLE_TARGET_ROOT=/ci/target, a bind mount of PER-RUNNER storage shown
# at the same path to every job, so sccache keys (which include absolute
# paths) match across runners. It is used only when that variable is set and
# names a writable plain directory; /ci/target merely existing never counts.
# Otherwise the namespace is $MOCKFORGE_RUNNER_TARGET_ROOT (default /tmp)
# /cargo-mockforge-target-$RUNNER_NAME, as before.
#
# The guard may delete the namespace's class dirs at job start only because no
# other job can be using them: a runner runs one job at a time and the
# namespace is private to it. On the managed root that privacy comes from the
# host (per-runner bind storage), not from the path, so it is checked: the
# first selector writes its runner name to $ns/.owner-runner with O_EXCL. A
# namespace owned by another runner means CI_STABLE_TARGET_ROOT is shared
# storage; this runner then falls back to its own /tmp namespace and never
# reclaims the shared one.

RUNNER_TARGET_OWNER_MARKER=.owner-runner

_runner_target_owner() { # <ns> : prints the marker's runner name, if a plain file
  local marker="$1/$RUNNER_TARGET_OWNER_MARKER"
  if [ -L "$marker" ] || { [ -e "$marker" ] && [ ! -f "$marker" ]; }; then
    echo "<invalid marker>"
    return 0
  fi
  [ -f "$marker" ] || return 0
  head -n 1 -- "$marker" 2>/dev/null || echo "<unreadable marker>"
}

resolve_runner_target_namespace() {
  local runner="$1" claim="$2" managed="${CI_STABLE_TARGET_ROOT:-}" ns owner
  local fallback_root="${MOCKFORGE_RUNNER_TARGET_ROOT:-/tmp}"
  local fallback_ns="$fallback_root/cargo-mockforge-target-$runner"

  RUNNER_TARGET_ROOT="$fallback_root"
  RUNNER_TARGET_NS="$fallback_ns"
  RUNNER_TARGET_CLAIMED=1
  RUNNER_TARGET_LEGACY_NS=""

  [ -n "$managed" ] || return 0
  if [ -L "$managed" ] || [ ! -d "$managed" ] || [ ! -w "$managed" ]; then
    echo "::warning::CI_STABLE_TARGET_ROOT=$managed is not a writable plain directory; using the per-runner target namespace $fallback_ns" >&2
    return 0
  fi
  ns="$managed/mockforge"
  if [ -L "$ns" ] || { [ -e "$ns" ] && [ ! -d "$ns" ]; }; then
    echo "::warning::$ns is not a plain directory; using the per-runner target namespace $fallback_ns" >&2
    return 0
  fi
  owner=$(_runner_target_owner "$ns")
  if [ -z "$owner" ] && [ "$claim" = 1 ]; then
    mkdir -p -- "$ns"
    # noclobber opens with O_EXCL: of two runners racing on shared storage,
    # exactly one writes the marker and the other reads the winner's name.
    (set -C; printf '%s\n' "$runner" > "$ns/$RUNNER_TARGET_OWNER_MARKER") 2>/dev/null || true
    owner=$(_runner_target_owner "$ns")
  fi
  if [ -n "$owner" ] && [ "$owner" != "$runner" ]; then
    echo "::warning::$ns belongs to runner '$owner', so CI_STABLE_TARGET_ROOT is not per-runner storage; using the per-runner target namespace $fallback_ns" >&2
    return 0
  fi

  RUNNER_TARGET_ROOT="$managed"
  RUNNER_TARGET_NS="$ns"
  if [ "$owner" = "$runner" ]; then RUNNER_TARGET_CLAIMED=1; else RUNNER_TARGET_CLAIMED=0; fi
  RUNNER_TARGET_LEGACY_NS="$fallback_ns"
}
