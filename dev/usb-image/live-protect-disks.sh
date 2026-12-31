#!/usr/bin/env bash
# Makes every disk of this computer read-only, but not the stick that it started from.
#
#   live-protect-disks [NAME...]     names as in /sys/block, by default all
set -euo pipefail

# The disk that holds the partition $1, or $1 itself.
disk_of() {
    local parent
    parent="$(lsblk -ndo PKNAME "$1" 2>/dev/null || true)"
    echo "${parent:-${1##*/}}"
}

stick=
source="$(findmnt -no SOURCE /iso 2>/dev/null || true)"
if [[ "$source" == /dev/* ]]; then
    stick="$(disk_of "$source")"
elif [[ -e /dev/disk/by-label/POISEREPORT ]]; then
    # The image was copied to memory.
    stick="$(disk_of "$(readlink -f /dev/disk/by-label/POISEREPORT)")"
fi

if (($# == 0)); then
    cd /sys/block
    set -- *
fi
for name; do
    # Without a device it is no disk but a loop or a RAM disk.
    [[ -e "/sys/block/$name/device" && "$name" != "$stick" ]] || continue
    blockdev --setro "/dev/$name" && echo "read-only: $name"
done
