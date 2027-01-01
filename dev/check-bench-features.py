#!/usr/bin/env python3
"""Check that the baseline bench measures the Poise that is installed (docs/internals/PERFORMANCE.md).

Every workspace crate, and the copy of Smithay, must have the same features in the bench (`poise-bench`) as in
the package (`ownPackages` in nix/package.nix). Other dependencies are not compared.

What is for tests stays out of the package: no crate there has the feature `fake`.

Usage: check-bench-features.py
"""

import subprocess
import sys

PROGRAMS = ["poise-compositor", "poisectl", "poise-host", "poise-portal"]
INSTALLED = [arg for name in PROGRAMS for arg in ("--package", name)] + ["--edges", "normal"]
BENCH = ["--package", "poise-bench", "--edges", "normal,dev"]


def features(tree):
    """crate -> its features, from lines of `name|feature,feature`. `default` only names others."""
    found = {}
    for line in tree.splitlines():
        package, _, listed = line.partition("|")
        name = package.split(" ", 1)[0]
        if name.startswith("poise"):
            wanted = {f for f in listed.removesuffix(" (*)").split(",") if f}
            found.setdefault(name, set()).update(wanted - {"default"})
    return found


def differences(installed, bench):
    errors = []
    if "poise-backend" not in bench or "poise-backend" not in installed:
        errors.append("poise-backend is missing: the output of `cargo tree` was not understood")
    for name in sorted(name for name, has in installed.items() if "fake" in has):
        errors.append(f"{name}: the installed Poise has the feature `fake`, which is for tests")
    for name in sorted(installed.keys() & bench.keys()):
        for feature in sorted(installed[name] - bench[name]):
            errors.append(f"{name}: the installed Poise has the feature `{feature}`, the bench does not")
        for feature in sorted(bench[name] - installed[name]):
            errors.append(f"{name}: the bench has the feature `{feature}`, the installed Poise does not")
    return errors


def cargo_tree(args):
    command = ["cargo", "tree", "--locked", "--prefix", "none", "--format", "{p}|{f}", *args]
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


def self_test():
    """A planted difference is found, in both directions, and a match is not."""
    same = "poise-backend v1 (/x)|\npoise-smithay v1 (/x)|a,b\npoise-shell-i3 v1|ai,default (*)\nlog v1|std\n"
    poor = same.replace("ai,default", "").replace("|std", "|")
    assert differences(features(same), features(same.replace(",default", ""))) == []
    assert len(differences(features(same), features(poor))) == 1
    assert len(differences(features(poor), features(same))) == 1
    assert len(differences({}, {})) == 1
    faked = features(same.replace("a,b", "a,b,fake"))
    assert len(differences(faked, faked)) == 1


def main():
    self_test()
    errors = differences(features(cargo_tree(INSTALLED)), features(cargo_tree(BENCH)))
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        print("Set the features of the crates in crates/poise-bench/Cargo.toml.", file=sys.stderr)
        sys.exit(1)
    print("the bench has the features of the installed Poise")


if __name__ == "__main__":
    main()
