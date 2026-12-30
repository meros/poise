#!/usr/bin/env python3
"""Check that somebody new finds the right file (docs/internals/ARCHITECTURE.md, Which file to open).

1. A page in docs/ names no source file or folder that is gone.
2. Every source file starts with a line that says what it is about.
3. A document that a source file reads is in scripts/only-documents.sh, so that a change to it runs the
   tests.
4. In poise-backend nothing outside src/drm/ uses what is in it, but lib.rs, which offers its start.

Usage: check-files.py [ROOT]
"""

import re
import sys
from pathlib import Path

# `crates/a/src/b.rs`, `a/src/b/`, `b.rs:12`: a source file, or a folder under src/ or tests/.
NAMED = re.compile(r"`([\w./-]+\.rs|[\w./-]*(?:src|tests)/[\w./-]*/|[\w-]+/(?:src|tests)/)(?::\d+)?`")

# `"../../../docs/SETTINGS.md"` in a source file, which a test or a build then reads.
READ = re.compile(r'\.\./(docs/[\w./-]+)"')

DRM = "crates/poise-backend/src/drm/"
USES_DRM = re.compile(r"\bcrate::(?:drm\b|\{[^}]*\bdrm\b)")


def named_in(text):
    """The source files and folders that `text` names, with their lines."""
    for number, line in enumerate(text.splitlines(), 1):
        for match in NAMED.finditer(line):
            yield number, match[1]


def gone(name, paths):
    """Whether no path of `paths` ends with `name`, by whole parts."""
    return not any(f"/{path}".endswith(f"/{name}") for path in paths)


def is_test(path):
    return "tests" in path.parts or path.name == "tests.rs"


def check(root):
    errors = []
    sources = sorted((root / "crates").glob("*/**/*.rs"))
    paths = [p.relative_to(root).as_posix() for p in sources]
    folders = [f"{p.relative_to(root).as_posix()}/" for p in (root / "crates").rglob("*/") if p.is_dir()]
    for page in sorted((root / "docs").rglob("*.md")):
        for number, name in named_in(page.read_text()):
            if gone(name, folders if name.endswith("/") else paths):
                errors.append(f"{page.relative_to(root)}:{number}: `{name}` does not exist")
    known = (root / "scripts/only-documents.sh").read_text()
    for source, path in zip(sources, paths):
        for page in READ.findall(source.read_text()):
            if page not in known:
                errors.append(f"{path}: reads {page}, which scripts/only-documents.sh does not name")
        relative = Path(path)
        if "src" in relative.parts and not is_test(relative) and not source.read_text().startswith("//!"):
            errors.append(f"{path}: the first line does not say what the file is about (`//! ...`)")
        if path.startswith("crates/poise-backend/src/") and not path.startswith(DRM):
            for number, line in enumerate(source.read_text().splitlines(), 1):
                if USES_DRM.search(line.split("//")[0]):
                    errors.append(f"{path}:{number}: only drm/ itself uses `crate::drm`")
    return errors


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    errors = check(root)
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print("files ok")


if __name__ == "__main__":
    main()
