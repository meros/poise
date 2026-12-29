#!/usr/bin/env bash
# Poise on a Linux that is not NixOS: an Ubuntu in a virtual machine, with the steps of
# docs/INSTALL.md ("Without NixOS") taken from that page, a login through GDM, an app, an X11 app,
# the portals, and the lock screen with the user's password.
#
#   dev/test-other-distribution.sh [OUTDIR]     needs KVM and a network; pictures and logs in OUTDIR
#
# The machine has no Nix. It gets this checkout's package as a disk, mounted on /nix/store, and a
# ~/.nix-profile that points into it, as `nix profile add` leaves one.
set -euo pipefail

IMAGE="${POISE_TEST_IMAGE:-https://cloud-images.ubuntu.com/minimal/releases/noble/release/ubuntu-24.04-minimal-cloudimg-amd64.img}"
PASSWORD=hunter2
PORT=2299

say() { echo "other-distribution: $*"; }
fail() {
    echo "other-distribution: FAIL: $*" >&2
    vm 'journalctl -b --no-pager | tail -n 400' >"$OUT/journal.log" 2>/dev/null || true
    screen failed || true
    exit 1
}

main() {
    local here
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    OUT="$(realpath -m "${1:-$here/target/other-distribution}")"
    mkdir -p "$OUT"
    if [[ -z "${POISE_TEST_TOOLS:-}" ]]; then
        POISE_TEST_TOOLS=1 exec nix shell --inputs-from "$here" \
            nixpkgs#qemu_kvm nixpkgs#squashfsTools nixpkgs#openssh nixpkgs#python3 nixpkgs#curl nixpkgs#socat \
            -c "${BASH_SOURCE[0]}" "$OUT"
    fi

    WORK="$(mktemp -d)"
    trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$WORK"' EXIT
    # What the page says, between its two marks. The answers that a person gives come from here.
    awk '/^<!-- dev\/test-other-distribution.sh/ { on = 1 } /^<!-- The second mark/ { on = 0 }
        /^```/ { code = !code; next } on && code' "$here/docs/INSTALL.md" \
        | sed 's/apt install/apt install -y/' >"$WORK/steps.sh"
    [[ "$(grep -c '' "$WORK/steps.sh")" -gt 10 ]] || { say "no steps in docs/INSTALL.md"; exit 1; }

    say "building the package"
    local poise
    poise="$(nix build --no-link --print-out-paths "$here#poise")"
    local paths
    mapfile -t paths < <(nix path-info -r "$poise")
    mksquashfs "${paths[@]}" "$WORK/store.squashfs" -comp zstd -Xcompression-level 3 -no-progress -quiet

    say "starting Ubuntu"
    curl -sfL --retry 3 -o "$WORK/image" "$IMAGE"
    qemu-img create -q -f qcow2 -b "$WORK/image" -F qcow2 "$WORK/disk" 16G
    ssh-keygen -q -t ed25519 -N '' -f "$WORK/key"
    mkdir "$WORK/seed"
    echo "instance-id: poise" >"$WORK/seed/meta-data"
    : >"$WORK/seed/vendor-data"
    # Another name and number than anybody who writes Poise has, and a Swedish keyboard.
    cat >"$WORK/seed/user-data" <<EOF
#cloud-config
users:
  - name: bob
    uid: 1234
    shell: /bin/bash
    lock_passwd: false
    plain_text_passwd: $PASSWORD
    sudo: "ALL=(ALL) NOPASSWD:ALL"
    ssh_authorized_keys: ["$(cat "$WORK/key.pub")"]
EOF
    python3 -m http.server 8123 --bind 127.0.0.1 -d "$WORK/seed" >/dev/null 2>&1 &
    qemu-system-x86_64 -enable-kvm -cpu host -smp "$(nproc)" -m 4096 -display none -vga none -device virtio-gpu-pci \
        -drive "file=$WORK/disk,if=virtio" \
        -drive "file=$WORK/store.squashfs,if=virtio,format=raw,readonly=on" \
        -nic "user,model=virtio,hostfwd=tcp:127.0.0.1:$PORT-:22" \
        -smbios "type=1,serial=ds=nocloud;s=http://10.0.2.2:8123/" \
        -monitor "unix:$WORK/monitor,server,nowait" -serial "file:$OUT/serial.log" &
    until_true "the machine answers" 180 vm true
    vm 'cloud-init status --wait' >/dev/null || true

    say "installing a login screen, as on a desktop"
    vm 'export DEBIAN_FRONTEND=noninteractive
        sudo apt-get update -q
        sudo apt-get install -qy --no-install-recommends gdm3 gnome-session xterm pipewire wireplumber jq \
            libpam-systemd dbus-user-session "linux-modules-extra-$(uname -r)"
        sudo modprobe virtio_gpu
        echo XKBLAYOUT=\"se\" | sudo tee /etc/default/keyboard
        sudo mkdir -p /nix/store
        echo "/dev/vdb /nix/store squashfs ro 0 0" | sudo tee -a /etc/fstab
        sudo mount /nix/store' >"$OUT/apt.log" 2>&1 || fail "the packages, see apt.log"
    vm "mkdir -p ~/.local/state/nix/profiles
        ln -s $poise ~/.local/state/nix/profiles/profile
        ln -s ~/.local/state/nix/profiles/profile ~/.nix-profile"

    say "the steps of docs/INSTALL.md"
    vm 'export DEBIAN_FRONTEND=noninteractive; bash -euxs' <"$WORK/steps.sh" >"$OUT/steps.log" 2>&1 \
        || fail "a step of the page, see steps.log"
    vm '~/.nix-profile/bin/poise --check-config' >"$OUT/check-config.log" || fail "poise --check-config"

    say "logging in through GDM"
    vm 'printf "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=bob\n" | sudo tee /etc/gdm3/custom.conf
        sudo mkdir -p /var/lib/AccountsService/users
        printf "[User]\nSession=poise\nSystemAccount=false\n" | sudo tee /var/lib/AccountsService/users/bob
        sudo reboot' >/dev/null 2>&1 || true
    sleep 10
    until_true "the machine is back" 180 vm true
    until_true "the session's target" 120 vm 'systemctl --user is-active poise-session.target graphical-session.target'
    until_true "a picture on the screen" 60 session \
        'poisectl debug dump | jq -e "[.backend.gpus[].outputs[]] | length > 0 and all(.lit and .stats.frames_presented > 0)"'
    session 'poisectl debug dump | jq .backend.renderer' | tee "$OUT/renderer.json"
    vm 'pgrep -u bob -f "[p]oise-host --seat"' >/dev/null || fail "Poise runs without poise-host"
    session 'poisectl -t get_inputs' | grep -q Swedish || fail "the keyboard is not Swedish"
    screen first-screen

    say "apps, for Wayland and X11"
    key meta_l-ret
    until_true "a terminal" 60 session 'poisectl -t get_tree | grep -q foot'
    vm '! tr "\0" "\n" </proc/$(pgrep -u bob -x foot | head -1)/environ | grep -E "^(LD_LIBRARY_PATH|VK_DRIVER_FILES|__EGL_VENDOR)"' \
        || fail "an app got the libraries of Poise"
    session 'poisectl exec xterm' >/dev/null
    until_true "an X11 window" 60 session 'poisectl -t get_tree | grep -qi xterm'
    screen apps

    say "the portals"
    for what in GlobalShortcuts ScreenCast Screenshot FileChooser; do
        until_true "the portal for $what" 60 vm \
            "busctl --user introspect org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop | grep org.freedesktop.portal.$what"
    done
    until_true "poise-portal" 60 vm \
        'busctl --user introspect org.freedesktop.impl.portal.desktop.poise /org/freedesktop/portal/desktop | grep GlobalShortcuts'

    say "the lock screen"
    key meta_l-ctrl-l
    until_true "a locked screen" 30 session "poise-host ctl status | jq -e .locked"
    sleep 3
    screen locked
    for ((i = 0; i < ${#PASSWORD}; i++)); do key "${PASSWORD:i:1}"; done
    key ret
    until_true "an open screen after the password" 30 session "poise-host ctl status | jq -e '.locked | not'"

    say "logging out"
    key meta_l-shift-e
    until_true "the end of the session" 60 vm '! pgrep -u bob -f "[p]oise-host --seat"'
    say "PASS"
}

vm() {
    ssh -q -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 \
        -i "$WORK/key" -p "$PORT" bob@127.0.0.1 "$@"
}

# As a program in the session.
session() {
    vm "export \$(systemctl --user show-environment | grep -E '^(SWAYSOCK|WAYLAND_DISPLAY)=') PATH=\$HOME/.nix-profile/bin:\$PATH; $1"
}

monitor() { echo "$1" | socat - "unix-connect:$WORK/monitor" >/dev/null; }
key() { monitor "sendkey $1"; sleep 0.2; }
screen() { monitor "screendump $OUT/$1.png -f png"; sleep 1; }

until_true() {
    local what="$1" until=$((SECONDS + $2))
    shift 2
    until "$@" >/dev/null 2>&1; do
        ((SECONDS < until)) || fail "no $what"
        sleep 2
    done
}

main "$@"
exit
