#!/usr/bin/env bash
# Names for the caches of .github/workflows, as `name=value` lines for $GITHUB_OUTPUT. Nix names a
# build by all that goes into it, so an edit of flake.nix that changes none of these keeps the caches.
set -euo pipefail
cd "$(dirname "$0")/.."
name() { basename "$(nix eval --raw ".#$1.drvPath")" .drv; }
satellite="$(name packages.x86_64-linux.xwayland-satellite)"
dependencies="$(name packages.x86_64-linux.release-dependencies)"
shell="$(name devShells.x86_64-linux.ci)"
printf 'satellite=%s\ndependencies=%s\nshell=%s\n' "$satellite" "$dependencies" "$shell"
