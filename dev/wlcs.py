#!/usr/bin/env python3
"""Run the tests of WLCS that match a filter, each in a process of its own, and compare what they do with
crates/poise-wlcs/expected.toml. dev/run-wlcs.sh calls it."""

import os
import re
import subprocess
import sys
import tempfile
import time
import tomllib
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatchcase
from itertools import product
from pathlib import Path

# A guard against a hang, and no measure of speed: a test takes under a second.
LIMIT = 60 * float(os.environ.get("POISE_TEST_TIMEOUT_SCALE", "1"))

EXPECTED = Path(__file__).parent.parent / "crates/poise-wlcs/expected.toml"

# What a test may do, by the `result` of its group in that file.
ALLOWED = {
    "passes": {"passed"},
    "fails": {"failed"},
    "does not apply": {"skipped"},
    "unsteady": {"passed", "failed"},
}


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


def spelled_out(pattern):
    """`a{b,c}` is `ab` and `ac`."""
    parts = re.split(r"\{([^}]*)\}", pattern)
    choices = [part.split(",") if i % 2 else [part] for i, part in enumerate(parts)]
    return ["".join(choice) for choice in product(*choices)]


def expectations(groups, names):
    """The group of each test in `names` that has one, and what is wrong with the groups themselves.
    `names` are all tests that WLCS has."""
    found, wrong = {}, []
    for group in groups:
        if group["result"] not in ALLOWED or not group.get("why"):
            wrong.append(f"a group needs a known result and a reason: {group}")
            continue
        for pattern in (p for written in group["tests"] for p in spelled_out(written)):
            matches = [name for name in names if fnmatchcase(name, pattern)]
            if not matches:
                wrong.append(f"no test is called {pattern}")
            for name in matches:
                if name in found:
                    wrong.append(f"{name} is in two places")
                found[name] = group
    return found, wrong


def surprises(results, groups):
    """A line for each test that did not do what is expected of it."""
    lines = []
    for name, verdict in sorted(results.items()):
        group = groups.get(name, {"result": "passes"})
        if verdict in ALLOWED[group["result"]]:
            continue
        line = f"{name} {verdict}, and the file says it {group['result']}".replace("it unsteady", "it is unsteady")
        if group["result"] != "passes":
            issue = f" (#{group['issue']})" if "issue" in group else ""
            line += f"{issue}: {group['why'].strip()}"
            if verdict == "passed":
                line += " Take it out of the file if this is repaired."
        lines.append(line)
    return lines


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

    def listed(pattern):
        listing = [*command, "--gtest_list_tests", f"--gtest_filter={pattern}"]
        return tests_in(subprocess.run(listing, check=True, capture_output=True, text=True).stdout)

    names = listed(pattern)
    if not names:
        sys.exit(f"no test matches {pattern}")
    groups, wrong = expectations(tomllib.loads(EXPECTED.read_text())["group"], listed("*"))
    if wrong:
        sys.exit("\n".join([f"{EXPECTED}:", *wrong]))
    out = Path(os.environ.get("WLCS_OUT") or tempfile.mkdtemp(prefix="wlcs-out-"))
    out.mkdir(parents=True, exist_ok=True)
    jobs = int(os.environ.get("WLCS_JOBS") or os.cpu_count())
    began = time.monotonic()
    with ThreadPoolExecutor(jobs) as pool:
        done = dict(zip(names, pool.map(lambda name: run(command, name, out), names)))
    results = {name: verdict for name, (verdict, _) in done.items()}
    (out / "results.txt").write_text("".join(f"{v} {n}\n" for n, v in sorted(results.items())))
    slowest = max(done, key=lambda name: done[name][1])
    print(", ".join(f"{count} {verdict}" for verdict, count in sorted(Counter(results.values()).items())))
    print(f"{time.monotonic() - began:.0f} s, {jobs} at a time; the slowest is {slowest}: {done[slowest][1]:.1f} s")
    print(f"What each test printed: {out}")
    unexpected = surprises(results, groups)
    for line in unexpected:
        print(f"UNEXPECTED: {line}")
    if not unexpected:
        print(f"All as {EXPECTED.name} says.")
    sys.exit(bool(unexpected))


if __name__ == "__main__":
    main()
