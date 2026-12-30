#!/usr/bin/env bash
# Deletes the old copies of main's caches on GitHub. Each run of main saves its caches under a name of
# their own, only the newest is read, and a repository has room for 10 GB.
#
#   scripts/ci-trim-caches.sh [-n] KEEP PATTERN...
#
# Of the caches whose name matches a PATTERN (a regular expression), the newest KEEP stay. One that no
# PATTERN matches is left alone. Two, not one, so that a run which has just chosen the older one can
# still load it.
#   -n   only say which would go
#
# Needs GITHUB_REPOSITORY, and a token with `actions: write` in GH_TOKEN.
set -euo pipefail

dry=0
if [[ "${1:-}" == -n ]]; then dry=1; shift; fi
[[ $# -ge 2 && "$1" =~ ^[1-9][0-9]*$ ]] \
    || { echo "usage: scripts/ci-trim-caches.sh [-n] KEEP PATTERN..." >&2; exit 2; }
keep="$1"
shift

caches="$(gh api --paginate "repos/$GITHUB_REPOSITORY/actions/caches?ref=refs/heads/main&per_page=100" \
    --jq '.actions_caches[] | [.created_at, .id, .size_in_bytes, .key] | @tsv')"
for pattern in "$@"; do
    seen=0
    while IFS=$'\t' read -r created id size key; do
        [[ "$key" =~ $pattern ]] || continue
        seen=$((seen + 1))
        verb=keep
        ((seen <= keep)) || verb=delete
        echo "$verb $created $((size / 1000000)) MB ${key:0:60}"
        [[ $verb == delete && $dry == 0 ]] || continue
        # Another run can have deleted it a moment ago.
        gh api -X DELETE "repos/$GITHUB_REPOSITORY/actions/caches/$id" >/dev/null \
            || echo "it is still there: $id"
        sleep 1 # GitHub limits how fast one may write.
    done < <(sort -r <<<"$caches")
done
