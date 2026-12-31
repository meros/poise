#!/usr/bin/env python3
"""The licence texts of what is compiled into Poise, for a package to bring along.

  dist/licences.py > THIRD_PARTY_LICENCES.txt     in the checkout, after `cargo fetch`
  LICENCES_OF=fussy dist/licences.py              of another program than Poise's own

Reads what cargo resolved (or the output of `cargo metadata` in the file named as argument). Takes
the crates that end up in the programs: no build scripts, macros or test helpers.
"""

import json
import os
import subprocess
import sys
from pathlib import Path

PROGRAMS = set(os.environ.get("LICENCES_OF", "poise-compositor poisectl poise-host poise-portal").split())
NAMES = ("license", "licence", "copying", "notice", "copyright", "unlicense")


def metadata():
    if len(sys.argv) > 1:
        return json.loads(Path(sys.argv[1]).read_text())
    host = next(
        line.split()[1]
        for line in subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
        if line.startswith("host:")
    )
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"]
    return json.loads(subprocess.check_output([*command, "--filter-platform", host]))


def linked(meta):
    """The packages of others that the programs are linked with, vendor/ among them."""
    own = set(meta["workspace_members"])
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] in PROGRAMS]
    assert len(todo) == len(PROGRAMS), "a program of Poise has another name now"
    seen = set(todo)
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            macro = any("proc-macro" in t["kind"] for t in packages[dep["pkg"]]["targets"])
            normal = any(k["kind"] is None for k in dep["dep_kinds"])
            if normal and not macro and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    found = [packages[i] for i in seen - own]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def texts(package):
    folder = Path(package["manifest_path"]).parent
    files = {f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(NAMES)}
    if package.get("license_file"):
        files.add((folder / package["license_file"]).resolve())
    return [f.read_text(errors="replace").strip() for f in sorted(files)]


def main():
    by_text, without = {}, []
    packages = linked(metadata())
    for package in packages:
        name = f"{package['name']} {package['version']}"
        found = texts(package)
        for text in found:
            by_text.setdefault(text, []).append(name)
        if not found:
            by = ", ".join(package.get("authors") or [package.get("repository") or "not said"])
            without.append(f"{name}: {package.get('license') or 'not said'}, by {by}")
    print("This is built from the packages below. Each keeps its own licence.\n")
    for package in packages:
        print(f"  {package['name']} {package['version']}: {package.get('license') or 'see below'}")
    if without:
        print("\nThese name their licence but bring no text:\n")
        print("\n".join(f"  {line}" for line in without))
    for text, names in by_text.items():
        print(f"\n{'=' * 80}\n{', '.join(names)}\n{'-' * 80}\n{text}")
    print(f"{len(packages)} packages, {len(without)} without a text", file=sys.stderr)


if __name__ == "__main__":
    main()
