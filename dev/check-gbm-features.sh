#!/bin/sh
# Check that a build found what the GBM library can do. vendor/smithay/build.rs tries two small C
# files, and when that fails for any reason the feature is off without a word.
#
#   dev/check-gbm-features.sh target/debug     after a build: the folder that holds build/
set -eu

# The newest: the folder can hold older builds.
# shellcheck disable=SC2012 # cargo chose the names
output="$(ls -t "$1"/build/poise-smithay-*/output 2>/dev/null | head -n 1)"
[ -n "$output" ] || { echo "check-gbm-features: no build of poise-smithay in $1" >&2; exit 1; }
missing=0
for feature in backend_gbm_has_fd_for_plane backend_gbm_has_create_with_modifiers2; do
    grep -qxF "cargo:rustc-cfg=feature=\"$feature\"" "$output" && continue
    echo "check-gbm-features: $feature is off, says $output" >&2
    missing=1
done
[ "$missing" = 0 ] || exit 1
echo "both features of GBM were found"
