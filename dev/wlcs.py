#!/usr/bin/env python3
"""Run the tests of WLCS that match a filter, each in a process of its own. dev/run-wlcs.sh calls it."""

import os
import re
import subprocess
import sys
import tempfile
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# A guard against a hang, and no measure of speed: a test takes under a second.
LIMIT = 60 * float(os.environ.get("POISE_TEST_TIMEOUT_SCALE", "1"))


def tests_in(listing):
    """The names in what `--gtest_list_tests` prints: a line for each group, then its tests, indented.
    Not those that WLCS itself has turned off."""
    names, group = [], None
    for line in listing.splitlines():
        name = line.split("#")[0].strip()
        if re.fullmatch(r"[\w/]+\.", name) and not line.startswith(" "):
            group = name
        elif group and line.startswith("  ") and name and "DISABLED_" not in group + name:
            names.append(group + name)
    return names


def verdict(output, code):
    """What became of one test: passed, failed, skipped, crashed or hung (`code` is None)."""
    if code is None:
        return "hung"
    if re.search(r"^\[\s*SKIP(PED)?\s*\]", output, re.M):
        return "skipped"
    if re.search(r"^\[\s*FAILED\s*\]", output, re.M):
        return "failed"
    if code == 0 and re.search(r"^\[\s*OK\s*\]", output, re.M):
        return "passed"
    return "crashed"


def environment(runtime):
    """Nothing in it leads to the session around us."""
    away = {"WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS"}
    env = {name: value for name, value in os.environ.items() if name not in away}
    return env | {"XDG_RUNTIME_DIR": runtime, "LIBGL_ALWAYS_SOFTWARE": "1"}


def run(command, name, out):
    began = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="wlcs-") as runtime:
        # A file, not a pipe: what a hanging test has printed is kept.
        log = out / (name.replace("/", "_") + ".log")
        with log.open("wb") as file:
            try:
                code = subprocess.run(
                    [*command, f"--gtest_filter={name}"],
                    stdin=subprocess.DEVNULL,
                    stdout=file,
                    stderr=subprocess.STDOUT,
                    env=environment(runtime),
                    timeout=LIMIT,
                ).returncode
            except subprocess.TimeoutExpired:
                code = None
    return verdict(log.read_text(errors="replace"), code), time.monotonic() - began


def main():
    wlcs, library, pattern = sys.argv[1:]
    command = [wlcs, library]
    listing = subprocess.run(
        [*command, "--gtest_list_tests", f"--gtest_filter={pattern}"],
        check=True,
        capture_output=True,
        text=True,
    )
    names = tests_in(listing.stdout)
    if not names:
        sys.exit(f"no test matches {pattern}")
    out = Path(os.environ.get("WLCS_OUT") or tempfile.mkdtemp(prefix="wlcs-out-"))
    out.mkdir(parents=True, exist_ok=True)
    jobs = int(os.environ.get("WLCS_JOBS") or os.cpu_count())
    began = time.monotonic()
    with ThreadPoolExecutor(jobs) as pool:
        done = dict(zip(names, pool.map(lambda name: run(command, name, out), names)))
    results = {name: verdict for name, (verdict, _) in done.items()}
    (out / "results.txt").write_text("".join(f"{v} {n}\n" for n, v in sorted(results.items())))
    for name, verdict in sorted(results.items()):
        if verdict not in ("passed", "skipped"):
            print(f"{verdict} {name}")
    slowest = max(done, key=lambda name: done[name][1])
    print(", ".join(f"{count} {verdict}" for verdict, count in sorted(Counter(results.values()).items())))
    print(f"{time.monotonic() - began:.0f} s, {jobs} at a time; the slowest is {slowest}: {done[slowest][1]:.1f} s")
    print(f"What each test printed: {out}")
    sys.exit(any(v not in ("passed", "skipped") for v in results.values()))


if __name__ == "__main__":
    main()
