#!/usr/bin/env bash
# Write an image to a USB stick, and read it back. Everything on the stick is erased.
#
#   dev/usb-image/write-stick.sh                  list the sticks, and write nothing
#   dev/usb-image/write-stick.sh IMAGE STICK SIZE   as root
#
# STICK is a name in /dev/disk/by-id, which stays with one stick: /dev/sdb can be another disk after the
# next start. SIZE is its size in bytes. The list shows both. It writes only when the disk is removable,
# on USB, of that size, and no part of the running system.
set -euo pipefail

refuse() { echo "Nothing was written: $*" >&2; exit 1; }

# Why the disk /dev/$1 is not a stick to write to. Empty: it is one.
objection() {
    local sys="/sys/block/$1" tree mounts
    [[ -e "$sys" ]] || { echo "$1 is not a whole disk"; return; }
    [[ "$(<"$sys/removable")" == 1 ]] || { echo "$1 is not removable"; return; }
    [[ "$(lsblk -dno TRAN "/dev/$1")" == usb ]] || { echo "$1 is not on USB"; return; }
    (("$(<"$sys/size")" > 0)) || { echo "$1 is empty: a card reader without a card"; return; }
    [[ "$(<"$sys/ro")" == 0 ]] || { echo "$1 is read-only"; return; }
    # An encrypted disk, a RAID or LVM on it is in use, and lsblk shows that below the disk.
    tree="$(lsblk -nro TYPE "/dev/$1" | grep -vxE 'disk|part' || true)"
    [[ -z "$tree" ]] || { echo "$1 is in use ($tree)"; return; }
    mounts="$(lsblk -nro MOUNTPOINTS "/dev/$1" | sed 's/\\x0a/\n/g' | grep -vE '^$|^/run/media/|^/media/' || true)"
    [[ -z "$mounts" ]] || echo "$1 is part of this system ($mounts)"
}

list() {
    local sys name link found=
    for sys in /sys/block/*; do
        name="${sys##*/}"
        [[ -z "$(objection "$name")" ]] || continue
        for link in /dev/disk/by-id/usb-*; do
            [[ "$(readlink -f "$link")" == "/dev/$name" ]] || continue
            found=1
            lsblk -dno VENDOR,MODEL,SIZE "/dev/$name" | xargs
            echo "    ${link##*/} $(lsblk -bdno SIZE "/dev/$name" | xargs)"
            break
        done
    done
    [[ -n "$found" ]] || echo "No USB stick is plugged in."
}

if (($# == 0)); then
    list
    exit
fi
(($# == 3)) || refuse "usage: write-stick.sh IMAGE STICK SIZE"
image="$1" link="/dev/disk/by-id/${2##*/}" size="$3"
[[ -f "$image" ]] || refuse "there is no $image"
[[ -L "$link" ]] || refuse "the stick $2 is not plugged in"
device="$(readlink -f "$link")"
name="${device##*/}"
why="$(objection "$name")"
[[ -z "$why" ]] || refuse "$why"
[[ "$(lsblk -bdno SIZE "$device" | xargs)" == "$size" ]] || refuse "the stick has another size than $size"
bytes="$(stat -Lc %s "$image")"
((bytes <= size)) || refuse "the image is larger than the stick"
echo "Checking the image."
(cd "$(dirname "$image")" && sha256sum --quiet -c "$(basename "$image").sha256") || refuse "the image is damaged"

echo "The stick: $(lsblk -dno VENDOR,MODEL,SIZE "$device" | xargs), $device"
lsblk -nro MOUNTPOINTS "$device" | sed 's/\\x0a/\n/g' | while IFS= read -r mounted; do
    [[ -z "$mounted" ]] || umount -- "$(printf '%b' "$mounted")"
done
[[ -z "$(lsblk -nro MOUNTPOINTS "$device" | grep . || true)" ]] || refuse "the stick is still in use"
dd if="$image" of="$device" bs=4M oflag=direct conv=fsync,nocreat status=none
echo "Written. Reading it back."
blockdev --flushbufs "$device"
cmp -n "$bytes" -- "$image" "$device" || { echo "The stick does not hold what was written. Use another." >&2; exit 1; }
blockdev --rereadpt "$device" 2>/dev/null || true
sync
echo "The stick is right. Pull it out."
