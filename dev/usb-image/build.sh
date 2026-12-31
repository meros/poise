#!/usr/bin/env bash
# Build the image that starts Poise from a USB stick (docs/USB_IMAGE.md).
#
#   dev/usb-image/build.sh [--main COMMIT] [--out DIR] [COMMIT]
#
# COMMIT is the Poise to try, by default HEAD. --main is the one to go back to, by default origin/main.
# DIR gets poise-usb-<commit>.img, by default target/usb-image. The checklist and the rest of the image
# are those of this checkout, also where nothing is committed. It writes to no disk but this folder and
# Nix's store, and sends nothing anywhere.
set -euo pipefail
usage="usage: dev/usb-image/build.sh [--main COMMIT] [--out DIR] [COMMIT]"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
main=origin/main out="$root/target/usb-image" try=HEAD
while (($#)); do
    case "$1" in
        --main) main="${2:?$usage}"; shift 2 ;;
        --out) out="$(realpath -m "${2:?$usage}")"; shift 2 ;;
        -*) echo "$usage" >&2; exit 2 ;;
        *) try="$1"; shift ;;
    esac
done
cd "$root"
try="$(git rev-parse --verify "$try^{commit}")"
main="$(git rev-parse --verify "$main^{commit}")"
echo "to try:        $(git log -1 --format='%h %s' "$try")"
echo "to go back to: $(git log -1 --format='%h %s' "$main")"

flake() { printf 'builtins.getFlake "git+file://%s?rev=%s"' "$root" "$1"; }
iso="$(nix build --impure --no-link --print-out-paths --print-build-logs --expr "
    import $root/dev/usb-image/image.nix {
        try = $(flake "$try");
        main = $(flake "$main");
        tryRev = \"${try:0:8}\";
        mainRev = \"${main:0:8}\";
    }")"

mkdir -p "$out"
image="$out/poise-usb-${try:0:8}.img"
# -f: a copy that was interrupted is read-only.
cp -f --reflink=auto --no-preserve=mode "$iso"/iso/poise-usb.iso "$image.part"
nix shell --inputs-from "$root" nixpkgs#dosfstools nixpkgs#mtools nixpkgs#python3 --command \
    python3 dev/usb-image/report_partition.py "$image.part"
mv "$image.part" "$image"
(cd "$out" && sha256sum "${image##*/}" >"$image.sha256")
echo "$image"
echo "$(($(stat -c %s "$image") / 1000000)) MB"
