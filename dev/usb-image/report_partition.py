#!/usr/bin/env python3
"""Adds a small FAT partition behind an image, for the reports: Windows can read it.

Usage: report_partition.py IMAGE      needs mkfs.vfat and mcopy

The image is an ISO file that also has a table of partitions in its first block, as `xorriso
-isohybrid-mbr` writes it. The partition becomes the third one there.
"""

import struct
import subprocess
import sys
from pathlib import Path

LABEL = "POISEREPORT"
SECTOR = 512
MIB = 1024 * 1024
SIZE = 64 * MIB
# FAT32 with LBA: Windows gives it a letter.
KIND = 0x0C

README = """Poise from a USB stick keeps its reports here, once you have looked at one and saved it.
They are text files: double-click one to read it. Nothing is sent by itself.

What to do with one: https://github.com/meros/poise/blob/main/docs/USB_IMAGE.md
"""


def entries(block):
    """Kind, first sector and length of each of the four partitions."""
    if block[510:512] != b"\x55\xaa":
        raise ValueError("no table of partitions in the first block")
    found = []
    for number in range(4):
        entry = block[446 + 16 * number : 462 + 16 * number]
        found.append((entry[4], *struct.unpack("<II", entry[8:16])))
    return found


def with_partition(block, first, sectors):
    """The first block with one more partition, in the third place."""
    table = entries(block)
    if table[2] != (0, 0, 0):
        raise ValueError(f"the third partition is taken: {table[2]}")
    if any(kind == 0xEE for kind, _, _ in table):
        raise ValueError("a GPT disk: this table is not the one that counts")
    if any(start + length > first for _, start, length in table):
        raise ValueError("it would lie over another partition")
    # Cylinders, heads and sectors: "beyond what these can say".
    entry = struct.pack("<B3sB3sII", 0, b"\xfe\xff\xff", KIND, b"\xfe\xff\xff", first, sectors)
    return block[: 446 + 32] + entry + block[446 + 48 :]


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    image = Path(sys.argv[1])
    start = -(-image.stat().st_size // MIB) * MIB
    with open(image, "r+b") as file:
        block = with_partition(file.read(SECTOR), start // SECTOR, SIZE // SECTOR)
        file.truncate(start + SIZE)
        file.seek(0)
        file.write(block)
    offset = ["--offset", str(start // SECTOR)]
    # One sector for each cluster: with fewer clusters than 65525 Windows would take it for FAT16.
    fat32 = ["-F", "32", "-s", "1", "-n", LABEL]
    subprocess.run(["mkfs.vfat", *fat32, *offset, str(image), str(SIZE // 1024)], check=True)
    readme = README.replace("\n", "\r\n").encode()
    subprocess.run(["mcopy", "-i", f"{image}@@{start}", "-", "::README.txt"], input=readme, check=True)


if __name__ == "__main__":
    main()
