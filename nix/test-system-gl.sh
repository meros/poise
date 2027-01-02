#!/bin/sh
# nix/system-gl.sh, with stand-ins for the drivers of a NixOS system.
#
#   nix/test-system-gl.sh
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT

# What EGL gets on a system with the drivers $1.
egl() {
    rm -rf "$dir/gl"
    mkdir -p "$dir/gl/lib/gbm" "$dir/gl/share/glvnd/egl_vendor.d"
    for driver in $1; do touch "$dir/gl/share/glvnd/egl_vendor.d/$driver.json"; done
    (
        unset __EGL_VENDOR_LIBRARY_FILENAMES
        POISE_SYSTEM_GL="$dir/gl"
        LD_LIBRARY_PATH=/poise
        . "$here/system-gl.sh"
        [ "$LD_LIBRARY_PATH" = "$dir/gl/lib:/poise" ] || echo "LD_LIBRARY_PATH=$LD_LIBRARY_PATH"
        [ "$GBM_BACKENDS_PATH" = "$dir/gl/lib/gbm" ] || echo "GBM_BACKENDS_PATH=$GBM_BACKENDS_PATH"
        echo "${__EGL_VENDOR_LIBRARY_FILENAMES-unset}" | sed "s|$dir/gl/share/glvnd/egl_vendor.d/||g"
    )
}

expect() {
    got="$(egl "$1")"
    [ "$got" = "$2" ] || { echo "drivers '$1': '$got', not '$2'" >&2; exit 1; }
}

expect "50_mesa" "50_mesa.json"
expect "50_mesa 10_nvidia" "10_nvidia.json:50_mesa.json"
expect "10_nvidia" "10_nvidia.json"
expect "" "unset"

# Without a system driver and a Mesa of our own nothing changes.
(
    unset __EGL_VENDOR_LIBRARY_FILENAMES
    POISE_SYSTEM_GL="$dir/none"
    LD_LIBRARY_PATH=/poise
    . "$here/system-gl.sh"
    [ "$LD_LIBRARY_PATH" = /poise ] && [ -z "${__EGL_VENDOR_LIBRARY_FILENAMES-}" ]
) || { echo "a system without /run/opengl-driver got a change" >&2; exit 1; }
# Another distribution: all from the package's Mesa, unless somebody chose.
elsewhere() {
    (
        unset __EGL_VENDOR_LIBRARY_FILENAMES GBM_BACKENDS_PATH VK_DRIVER_FILES
        [ -z "$1" ] || export __EGL_VENDOR_LIBRARY_FILENAMES="$1"
        POISE_SYSTEM_GL="$dir/none"
        POISE_OWN_MESA="$dir/mesa"
        . "$here/system-gl.sh"
        echo "${__EGL_VENDOR_LIBRARY_FILENAMES-} ${GBM_BACKENDS_PATH-} ${VK_DRIVER_FILES-}" | sed "s|$dir/||g"
    )
}
mkdir -p "$dir/mesa/share/vulkan/icd.d"
touch "$dir/mesa/share/vulkan/icd.d/intel.json" "$dir/mesa/share/vulkan/icd.d/radeon.json"
vk=mesa/share/vulkan/icd.d
got="$(elsewhere "")"
want="mesa/share/glvnd/egl_vendor.d/50_mesa.json mesa/lib/gbm $vk/intel.json:$vk/radeon.json"
[ "$got" = "$want" ] || { echo "another distribution: '$got', not '$want'" >&2; exit 1; }
got="$(elsewhere /nvidia.json)"
[ "$got" = "/nvidia.json  " ] || { echo "a driver that was chosen: '$got'" >&2; exit 1; }
# Vulkan on the processor: the system's, else the package's.
lavapipe() {
    (
        unset __EGL_VENDOR_LIBRARY_FILENAMES VK_ADD_DRIVER_FILES
        POISE_SYSTEM_GL="$dir/gl"
        POISE_OWN_MESA="$dir/mesa"
        . "$here/system-gl.sh"
        echo "${VK_ADD_DRIVER_FILES-}" | sed "s|$dir/||g"
    )
}
touch "$dir/mesa/share/vulkan/icd.d/lvp_icd.any.json"
got="$(lavapipe)"
[ "$got" = "$vk/lvp_icd.any.json" ] || { echo "a system without Lavapipe: '$got'" >&2; exit 1; }
mkdir -p "$dir/gl/share/vulkan/icd.d"
touch "$dir/gl/share/vulkan/icd.d/lvp_icd.any.json"
got="$(lavapipe)"
[ -z "$got" ] || { echo "a system with Lavapipe: '$got'" >&2; exit 1; }
echo "system-gl ok"
