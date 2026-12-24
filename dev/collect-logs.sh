#!/usr/bin/env bash
# Bundle everything needed to debug a Poise bare-metal run into one tarball:
# rotating logs, run-tty logs, crash reports, the journal (poise + kernel DRM lines) and a
# read-only hardware snapshot. Prints the tarball path.
#
#   dev/collect-logs.sh [SINCE]     SINCE defaults to "3 hours ago" (journalctl --since syntax)
set -euo pipefail

SINCE="${1:-3 hours ago}"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/poise"
OUT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/poise-logs.XXXXXX")"
STAMP="$(date +%Y%m%d-%H%M%S)"
BUNDLE="$STATE_DIR/poise-logs-$STAMP.tar.gz"
mkdir -p "$STATE_DIR"

# Files modified since SINCE (approximation: last 24 h of rotated logs, all crash reports).
find "$STATE_DIR" -maxdepth 1 -type f \( -name 'poise.*log' -o -name 'run-tty-*.log' -o -name 'crash-*.log' \) \
    -mmin -1440 -exec cp {} "$OUT_DIR/" \; 2>/dev/null || true

# What Poise and its host are called: the kernel cuts names at 15 characters, and the packaged
# binary behind Nix's wrapper is `.poise-wrapped`.
COMMS=(poise .poise-wrapped poise-host .poise-host-wra)
MATCHES=(SYSLOG_IDENTIFIER=poise + SYSLOG_IDENTIFIER=poise-session)
for comm in "${COMMS[@]}"; do MATCHES+=(+ "_COMM=$comm"); done
# One query, so that a line that several of these match comes once and in its place.
journalctl --no-pager -o short-precise --since "$SINCE" "${MATCHES[@]}" \
    >"$OUT_DIR/journal-poise.txt" 2>&1 || true
journalctl --no-pager -o short-precise --since "$SINCE" -k \
    | grep -iE 'drm|xe |xe:|i915|gpu|hang|reset|dp-|edp|mst|seat|suspend|resume|PM:' \
    >"$OUT_DIR/journal-kernel-drm.txt" 2>&1 || true
journalctl --no-pager -o short-precise --since "$SINCE" -u systemd-logind \
    >"$OUT_DIR/journal-logind.txt" 2>&1 || true
coredumpctl --no-pager list "${COMMS[@]}" >"$OUT_DIR/coredumps.txt" 2>&1 || true

{
    echo "# $(date -Is) $(uname -a)"
    for c in /sys/class/drm/card*-*; do
        echo "$(basename "$c") $(cat "$c/status" 2>/dev/null) $(cat "$c/enabled" 2>/dev/null)"
    done
    loginctl list-sessions --no-pager 2>/dev/null || true
} >"$OUT_DIR/hardware.txt" 2>&1

tar -C "$OUT_DIR" -czf "$BUNDLE" .
rm -rf "$OUT_DIR"
echo "$BUNDLE"
