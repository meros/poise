#!/usr/bin/env python3
"""Plays input devices to `poise --drm` on the virtual card, and takes them away (dev/run-vkms-devices.sh).

1. What each kind of device reports, through libinput, against expected.json.
2. Each order in which a console switch can happen, with and without poise-host: after it, every device that
   is plugged in types, clicks and turns again, one that went is gone, and no key or button is held.
3. With --from, the same after a live switch from another build, and back to it.
"""

import argparse
import contextlib
import json
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import uinput as ui

HERE = Path(__file__).resolve().parent
SEAT = os.environ.get("VKMS_SEAT", "seat-vkms")
BIN = Path(os.environ["POISE_BIN"]).parent
OUT = Path(os.environ.get("VKMS_OUT") or tempfile.mkdtemp(prefix="poise-vkms-devices."))
KEY_A, KEY_B = 30, 48
# The message type of `poisectl debug`.
INSPECT = 0x1000
NOTHING = {"keys": [], "buttons": []}
# Plain numbers: with acceleration a move depends on when it was made. The lid and the tablet mode run
# commands that do nothing.
CONFIG = """
input * accel_profile flat
input * pointer_accel 0
input type:touchpad tap enabled
input type:touchpad dwt disabled
"""
fails = []


def say(text):
    print(f"run-vkms-devices: {text}", flush=True)


def check(what, good, more=""):
    say(f"{'ok  ' if good else 'FAIL'} {what}{'' if good else f' {more}'}")
    if not good:
        fails.append(what)


def until(what, seconds=10.0):
    """Waits for `what()` to be true, and returns it."""
    end = time.monotonic() + seconds
    while True:
        value = what()
        if value or time.monotonic() > end:
            return value
        time.sleep(0.02)


def the_card():
    for path in sorted(Path("/sys/class/drm").glob("card*")):
        node = f"/dev/dri/{path.name}"
        if not re.fullmatch(r"card\d+", path.name) or not re.search("/faux/|vkms", str((path / "device").resolve())):
            continue
        seat = subprocess.run(["udevadm", "info", "--query=property", "--property=ID_SEAT", "--value", node],
                              capture_output=True, text=True).stdout.strip()
        if seat == SEAT:
            return node
    sys.exit("run-vkms-devices: no virtual card")


class Poise:
    """A running Poise, alone or under poise-host."""

    def __init__(self, card, hosted, builds):
        self.hosted, self.dir = hosted, Path(tempfile.mkdtemp(prefix="poise-devices-"))
        self.recording = OUT / f"input-{'hosted' if hosted else 'direct'}.jsonl"
        self.recording.unlink(missing_ok=True)
        config = self.dir / "config"
        config.write_text(CONFIG)
        # poise-host runs Poise by this path: another build behind it is an upgrade.
        self.link, self.ipc = self.dir / "poise", self.dir / "ipc.sock"
        self.run_build(builds[0])
        self.socket = self.dir / "wayland-vkms"
        command = [self.link, "--drm", "--seat", SEAT, "--drm-device", card, "--no-startup", "--config", config,
                   "--ipc-socket", self.ipc, "--record-input", self.recording]
        self.ctl = [BIN / "poise-host", "--admin-socket", f"{self.socket}.host", "ctl"]
        if hosted:
            command = [BIN / "poise-host", "--seat", "--allow-device", card, "--udev-seat", SEAT, "--probation", "0",
                       "--socket", self.socket, "--", *command]
        env = {k: v for k, v in os.environ.items() if k not in ("WAYLAND_DISPLAY", "DISPLAY", "SWAYSOCK")}
        env |= {"XDG_RUNTIME_DIR": str(self.dir), "XDG_STATE_HOME": str(OUT / "state"), "LIBSEAT_BACKEND": "noop",
                "POISE_SYSTEMD_SESSION": "0", "POISE_LOG_JOURNAL": "0", "POISE_LOG": "info,poise_backend=debug,poise_devices=debug"}
        log = open(OUT / f"{'hosted' if hosted else 'direct'}.log", "wb")
        self.process = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        self.root = subprocess.Popen(["sudo", "-n", sys.executable, HERE / "logind.py"], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, text=True)
        self.pid = self.ready(None)

    def run_build(self, build):
        new = self.dir / "next"
        new.symlink_to(build)
        new.rename(self.link)

    def ready(self, old):
        def look():
            assert self.process.poll() is None, "Poise ended"
            if not self.hosted:
                return self.ask("nop") and self.process.pid
            s = self.status()
            return s.get("ready") and s.get("poise_pid") != old and self.ask("nop") and s["poise_pid"]
        pid = until(look, 90)
        assert pid, "Poise did not start"
        return pid

    def status(self):
        out = subprocess.run([*self.ctl, "status"], capture_output=True, text=True).stdout
        return json.loads(out) if out else {}

    def ask(self, text, kind=0):
        """What swaymsg does. None when Poise does not answer."""
        with contextlib.suppress(OSError, struct.error), socket.socket(socket.AF_UNIX) as s:
            s.settimeout(20)
            s.connect(str(self.ipc))
            s.sendall(b"i3-ipc" + struct.pack("=II", len(text), kind) + text.encode())
            head = s.recv(14, socket.MSG_WAITALL)
            return json.loads(s.recv(struct.unpack("=6xII", head)[0], socket.MSG_WAITALL))
        return None

    def held(self):
        """None when an older build cannot tell."""
        return (self.ask("input", INSPECT) or {}).get("held")

    def inputs(self):
        return sorted({d["name"] for d in self.ask("", 100) or [] if d["name"].startswith("poise test")})

    def session(self):
        dump = subprocess.run([BIN / "poisectl", "-s", self.ipc, "debug", "dump"], capture_output=True, text=True).stdout
        return json.loads(dump)["backend"]["state"] if dump else {}

    def events(self):
        """All events so far, with the name of the device of each."""
        names, events = {}, []
        # Poise may be in the middle of the last line.
        whole = self.recording.read_text().rpartition("\n")[0] if self.recording.exists() else ""
        for line in whole.splitlines():
            event = json.loads(line)
            kind, more = next(iter(event["input"].items())) if isinstance(event["input"], dict) else (event["input"], {})
            if kind == "Added":
                names[event["device"]] = more["name"].removeprefix("poise test ")
            events.append((names.get(event["device"]), kind, more))
        return events

    # What happens to the session.

    def stop(self):
        os.kill(self.pid, signal.SIGSTOP)

    def go_on(self):
        os.kill(self.pid, signal.SIGCONT)

    def _root(self, order):
        self.root.stdin.write(f"{order} {self.pid}\n")
        self.root.stdin.flush()
        assert self.root.stdout.readline().startswith("ok"), order

    def take(self):
        self._root("take")

    def give(self):
        self._root("give")

    def tell(self, here):
        if self.hosted:
            subprocess.run([*self.ctl, "session", "back" if here else "away"], check=True, capture_output=True)
        else:
            # It answers once it runs again.
            asked = threading.Thread(target=self.ask, args=(f"poise_test_session {'resume' if here else 'pause'}",))
            asked.start()
            asked.join(0.1)

    def switch(self, build):
        old = self.pid
        self.run_build(build)
        subprocess.run([*self.ctl, "switch"], check=True, capture_output=True)
        self.pid = self.ready(old)
        runs = Path(f"/proc/{self.pid}/exe").resolve()
        check(f"the new Poise is {build}", runs == Path(build).resolve(), runs)

    def end(self):
        self.go_on()
        self.process.terminate()
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            check("Poise ends when it is told to", False)
        self.root.stdin.close()
        self.root.wait()


# 1. What the devices report.

def summary(events):
    """Short, and the same whenever the same is played: moves of one kind are added up."""
    lines = []
    for kind, more in events:
        if kind == "Gesture":
            kind, more = f"{more[0]} {next(iter(more[1]))}", next(iter(more[1].values()))
            if "delta" in more:
                more = {"x": more["delta"]["x"], "y": more["delta"]["y"], "scale": more["scale"], "turned": more["rotation"]}
        elif kind in ("Touch", "Pen", "Scroll", "Motion"):
            if more == "Frame":
                continue
            if kind == "Touch":
                name, more = next(iter(more.items()))
                kind = f"Touch {name} {more['slot']}"
                more = dict(zip("xy", more.get("at", []), strict=False))
            elif kind == "Pen":
                action = more["action"]
                axes = {k: v for k, v in more["axes"].items() if v is not None}
                tool = {k for k, v in more["tool"].items() if v is True}
                kind = f"Pen {json.dumps(action)} {more['tool']['kind']} {sorted(tool)}"
                more = dict(zip("xy", more["at"], strict=True))
                more |= {k: v for k, v in axes.items() if not isinstance(v, list)}
                more |= {f"{k}{i}": n for k, v in axes.items() if isinstance(v, list) for i, n in enumerate(v)}
            elif kind == "Scroll":
                kind = f"Scroll {more['source']}"
                more = {f"{way} {k}": v for way in ("horizontal", "vertical") if more[way]
                        for k, v in more[way].items() if v is not None}
            else:
                more = {"x": more["by"][0], "y": more["by"][1], "plain x": more["unaccelerated"][0],
                        "plain y": more["unaccelerated"][1]}
        elif kind == "Added":
            more = {k: v for k, v in more.items() if k != "builtin"}
            kind, more = f"Added {json.dumps(more)}", {}
        else:
            kind, more = f"{kind} {json.dumps(more)}", {}
        adds = ("Scroll", "Motion", "Swipe Update", "Pinch Update")
        if lines and lines[-1][0] == kind and more and kind.startswith((*adds, "Touch Motion", 'Pen "Move"')):
            for key, value in more.items():
                before = lines[-1][1].get(key, 0)
                lines[-1][1][key] = before + value if kind.startswith(adds) and key != "scale" else value
        else:
            lines.append((kind, dict(more)))
    return [[kind, {k: round(v, 3) for k, v in more.items()}] for kind, more in lines]


def alike(a, b):
    """The same steps, and numbers that differ by less than 2 % or 0.02."""
    return len(a) == len(b) and all(
        x[0] == y[0] and x[1].keys() == y[1].keys()
        and all(abs(v - y[1][k]) <= max(0.02, abs(v) * 0.02) for k, v in x[1].items())
        for x, y in zip(a, b, strict=True))


def play(devices):
    """What is done with each device: name -> a function that does it."""
    wait = time.sleep

    def keys(d):
        for code in (KEY_A, 125, 1):
            d.press(code, True)
            d.press(code, False)

    def mouse(d):
        for x, y in [(5, 0), (-3, 7), (0, -2)]:
            d.say((ui.REL, 0, x), (ui.REL, 1, y))
        d.press(ui.BTN_RIGHT, True)
        d.press(ui.BTN_RIGHT, False)
        # A whole step down, half a step and back, a step to the right.
        d.say((ui.REL, ui.WHEEL_FINE, -120), (ui.REL, ui.WHEEL, -1))
        wait(0.6)
        d.say((ui.REL, ui.WHEEL_FINE, 60))
        d.say((ui.REL, ui.WHEEL_FINE, -60))
        wait(0.6)
        d.say((ui.REL, ui.HWHEEL_FINE, 120), (ui.REL, ui.HWHEEL, 1))

    def pad(d):
        f = ui.Fingers(d, True)
        f.slide({0: (1500, 1200)}, {0: (20, 10)}, 20)
        f.lift(0)
        wait(0.4)
        f.put({0: (2000, 1000)})
        wait(0.03)
        f.lift(0)
        wait(0.5)
        f.slide({0: (1500, 600), 1: (2300, 600)}, {0: (0, 30), 1: (0, 30)}, 30)
        f.lift(0, 1)
        wait(0.5)
        f.slide({0: (1200, 800), 1: (1900, 800), 2: (2600, 800)}, {i: (30, 0) for i in range(3)}, 25)
        f.lift(0, 1, 2)
        wait(0.5)
        f.slide({0: (1900, 1200), 1: (2200, 1300)}, {0: (-30, 0), 1: (30, 0)}, 30)
        f.lift(0, 1)
        wait(0.5)

    def screen(d):
        f = ui.Fingers(d, False)
        f.slide({0: (300, 200)}, {0: (30, 20)}, 10)
        f.put({0: (600, 400), 1: (1500, 1000)})
        f.lift(0)
        f.lift(1)

    def pen(d):
        where = [(ui.ABS, ui.ABS_X, 5000), (ui.ABS, ui.ABS_Y, 2500)]
        d.say((ui.KEY, ui.BTN_TOOL_PEN, 1), *where, (ui.ABS, ui.ABS_DISTANCE, 50), (ui.ABS, ui.ABS_TILT_X, 30),
              (ui.ABS, ui.ABS_TILT_Y, -20))
        wait(0.05)
        d.say((ui.KEY, ui.BTN_TOUCH, 1), (ui.ABS, ui.ABS_DISTANCE, 0), (ui.ABS, ui.ABS_PRESSURE, 400))
        for i in range(1, 11):
            wait(0.01)
            d.say((ui.ABS, ui.ABS_X, 5000 + i * 500), (ui.ABS, ui.ABS_Y, 2500 + i * 250), (ui.ABS, ui.ABS_PRESSURE, 400 + i * 30))
        d.press(ui.BTN_STYLUS, True)
        d.press(ui.BTN_STYLUS, False)
        d.say((ui.KEY, ui.BTN_TOUCH, 0), (ui.ABS, ui.ABS_PRESSURE, 0), (ui.ABS, ui.ABS_DISTANCE, 40))
        d.say((ui.KEY, ui.BTN_TOOL_PEN, 0))

    def switches(d):
        d.say((ui.SW, ui.LID, 0))
        d.say((ui.SW, ui.TABLET_MODE, 1))
        d.say((ui.SW, ui.TABLET_MODE, 0))

    does = {"keyboard": keys, "mouse": mouse, "touchpad": pad, "touchscreen": screen, "pen": pen, "switches": switches}
    # Side by side: each has its own place in the record. The lid is the first, as it turns the touchpad off,
    # and the touchscreen the second, as a pen near one turns it off.
    for name in ("switches", "touchscreen"):
        does.pop(name)(devices[name])
        wait(0.3)
    threads = [threading.Thread(target=does[n], args=(devices[n],)) for n in does]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    wait(1.0)


def reports(poise, devices, update):
    play(devices)
    for device in devices.values():
        device.unplug()
    until(lambda: not poise.inputs())
    events = poise.events()
    got = {name: summary([(k, m) for n, k, m in events if n == name]) for name in devices}
    (OUT / "reported.json").write_text(json.dumps(got, indent=1) + "\n")
    expected = HERE / "expected.json"
    if update:
        # /poise may be read only for us: the caller takes it from the folder of the results.
        say("wrote reported.json, to be copied to dev/devices/expected.json")
        return
    want = json.loads(expected.read_text()) if expected.exists() else {}
    for name in devices:
        same = alike(want.get(name, []), got[name])
        check(f"{name}: reports what it did", same)
        if not same:
            for w, g in zip(want.get(name, []) + [None] * 99, got[name] + [None] * 99, strict=False):
                if w is None and g is None:
                    break
                if w is None or g is None or not alike([w], [g]):
                    say(f"     expected {json.dumps(w)}\n                       got      {json.dumps(g)}")


def plugin(p):
    """libinput runs the plugins in /etc/libinput/plugins (plugin.lua makes this keyboard's A a B)."""
    odd = ui.keyboard("odd keyboard", 7)
    until(lambda: odd.name in p.inputs())

    def keys():
        odd.press(KEY_A, True)
        odd.press(KEY_A, False)
        time.sleep(0.1)
        return {m["code"] for n, k, m in p.events() if n == "odd keyboard" and k == "Key"}

    heard = until(keys)
    check("a plugin of libinput's changes what a keyboard says", heard == {KEY_B}, heard)
    odd.unplug()
    until(lambda: odd.name not in p.inputs())


# 2. Every way to go away and come back.

def orders(p):
    """Name -> what happens before `middle` runs (something changes while away), and after it."""
    def word(here):
        return lambda: p.tell(here)
    pause = lambda seconds: lambda: time.sleep(seconds)  # noqa: E731
    return {
        "untold": ([p.take], [p.give]),
        "untold, Poise held": ([p.stop, p.take], [p.give, p.go_on]),
        "untold twice": ([p.take, p.give, p.take], [p.give]),
        "revoked, then told": ([p.take, word(False)], [p.give, word(True)]),
        "told, then revoked": ([word(False), p.take], [p.give, word(True)]),
        "told of the way back before the card": ([p.take, word(False)], [word(True), p.give]),
        "the word comes when all is over": ([p.take], [p.give, word(False), word(True)]),
        "told and revoked, Poise held": ([p.stop, p.take, word(False), pause(1.2)], [p.give, word(True), p.go_on]),
        "told, and untold right after": ([p.take, word(False)], [p.give, word(True), p.take, p.give]),
        "only told": ([word(False)], [word(True)]),
    }


def works(p, desk):
    """Every device there, each does something, nothing is held. Returns what is wrong."""
    names = sorted(d.name for d in desk.values())
    if not until(lambda: p.session().get("session_active") and not p.session().get("gpu_restoring") and p.inputs() == names):
        return f"devices {p.inputs()}, expected {names}, {p.session()}"
    for short, device in desk.items():
        code = ui.BTN_LEFT if short == "mouse" else KEY_A
        kind = "Button" if short == "mouse" else "Key"

        def heard(since):
            new = [(k, m) for n, k, m in p.events()[since:] if n == short]
            return (kind, {"code": code, "pressed": True}) in new and (kind, {"code": code, "pressed": False}) in new

        def tries(short=short, device=device):
            since = len(p.events())
            device.press(code, True)
            device.press(code, False)
            return until(lambda: heard(since), 0.5)

        if not until(tries, 8):
            return f"the {short} does nothing"
    if not until(lambda: p.held() in (None, NOTHING), 2):
        return f"held: {p.held()}"
    return ""


def away_and_back(p, desk, label, names=None):
    def nothing():
        pass

    def unplug():
        desk.pop("mouse").unplug()

    def plug():
        desk["second"] = ui.keyboard("second", 7)

    for name, (before, after) in orders(p).items():
        if names and name not in names:
            continue
        for what, middle in {"": nothing, ", the mouse is unplugged meanwhile": unplug,
                             ", a keyboard is plugged in meanwhile": plug}.items():
            # A key and a button are down when it begins.
            desk["keyboard"].press(KEY_A, True)
            desk["mouse"].press(ui.BTN_LEFT, True)
            until(lambda: p.held() == {"keys": [KEY_A], "buttons": [ui.BTN_LEFT]}, 3)
            for step in (*before, middle, *after):
                step()
            desk["keyboard"].press(KEY_A, False)
            if "mouse" in desk:
                desk["mouse"].press(ui.BTN_LEFT, False)
            wrong = works(p, desk)
            check(f"{label}: {name}{what}", not wrong, wrong)
            if wrong:
                # The next one starts from a session that works.
                p.tell(False)
                p.tell(True)
            if "second" in desk:
                desk.pop("second").unplug()
            if "mouse" not in desk:
                desk["mouse"] = ui.mouse()
            until(lambda: p.inputs() == sorted(d.name for d in desk.values()), 5)


def sleeps(p, desk):
    """After a sleep the kernel may have made the devices of a hub anew."""
    desk["keyboard"].press(KEY_A, True)
    desk["mouse"].press(ui.BTN_LEFT, True)
    for d in desk.values():
        d.unplug()
    desk |= {"keyboard": ui.keyboard(), "mouse": ui.mouse()}
    p.ask("poise_test_session sleep")
    wrong = works(p, desk)
    check("after a sleep that made the devices anew", not wrong, wrong)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--from", dest="old", type=Path)
    parser.add_argument("--only", choices=["direct", "hosted"])
    parser.add_argument("--update", action="store_true")
    args = parser.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    card, mine = the_card(), BIN / "poise"

    for hosted in (False, True):
        mode = "under poise-host" if hosted else "alone"
        if args.only and hosted != (args.only == "hosted"):
            continue
        began = time.monotonic()
        desk = {"keyboard": ui.keyboard(), "mouse": ui.mouse()}
        rest = {}
        if not hosted:
            rest = {"touchpad": ui.touchpad(), "touchscreen": ui.touchscreen(), "pen": ui.pen(), "switches": ui.switches()}
            # Closed before Poise starts.
            rest["switches"].say((ui.SW, ui.LID, 1))
        # udev has to know them first, or they come as plugged in.
        subprocess.run(["udevadm", "settle"], check=True)
        builds = [args.old / "bin/poise", mine] if hosted and args.old else [mine]
        p = Poise(card, hosted, builds)
        try:
            everything = {**desk, **rest}
            names = sorted(d.name for d in everything.values())
            check(f"{mode}: the devices are known without a key", until(lambda: p.inputs() == names), p.inputs())
            if rest:
                closed = ("switches", "Switch", {"switch": "Lid", "on": True})
                check(f"{mode}: a lid that is closed at the start is known", until(lambda: closed in p.events(), 3))
                reports(p, everything, args.update)
                plugin(p)
                desk = {"keyboard": ui.keyboard(), "mouse": ui.mouse()}
                until(lambda: len(p.inputs()) == 2)
            if len(builds) > 1:
                few = ["untold", "revoked, then told", "told and revoked, Poise held"]
                away_and_back(p, desk, "the build before", few)
                p.switch(mine)
                away_and_back(p, desk, "after the switch from it", few)
                p.switch(builds[0])
                away_and_back(p, desk, "after the switch back to it", few)
            else:
                away_and_back(p, desk, mode)
                sleeps(p, desk)
        finally:
            p.end()
            for d in desk.values():
                d.unplug()
        say(f"     {mode}: {time.monotonic() - began:.0f} s")
    say(f"output in {OUT}")
    if fails:
        sys.exit(f"run-vkms-devices: FAIL: {len(fails)} checks failed")
    say("PASS")


main()
