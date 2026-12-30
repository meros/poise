#!/usr/bin/env python3
"""Check that Poise's use of the copy of Smithay in vendor/smithay only shrinks (#265).

dev/smithay-uses.txt lists which modules of the copy each crate names, tests and benches included:
`poise-backend: wayland::shell::xdg`. A module that is not listed is an error, and so is a line that is no
longer needed. A module is a file or folder of the copy; one of `reexports` is a library behind it. A macro
counts for the module that has it.

This reads the text of the sources: renames within a file are followed, a re-export to another file is not.
The hard rule is which crate may depend on the copy at all (check-crate-deps.py). It ends with the copy.

Usage: check-smithay-uses.py [ROOT]
"""

import re
import sys
from pathlib import Path

ROOT_NAME = "smithay"
NOT_CODE = re.compile(
    r"""//[^\n]* | /\*.*?\*/ | \bb?r(\#*)".*?"\1 | "(?:\\.|[^"\\])*" | '(?:\\.|[^'\\])'""", re.S | re.X
)
MACRO = re.compile(r"#\[macro_export\][^{]*?macro_rules!\s*(\w+)")
# A name, then `::name` as often as it comes, then `::{` or `::*`.
PATH = re.compile(r"(?<![\w:])([A-Za-z_]\w*)((?:::\w+)*)(::[{*])?")
RENAME = re.compile(r"(.*?)\s+as\s+(\w+)", re.S)


def modules_of(files):
    """files: name below the copy's src/ -> its text. The modules, and macro -> its module."""
    modules, macros = set(), {}
    for name, text in files.items():
        parts = Path(name).with_suffix("").parts
        module = () if parts == ("lib",) else parts[:-1] if parts[-1] == "mod" else parts
        modules |= {module[:end] for end in range(1, len(module) + 1)}
        macros |= dict.fromkeys(MACRO.findall(text), module)
        if module == ("reexports",):
            modules |= {(*module, library) for library in re.findall(r"pub use (\w+);", text)}
    return modules, macros


def leaves(tree):
    """Each path of what stands in braces, `a::{b as c, d::*}`, as (parts, the name it gets or None)."""
    items, depth, start = [], 0, 0
    for at, letter in enumerate(tree):
        depth += {"{": 1, "}": -1}.get(letter, 0)
        if letter == "," and not depth:
            items.append(tree[start:at])
            start = at + 1
    for item in filter(None, map(str.strip, [*items, tree[start:]])):
        head, brace, rest = item.partition("{")
        if brace:
            prefix = [part for part in head.split("::") if part]
            for parts, name in leaves(rest.rpartition("}")[0]):
                yield [*prefix, *parts], name
            continue
        rename = RENAME.fullmatch(item)
        path, name = rename.groups() if rename else (item, None)
        yield path.split("::"), name


def named_in(code):
    """Every path in `code` as (parts, the name it gets), with braces written out."""
    for match in PATH.finditer(code):
        parts = (match[1] + match[2]).split("::")
        if match[3] == "::*":
            yield [*parts, "*"], None
        elif match[3]:
            depth, end = 1, match.end()
            while depth and end < len(code):
                depth += {"{": 1, "}": -1}.get(code[end], 0)
                end += 1
            for rest, name in leaves(code[match.end() : end - 1]):
                yield [*parts, *rest], name
        else:
            rename = re.match(r"\s+as\s+(\w+)", code[match.end() :][:80])
            yield parts, rename and rename[1]


def uses(text, modules, macros):
    """The modules of the copy that one source file names."""
    if ROOT_NAME not in text:
        return set()
    code = NOT_CODE.sub(" ", text)
    # A path may go on in the next line; `use ::smithay` starts one.
    code = re.sub(r"\s*\n\s*::|::\s+", "::", code)
    code = re.sub(r"(?<![\w>])::(?=\w)", " ", code)
    paths = list(named_in(code))
    # Names in this file that stand for a module: `use smithay::wayland as w`. A rename may build on another.
    known, found = {ROOT_NAME: ()}, set()
    before = None
    while before != len(known):
        before = len(known)
        for parts, name in paths:
            if parts[0] not in known:
                continue
            path = known[parts[0]] + tuple(part for part in parts[1:] if part != "self")
            if path[-1:] == ("*",):
                inside = [m for m in modules if m[:-1] == path[:-1]]
                for module in inside:
                    known.setdefault(module[-1], module)
                path = path[:-1]
            elif path in modules or (not path and name):
                known.setdefault(name or path[-1], path)
            if len(path) == 1 and path[0] in macros:
                path = macros[path[0]]
            while path and path not in modules:
                path = path[:-1]
            if path:
                found.add("::".join(path))
    return found


def read_list(text, name):
    """The listed (crate, module) pairs, and the errors in the file."""
    listed, errors = set(), []
    for number, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        crate, _, module = (part.strip() for part in line.partition(": "))
        if not module:
            errors.append(f"{name}:{number}: expected `crate: module`, got `{line}`")
        elif (crate, module) in listed:
            errors.append(f"{name}:{number}: duplicate line `{line}`")
        listed.add((crate, module))
    return listed, errors


def check(sources, copy, list_text, list_name="list"):
    """sources: (crate, file) -> its text; copy: as for modules_of. Returns the errors and the uses."""
    modules, macros = modules_of(copy)
    listed, errors = read_list(list_text, list_name)
    found = {}
    for (crate, file), text in sorted(sources.items()):
        for module in uses(text, modules, macros):
            found.setdefault((crate, module), file)
    for crate, module in sorted(found.keys() - listed):
        errors.append(
            f"{found[crate, module]}: {crate} starts to use `{module}` of Smithay, which Poise is to use less of "
            f"(#265). If there is no other way, add `{crate}: {module}` to {list_name}"
        )
    for crate, module in sorted(listed - found.keys()):
        errors.append(f"{list_name}: `{crate}: {module}` is no longer needed, remove it")
    return errors, found


def main():
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
    crates, copy = root / "crates", root / "vendor/smithay/src"
    sources = {
        (path.relative_to(crates).parts[0], path.relative_to(root).as_posix()): path.read_text()
        for path in crates.glob("*/**/*.rs")
    }
    modules = {path.relative_to(copy).as_posix(): path.read_text() for path in copy.rglob("*.rs")}
    errors, found = check(sources, modules, (root / "dev/smithay-uses.txt").read_text(), "dev/smithay-uses.txt")
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"uses of Smithay ok, {len(found)} left")


if __name__ == "__main__":
    main()
