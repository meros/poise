#!/usr/bin/env python3
"""Copies and drags text between real apps of several toolkits, on a Poise that nobody sees.

  nix-shell dev/exchange/shell.nix --run 'dev/try-exchange.py OUT [A-B...]'

Each pair of apps has a Poise, a home and a bus of its own, as in dev/record-apps.py. In both directions the
text is copied with Ctrl+C and pasted with Ctrl+V, and then dragged from one window to the other. The apps
are in dev/exchange/, and say in their title what came. `tab` drags a tab out of a browser's window.

OUT/A-B.log has every message, OUT/A-B.txt those of the clipboard and of dragging, in order. POISE_BIN is
the poise, by default target/debug/poise. Exit 0: all came.
"""

import importlib.util
import itertools
import os
import re
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
# Leaves no __pycache__ in the repo.
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("record_apps", HERE / "record-apps.py")
apps = importlib.util.module_from_spec(spec)
spec.loader.exec_module(apps)

PAGE = (HERE / "exchange/page.html").as_uri()
CHROMIUM = [*apps.APPS["chromium"][1:-1], "--disable-gpu"]
APPS = {
    "gtk": [sys.executable, HERE / "exchange/gtk.py", "gtk"],
    "qt": [sys.executable, HERE / "exchange/qt.py", "qt"],
    "chromium": ["chromium", *CHROMIUM, f"{PAGE}#chromium"],
    "firefox": ["firefox", "--no-remote", "--profile", "{home}/profile", f"{PAGE}#firefox"],
    "x11": [sys.executable, HERE / "exchange/gtk.py", "x11"],
}
SAID = re.compile(r"(->)?\s*(wl_data_(?:device|source|offer))[#@]\d+\.(\w+)\((.*)\)")
LEFT, CTRL, C, V = 272, 29, 46, 47


class Desk(apps.Desk):
    def titles(self):
        return [w.get("name") or "" for w in self.ipc.windows()]

    def place(self, name):
        for w in self.ipc.windows():
            if (w.get("name") or "").startswith((name + " ", name)):
                return w["rect"], w["id"]
        return None

    def point(self, name, part):
        """A point in the window of `name`: `part` of its width, in the middle of its height."""
        rect, _ = self.place(name)
        return int(rect["x"] + rect["width"] * part), rect["y"] + rect["height"] // 2

    def move(self, x, y):
        self.ipc.run(f"poise_motion_abs {x} {y}")
        time.sleep(0.03)

    def walk(self, start, end, steps=12):
        for i in range(steps + 1):
            self.move(*(round(a + (b - a) * i / steps) for a, b in zip(start, end, strict=True)))

    def button(self, down):
        self.ipc.run(f"poise_button {LEFT} {int(down)}")
        time.sleep(0.1)

    def chord(self, key):
        for code, down in ((CTRL, 1), (key, 1), (key, 0), (CTRL, 0)):
            self.ipc.run(f"poise_key {code} {down}")
        time.sleep(0.3)

    def focus(self, name):
        self.walk(self.point(name, 0.75), self.point(name, 0.8), 2)
        self.button(True)
        self.button(False)

    def came(self, title):
        # A browser puts its name behind.
        return apps.wait_for(lambda: any(t.startswith(title) for t in self.titles()), 10) is not None

    def copy(self, a, b):
        self.focus(a)
        self.chord(C)
        self.focus(b)
        self.chord(V)
        return self.came(f"{b} pasted: from {a}")

    def drag(self, a, b):
        start = self.point(a, 0.25)
        self.move(*start)
        self.button(True)
        end = self.point(b, 0.75)
        self.walk(start, (start[0] + 30, start[1] + 10), 6)
        time.sleep(0.3)
        self.walk((start[0] + 30, start[1] + 10), end)
        # It asks its page before it takes the drop.
        time.sleep(0.5)
        self.button(False)
        return self.came(f"{b} dropped: from {a}")


def try_pair(a, b, poise, out):
    """Returns what did not come."""
    name = f"{a}-{b}"
    with Desk(f"exchange-{a}-{b}", poise, out / f"{name}.poise.log") as desk:
        if desk.failed:
            return [desk.failed]
        logs = {}
        for app in (a, b):
            logs[app] = out / f"{name}.{app}.log"
            logs[app].unlink(missing_ok=True)
            more = {"GDK_BACKEND": "wayland", "QT_QPA_PLATFORM": "wayland", "GSK_RENDERER": "cairo"}
            if app == "x11":
                more = {"GDK_BACKEND": "x11", "DISPLAY": desk.x11(logs[app]), "GSK_RENDERER": "cairo"}
            if app == "firefox":
                (desk.home / "profile/user.js").write_text('user_pref("browser.aboutwelcome.enabled", false);\n'
                    'user_pref("datareporting.policy.dataSubmissionEnabled", false);\n')
            desk.start([str(p).format(home=desk.home) for p in APPS[app]], logs[app], WAYLAND_DEBUG="1", MOZ_ENABLE_WAYLAND="1", **more)
            if not apps.wait_for(lambda app=app: desk.place(app)):
                return [f"{app} did not open: {desk.titles()}"]
        time.sleep(2)
        missing = []
        for what, way in (("copied", desk.copy), ("dragged", desk.drag)):
            for one, other in ((a, b), (b, a)):
                if not way(one, other):
                    missing.append(f"{one} to {other}, {what}: {desk.titles()}")
        text = []
        for app, log in logs.items():
            text.append(f"# {app}")
            for line in log.read_text(errors="replace").splitlines():
                if found := SAID.search(line):
                    sent, interface, event, args = found.groups()
                    args = re.sub(r"\b\d+(\.\d+)?\b|[#@]\d+", "N", args)
                    entry = f"{'->' if sent else '  '} {interface}.{event}({args})"
                    if event != "motion" or text[-1] != entry:
                        text.append(entry)
        (out / f"{name}.txt").write_text("\n".join(text) + "\n")
        return missing


def try_tab(poise, out):
    with Desk("exchange-tab", poise, out / "tab.poise.log") as desk:
        if desk.failed:
            return [desk.failed]
        argv = ["chromium", *CHROMIUM, f"{PAGE}#one", f"{PAGE}#two"]
        desk.start([str(p).format(home=desk.home) for p in argv], out / "tab.log", WAYLAND_DEBUG="1")
        if not apps.wait_for(lambda: desk.place("two") or desk.place("one")):
            return [f"it did not open: {desk.titles()}"]
        time.sleep(3)
        rect = desk.ipc.windows()[0]["rect"]
        start = (rect["x"] + 130, rect["y"] + 20)
        desk.move(*start)
        desk.button(True)
        desk.walk(start, (start[0] + 60, start[1] + 10), 6)
        desk.walk((start[0] + 60, start[1] + 10), (start[0] + 300, start[1] + 300), 20)
        time.sleep(0.5)
        desk.button(False)
        two = apps.wait_for(lambda: len(desk.ipc.windows()) == 2, 10)
        return [] if two else [f"no window of its own: {desk.titles()}"]


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    out = Path(sys.argv[1]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    poise = Path(os.environ.get("POISE_BIN", apps.ROOT / "target/debug/poise")).resolve()
    if not poise.exists():
        sys.exit(f"no {poise}")
    pairs = ["-".join(p) for p in itertools.combinations(APPS, 2)] + ["tab"]
    chosen = sys.argv[2:] or pairs
    with ThreadPoolExecutor(3) as pool:
        runs = {p: pool.submit(try_tab, poise, out) if p == "tab" else pool.submit(try_pair, *p.split("-"), poise, out) for p in chosen}
        failed = 0
        for pair, run in runs.items():
            missing = run.result()
            failed += bool(missing)
            print(f"{pair}: " + ("; ".join(missing) or "all came"), flush=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
