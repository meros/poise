#!/usr/bin/env python3
"""Runs real apps on a Poise that nobody sees, and writes down what each is told about its windows.

  nix develop -c dev/record-apps.py OUT [APP...]     default: every app that is found
  dev/record-apps.py --compare BEFORE AFTER          what differs between two such folders

For a change to a protocol that every app uses: record with the build before it and with the one after
it, and look at each line that differs. Each app has a Poise, a home, a runtime folder and a session bus
of its own, and no system bus, so nothing reaches your session or your files. Drawing is in software.

Each app opens, is resized, goes to fullscreen and back, gets a click, a right click (a menu) and Escape, goes
out of sight and back, and is asked to close. OUT/APP.txt has the messages of the shell protocols for each
step, and whether the app was still there. OUT/APP.log has every message.

POISE_BIN is the poise, by default target/debug/poise. Apps come from PATH and from RECORD_APPS_PATH.
"""

import argparse
import difflib
import json
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = """
default_border none
poise_reduced_motion on
output * resolution 1280x720
"""
# Programs that are asked for on the bus are not started: they would outlive the app.
BUS = """<busconfig><type>session</type><listen>unix:tmpdir=/nonexistent</listen><policy context="default">
<allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"""
# {home} is the app's own home.
APPS = {
    "foot": ["foot", "--config=/dev/null"],
    "alacritty": ["alacritty"],
    "mpv": ["mpv", "--no-config", "--ao=null", "--vo=wlshm", "--force-window", "av://lavfi:testsrc=size=640x360"],
    "gtk3": ["gtk3-widget-factory"],
    "gtk4": ["gtk4-demo"],
    "zenity": ["zenity", "--question", "--text=ok?"],
    "qt": ["kcalc"],
    "firefox": ["firefox", "--no-remote", "--profile", "{home}/profile", "about:support"],
    "chromium": [
        "google-chrome-stable",
        "--user-data-dir={home}/profile",
        "--ozone-platform=wayland",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-sync",
        "--disable-background-networking",
        "--password-store=basic",
        "about:blank",
    ],
    "x11": ["xterm"],
    "posture": ["posture"],
}
# These draw late, or say something a while after the pointer came to rest.
SLOW = {"firefox", "chromium", "posture", "qt", "gtk4"}
# Where a right click opens a menu, if not in the middle, and the key to hold for it.
MENU = {"gtk3": ((150, 78), None), "x11": ((640, 360), 29)}
SHELL = re.compile(
    r"\b(xdg_surface|xdg_toplevel|xdg_popup|zxdg_toplevel_decoration_v1|zwlr_layer_surface_v1|ext_session_lock_v1"
    r"|ext_session_lock_surface_v1|wl_display)[#@]\d+"
    r"\.(configure|configure_bounds|wm_capabilities|close|closed|popup_done|repositioned|locked|finished|error)"
    # The Rust library puts a comma ahead of what is sent.
    r"(?:, )?\((.*)\)"
)
LIST = re.compile(r"(?<!array)\[([\d, ]*)\]")
BTN_LEFT, BTN_RIGHT, ESCAPE = 0x110, 0x111, 1


class Ipc:
    """The i3 protocol, which Poise speaks."""

    def __init__(self, path):
        self.path = path

    def ask(self, kind, text=""):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(30)
            s.connect(str(self.path))
            body = text.encode()
            s.sendall(b"i3-ipc" + struct.pack("=II", len(body), kind) + body)
            head = self.read(s, 14)
            return json.loads(self.read(s, struct.unpack("=II", head[6:])[0]))

    @staticmethod
    def read(s, size):
        data = b""
        while len(data) < size:
            more = s.recv(size - len(data))
            if not more:
                raise ConnectionError("Poise is gone")
            data += more
        return data

    def run(self, command):
        return self.ask(0, command)

    def windows(self):
        found = []

        def walk(node):
            if node.get("app_id") or node.get("window_properties"):
                found.append(node)
            for child in node.get("nodes", []) + node.get("floating_nodes", []):
                walk(child)

        walk(self.ask(4))
        return found


def wait_for(what, limit=60):
    until = time.monotonic() + limit
    while time.monotonic() < until:
        if got := what():
            return got
        time.sleep(0.05)
    return None


def plain(line):
    """A message without what differs from run to run: its time, ids and serials."""
    found = SHELL.search(line)
    if not found or "->" in line.split(found[0])[0]:
        return None
    interface, name, args = found.groups()
    if interface == "xdg_surface":
        args = ""
    elif interface in ("zwlr_layer_surface_v1", "ext_session_lock_surface_v1") and name == "configure":
        args = args.split(",", 1)[1].strip()
    return f"{interface}.{name}({LIST.sub(numbers, args)})"


def numbers(found):
    """A list of numbers, which the Rust library prints byte by byte. Their order means nothing."""
    data = bytes(int(b) for b in found[1].split(",") if b.strip())
    return str(sorted(struct.unpack(f"={len(data) // 4}I", data)))


class Desk:
    """A Poise with a home, a runtime folder and a session bus of its own, and what runs on it."""

    def __init__(self, name, poise, log):
        self.name, self.poise, self.poise_log = name, poise, log
        self.started, self.failed, self.server = [], None, None

    def __enter__(self):
        self.folder = tempfile.TemporaryDirectory(prefix=f"{self.name}-")
        tmp = Path(self.folder.name)
        self.home, self.runtime = tmp / "home", tmp / "run"
        self.home.mkdir()
        (self.home / "profile").mkdir()
        self.runtime.mkdir(mode=0o700)
        self.env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("WAYLAND_DISPLAY", "DISPLAY", "SWAYSOCK", "I3SOCK", "DBUS_SESSION_BUS_ADDRESS")
            and not k.startswith("POISE_")
        }
        self.env |= {
            "HOME": str(self.home),
            "XDG_RUNTIME_DIR": str(self.runtime),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "XDG_STATE_HOME": str(self.home / ".local/state"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "DBUS_SYSTEM_BUS_ADDRESS": "unix:path=/nonexistent",
            "GSETTINGS_BACKEND": "memory",
            "LIBGL_ALWAYS_SOFTWARE": "1",
            "NO_AT_BRIDGE": "1",
            "GIO_USE_VFS": "local",
        }
        try:
            self.failed = self.begin(tmp)
        except BaseException:
            self.__exit__()
            raise
        return self

    def begin(self, tmp):
        config, bus = tmp / "config", tmp / "bus.conf"
        config.write_text(CONFIG + "xwayland disable\n")
        bus.write_text(BUS)
        self.ipc = Ipc(self.runtime / "ipc")
        args = ["--offscreen", "--config", config, "--socket", "wayland-record", "--ipc-socket", self.ipc.path]
        self.server = self.start([self.poise, *args], self.poise_log)
        if not wait_for(lambda: self.ipc.path.exists() and (self.runtime / "wayland-record").exists()):
            return "Poise did not start"
        self.env["WAYLAND_DISPLAY"] = "wayland-record"
        self.env["SWAYSOCK"] = str(self.ipc.path)
        # Not with dbus-run-session: what is started later for the same app needs the bus too.
        address = f"unix:path={self.runtime}/bus"
        self.start(["dbus-daemon", f"--config-file={bus}", f"--address={address}", "--nofork"], self.poise_log)
        wait_for((self.runtime / "bus").exists, 10)
        self.env["DBUS_SESSION_BUS_ADDRESS"] = address
        return None

    def start(self, argv, log, **more):
        with open(log, "ab") as to:
            p = subprocess.Popen(
                argv,
                env=self.env | more,
                cwd=self.home,
                stdin=subprocess.DEVNULL,
                stdout=to,
                stderr=to,
                start_new_session=True,
            )
        self.started.append(p)
        return p

    def x11(self, log):
        """Starts what X11 apps need, and returns their DISPLAY."""
        display = next(f":{n}" for n in range(700 + os.getpid() % 200, 2000) if Desk.take(n))
        self.start(["xwayland-satellite", display], log, WAYLAND_DEBUG="1")
        wait_for(lambda: Path(f"/tmp/.X11-unix/X{display[1:]}").exists(), 10)
        return display

    taken, lock = set(), threading.Lock()

    @classmethod
    def take(cls, number):
        with cls.lock:
            free = number not in cls.taken and not Path(f"/tmp/.X11-unix/X{number}").exists()
            cls.taken.add(number)
            return free

    def __exit__(self, *_):
        for p in reversed(self.started):
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait()
        self.folder.cleanup()


def record(name, command, poise, out):
    """Returns one line on how it went."""
    with Desk(f"record-{name}", poise, out / f"{name}.poise.log") as desk:
        if desk.failed:
            return desk.failed
        log = out / f"{name}.log"
        log.unlink(missing_ok=True)
        argv = [a.format(home=desk.home) for a in command]
        if name == "x11":
            app = desk.start(argv, out / "x11.app.log", DISPLAY=desk.x11(log))
        else:
            app = desk.start(argv, log, WAYLAND_DEBUG="1")
        return drive(name, desk.ipc, desk.server, app, log, out, lambda *argv: desk.start(argv, log, WAYLAND_DEBUG="1"))


def drive(name, ipc, server, app, log, out, run):
    rest = 1.5 if name in SLOW else 0.7
    text, read = [], 0

    def step(what, *commands):
        nonlocal read
        for command in commands:
            ipc.run(command)
            time.sleep(0.05)
        # Until nothing was said for a while.
        size, since, until = -1, time.monotonic(), time.monotonic() + 8
        while time.monotonic() < until and time.monotonic() - since < rest:
            lines = len(shell_lines(log))
            if lines != size:
                size, since = lines, time.monotonic()
            time.sleep(0.1)
        lines = shell_lines(log)
        text.append(what)
        text.extend(f"    {line}" for line in lines[read:])
        read = len(lines)

    def click(button, x=640, y=360):
        return [f"poise_motion_abs {x} {y}", f"poise_button {button} 1", f"poise_button {button} 0"]

    def key(code):
        return [f"poise_key {code} 1", f"poise_key {code} 0"]

    if name == "posture":
        if not wait_for(lambda: any("zwlr_layer_surface_v1.configure" in s for s in shell_lines(log))):
            return "no panel came"
        time.sleep(3)
        step("start")
        step("a click on the bar", *click(BTN_LEFT, 1240, 12))
        step("Escape", *key(ESCAPE))
        step("another scale", "output * scale 1.5")
        step("and back", "output * scale 1")
        run("posture", "launcher")
        time.sleep(1)
        step("the launcher")
        step("Escape", *key(ESCAPE))
        run("posture", "page", ":look")
        time.sleep(1)
        step("the settings")
        step("Escape", *key(ESCAPE), *key(ESCAPE))
        run("posture", "lock")
        time.sleep(2)
        step("the lock")
        step("another scale behind it", "output * scale 1.5")
        step("and back", "output * scale 1")
    else:
        if not wait_for(ipc.windows):
            return "no window came"
        time.sleep(3 if name in SLOW else 0.5)
        step("open")
        step("floating", "floating enable")
        step("700 x 500", "resize set 700 px 500 px")
        step("600 x 450", "resize set 600 px 450 px")
        step("tiled", "floating disable")
        step("fullscreen", "fullscreen enable")
        step("no fullscreen", "fullscreen disable")
        step("a click", *click(BTN_LEFT))
        (x, y), hold = MENU.get(name, ((640, 360), None))
        menu = click(BTN_RIGHT, x, y)
        # The menus of the oldest X11 apps are open only while the button is down.
        if hold:
            step("a right click", f"poise_key {hold} 1", *menu[:2])
            step("let go", menu[2], f"poise_key {hold} 0")
        else:
            step("a right click", *menu)
        step("Escape", *key(ESCAPE))
        step("out of sight", "workspace 2")
        step("in sight", "workspace 1")
    there = "there" if app.poll() is None else "gone"
    step("asked to close", "kill")
    if name != "posture":
        wait_for(lambda: app.poll() is not None or not ipc.windows(), 10)
        closed = "closed" if not ipc.windows() else "still open"
        text.append(f"before it was asked to close: {there}. Then: {closed}")
    text.append("Poise: " + ("runs" if server.poll() is None else "ENDED"))
    (out / f"{name}.txt").write_text("\n".join(text) + "\n")
    errors = [line for line in text if "wl_display.error" in line]
    return errors[0].strip() if errors else text[-2] if name != "posture" else text[-1]


def shell_lines(log):
    return [p for line in log.read_text(errors="replace").splitlines() if (p := plain(line))]


def compare(before, after):
    differs = 0
    names = {p.name for folder in (before, after) for p in folder.glob("*.txt")}
    for name in sorted(names):
        texts = [(f / name).read_text().splitlines() if (f / name).exists() else [] for f in (before, after)]
        diff = list(difflib.unified_diff(*texts, f"before/{name}", f"after/{name}", lineterm="", n=2))
        print("\n".join(diff) if diff else f"{name}: the same, {len(texts[0])} lines")
        differs += bool(diff)
    return 1 if differs or not names else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--compare", nargs=2, type=Path, metavar=("BEFORE", "AFTER"))
    parser.add_argument("out", nargs="?", type=Path)
    parser.add_argument("apps", nargs="*", choices=[*APPS, []])
    args = parser.parse_args()
    if args.compare:
        sys.exit(compare(*args.compare))
    if not args.out:
        parser.error("OUT is missing")
    args.out.mkdir(parents=True, exist_ok=True)
    os.environ["PATH"] = os.pathsep.join(filter(None, [os.environ.get("RECORD_APPS_PATH"), os.environ["PATH"]]))
    poise = Path(os.environ.get("POISE_BIN", ROOT / "target/debug/poise")).resolve()
    if not poise.exists():
        sys.exit(f"no {poise}")
    chosen = {n: c for n, c in APPS.items() if not args.apps or n in args.apps}
    missing = [n for n, c in chosen.items() if not shutil.which(c[0])]
    # A few at a time: each draws in software, and a slow app is told other things.
    with ThreadPoolExecutor(4) as pool:
        runs = {
            n: pool.submit(record, n, c, poise, args.out.resolve())
            # The slow ones first, or they would be waited for alone.
            for n, c in sorted(chosen.items(), key=lambda at: at[0] not in SLOW)
            if n not in missing
        }
        for name, run in runs.items():
            print(f"{name}: {run.result()}")
    for name in missing:
        print(f"{name}: not on this computer")


if __name__ == "__main__":
    main()
