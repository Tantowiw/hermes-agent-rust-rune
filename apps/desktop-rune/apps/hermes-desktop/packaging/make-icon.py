#!/usr/bin/env python3
"""Draw the app icon (a white H on an amber rounded square) and build `AppIcon.icns` from it.

No third-party code: the PNG is written with `zlib`, the sizes come from macOS `sips`, the bundle
from `iconutil`. The result is committed (`AppIcon.icns`); run this only to change the icon:

    python3 -I apps/hermes-desktop/packaging/make-icon.py
"""
import math
import pathlib
import struct
import subprocess
import sys
import tempfile
import zlib

SIZE = 1024
RADIUS = 228          # corner radius of the square, about macOS's
TOP, BOTTOM = (247, 176, 51), (217, 119, 6)
# The H, in the 1024 grid: two stems and a crossbar.
BARS = [(300, 262, 392, 762), (632, 262, 724, 762), (392, 468, 632, 556)]


def coverage(x: float, y: float) -> float:
    """How much of the pixel centred at (x, y) the rounded square covers (soft 1 px edge)."""
    dx = max(abs(x - SIZE / 2) - (SIZE / 2 - RADIUS), 0.0)
    dy = max(abs(y - SIZE / 2) - (SIZE / 2 - RADIUS), 0.0)
    return min(max(RADIUS - math.hypot(dx, dy) + 0.5, 0.0), 1.0)


def in_h(x: int, y: int) -> bool:
    return any(x0 <= x < x1 and y0 <= y < y1 for x0, y0, x1, y1 in BARS)


def png(path: pathlib.Path) -> None:
    rows = bytearray()
    for y in range(SIZE):
        rows.append(0)  # filter: none
        t = y / (SIZE - 1)
        base = tuple(round(TOP[i] + (BOTTOM[i] - TOP[i]) * t) for i in range(3))
        for x in range(SIZE):
            a = coverage(x + 0.5, y + 0.5)
            r, g, b = (255, 255, 255) if in_h(x, y) else base
            rows += bytes((r, g, b, round(255 * a)))
    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    header = struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0)
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b""))


def main() -> int:
    out = pathlib.Path(__file__).with_name("AppIcon.icns")
    with tempfile.TemporaryDirectory() as tmp:
        master = pathlib.Path(tmp) / "icon-1024.png"
        png(master)
        iconset = pathlib.Path(tmp) / "AppIcon.iconset"
        iconset.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = size * scale
                name = f"icon_{size}x{size}{'@2x' if scale == 2 else ''}.png"
                subprocess.run(["sips", "-z", str(px), str(px), str(master), "--out", str(iconset / name)],
                               check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["iconutil", "-c", "icns", str(iconset), "-o", str(out)], check=True)
    print(f"wrote {out} ({out.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
