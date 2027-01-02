#!/usr/bin/env python3
"""Check that `cargo nextest run -p <crate>` uses the libraries that a build of the whole workspace made.

Cargo joins the features that the chosen crates ask for. With -p it chose fewer, got other features, and built
the libraries and much of Poise once more: minutes. So every crate has the same features however it is chosen:

- Libraries: crates/poise-same-features asks for what the whole workspace asks for, and each crate has it as a
  dev-dependency. Only builds of tests see those, never the programs. This script writes its Cargo.toml.
- Our own crates: where one has features, the crates that use it name them in their dev-dependencies.

poise-bench is left out: it has to have the features of the installed Poise (dev/check-bench-features.py).

Usage: check-features.py [--write]
--write makes crates/poise-same-features/Cargo.toml anew, after an edit of a Cargo.toml or of Cargo.lock.
"""

import hashlib
import json
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SAME = "poise-same-features"
MANIFEST = ROOT / "crates" / SAME / "Cargo.toml"
LEFT_OUT = {"poise-bench"}
OURS = re.compile(r"(poise|fussy)")

HEAD = """\
# Written by `dev/check-features.py --write`, which says why. No crate of ours uses these libraries by this list.
[package]
name = "poise-same-features"
version.workspace = true
edition.workspace = true
license.workspace = true
rust-version.workspace = true
publish = false

[lints]
workspace = true

[lib]
test = false
doctest = false
"""


def variants(tree):
    """(name, version) -> the sets of features it is built with, from lines of `name v1.2.3 (path)|a,b`."""
    found = {}
    for line in tree.splitlines():
        package, bar, features = line.removesuffix(" (*)").partition("|")
        if bar:
            name, version = package.split(" ")[:2]
            found.setdefault((name, version.removeprefix("v")), set()).add(frozenset(filter(None, features.split(","))))
    return found


def differences(whole, one):
    """What `one` needs built that the build of the whole workspace has not made."""
    return {(package, features) for package, has in one.items() for features in has - whole.get(package, set())}


def cargo_tree(*args, edges="normal,build,dev"):
    command = ["cargo", "tree", "--locked", "--prefix", "none", "--format", "{p}|{f}", "--edges", edges, *args]
    done = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    if done.returncode:
        sys.exit(done.stderr)
    return variants(done.stdout)


def members():
    command = ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    found = json.loads(subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout)
    return [p["name"] for p in found["packages"] if p["name"] not in LEFT_OUT]


def all_differences():
    """(package, features) -> the crates that would build it again with -p."""
    with ThreadPoolExecutor() as pool:
        whole = pool.submit(cargo_tree, "--workspace")
        names = members()
        trees = list(pool.map(lambda name: cargo_tree("--package", name), names))
    found = {}
    for name, tree in zip(names, trees):
        for difference in differences(whole.result(), tree):
            found.setdefault(difference, []).append(name)
    return found


def compatible(version):
    """The part of a version that cargo holds fixed: 1, 0.38."""
    parts = version.split("+")[0].split(".")
    return parts[0] if parts[0] != "0" else ".".join(parts[:2])


def table(title, packages):
    lines = [f"\n[{title}]"]
    for (name, version), features in sorted(packages.items()):
        version = compatible(version)
        key = f"{name}-{version.replace('.', '_')}"
        listed = ", ".join(f'"{f}"' for f in sorted(features))
        lines.append(f'{key} = {{ package = "{name}", version = "{version}", default-features = false, features = [{listed}] }}')
    return "\n".join(lines) + "\n"


def write():
    """Adds what differs, until nothing does: what is added can change the features of something else."""
    needed = {"dependencies": {}, "build-dependencies": {}}
    for _ in range(6):
        MANIFEST.write_text(HEAD + "".join(table(title, packages) for title, packages in needed.items()))
        # The lock file names what this crate uses, and nothing else of it may move.
        subprocess.run(["cargo", "metadata", "--offline", "--format-version", "1"], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
        found = all_differences()
        wrong = {package for package, _ in found if not OURS.match(package[0])}
        # What the programs are made of, apart from what runs in the compiler: cargo keeps their features apart.
        target = cargo_tree("--workspace", edges="normal,dev,no-proc-macro")
        whole = cargo_tree("--workspace")
        before = json.dumps([[*map(str, p)] for p in needed.values()])
        for package in wrong:
            on_target = target.get(package, set())
            if on_target:
                needed["dependencies"][package] = frozenset().union(*on_target)
            if on_host := whole[package] - on_target or (not on_target and whole[package]):
                needed["build-dependencies"][package] = frozenset().union(*on_host)
        if not wrong or before == json.dumps([[*map(str, p)] for p in needed.values()]):
            return found
    return found


def asked():
    """A hash of all that decides the features: every manifest, the lock file, cargo and this script."""
    names = subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "--", "*Cargo.toml", "Cargo.lock", ".cargo"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    ).stdout.splitlines()
    files = [ROOT / name for name in sorted(set(names)) if (ROOT / name).is_file()]
    total = hashlib.sha256(subprocess.run(["cargo", "-V"], check=True, stdout=subprocess.PIPE).stdout)
    for file in [Path(__file__), *files]:
        total.update(f"{file}\0{hashlib.sha256(file.read_bytes()).hexdigest()}\0".encode())
    return total.hexdigest()


def self_test():
    """A planted difference is found, and a match is not."""
    whole = variants("serde v1.0.1|std\nserde v1.0.1|rc,std (*)\n\npoise-wm v1 (/x)|test-support\n")
    assert differences(whole, variants("serde v1.0.1|std,rc\n")) == set()
    assert differences(whole, variants("serde v1.0.1|rc\n")) == {(("serde", "1.0.1"), frozenset({"rc"}))}
    assert len(differences(whole, variants("poise-wm v1 (/x)|\n"))) == 1
    assert len(differences(whole, variants("new v1|\n"))) == 1
    assert (compatible("1.2.3"), compatible("0.38.44")) == ("1", "0.38")


def main():
    self_test()
    if sys.argv[1:] not in ([], ["--write"]):
        sys.exit(__doc__)
    # Half a minute of processor time, so once for the same manifests. In the Nix checks there is no git.
    passed = ROOT / "target/check-features-passed" if (ROOT / ".git").exists() else None
    if sys.argv[1:]:
        found = write()
    elif passed and passed.exists() and passed.read_text() == asked():
        found = {}
    else:
        found = all_differences()
    for ((name, version), features), crates in sorted(found.items(), key=str):
        which = ", ".join(crates[:4]) + (" and more" if len(crates) > 4 else "")
        print(f"error: {name} {version} has only the features [{','.join(sorted(features))}] with -p {which}", file=sys.stderr)
    if found:
        print(
            "With -p these would be built again. For a library run dev/check-features.py --write. For a crate of ours\n"
            "name its features in the [dev-dependencies] of the crates above. dev/check-features.py says why.",
            file=sys.stderr,
        )
        sys.exit(1)
    if passed:
        passed.parent.mkdir(exist_ok=True)
        passed.write_text(asked())
    print("every crate has the same features with -p as in the whole workspace")


if __name__ == "__main__":
    main()
