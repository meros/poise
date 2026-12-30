#!/usr/bin/env bash
# Root, idempotent: create the virtual KMS card Poise's DRM tests run on (dev/run-vkms.sh).
#
#   dev/vkms-setup.sh            set up (modprobe, udev rule, configfs instance "poise")
#   dev/vkms-setup.sh --teardown remove the instance and the rule (module stays loaded)
#
# The NixOS module (nix/vkms.nix, flake output nixosModules.vkms) runs this at boot; run it by
# hand (as root) on a host without the module.
#
# Safety: the card goes to its own udev seat (ID_SEAT=seat-vkms, no seat/master-of-seat tags, no
# uaccess) BEFORE the kernel creates it, so logind never makes a seat of it and the running sway
# (seat0) ignores its hotplug. Access is by group (video, 0660) instead of the seat0 ACL.
#
# Topology: 2 CRTCs (crtc0 with writeback), each with a primary, an overlay and a cursor plane; 2 encoders
# that can each drive BOTH CRTCs, and 2 connected connectors. Both connectors appear in one scan
# and may pick the same CRTC: the shape of the bare-metal bug "eDP-1 + DP-3 lit one screen".
set -euo pipefail

NAME="${VKMS_INSTANCE:-poise}"
SEAT="${VKMS_SEAT:-seat-vkms}"
GROUP="${VKMS_GROUP:-video}"
OWNER="${VKMS_OWNER:-}" # optional user to chown the configfs instance to (connector status)
RULE=/run/udev/rules.d/72-poise-vkms.rules
CFS=/sys/kernel/config
INST="$CFS/vkms/$NAME"

[[ $(id -u) == 0 ]] || { echo "vkms-setup: run as root" >&2; exit 1; }

teardown() {
    if [[ -d "$INST" ]]; then
        echo 0 >"$INST/enabled" 2>/dev/null || true
        rm -f "$INST"/planes/*/possible_crtcs/* "$INST"/encoders/*/possible_crtcs/* \
            "$INST"/connectors/*/possible_encoders/*
        rmdir "$INST"/planes/* "$INST"/crtcs/* "$INST"/encoders/* "$INST"/connectors/* 2>/dev/null || true
        rmdir "$INST"
    fi
    rm -f "$RULE"
    udevadm control --reload || true
    echo "vkms-setup: removed instance $NAME"
}

if [[ "${1:-}" == --teardown ]]; then
    teardown
    exit 0
fi

# 1. The udev rule first: the card must never be seat0's, not even for one event. Rules in 71-
#    add the seat tags, 73-seat-late fills ID_SEAT=seat0 when unset and applies uaccess.
#    vkms instances are faux devices (/sys/devices/faux/...) on current kernels, a platform
#    device named vkms on older ones.
mkdir -p "$(dirname "$RULE")"
cat >"$RULE" <<EOF
# Poise vkms test card: its own seat, never seat0 (dev/vkms-setup.sh)
SUBSYSTEM=="drm", KERNEL=="card*", KERNELS=="faux", GOTO="poise_vkms"
SUBSYSTEM=="drm", KERNEL=="card*", SUBSYSTEMS=="faux", GOTO="poise_vkms"
SUBSYSTEM=="drm", KERNEL=="card*", DRIVERS=="vkms", GOTO="poise_vkms"
GOTO="poise_vkms_end"
LABEL="poise_vkms"
TAG-="seat", TAG-="master-of-seat", TAG-="uaccess", ENV{ID_SEAT}="$SEAT", GROUP="$GROUP", MODE="0660"
LABEL="poise_vkms_end"
EOF
udevadm control --reload

# 2. The module, without its default (seat0-tagged-before-the-rule) device.
if [[ ! -d /sys/module/vkms ]]; then
    modprobe vkms create_default_dev=0 enable_cursor=1 enable_writeback=1
fi
mountpoint -q "$CFS" || mount -t configfs none "$CFS"
[[ -d "$CFS/vkms" ]] || { echo "vkms-setup: $CFS/vkms missing (kernel without vkms configfs?)" >&2; exit 1; }

# 3. The instance.
if [[ -d "$INST" && "$(cat "$INST/enabled")" == 1 ]]; then
    echo "vkms-setup: instance $NAME already enabled"
else
    mkdir -p "$INST"
    for i in 0 1; do
        mkdir -p "$INST/crtcs/crtc$i" "$INST/planes/primary$i" "$INST/planes/overlay$i" "$INST/planes/cursor$i" \
            "$INST/encoders/encoder$i" "$INST/connectors/connector$i"
        echo 0 >"$INST/planes/overlay$i/type"
        echo 1 >"$INST/planes/primary$i/type"
        echo 2 >"$INST/planes/cursor$i/type"
        ln -sfn "$INST/crtcs/crtc$i" "$INST/planes/primary$i/possible_crtcs/crtc$i"
        ln -sfn "$INST/crtcs/crtc$i" "$INST/planes/overlay$i/possible_crtcs/crtc$i"
        ln -sfn "$INST/crtcs/crtc$i" "$INST/planes/cursor$i/possible_crtcs/crtc$i"
        echo 1 >"$INST/connectors/connector$i/status"
        ln -sfn "$INST/encoders/encoder$i" "$INST/connectors/connector$i/possible_encoders/encoder$i"
    done
    echo 1 >"$INST/crtcs/crtc0/writeback"
    for e in 0 1; do
        for c in 0 1; do
            ln -sfn "$INST/crtcs/crtc$c" "$INST/encoders/encoder$e/possible_crtcs/crtc$c"
        done
    done
    echo 1 >"$INST/enabled"
fi
[[ -n "$OWNER" ]] && chown -R "$OWNER" "$INST" 2>/dev/null || true
udevadm settle --timeout=10 || true

# 4. Check the result: the card exists and is on its own seat. If it ended up on seat0 the rule
#    did not match: take it down again before a seat0 compositor uses it.
card=""
for c in /sys/class/drm/card*; do
    [[ "$c" == *-* ]] && continue
    if realpath "$c/device" | grep -qE '/faux/|vkms'; then card="/dev/dri/$(basename "$c")"; fi
done
if [[ -z "$card" ]]; then
    echo "vkms-setup: no vkms card appeared" >&2
    exit 1
fi
seat="$(udevadm info --query=property --property=ID_SEAT --value "$card" || true)"
if [[ "$seat" != "$SEAT" ]]; then
    echo "vkms-setup: $card has ID_SEAT='${seat}' (want $SEAT); tearing it down" >&2
    teardown
    exit 1
fi
echo "vkms-setup: $card ready on $SEAT ($(stat -c '%G %a' "$card"))"
