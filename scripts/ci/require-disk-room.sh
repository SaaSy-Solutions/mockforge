#!/usr/bin/env bash
# Stop a job before it builds where the disk cannot hold what it builds.
# A job that grows past what is left does not fail: the runner dies, with no
# log, and every job on the host with it.
# usage: require-disk-room.sh <directory on the disk> <GiB wanted>
set -euo pipefail

[ "$#" -eq 2 ] || { echo "usage: $0 <directory on the disk> <GiB wanted>" >&2; exit 2; }
where="$1"
wanted="$2"
case "$wanted" in
  '' | *[!0-9]*) echo "::error::$wanted is not a whole number of GiB" >&2; exit 2 ;;
esac
if ! free_kb=$(df -Pk -- "$where" | awk 'NR == 2 {print $4}'); then
  echo "::error::could not read the free space of $where" >&2
  exit 1
fi
case "$free_kb" in
  '' | *[!0-9]*) echo "::error::could not read the free space of $where" >&2; exit 1 ;;
esac
free_gb=$((free_kb / 1024 / 1024))
echo "Free on the disk of $where: ${free_gb} GiB; this job wants ${wanted}."
if [ "$free_kb" -lt "$((wanted * 1024 * 1024))" ]; then
  echo "::error::Not enough room: ${free_gb} GiB free on the disk, ${wanted} wanted. The job is stopped before it builds."
  exit 1
fi
