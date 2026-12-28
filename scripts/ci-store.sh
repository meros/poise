#!/usr/bin/env bash
# Keeps what Nix built on one of GitHub's runners for another one.
#
#   scripts/ci-store.sh save FILE PATH...    write these store paths to FILE, with all they need that
#                                          is not on a public cache
#   scripts/ci-store.sh load FILE            take them into the store; nothing if there is no FILE
#
# What is on cache.nixos.org has its signature and comes from there again. `nix copy` to a folder
# cannot leave it out.
set -euo pipefail
file="${2:?usage: scripts/ci-store.sh save FILE PATH... | load FILE}"
case "$1" in
    save)
        mkdir -p "$(dirname "$file")"
        mapfile -t kept < <(nix path-info --recursive --json --json-format 1 "${@:3}" \
            | jq -r 'to_entries[] | select(.value.signatures == []) | .key')
        [[ ${#kept[@]} -gt 0 ]] || { echo "ci-store: all of it is on a public cache" >&2; exit 1; }
        nix-store --query --references "${kept[@]}" | sort -u \
            | { grep -vxF "$(printf '%s\n' "${kept[@]}")" || true; } >"$file.needs"
        nix-store --export "${kept[@]}" | zstd -q -T0 -f -o "$file"
        echo "kept ${#kept[@]} paths, $(du -h "$file" | cut -f1)"
        ;;
    load)
        [[ -f "$file" ]] || { echo "nothing kept: it is built"; exit 0; }
        # A cache that does not answer for a moment looks like one without the path, and Nix
        # remembers that for an hour: so ask again, and do not believe a remembered no.
        for wait in 10 30 60 0; do
            xargs --no-run-if-empty nix-store --realise --option narinfo-cache-negative-ttl 0 \
                <"$file.needs" >/dev/null && break
            [[ $wait != 0 ]] || { echo "ci-store: the cache does not have what $file needs" >&2; exit 1; }
            echo "ci-store: once more in $wait s"
            sleep "$wait"
        done
        zstd -q -d -c "$file" | nix-store --import | wc -l
        ;;
esac
