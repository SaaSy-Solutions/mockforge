#!/usr/bin/env bash
# Append the coverage table of an lcov report to the summary of a job: lines
# found and lines covered by crate, and in all. The coverage job of main
# writes it, so that a run has numbers to show where Codecov has none.
set -euo pipefail

[ "$#" -eq 2 ] || { echo "usage: $0 <lcov file> <summary file>" >&2; exit 2; }
report="$1"
summary="$2"

{
    echo '## Coverage of main'
    echo
    echo '| Crate | Lines | Covered |'
    echo '| --- | ---: | ---: |'
    # A record opens with SF: and the path of its file; LF: and LH: count the
    # lines found and hit.
    awk -F: '
        /^SF:/ {
            file = substr($0, 4)
            if (match(file, /(^|\/)crates\/[^\/]+/))
                crate = substr(file, RSTART, RLENGTH)
            else
                crate = "other sources"
            sub(/^.*\/crates\//, "", crate)
            sub(/^crates\//, "", crate)
            seen[crate] = 1
        }
        /^LF:/ { found[crate] += $2 }
        /^LH:/ { hit[crate] += $2 }
        END {
            for (crate in seen)
                if (found[crate] > 0)
                    printf "| `%s` | %d | %.1f%% |\n", crate, found[crate], 100 * hit[crate] / found[crate]
        }' "$report" | sort
    awk -F: '
        /^LF:/ { found += $2 }
        /^LH:/ { hit += $2 }
        END {
            if (found > 0)
                printf "| **all** | **%d** | **%.1f%%** |\n", found, 100 * hit / found
        }' "$report"
} >> "$summary"
