#!/usr/bin/env python3
"""Starts the USB image in a virtual machine, as a stick, and goes through what a person would do.

Usage: try-in-qemu.py IMAGE OUTDIR      needs KVM; takes about ten minutes

The machine has UEFI, a virtio graphics card and a disk of its own, whose content must be the same
afterwards. IMAGE is copied first. OUTDIR gets pictures of the screen, the serial console and the reports.
"""

import base64
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIB = 1024 * 1024


def nix(attribute):
    build = ["nix", "build", "--inputs-from", str(ROOT), "--no-link", "--print-out-paths", f"nixpkgs#{attribute}"]
    paths = subprocess.run(build, check=True, stdout=subprocess.PIPE, text=True).stdout.split()
    # A package can come with its manual pages, in a place of their own.
    return next(Path(path) for path in paths if not path.endswith("-man"))


class Machine:
    def __init__(self, qemu, firmware, stick, disk, out, name):
        self.out, self.name = out, name
        for old in (out / "qmp", out / "tty"):
            old.unlink(missing_ok=True)
        shutil.copy(firmware / "FV/OVMF_VARS.fd", out / "vars.fd")
        (out / "vars.fd").chmod(0o600)
        self.process = subprocess.Popen(
            [
                qemu / "bin/qemu-system-x86_64", "-nodefaults", "-machine", "q35,accel=kvm", "-cpu", "host",
                "-m", "4096", "-smp", "4", "-display", "none",
                "-drive", f"if=pflash,format=raw,readonly=on,file={firmware}/FV/OVMF_CODE.fd",
                "-drive", f"if=pflash,format=raw,file={out}/vars.fd",
                "-device", "virtio-vga,xres=1280,yres=800", "-device", "qemu-xhci", "-device", "usb-kbd",
                "-device", "usb-tablet",
                "-drive", f"if=none,id=stick,format=raw,file={stick}",
                "-device", "usb-storage,drive=stick,removable=on,bootindex=0",
                "-drive", f"if=none,id=disk,format=raw,file={disk}", "-device", "nvme,drive=disk,serial=SECRET123",
                "-qmp", f"unix:{out}/qmp,server=on,wait=off", "-serial", f"unix:{out}/tty,server=on,wait=off",
                # A shell on the serial port, with no change to the image.
                "-smbios", "type=11,value=io.systemd.credential:getty.ttys.serial=ttyS0",
            ]
        )
        self.qmp, self.tty = self.connect("qmp"), self.connect("tty")
        self.replies = self.qmp.makefile("r")
        self.replies.readline()
        self.ask("qmp_capabilities")
        self.said = ""
        self.log = open(out / f"{name}-serial.txt", "w")

    def connect(self, name):
        for _ in range(100):
            try:
                link = socket.socket(socket.AF_UNIX)
                link.connect(str(self.out / name))
                return link
            except OSError:
                time.sleep(0.1)
        raise SystemExit("qemu does not start")

    def ask(self, command, **arguments):
        self.qmp.sendall((json.dumps({"execute": command, "arguments": arguments}) + "\n").encode())
        while True:
            reply = json.loads(self.replies.readline())
            if "error" in reply:
                raise RuntimeError(reply)
            if "return" in reply:
                return reply["return"]

    def picture(self, name):
        self.ask("screendump", filename=str(self.out / f"{self.name}-{name}.png"), format="png")

    def keys(self, *chords):
        for chord in chords:
            self.ask("send-key", keys=[{"type": "qcode", "data": key} for key in chord.split("+")])
            time.sleep(0.3)

    def wait_for(self, pattern, seconds):
        """Reads the serial console until `pattern` is there, and takes what is before it away."""
        until = time.monotonic() + seconds
        while not (found := re.search(pattern, self.said, re.S)):
            self.tty.settimeout(max(0.1, until - time.monotonic()))
            try:
                got = self.tty.recv(65536).decode("utf-8", "replace")
            except TimeoutError:
                got = ""
            if not got and time.monotonic() > until:
                self.picture("failed")
                raise SystemExit(f"{self.name}: no {pattern!r} in {seconds} s. The end: {self.said[-1500:]}")
            self.log.write(got)
            self.log.flush()
            self.said += got
        self.said = self.said[found.end() :]
        return found

    def started(self, pattern, seconds):
        """Waits for `pattern`. On a busy computer QEMU's firmware can give up on the stick before it answers."""
        for _ in range(4):
            if "No bootable" not in self.wait_for(rf"{pattern}|No bootable option", seconds)[0]:
                return
            say("the firmware did not find the stick: once more")
            self.ask("system_reset")
        raise SystemExit(f"{self.name}: the firmware does not start the stick")

    def shell(self):
        self.started("Type a digit", 900)
        self.tty.sendall(b"4\n")
        self.wait_for(r"come back", 20)
        time.sleep(2)
        self.tty.sendall(b"stty -echo; PS1=; PS2=; bind 'set enable-bracketed-paste off'\n")
        time.sleep(1)

    def run(self, script, seconds=60):
        """Exit code and output of a shell script in the machine, as the one who is logged in."""
        # In base64, so that nothing in it means something to the terminal.
        code = base64.b64encode(f"export {SESSION}\n{script}".encode()).decode()
        for start in range(0, len(code), 900):
            self.tty.sendall(f"printf %s '{code[start : start + 900]}' >>/tmp/script\n".encode())
        self.tty.sendall(b"echo BEG''IN; base64 -d /tmp/script | bash 2>&1; echo EN''D=$?; rm /tmp/script\n")
        found = self.wait_for(r"BEGIN\r?\n(.*?)END=(\d+)\r?\n", seconds)
        return int(found[2]), found[1].replace("\r", "")

    def succeed(self, script, seconds=60):
        code, text = self.run(script, seconds)
        if code:
            self.picture("failed")
            raise SystemExit(f"{self.name}: exit {code}: {script}\n{text}")
        return text

    def until(self, script, seconds=60):
        end = time.monotonic() + seconds
        while True:
            code, text = self.run(script)
            if code == 0:
                return text
            if time.monotonic() > end:
                self.picture("failed")
                raise SystemExit(f"{self.name}: not within {seconds} s: {script}\n{text}")
            time.sleep(1)

    def off(self, seconds=90):
        self.process.wait(timeout=seconds)


# The session's, for the shell on the serial port.
SESSION = (
    "XDG_RUNTIME_DIR=/run/user/$(id -u) WAYLAND_DISPLAY=$(cd /run/user/$(id -u) && ls -t *.host 2>/dev/null"
    " | head -1 | sed 's/[.]host$//') SWAYSOCK=$(ls -t /run/user/$(id -u)/sway-ipc.*.sock 2>/dev/null | head -1)"
)
RUNS = "poise-host ctl status | grep -q '\"ready\": *true' ; poise-host ctl status | tr -d ' \\n' | grep -q '\"command\":\\[\"{}/bin/poise\"'"
ANSWERS = "~/.local/state/poise-live/answers.json"
CHECKLIST = "poisectl -t get_tree -r | grep -q io.github.meros.poise.checklist"


def say(text):
    print(f"[{time.strftime('%H:%M:%S')}] {text}", flush=True)


def first_start(machine):
    time.sleep(12)
    machine.picture("menu")
    machine.shell()
    machine.until(CHECKLIST, 300)
    time.sleep(3)
    machine.picture("checklist")
    share = machine.succeed("echo $(dirname $(readlink -f $(command -v live-do)))/../share/poise-live").strip()
    builds = {b: machine.succeed(f"readlink -f {share}/{b}").strip() for b in ("try", "main")}
    machine.until(RUNS.format(builds["try"]))
    say("it starts, logs in to the Poise to try under poise-host, and the checklist is open")

    machine.succeed("test $(cat /sys/block/nvme0n1/ro) = 1 && test $(cat /sys/block/sda/ro) = 0")
    machine.succeed("! grep nvme /proc/mounts && ! grep -v '^Filename' /proc/swaps")
    machine.succeed("! command -v sudo && ! command -v udisksctl && ! id -nG | grep -qw wheel")
    machine.succeed("! journalctl -b -t poise --no-pager | grep -i 'config.*\\(unknown\\|mistake\\|ignored\\)'")
    machine.succeed("findmnt -no SOURCE /iso | grep -x /dev/sda1 && ls /report | grep README")
    print(machine.succeed("systemctl --failed --no-legend; systemd-analyze; free -m; cat /proc/partitions"))
    say("the computer's own disk is read-only and not mounted")

    for action, wait in [("windows", 3), ("night", 4), ("video", 7), ("video-full", 7), ("tearing", 7)]:
        machine.succeed(f"live-do {action} >/tmp/{action}.log 2>&1 & sleep {wait}")
        machine.picture(action)
        machine.succeed("pkill mpv; pkill vkcube; pkill gammastep; live-do close; sleep 2; true")
        print(action, machine.run(f"cat /tmp/{action}.log | head -20")[1])
    for action in ("mode", "turn", "off"):
        machine.succeed(f"live-do {action} >/tmp/{action}.log 2>&1 & sleep 3")
        machine.picture(action)
        machine.succeed(f"for i in $(seq 40); do pgrep -f 'actions.py {action}' || break; sleep 1; done", 90)
    machine.succeed("poisectl -t get_outputs -r | tr -d ' \\n' | grep '\"power\":true.*\"transform\":\"normal\"'")
    print(machine.succeed("cat ~/.local/state/poise-live/seen.jsonl | cut -c1-900"))
    machine.succeed("grep -q 'does not turn the picture' ~/.local/state/poise-live/seen.jsonl")
    fussy = machine.succeed("live-do fussy; cat ~/.local/state/poise-live/fussy.json", 330)
    print(json.dumps(json.loads(fussy))[:1500])
    # OpenGL goes through NVIDIA's library first, also with another card.
    machine.succeed("! grep 'mpv ended with -' ~/.local/state/poise-live/seen.jsonl")
    say("the actions ran, and the screen is as before")

    for build in ("main", "try"):
        machine.succeed(f"live-do {build}", 150)
        machine.until(RUNS.format(builds[build]))
        machine.succeed(CHECKLIST)
    say("to main and back, with the checklist open")

    machine.succeed("poisectl '[app_id=io.github.meros.poise.checklist] focus'; sleep 1")
    machine.keys("alt+s")
    time.sleep(1)
    machine.keys("tab", "tab", "tab", "tab", "tab")
    machine.picture("step")
    machine.succeed("makoctl dismiss --all; true")
    # A key that comes before the next page is drawn goes nowhere, so each answer has to arrive.
    for number, key in enumerate(["alt+f", "alt+s", *["alt+f"] * 7, "alt+n"], 1):
        answered = f"test $(grep -o '\"answer\"' {ANSWERS} | wc -l) -ge {number}"
        for _ in range(6):
            machine.keys(key)
            if machine.run(f"for i in $(seq 10); do {answered} && exit; sleep 0.5; done; exit 1")[0] == 0:
                break
        else:
            machine.succeed(answered)
        time.sleep(1)
    machine.succeed(f"grep -q '\"switch\"' {ANSWERS}")
    time.sleep(1)
    machine.picture("end")
    machine.keys("alt+r")
    time.sleep(40)
    machine.picture("report")
    machine.succeed("test -z \"$(ls /report | grep poise-report)\"")
    machine.keys("alt+s")
    machine.until("ls /report/poise-report-*.txt")
    # It is unmounted a moment after the last byte is written.
    machine.until("! grep ' /report vfat' /proc/mounts")
    machine.picture("saved")
    say("the checklist is gone through, and the report is saved only when asked for")

    machine.keys("ctrl+alt+f2")
    time.sleep(3)
    machine.picture("console")
    machine.keys("3", "ret")
    time.sleep(40)
    machine.keys("ret")
    time.sleep(2)
    machine.picture("console-report")
    # A busy machine can lose a key.
    for _ in range(5):
        machine.keys("q")
        if machine.run("sleep 1; pgrep -x less")[0]:
            break
    machine.keys("ret")
    machine.until("test $(ls /report/poise-report-*.txt | wc -l) = 2")
    say("the report from the text console")
    machine.keys("ret", "2", "ret")
    machine.until(RUNS.format(builds["main"]), 120)
    machine.until(CHECKLIST, 60)
    # What starts it must not end it: that waits up to 10 seconds for the one before.
    time.sleep(12)
    machine.succeed(CHECKLIST)
    machine.picture("main")
    say("the text console starts main in its place")
    machine.keys("ctrl+alt+f2")
    time.sleep(2)
    machine.keys("ret", "5", "ret")
    machine.off()
    say("off")
    return builds


def other_start(machine, entry, build, check):
    # The menu draws itself some seconds after this, and a key before that is lost.
    machine.started("Loading graphical boot menu", 300)
    time.sleep(6)
    machine.keys(*["down"] * entry)
    machine.picture("menu")
    machine.keys("ret")
    machine.shell()
    machine.until(CHECKLIST, 300)
    machine.succeed(check)
    machine.until(RUNS.format(build))
    machine.succeed("findmnt -no SOURCE /iso | grep -x /dev/sda1 && ls /report | grep README")
    print(machine.succeed("cat /proc/cmdline; lsmod | grep -c nvidia || true"))
    time.sleep(3)
    machine.picture("desktop")
    # From the session, as the bar does. This shell is not at the computer and would need a password.
    machine.succeed("poisectl exec systemctl poweroff")
    machine.off()


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    image, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    qemu, firmware, mtools = nix("qemu_kvm"), nix("OVMF.fd"), nix("mtools")
    stick, disk = out / "stick.img", out / "disk.img"
    subprocess.run(["cp", "--reflink=auto", str(image), str(stick)], check=True)
    disk.write_bytes(os.urandom(64 * MIB))

    def digest():
        return hashlib.sha256(disk.read_bytes()).hexdigest()

    before = digest()
    machine = None
    try:
        machine = Machine(qemu, firmware, stick, disk, out, "try")
        builds = first_start(machine)
        others = [
            (1, "main", builds["main"], "test $LIVE_BUILD = main"),
            (2, "older", builds["try"], "test $LIVE_BUILD = try && ! modinfo nvidia && modinfo nouveau"),
        ]
        for entry, name, build, check in others:
            machine = Machine(qemu, firmware, stick, disk, out, f"entry-{name}")
            other_start(machine, entry, build, check)
            say(f"line {entry + 1} of the boot menu starts")
    finally:
        if machine and machine.process.poll() is None:
            machine.process.kill()
    assert digest() == before, "the computer's disk changed"
    say("the computer's disk is the same as before")
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(Path(__file__).parent))
    from report_partition import entries

    with open(stick, "rb") as file:
        _, start, _ = entries(file.read(512))[2]
    drive = f"{stick}@@{start * 512}"
    subprocess.run([mtools / "bin/mcopy", "-n", "-o", "-i", drive, "::*.txt", str(out)], check=True)
    for file in sorted(out.glob("poise-report-*.txt")):
        assert "SECRET123" not in file.read_text()
        say(f"{file} {file.stat().st_size // 1000} kB")


if __name__ == "__main__":
    main()
