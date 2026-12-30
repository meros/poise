#!/usr/bin/env python3
"""Print a code block of a guide: guide.py <guide.md> <words of the text right before the block>.

So the pictures use exactly what the guide tells a reader to write."""
import re, sys

parts = re.split(r"^```\w*\n(.*?)^```$", open(sys.argv[1], encoding="utf-8").read(), flags=re.S | re.M)
for text, block in zip(parts[::2], parts[1::2]):
    if sys.argv[2] in text:
        sys.exit(print(block, end=""))
sys.exit(f"guide.py: no block after {sys.argv[2]!r} in {sys.argv[1]}")
