#!/usr/bin/env python3
"""Check the dependency direction of the workspace crates (docs/internals/ENGINE_AND_SHELL.md, Crates).

1. An engine crate depends on the workspace crates that MAY names for it, and on no other. So does fussy, which
   tests Poise from outside. Its tests may use those too, and what TESTS_MAY names.
2. A WM crate and a look crate do not reach each other, also not through other crates.
3. Only the crates in USES_SMITHAY use the copy of Smithay in vendor/.

And one line inside a crate: the layouts in poise-wm/src/layout/ see their windows, an area and a gap,
and nothing of the WM around them (docs/LAYOUTS.md). Their tests may.

Optional, build and target dependencies count. Dev-dependencies count for rule 1 alone. Known violations are in
crate-deps-allowlist.txt, and an entry there that is no longer needed is an error too.

Usage: check-crate-deps.py [--metadata FILE] [--allowlist FILE] [--wm DIR]
Without --metadata it runs `cargo metadata --no-deps --offline`.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

# The engine: crate -> what it may depend on. This is the table of https://github.com/meros/poise/issues/265.
# A border is here before its crate, so that the crate is born with it.
COMMON = {"poise-math", "poise-types"}
MAY = {
    "poise-math": set(),
    "poise-types": {"poise-math"},
    "poise-buffer": COMMON,
    "poise-kms": COMMON | {"poise-buffer"},
    "poise-pacing": COMMON,
    "poise-devices": COMMON,
    # Every protocol object of the apps, and its state. A test of it starts no Poise.
    "poise-wayland": COMMON | {"poise-buffer"},
    # A very small compositor for tests, which shows that the parts of the engine are parts (#433). Not in the package.
    "poise-tiny": COMMON | {"poise-wayland"},
    "poise-scene": COMMON,
    "poise-shell": COMMON | {"poise-scene"},
    "poise-input": COMMON | {"poise-scene", "poise-shell"},
    "poise-render": COMMON | {"poise-buffer", "poise-scene"},
    # The Wayland wire format and protocol tables.
    "poise-wire": set(),
    # Owns app connections across Poise restarts (docs/LIVE_SWITCH.md).
    "poise-host": {"poise-wire"},
    # Joins them to a shell.
    "poise-backend": COMMON
    | {
        "poise-buffer",
        "poise-devices",
        "poise-host",
        "poise-input",
        "poise-kms",
        "poise-pacing",
        "poise-render",
        "poise-scene",
        "poise-shell",
        "poise-wayland",
        "poise-wire",
    },
}
ENGINE = set(MAY)
# A test client that also runs on other compositors: it must not lean on what it tests.
MAY["fussy"] = {"poise-wire"}
TESTS_MAY = {
    # Its client can say what no library would.
    "poise-wayland": {"fussy"},
    # poise-buffer only for its features, as in the whole workspace (dev/check-features.py).
    "poise-tiny": {"fussy", "poise-buffer"},
    "poise-render": {"poise-golden"},
}
# Libraries from outside, and no code: the tests of every crate have it (dev/check-features.py).
SAME_FEATURES = "poise-same-features"
WM = {"poise-wm", "poise-wm-i3"}
LOOK = {"poise-look-edge", "poise-look-retro"}
OTHER = {
    "poise-desktop",
    "poise-ai",
    "poise-presence",
    "poise-config",
    "poise-ipc",
    "poise-shell-i3",
    # A second shell, for tests: a floating WM with its own look, on contract 1 alone.
    "poise-shell-float",
    "poise-compositor",
    "poisectl",
    # Global shortcuts for apps over D-Bus; a client of Poise, without workspace dependencies.
    "poise-portal",
    "poise-harness",
    "poise-bench",
    # Reads pictures and compares them with the golden ones, for tests.
    "poise-golden",
    "poise-testkit",
    SAME_FEATURES,
    "fussy",
    # What WLCS loads to test Poise (dev/run-wlcs.sh). Not in the package.
    "poise-wlcs",
}
KNOWN = ENGINE | WM | LOOK | OTHER

# The copy of Smithay (vendor/smithay/UPSTREAM.md) is no workspace crate. Who may use it: the engine's
# two heavy crates, poise-wayland until the surfaces and the seat are there too, and what tests and measures a whole Poise.
SMITHAY = "poise-smithay"
USES_SMITHAY = {"poise-backend", "poise-wayland", "poise-tiny", "poise-harness", "poise-bench"}

# What a layout may name, but for the other parts of its folder.
LAYOUT_USES = {
    "crate::command::Direction",
    "crate::command::ResizeEdge",
    "crate::command::SplitOrientation",
    "crate::id::WindowId",
}
LAYOUT_CRATES = {"std", "core", "poise_math", "serde"}

HERE = Path(__file__).resolve().parent


def workspace_edges(metadata, tests=False):
    """crate -> the workspace crates and the Smithay it depends on; with `tests`, what only its tests do."""
    members = set(metadata["workspace_members"])
    packages = [p for p in metadata["packages"] if p["id"] in members]
    names = {p["name"] for p in packages} | {SMITHAY}
    return {
        p["name"]: {d["name"] for d in p["dependencies"] if (d["kind"] == "dev") == tests and d["name"] in names}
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


def violations(edges, test_edges):
    """(from, to) -> why it is not allowed. What only the tests of `from` use is `to (tests)`."""
    found = {}
    for crate in sorted(MAY.keys() & edges.keys()):
        may = MAY[crate] | {SMITHAY}
        for dep in sorted(edges[crate] - may):
            found[crate, dep] = "MAY in dev/check-crate-deps.py does not name it"
        may = MAY[crate] | TESTS_MAY.get(crate, set()) | {crate, SAME_FEATURES} | ({SMITHAY} if crate in USES_SMITHAY else set())
        for dep in sorted(test_edges[crate] - may):
            found[crate, f"{dep} (tests)"] = "the tests of a crate lean on no more than the crate"
    for starts, goals in ((WM, LOOK), (LOOK, WM)):
        for start in sorted(starts & edges.keys()):
            for goal in sorted(goals & edges.keys()):
                if path := path_between(edges, start, goal):
                    found[start, goal] = f"WM and look must not know each other ({' -> '.join(path)})"
    for crate in sorted(edges.keys() - USES_SMITHAY):
        if SMITHAY in edges[crate]:
            found[crate, SMITHAY] = "only some crates may use Smithay (USES_SMITHAY)"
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
    found = violations(edges, workspace_edges(metadata, tests=True))
    for (start, goal), why in found.items():
        if (start, goal) not in allowed:
            errors.append(f"{start} -> {goal}: {why}")
    for start, goal in sorted(allowed - found.keys()):
        errors.append(f"{allowlist_name}: `{start} -> {goal}` is no longer needed, remove it")
    return errors, len(found)


def paths_in(code):
    """Every path that starts at a crate, with `{a, b::c}` written out."""
    found = []
    for match in re.finditer(r"(?<![\w:])(crate|super|[a-z]\w*)((?:::\w+)*)(::\{)?", code):
        path = match[1] + match[2]
        if not match[3]:
            if match[2]:
                found.append(path)
            continue
        depth, end = 1, match.end()
        while depth and end < len(code):
            depth += {"{": 1, "}": -1}.get(code[end], 0)
            end += 1
        inner = re.split(r",(?![^{]*\})", code[match.end() : end - 1])
        found += [f"{path}::{item.strip()}" for item in inner if item.strip()]
    return found


def layout_errors(files):
    """files: name below src/ -> its text. What the layouts name that they should not know."""
    errors = []
    for name, text in sorted(files.items()):
        code = re.split(r"#\[cfg\(test\)\]\s*mod ", text)[0]
        code = re.sub(r"//.*", "", code)
        # How far up `super` stays in the folder.
        depth = len(Path(name).with_suffix("").parts) - Path(name).name.count("mod.rs")
        crates = {p.split("::")[0] for p in re.findall(r"\buse ([\w:]+)", code)}
        for path in paths_in(code):
            root = path.split("::")[0]
            if root == "crate":
                bad = path not in LAYOUT_USES and not path.startswith("crate::layout::")
            elif root == "super":
                bad = path.split("::").count("super") >= depth
            else:
                bad = root.startswith("poise_") and root not in LAYOUT_CRATES
            if bad:
                errors.append(f"{name}: a layout must not know `{path}`")
        for root in sorted(crates - LAYOUT_CRATES - {"crate", "super", "self"}):
            own = f"mod {root};" in code
            if not own and not root.startswith("poise_"):
                errors.append(f"{name}: a layout must not use the crate `{root}`")
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--metadata", type=Path, help="saved `cargo metadata` output")
    parser.add_argument("--allowlist", type=Path, default=HERE / "crate-deps-allowlist.txt")
    parser.add_argument("--wm", type=Path, default=HERE.parent / "crates/poise-wm/src")
    args = parser.parse_args()
    if args.metadata:
        raw = args.metadata.read_text()
    else:
        command = ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"]
        raw = subprocess.run(command, cwd=HERE.parent, check=True, stdout=subprocess.PIPE, text=True).stdout
    errors, count = check(json.loads(raw), args.allowlist.read_text(), args.allowlist.name)
    layouts = [args.wm / "layout.rs", *(args.wm / "layout").rglob("*.rs")]
    errors += layout_errors({str(p.relative_to(args.wm)): p.read_text() for p in layouts})
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"crate dependencies ok, {count} known violations left")


if __name__ == "__main__":
    main()
