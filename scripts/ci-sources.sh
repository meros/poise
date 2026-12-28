#!/usr/bin/env bash
# Lets cargo on GitHub reuse what main built of Poise's own crates.
#
#   scripts/ci-sources.sh save    note in target/ which sources it was built from
#   scripts/ci-sources.sh load    give the sources that are the same an old time
#
# Cargo builds a crate again when a file of it is newer than the last build, and a fresh checkout
# makes every file new. The comparison is by git's hash of the content, never by a date: a file that
# differs from what was built, or that is new, keeps the time of the checkout and is built.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
sources() { git -c core.quotePath=false ls-files --stage | LC_ALL=C sort; }

case "${1:-}" in
    save) sources >target/ci-sources ;;
    load)
        [[ -f target/ci-sources ]] || { echo "nothing built before: all of it is built"; exit 0; }
        LC_ALL=C comm -12 target/ci-sources <(sources) | cut -f2- | tr '\n' '\0' \
            | xargs -0r touch --no-dereference --date=2000-01-01
        echo "built again, with what uses them:"
        LC_ALL=C comm -13 target/ci-sources <(sources) | cut -f2-
        ;;
    *) echo "usage: scripts/ci-sources.sh save|load" >&2; exit 2 ;;
esac
