#!/usr/bin/env bash
# Keyboards, mice, touchpads, touchscreens, pens and lids on the real `poise --drm`, in a virtual machine:
# devices made with uinput, which are unplugged, and taken away as logind takes them at a console switch.
# dev/devices/test.py says what it looks at.
#
#   dev/vkms-vm.sh run-vkms-devices OUTDIR [--from DIR] [--only direct|hosted] [--update]
#
# --from DIR: another build (DIR/bin/poise), to switch from and back to while it runs. --update writes what
# the devices report to OUTDIR/files/reported.json, to be copied to dev/devices/expected.json.
#
# Only in a virtual machine (nix/vkms-test.nix), where a udev rule puts the devices on the seat of the
# virtual card. On your own computer they would type into your session.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[[ "${VKMS_KEYBOARD:-}" == 1 ]] || { echo "run-vkms-devices: only in the virtual machine of dev/vkms-vm.sh" >&2; exit 2; }
if [[ -d /run/opengl-driver/lib ]]; then
    # shellcheck source=/dev/null
    source "$ROOT/dev/mark-gl-env.sh"
    export LD_LIBRARY_PATH="${POISE_LIBGLVND:+$POISE_LIBGLVND/lib:}/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export __EGL_VENDOR_LIBRARY_FILENAMES=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json
    [[ -d /run/opengl-driver/lib/gbm ]] && export GBM_BACKENDS_PATH=/run/opengl-driver/lib/gbm
    [[ -d /run/opengl-driver/lib/dri ]] && export LIBGL_DRIVERS_PATH=/run/opengl-driver/lib/dri
fi
exec python3 "$ROOT/dev/devices/test.py" "$@"
