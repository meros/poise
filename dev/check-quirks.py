#!/usr/bin/env python3
"""Check that only a crate's table of quirks goes by the name of a driver or an app.

The rule and why: docs/internals/QUIRKS.md, "Adding one". The table is a file `quirks.rs`. Everywhere else in
the sources of Poise a string with such a name is an error, but for the files in EXCEPTIONS, and an exception
that is no longer needed is an error too. Comments, tests and the crates that only test do not count, nor does
a string of four words or more: that is a text for a person. Nor does an extension of EGL, OpenGL or Vulkan:
the maker in its name is who wrote it down, and to ask for it is to ask what a driver can do.

It knows the names below and no others, so it finds a slip and proves nothing.

Usage: check-quirks.py [ROOT]
"""

import re
import sys
from pathlib import Path

DRIVERS = """
    amd amdgpu asahi ast cirrus etnaviv evdi i915 intel lavapipe lima llvmpipe mesa mgag200 msm nouveau
    nvidia nvkm panfrost panthor qxl radeon radeonsi radv simpledrm softpipe swrast udl v3d vc4 virtio virtio_gpu
    vkms vmwgfx xe zink
""".split()
APPS = """
    alacritty chrome chromium discord electron emacs firefox foot fuzzel ghostty gimp gtk gtk3 gtk4 inkscape
    jetbrains kitty krita libreoffice mpv mypaint obs qt qt5 qt6 rofi slack spotify steam swaylock telegram
    thunderbird vlc vscode wine wofi
""".split()

# File -> why it may name them.
EXCEPTIONS = {
    "crates/poise-backend/src/drm/stall_watch.rs": "finds the graphics drivers in the kernel's stack, for the log",
    "crates/poise-kms/src/fake/compare.rs": "a check that lights the kernel's virtual card, and must take no other",
    "crates/poise-host/src/diagnose.rs": "says which driver a stuck Poise waits for, for the log",
    "crates/poisectl/src/cli/report.rs": "picks the kernel's lines about graphics for a report",
    "crates/poise-config/src/first_run.rs": "the programs that a first config offers",
    "crates/poise-config/src/lib.rs": "the terminal that Poise starts if nothing is set",
    "crates/poise-shell-i3/src/switcher.rs": "what the switcher calls some apps",
}
ONLY_TESTS = {"poise-harness", "poise-bench", "poise-golden", "poise-testkit"}

NAME = re.compile(rf"(?<![a-z0-9])(?:{'|'.join(DRIVERS + APPS)})(?![a-z0-9])", re.I)
EXTENSION = re.compile(r"(?:EGL|GL|VK)_[A-Z]+_\w+")
# A comment, or a string: raw, or with escapes. A letter in quotes too, as it may be a quote.
TOKEN = re.compile(
    r"""//[^\n]* | /\*.*?\*/ | '(?:\\.|[^'\\])'
      | \b[bc]?r(?P<hash>\#*)"(?P<raw>.*?)"(?P=hash) | "(?P<text>(?:\\.|[^"\\])*)" """,
    re.S | re.X,
)
TEST_MODULE = re.compile(r"^#\[cfg\(test\)\]\n(?:pub(?:\([^)]*\))? )?mod \w+ \{\n.*?^\}", re.S | re.M)


def names_in(text):
    """(line, string) for each string of a source file that goes by a name."""
    # A test module goes, and its lines stay, so that the numbers are right.
    code = TEST_MODULE.sub(lambda module: "\n" * module[0].count("\n"), text)
    found = []
    for token in TOKEN.finditer(code):
        string = token["raw"] if token["raw"] is not None else token["text"]
        if string and EXTENSION.fullmatch(string):
            continue
        if string and len(string.split()) < 4 and NAME.search(string):
            found.append((code.count("\n", 0, token.start()) + 1, string))
    return found


def is_checked(file):
    """Whether a source file, by its path from the root, is code that Poise runs."""
    _, crate, folder, *rest = Path(file).parts
    tests = any(part in ("tests", "tests.rs") or part.endswith("_tests.rs") for part in rest)
    return folder == "src" and crate not in ONLY_TESTS and not tests and rest[-1] != "quirks.rs"


def check(files, exceptions):
    """files: path from the root -> its text. Returns the errors."""
    errors, needed = [], set()
    for file, text in sorted(files.items()):
        found = names_in(text) if is_checked(file) else []
        if found and file in exceptions:
            needed.add(file)
            continue
        for line, string in found:
            errors.append(
                f'{file}:{line}: "{string}" names a driver or an app. Ask what it can do instead, or give the name '
                "a meaning in the crate's quirks.rs (docs/internals/QUIRKS.md, Adding one)"
            )
    for file in sorted(exceptions.keys() - needed):
        errors.append(f"dev/check-quirks.py: {file} is no longer an exception, remove it")
    return errors


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    files = {p.relative_to(root).as_posix(): p.read_text() for p in root.glob("crates/*/src/**/*.rs")}
    errors = check(files, EXCEPTIONS)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"names of drivers and apps ok, {len(EXCEPTIONS)} exceptions")


if __name__ == "__main__":
    main()
