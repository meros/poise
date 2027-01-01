#!/usr/bin/env python3
"""Check that a file that calls itself pure names nothing of Wayland.

A table or a state machine is a file of its own, which can be read and tested without an app (rule 7 in
crates/poise-wayland/src/lib.rs). Such a file says so in its first lines:

    //! Pure: names no Wayland type.

It finds the usual names in the code, comments and texts left out. So it finds a slip and proves nothing.

Usage: check-pure-files.py [ROOT]
"""

import re
import sys
from pathlib import Path

MARK = "//! Pure: names no Wayland type."
# The libraries, and `wire`, which is what poise-wayland calls the protocols.
WAYLAND = re.compile(r"\b(?:wayland_\w+|smithay|wire)\b")
NOT_CODE = re.compile(
    r"""//[^\n]* | /\*.*?\*/ | \bb?r(\#*)".*?"\1 | "(?:\\.|[^"\\])*" | '(?:\\.|[^'\\])'""", re.S | re.X
)


def is_pure(text):
    """Whether the lines at the top of the file, before any code, have the mark."""
    for line in text.splitlines():
        if line.strip() == MARK:
            return True
        if line.strip() and not line.startswith("//!"):
            return False
    return False


def named_in(text):
    """(line, name) for each name of Wayland in the code."""
    code = NOT_CODE.sub(lambda gone: "\n" * gone[0].count("\n") or " ", text)
    return [(code.count("\n", 0, name.start()) + 1, name[0]) for name in WAYLAND.finditer(code)]


def check(files):
    """files: path -> its text. Returns the errors, and how many files are pure."""
    pure = {file: text for file, text in files.items() if is_pure(text)}
    errors = [
        f"{file}:{line}: a pure file names `{name}`. Put what needs Wayland in the file that calls this one"
        for file, text in sorted(pure.items())
        for line, name in named_in(text)
    ]
    # A mark that is spelled or placed differently would hold nothing.
    for file in sorted(files.keys() - pure.keys()):
        if re.search(r"^//[/!]? *Pure: ", files[file], re.M):
            errors.append(f"{file}: to be checked, its first lines need `{MARK}`")
    return errors, len(pure)


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    files = {p.relative_to(root).as_posix(): p.read_text() for p in root.glob("crates/*/src/**/*.rs")}
    errors, count = check(files)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"{count} pure files name nothing of Wayland")


if __name__ == "__main__":
    main()
