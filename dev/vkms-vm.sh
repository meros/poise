#!/usr/bin/env bash
# dev/run-vkms.sh, dev/run-vkms-hdr.sh, dev/run-vkms-hosted.sh or dev/run-vkms-devices.sh in a virtual machine that has the
# card (nix/vkms-test.nix). Needs KVM, and nothing set up. .github/workflows/main.yml runs all four.
#
#   dev/vkms-vm.sh SCRIPT OUTDIR [ARGS]     SCRIPT is run-vkms, run-vkms-hdr, run-vkms-hosted or run-vkms-devices
#
# OUTDIR gets the log and what the script saves. Exit 0 is a pass. A check that the script skipped
# because a program is missing is a failure here.
set -euo pipefail
usage="usage: dev/vkms-vm.sh run-vkms|run-vkms-hdr|run-vkms-hosted|run-vkms-devices OUTDIR [ARGS]"
script="${1:?$usage}" out="$(realpath -m "${2:?$usage}")"
shift 2
cd "$(dirname "$0")/.."
[[ -x "dev/$script.sh" ]] || { echo "$usage" >&2; exit 2; }
mkdir -p "$out"

# The same build as the tests', so that nothing is compiled twice.
nix develop .#ci --command cargo build --locked --workspace --bins
libs="$(nix develop .#ci --command printenv LD_LIBRARY_PATH)"
driver="$(nix build --no-link --print-out-paths .#vkms-test.driver)"

# The log starts with this, and only the log of this run.
mark="vkms-vm: $script, run $(date +%s)-$$"

# shellcheck disable=SC2016 # The machine expands these.
{
    echo "export LD_LIBRARY_PATH=$(printf %q "$libs") LP_NUM_THREADS=2"
    echo "export POISE_BIN=/poise/target/debug/poise VKMS_OUT=/tmp/files"
    echo "mkdir -p /tmp/files"
    echo "echo '$mark' >/tmp/files/run.log"
    echo "/poise/dev/$script.sh ${*@Q} 2>&1 | tee -a /tmp/files/run.log"
    echo 'exit "${PIPESTATUS[0]}"'
} >"$out/run.sh"

TMPDIR="$(mktemp -d)"
export TMPDIR
trap 'rm -rf "$TMPDIR"' EXIT
# The driver shares a folder with the machine, below the runtime folder, and does not empty it: files of
# the run before would take the place of this one's.
XDG_RUNTIME_DIR="$TMPDIR" POISE_SRC="$PWD" POISE_VM_OUT="$out" "$driver/bin/nixos-test-driver" --output_directory "$out" \
    >"$out/machine.log" 2>&1 || { tail -n 60 "$out/machine.log"; cat "$out/files/run.log" || true; exit 1; }
cat "$out/files/run.log"
if [[ "$(head -n 1 "$out/files/run.log")" != "$mark" ]]; then
    echo "vkms-vm: this is the log of another run, not of $script" >&2
    exit 1
fi
if grep -E ': skip ' "$out/files/run.log"; then
    echo "vkms-vm: a check was skipped" >&2
    exit 1
fi
