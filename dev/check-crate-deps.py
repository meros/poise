#!/usr/bin/env python3
"""Check the dependency direction of the workspace crates (docs/ENGINE_AND_SHELL.md, Crates).

1. An engine crate does not depend on a crate below the line.
2. A WM crate and a look crate do not reach each other, also not through other crates.

Dev-dependencies do not count; optional, build and target dependencies do. Known violations are in
crate-deps-allowlist.txt, and an entry there that is no longer needed is an error too.

Usage: check-crate-deps.py [--metadata FILE] [--allowlist FILE]
Without --metadata it runs `cargo metadata --no-deps --offline`.
"""

import argparse
import json
import subprocess
import sys
from pathlib import Path

# Every workspace crate, also those that later steps create. Engine crates are above the line.
ENGINE = {
    "poise-math",
    "poise-types",
    "poise-scene",
    "poise-shell",
    "poise-input",
    "poise-render",
    "poise-backend",
    # Owns app connections across Poise restarts (docs/LIVE_SWITCH.md); no workspace dependencies.
    "poise-host",
}
WM = {"poise-wm", "poise-wm-i3"}
LOOK = {"poise-look-edge", "poise-look-win31"}
OTHER = {
    "poise-desktop",
    "poise-ai",
    "poise-presence",
    "poise-config",
    "poise-ipc",
    "poise-shell-i3",
    # The fixture shell of step 8: a floating WM with its own look, on contract 1 alone.
    "poise-shell-float",
    "poise-compositor",
    "poisectl",
    "poise-compare",
    "poise-harness",
    "poise-bench",
    "poise-testkit",
}
KNOWN = ENGINE | WM | LOOK | OTHER

HERE = Path(__file__).resolve().parent


def workspace_edges(metadata):
    """crate -> the workspace crates it depends on, without dev-dependencies."""
    members = set(metadata["workspace_members"])
    packages = [p for p in metadata["packages"] if p["id"] in members]
    names = {p["name"] for p in packages}
    return {
        p["name"]: {d["name"] for d in p["dependencies"] if d["kind"] != "dev" and d["name"] in names}
        for p in packages
    }


def path_between(edges, start, goal):
    """The shortest dependency path from start to goal, or None."""
    paths = [[start]]
    seen = {start}
    for path in paths:  # grows while it is read
        for dep in sorted(edges.get(path[-1], ())):
            if dep == goal:
                return [*path, dep]
            if dep not in seen:
                seen.add(dep)
                paths.append([*path, dep])
    return None


def violations(edges):
    """(from, to) -> why it is not allowed."""
    found = {}
    for crate in sorted(ENGINE & edges.keys()):
        for dep in sorted(edges[crate] - ENGINE):
            found[crate, dep] = "an engine crate depends on a crate below the line"
    for starts, goals in ((WM, LOOK), (LOOK, WM)):
        for start in sorted(starts & edges.keys()):
            for goal in sorted(goals & edges.keys()):
                if path := path_between(edges, start, goal):
                    found[start, goal] = f"WM and look must not know each other ({' -> '.join(path)})"
    return found


def read_allowlist(text, name):
    """Returns the allowed edges and the errors in the file."""
    allowed, errors = set(), []
    for number, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        edge = tuple(part.strip() for part in line.split("->"))
        if len(edge) != 2 or not all(edge):
            errors.append(f"{name}:{number}: expected `from -> to`, got `{line}`")
        elif edge in allowed:
            errors.append(f"{name}:{number}: duplicate entry `{line}`")
        else:
            allowed.add(edge)
    return allowed, errors


def check(metadata, allowlist_text, allowlist_name="allowlist"):
    edges = workspace_edges(metadata)
    allowed, errors = read_allowlist(allowlist_text, allowlist_name)
    for crate in sorted(edges.keys() - KNOWN):
        errors.append(f"{crate} is not listed in dev/check-crate-deps.py: say which side of the line it is on")
    found = violations(edges)
    for (start, goal), why in found.items():
        if (start, goal) not in allowed:
            errors.append(f"{start} -> {goal}: {why}")
    for start, goal in sorted(allowed - found.keys()):
        errors.append(f"{allowlist_name}: `{start} -> {goal}` is no longer needed, remove it")
    return errors, len(found)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--metadata", type=Path, help="saved `cargo metadata` output")
    parser.add_argument("--allowlist", type=Path, default=HERE / "crate-deps-allowlist.txt")
    args = parser.parse_args()
    if args.metadata:
        raw = args.metadata.read_text()
    else:
        command = ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"]
        raw = subprocess.run(command, cwd=HERE.parent, check=True, stdout=subprocess.PIPE, text=True).stdout
    errors, count = check(json.loads(raw), args.allowlist.read_text(), args.allowlist.name)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"crate dependencies ok, {count} known violations left")


if __name__ == "__main__":
    main()
