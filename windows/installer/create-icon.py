#!/usr/bin/env python3
"""Create OpsDeskDrive.ico using only the Python standard library."""

from pathlib import Path
import struct
import zlib


SIZES = (16, 32, 48, 64, 128, 256)
OUTPUT = Path(__file__).resolve().parents[1] / "OpsDeskDrive" / "Assets" / "OpsDeskDrive.ico"


def circle(x, y, cx, cy, radius):
    dx, dy = x - cx, y - cy
    return dx * dx + dy * dy <= radius * radius


def inside_rounded_rect(x, y, left, top, right, bottom, radius):
    if left + radius <= x <= right - radius and top <= y <= bottom:
        return True
    if top + radius <= y <= bottom - radius and left <= x <= right:
        return True
    if ((x - (left + radius)) ** 2 + (y - (top + radius)) ** 2 <= radius * radius
            and x < left + radius and y < top + radius):
        return True
    if ((x - (right - radius)) ** 2 + (y - (top + radius)) ** 2 <= radius * radius
            and x > right - radius and y < top + radius):
        return True
    if ((x - (left + radius)) ** 2 + (y - (bottom - radius)) ** 2 <= radius * radius
            and x < left + radius and y > bottom - radius):
        return True
    if ((x - (right - radius)) ** 2 + (y - (bottom - radius)) ** 2 <= radius * radius
            and x > right - radius and y > bottom - radius):
        return True
    return False


def inside_cloud(x, y, s):
    if inside_rounded_rect(x, y, s * 0.20, s * 0.40, s * 0.86, s * 0.70, s * 0.08):
        return True
    return (circle(x, y, s * 0.30, s * 0.44, s * 0.17)
            or circle(x, y, s * 0.50, s * 0.31, s * 0.18)
            or circle(x, y, s * 0.68, s * 0.44, s * 0.20)
            or circle(x, y, s * 0.78, s * 0.54, s * 0.16))


def inside_lock(x, y, s):
    body = inside_rounded_rect(x, y, s * 0.58, s * 0.59, s * 0.90, s * 0.84, s * 0.05)
    shackle = (inside_rounded_rect(x, y, s * 0.65, s * 0.43, s * 0.83, s * 0.66, s * 0.09)
               and not inside_rounded_rect(x, y, s * 0.69, s * 0.48, s * 0.79, s * 0.68, s * 0.05))
    return body or shackle


def render_png(size):
    scale = 4
    pixels = bytearray()

    for py in range(size):
        pixels.append(0)
        for px in range(size):
            counts = [0, 0, 0, 0]
            for oy in range(scale):
                for ox in range(scale):
                    x = (px * scale + ox + 0.5) * 256 // (size * scale)
                    y = (py * scale + oy + 0.5) * 256 // (size * scale)
                    s = 256
                    xf, yf = x, y
                    if inside_lock(xf, yf, s):
                        color = (15, 23, 42, 255)
                    elif inside_cloud(xf, yf, s):
                        color = (37, 99, 235, 255)
                    elif (xf - 128) ** 2 + (yf - 128) ** 2 < 128 * 128:
                        color = (246, 249, 255, 255)
                    else:
                        color = (0, 0, 0, 0)
                    counts[0] += color[0]
                    counts[1] += color[1]
                    counts[2] += color[2]
                    counts[3] += color[3]
            div = scale * scale
            pixels.extend((counts[0] // div, counts[1] // div, counts[2] // div, counts[3] // div))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xffffffff)

    raw = bytes(pixels)
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    return png


def main():
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    entries = []
    images = []
    for size in SIZES:
        image = render_png(size)
        entries.append((size, len(image)))
        images.append(image)

    offset = 6 + 16 * len(entries)
    ico = bytearray(struct.pack("<HHH", 0, 1, len(entries)))
    for size, length in entries:
        width = 0 if size == 256 else size
        height = 0 if size == 256 else size
        ico.extend(struct.pack("<BBBBHHII", width, height, 0, 0, 1, 32, length, offset))
        offset += length
    for image in images:
        ico.extend(image)
    OUTPUT.write_bytes(ico)
    print(f"Wrote {OUTPUT} with sizes {', '.join(map(str, SIZES))}")


if __name__ == "__main__":
    main()
