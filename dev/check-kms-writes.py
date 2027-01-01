#!/usr/bin/env python3
"""Check that only poise-kms changes what a screen shows.

Poise can keep, compare and send whole what a screen shows because one crate does it. A second writer makes
that untrue: a commit beside it can be refused as busy, and after a sleep nobody knows what is set.

Taking a framebuffer away is a write too: one that is shown takes the screen with it.

It finds the calls of the `drm` crate that change a screen, by name. So it finds a slip and proves nothing.

Usage: check-kms-writes.py [ROOT]
"""

import re
import sys
from pathlib import Path

WRITER = "poise-kms"
# File -> why it may.
EXCEPTIONS = {
    "crates/poise-host/src/kms.rs": "makes the screens dark when no Poise runs",
    "crates/poise-backend/src/drm/takeover.rs": "takes away what the last Poise showed, until #429 has it in Card",
}

WRITES = re.compile(
    r"""\b(?: AtomicModeReq | atomic_commit | (?:page_flip|set_crtc|set_plane|set_property|destroy_framebuffer)(?=\()
          | \w*CLOSEFB )\b
      | \.set_gamma\([^(){},]*,          # of a card: with the screen and three ramps
      | \.set_cursor2?\([\s&*\w.]*crtc """,
    re.X,
)
COMMENT = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)


def writes_in(text):
    """(line, call) for each call in a source file."""
    code = COMMENT.sub(lambda comment: "\n" * comment[0].count("\n"), text)
    return [(code.count("\n", 0, call.start()) + 1, call[0].strip(".(")) for call in WRITES.finditer(code)]


def check(files, exceptions):
    """files: path from the root -> its text. Returns the errors."""
    errors, needed = [], set()
    for file, text in sorted(files.items()):
        if Path(file).parts[1] == WRITER:
            continue
        found = writes_in(text)
        if found and file in exceptions:
            needed.add(file)
            continue
        for line, call in found:
            errors.append(
                f"{file}:{line}: {call} changes a screen. Only {WRITER} does that: make it a part of what the screen "
                "shows (crates/poise-kms/src/state.rs)"
            )
    for file in sorted(exceptions.keys() - needed):
        errors.append(f"dev/check-kms-writes.py: {file} is no longer an exception, remove it")
    return errors


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    files = {p.relative_to(root).as_posix(): p.read_text() for p in root.glob("crates/*/src/**/*.rs")}
    errors = check(files, EXCEPTIONS)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"only {WRITER} changes screens, {len(EXCEPTIONS)} exceptions")


if __name__ == "__main__":
    main()
