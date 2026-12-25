#!/usr/bin/env python3
"""Write the picture behind docs/baselines/v0.9-wallpaper.json: gradients plus noise, from a fixed
seed, so that anyone can repeat that baseline. Only its size changes the GPU work, not what it shows.

    dev/bench-wallpaper.py /tmp/wallpaper.png          # 3840 x 2560, as recorded
    cargo bench -p poise-bench --bench baseline -- --wallpaper /tmp/wallpaper.png ...

Standard library only. Prints the picture's SHA-256, which the baseline file records.
"""

import argparse
import hashlib
import random
import struct
import sys
import zlib


def chunk(kind: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + kind
        + data
        + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    )


def rows(width: int, height: int, seed: int):
    noise = random.Random(seed)
    # A horizontal gradient per channel, in the upper bits; the noise fills the lower five.
    across = bytes(
        (min(223, (x * 224) // width) if c == 0 else (223 - (x * 224) // width) if c == 1 else 112)
        & 0xE0
        for x in range(width)
        for c in range(3)
    )
    low = int.from_bytes(bytes([0x1F]) * (width * 3), "big")
    for y in range(height):
        # A vertical gradient shifts every channel down the picture.
        shift = (y * 224) // height
        table = bytes(((v + shift) % 224) & 0xE0 for v in range(256))
        base = int.from_bytes(across.translate(table), "big")
        speckle = int.from_bytes(noise.randbytes(width * 3), "big") & low
        yield b"\x00" + (base | speckle).to_bytes(width * 3, "big")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("out")
    parser.add_argument("--width", type=int, default=3840)
    parser.add_argument("--height", type=int, default=2560)
    parser.add_argument("--seed", type=int, default=9)
    args = parser.parse_args()
    raw = b"".join(rows(args.width, args.height, args.seed))
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", args.width, args.height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 6))
        + chunk(b"IEND", b"")
    )
    with open(args.out, "wb") as f:
        f.write(png)
    print(f"{args.width}x{args.height} seed {args.seed} sha256 {hashlib.sha256(png).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
