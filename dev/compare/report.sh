#!/usr/bin/env bash
# One table from several logins: dev/compare/report.sh [--ref SETUP] DIR...
# Without DIRs it takes every folder under results/compare/. Cells read
# "median (spread %, n runs)"; against the reference column (default: the first folder's
# set-up) a change is printed only when the runs' ranges do not overlap, else "≈ not real".
set -euo pipefail
# shellcheck source=dev/compare/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
args=("$@")
if ! printf '%s\n' "${args[@]}" | grep -qv -- '^--ref$'; then
    mapfile -t dirs < <(find "$ROOT/results/compare" -mindepth 1 -maxdepth 1 -type d | sort)
    args+=("${dirs[@]}")
fi
exec "$(compare_bin)" report "${args[@]}"
