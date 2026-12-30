#!/usr/bin/env python3
"""List what Smithay has done since our copy that nobody here has looked at (#265).

It prints, in Markdown, the commits on upstream's main branch since BASE that touch a file which
vendor/smithay still holds, also after upstream moved it (but see SPLIT_OFF). A commit that was looked at
has a row in vendor/smithay/UPSTREAM.md: | `sha`, `sha` | taken, not needed or replaced | a few words |.
.github/workflows/upstream-fixes.yml writes the list into issue #314 each week. It ends with the copy.

Usage: upstream-fixes.py [--repo DIR]
Without --repo, a clone of upstream, it makes one for the time it runs (12 MB).
"""

import argparse
import re
import subprocess
import sys
import tempfile
from pathlib import Path

UPSTREAM = "https://github.com/Smithay/smithay"
# 0.7.0: here the release branch that our copy started from leaves the main branch.
BASE = "a166cf4c94b5aedc332a65aa1dd753e8148829c3"
# New files into which upstream moved code that we still hold, which git does not call a move. Whoever answers
# a commit that does so adds them here.
SPLIT_OFF = (
    "src/input/dnd/",  # from wayland/selection/data_device
    "src/input/tablet/",  # from wayland/tablet_manager
    "src/input/keyboard/repeat.rs",
    "src/wayland/virtual_keyboard/input.rs",
)
DECISIONS = {"taken", "not needed", "replaced"}
COPY = Path(__file__).resolve().parent.parent / "vendor/smithay"
# An issue holds 65,536 characters.
MOST = 60_000


def held_files(copy):
    """What the copy holds of upstream's code. Cargo.toml and the like are our own."""
    return {path.relative_to(copy).as_posix() for path in [*copy.glob("*.c"), copy / "build.rs", *copy.rglob("src/**/*")]}


def history(repo, base, head="HEAD"):
    """The commits since `base`, oldest first: (sha, date, title, [(change, path, new path)])."""
    command = ["git", "-C", str(repo), "log", "--reverse", "--topo-order", "--find-renames", "--name-status"]
    command += ["-z", "--format=%x01%H%x02%as%x02%s%x02", f"{base}..{head}"]
    raw = subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout.decode(errors="replace")
    for entry in raw.split("\x01")[1:]:
        sha, date, title, rest = entry.split("\x02")
        words = iter([word.strip("\n") for word in rest.split("\0") if word.strip("\n")])
        changes = []
        for change in words:
            path = next(words)
            changes.append((change[0], path, next(words) if change[0] in "RC" else path))
        yield sha, date, title, changes


def touching(commits, held, split_off=()):
    """Those that touch a held file, as (sha, date, title, files). Follows a file that is moved."""
    held = set(held)
    for sha, date, title, changes in commits:
        files = [path for _, path, _ in changes if path in held or path.startswith(split_off)]
        held |= {new for change, path, new in changes if change == "R" and path in held}
        if files:
            yield sha, date, title, files


def looked_at(text):
    """The rows of UPSTREAM.md as sha -> decision, and the errors in them."""
    decided, errors = {}, []
    for number, line in enumerate(text.splitlines(), 1):
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if not re.match(r"\|\s*`[0-9a-f]{7,40}`", line):
            continue
        if len(cells) < 3 or cells[1] not in DECISIONS or not cells[2]:
            errors.append(f"UPSTREAM.md:{number}: expected | `sha` | {' or '.join(sorted(DECISIONS))} | words |")
            continue
        for sha in re.findall(r"`([0-9a-f]{7,40})`", cells[0]):
            if sha in decided:
                errors.append(f"UPSTREAM.md:{number}: `{sha}` is there twice")
            decided[sha] = cells[1]
    return decided, errors


def split(commits, decided):
    """The commits without a decision, and the errors: a decision on a commit that is not there."""
    lengths = {len(sha) for sha in decided}
    answered = {sha: next((sha[:n] for n in lengths if sha[:n] in decided), None) for sha, *_ in commits}
    unknown = sorted(decided.keys() - answered.values())
    return (
        [commit for commit in commits if not answered[commit[0]]],
        [f"UPSTREAM.md: `{sha}` is no commit on upstream's main branch since our base" for sha in unknown],
    )


def page(commits):
    """The body of the issue. Titles are others' words: as code they link to nothing and call nobody."""
    if not commits:
        return "Every commit upstream that touches our copy of Smithay has an answer.\n"
    lines = [
        f"{len(commits)} commits on [Smithay's]({UPSTREAM}) main branch touch files that `vendor/smithay` holds, and "
        "nobody here has looked at them. Read each, take it or not, and write that down in "
        "`vendor/smithay/UPSTREAM.md`: it then leaves this list. `dev/upstream-fixes.py` writes this text once a "
        "week; changes to it by hand are lost.\n"
    ]
    length = len(lines[0])
    for number, (sha, date, title, files) in enumerate(commits):
        title = title.replace("`", "'")
        more = f" and {len(files) - 3} more" if len(files) > 3 else ""
        named = ", ".join(f"`{file.removeprefix('src/')}`" for file in files[:3])
        line = f"- [`{sha[:8]}`]({UPSTREAM}/commit/{sha}) {date} `{title}`: {named}{more}"
        length += len(line) + 1
        if length > MOST:
            lines.append(f"\nAnd {len(commits) - number} newer ones.")
            break
        lines.append(line)
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", type=Path, help="a clone of upstream, up to date")
    args = parser.parse_args()
    decided, errors = looked_at((COPY / "UPSTREAM.md").read_text())
    with tempfile.TemporaryDirectory() as temporary:
        repo = args.repo or Path(temporary)
        if not args.repo:
            subprocess.run(["git", "clone", "--quiet", "--bare", "--single-branch", UPSTREAM, temporary], check=True)
        commits = list(history(repo, BASE))
    # A decision may outlive the file it was about.
    errors += split(commits, decided)[1]
    if errors:
        sys.exit("\n".join(f"error: {error}" for error in errors))
    print(page(split(list(touching(commits, held_files(COPY), SPLIT_OFF)), decided)[0]), end="")


if __name__ == "__main__":
    main()
