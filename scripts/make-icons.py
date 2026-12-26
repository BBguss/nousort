#!/usr/bin/env python3
"""Generate the nousort app icon (.ico) and UI logo (.png).

A rounded-square tile with a diagonal violet -> cyan gradient and a dark,
stroked folder outline with a plus inside. Drawn at 4x and reduced.

Needs Pillow. Run from the repository root: python3 scripts/make-icons.py
"""
import colorsys
import io
import struct
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates/nousort/assets/icon"
SS = 4  # supersampling factor


def hsl(h, s, l):
    r, g, b = colorsys.hls_to_rgb(h / 360, l / 100, s / 100)
    return (round(r * 255), round(g * 255), round(b * 255))


VIOLET = hsl(258, 82, 74)
CYAN = hsl(196, 92, 66)
INK = hsl(226, 40, 8)


def gradient(n):
    """Diagonal gradient: violet at the top-left corner, cyan at the bottom-right."""
    mask = Image.new("L", (n, n))
    span = max(2 * (n - 1), 1)
    mask.putdata([round(255 * (x + y) / span) for y in range(n) for x in range(n)])
    return Image.composite(Image.new("RGB", (n, n), CYAN), Image.new("RGB", (n, n), VIOLET), mask)


def folder_mask(n, inset):
    """Folder silhouette (tab + body), shrunk by `inset` pixels on every side."""
    m = Image.new("L", (n, n), 0)
    d = ImageDraw.Draw(m)
    left, right = 0.20 * n, 0.80 * n
    tab_top, body_top, bottom = 0.25 * n, 0.34 * n, 0.76 * n
    tab_right = 0.47 * n
    r = 0.07 * n
    # Tab reaches well into the body so the two shapes join into one outline.
    d.rounded_rectangle(
        (left + inset, tab_top + inset, tab_right - inset, body_top + 2 * r),
        radius=max(r - inset, 1), fill=255)
    d.rounded_rectangle(
        (left + inset, body_top + inset, right - inset, bottom - inset),
        radius=max(r - inset, 1), fill=255)
    return m, (left, body_top, right, bottom)


def tile(size):
    n = size * SS
    img = gradient(n).convert("RGBA")
    # Thicker strokes at small sizes so the glyph survives the reduction.
    stroke = n * (0.085 if size < 48 else 0.065)

    outer, (left, top, right, bottom) = folder_mask(n, 0)
    inner, _ = folder_mask(n, stroke)
    ink = ImageChops.subtract(outer, inner)

    d = ImageDraw.Draw(ink)
    cx, cy = (left + right) / 2, (top + bottom) / 2 + 0.01 * n
    arm = 0.11 * n
    half = stroke / 2
    rad = half
    d.rounded_rectangle((cx - arm, cy - half, cx + arm, cy + half), radius=rad, fill=255)
    d.rounded_rectangle((cx - half, cy - arm, cx + half, cy + arm), radius=rad, fill=255)

    img.paste(Image.new("RGBA", (n, n), INK + (255,)), (0, 0), ink)

    corners = Image.new("L", (n, n), 0)
    ImageDraw.Draw(corners).rounded_rectangle((0, 0, n - 1, n - 1), radius=int(n * 0.22), fill=255)
    img.putalpha(corners)
    return img.resize((size, size), Image.LANCZOS)


def png_bytes(img):
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=True)
    return buf.getvalue()


def write_ico(path, sizes):
    images = [(s, png_bytes(tile(s))) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries, blobs = b"", b""
    for s, data in images:
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset + len(blobs))
        blobs += data
    path.write_bytes(header + entries + blobs)


OUT.mkdir(parents=True, exist_ok=True)
write_ico(OUT / "nousort.ico", [16, 24, 32, 48, 64, 128, 256])
tile(256).save(OUT / "logo.png", optimize=True)
print("icons written", file=sys.stderr)
