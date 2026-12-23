#!/usr/bin/env python3
"""Draw djane's icon: two records, in the colours of the two decks.

Writes assets/djane-1024.png, using nothing but Python's standard library.
scripts/bundle-macos.sh turns that into the .icns the app bundle carries.
Run it again only to change the picture:

    python3 scripts/make-icon.py
"""
import math
import os
import struct
import zlib

SIZE = 1024
BACKGROUND = (27, 27, 30)
VINYL = (12, 12, 14)
GROOVE = (38, 38, 42)
DECK_A = (79, 163, 255)
DECK_B = (255, 159, 67)


def over(below, colour, alpha):
    """`colour` at `alpha` (0..1) on top of the pixel `below` (r, g, b, a)."""
    r, g, b, a = below
    out_a = alpha + a * (1 - alpha)
    if out_a <= 0:
        return (0, 0, 0, 0)
    mix = lambda c, under: (c * alpha + under * a * (1 - alpha)) / out_a
    return (mix(colour[0], r), mix(colour[1], g), mix(colour[2], b), out_a)


def edge(distance):
    """Coverage of a pixel whose centre is `distance` pixels inside a shape."""
    return min(1.0, max(0.0, distance + 0.5))


def rounded_square(x, y, margin, radius):
    """How far (x, y) is inside a square with rounded corners, in pixels."""
    half = SIZE / 2 - margin
    dx = abs(x - SIZE / 2) - (half - radius)
    dy = abs(y - SIZE / 2) - (half - radius)
    outside = math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0)
    return radius - outside


def record(pixel, x, y, cx, cy, radius, label):
    d = math.hypot(x - cx, y - cy)
    if d > radius + 1:
        return pixel
    pixel = over(pixel, VINYL, edge(radius - d))
    # Grooves: thin lighter rings between the label and the edge.
    for ring in (0.52, 0.62, 0.72, 0.82, 0.92):
        pixel = over(pixel, GROOVE, edge(3.0 - abs(d - ring * radius)) * 0.9)
    pixel = over(pixel, label, edge(0.40 * radius - d))
    pixel = over(pixel, BACKGROUND, edge(0.055 * radius - d))
    return pixel


def main():
    rows = []
    radius = 0.22 * SIZE
    a = (0.37 * SIZE, 0.40 * SIZE)
    b = (0.63 * SIZE, 0.60 * SIZE)
    for y in range(SIZE):
        row = bytearray([0])  # PNG filter type: none
        for x in range(SIZE):
            px, py = x + 0.5, y + 0.5
            pixel = over((0, 0, 0, 0), BACKGROUND, edge(rounded_square(px, py, 0.098 * SIZE, 0.185 * SIZE)))
            if pixel[3] > 0:
                inside = pixel[3]
                # Deck A's record, then a gap around deck B's, then deck B's on top.
                pixel = record(pixel, px, py, a[0], a[1], radius, DECK_A)
                d = math.hypot(px - b[0], py - b[1])
                pixel = over(pixel, BACKGROUND, edge(radius + 0.022 * SIZE - d))
                pixel = record(pixel, px, py, b[0], b[1], radius, DECK_B)
                pixel = (pixel[0], pixel[1], pixel[2], inside)
            row += bytes((round(pixel[0]), round(pixel[1]), round(pixel[2]), round(pixel[3] * 255)))
        rows.append(bytes(row))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
    png += chunk(b"IEND", b"")
    out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "djane-1024.png")
    with open(out, "wb") as file:
        file.write(png)
    print("wrote", os.path.normpath(out))


if __name__ == "__main__":
    main()
