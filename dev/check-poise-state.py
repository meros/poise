#!/usr/bin/env python3
"""Check that fewer and fewer files add to PoiseState (#169).

A method on PoiseState reaches all of it, so each `impl PoiseState` makes it harder to say who owns what.
dev/poise-state-files.txt lists the files that have one, also of a trait. A file that is not listed is an error,
and so is a line that is no longer needed. What to do instead: docs/internals/ENGINE_AND_SHELL.md, "What
belongs in PoiseState".

Usage: check-poise-state.py [ROOT]
"""

import re
import sys
from pathlib import Path

LIST = "dev/poise-state-files.txt"
COMMENT = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)
IMPL = re.compile(r"^\s*(?:unsafe\s+)?impl\b[^{};]*?(?<![\w<])(?:\w+::)*PoiseState\s*(?:where\b[^{]*)?\{", re.M)


def adds(text):
    """Whether a source file has an `impl PoiseState` or an `impl … for PoiseState`."""
    return "PoiseState" in text and bool(IMPL.search(COMMENT.sub("", text)))


def check(files, listed_text):
    """files: path from the root -> its text. Returns the errors and how many files add to PoiseState."""
    lines = [line.split("#", 1)[0].strip() for line in listed_text.splitlines()]
    listed = [line for line in lines if line]
    found = {file for file, text in files.items() if adds(text)}
    errors = [f"{LIST}: {file} is there twice" for file in sorted({f for f in listed if listed.count(f) > 1})]
    for file in sorted(found - set(listed)):
        errors.append(
            f"{file}: a new file with an `impl PoiseState`. Give what it does a type of its own, with its own state "
            "(docs/internals/ENGINE_AND_SHELL.md, What belongs in PoiseState). A file that is renamed or cut in "
            f"parts changes its line in {LIST}"
        )
    for file in sorted(set(listed) - found):
        errors.append(f"{LIST}: {file} no longer has an `impl PoiseState`, remove the line")
    return errors, len(found)


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    files = {p.relative_to(root).as_posix(): p.read_text() for p in root.glob("crates/*/src/**/*.rs")}
    errors, count = check(files, (root / LIST).read_text())
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"PoiseState does not grow, {count} files add to it")


if __name__ == "__main__":
    main()
