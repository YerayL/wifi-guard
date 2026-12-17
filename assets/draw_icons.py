"""Draw the four WiFi Guard icons from geometry. Only needed to change the artwork.

Requires Python 3.10+ and Pillow 10.4+. Run with no arguments to rebuild all ICOs.
Use --preview PATH.png to write a comparison sheet as well.
"""

import argparse
from math import cos, pi, sin
from pathlib import Path
from struct import pack
from zlib import compress, crc32

from PIL import Image, ImageColor, ImageDraw


SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)
# Top, middle, bottom, shaded edge.
PALETTES = {
    "app": ("#39bfff", "#1679f7", "#2443d7", "#183bb0"),
    "online": ("#24d8ac", "#00aa85", "#007b6e", "#006454"),
    "retry": ("#ffbc35", "#f48a0c", "#e75211", "#b9430d"),
    "paused": ("#a1aec0", "#74859e", "#4a5b74", "#334155"),
}
# Width, dot Y, dot radius, outer and inner signal radii, signal stroke.
# Align arc crests and the signal dot to the pixel grid at common tray DPIs.
HINTS = {
    16: (14, 11, 1.26, 7, 4, 1.67),
    20: (18, 13.5, 1.57, 8.5, 4.8, 2.02),
    24: (22, 16.5, 1.88, 10.5, 6, 2.48),
    32: (28, 22, 2.50, 14, 8, 3.28),
}


def cubic(p0, p1, p2, p3):
    for i in range(49):
        t = i / 48
        a = 1 - t
        yield tuple(
            x * a**3 + 3 * y * a**2 * t + 3 * z * a * t**2 + w * t**3
            for x, y, z, w in zip(p0, p1, p2, p3)
        )


def shield(n, width, inset):
    # One gently crowned half. Reflect across pixel centres for exact symmetry.
    half = [
        *cubic((0, 0), (.2, 0), (.43, .092), (.846, .122)),
        *cubic((.846, .122), (.952, .13), (1, .169), (1, .224)),
        (1, .429),
        *cubic((1, .429), (1, .687), (.69, .856), (.103, .988)),
        *cubic((.103, .988), (.042, 1.002), (.023, 1), (0, 1)),
    ]
    offset = n * .015 + inset
    edge = [
        (round((n - 1) / 2 + (width / 2 - inset) * x),
         round(offset + (n - 1 - 2 * offset) * y))
        for x, y in half
    ]
    return edge + [(n - 1 - x, y) for x, y in reversed(edge)]


def signal(draw, n, y, radius, stroke):
    angle = .235 * pi
    steps = 92
    t = [-angle + 2 * angle * i / steps for i in range(steps + 1)]
    cx = (n - 1) / 2

    def ring(at):
        return [(round(cx + at * sin(a)), round(y - at * cos(a))) for a in t]

    draw.polygon(ring(radius + stroke / 2) + ring(radius - stroke / 2)[::-1], "white")
    for x, top in (ring(radius)[0], ring(radius)[-1]):
        draw.circle((x, top), stroke / 2, "white")


def draw_icon(size, colors):
    scale = max(4, 1024 // size)
    n = scale * size
    width, y, dot, big, small, stroke = HINTS.get(
        size, (size * .875, size * .684, size * .076, size * .428,
               size * .242, size * .10)
    )
    width *= scale
    top, mid, base, rim = map(ImageColor.getrgb, colors)
    out = Image.new("RGBA", (n, n))
    draw = ImageDraw.Draw(out)
    outline = shield(n, width, 0)
    draw.polygon(outline, rim)

    # Fine lip at large sizes, substantially reduced in the tray.
    inset = n * (.012 if size >= 32 else .008)
    boundary = shield(n, width, inset)
    mask = Image.new("L", (n, n))
    ImageDraw.Draw(mask).polygon(boundary, 255)
    face = Image.new("RGB", (1, n))
    for row in range(n):
        t = row / (n - 1)
        a, b, mix = (top, mid, t / .53) if t <= .53 else (mid, base, (t - .53) / .47)
        face.putpixel((0, row), tuple(round(x + (y - x) * mix) for x, y in zip(a, b)))
    face = face.resize((n, n), Image.Resampling.NEAREST)
    tint = ImageDraw.Draw(face, "RGBA")
    if size >= 32:
        # One broad reflected curve and a narrow bevel keep the outline visible.
        bend = cubic((.07, .87), (.44, .79), (.72, .61), (.96, .22))
        tint.polygon([(x * n, y * n) for x, y in bend] + [(n, n), (0, n)], (*rim, 45))
        tint.line(boundary, (255, 255, 255, 90), width=round(n * .016))
    out.paste(face, mask=mask)
    cy = y * scale - .5
    for r in (big, small):
        signal(draw, n, cy, r * scale, stroke * scale)
    draw.circle(((n - 1) / 2, cy), dot * scale, "white")
    return out.resize((size, size), Image.Resampling.BOX)


def png(image):
    # These flat horizontal gradients compress best with PNG filter 0.
    def chunk(tag, data):
        return pack(">I", len(data)) + tag + data + pack(">I", crc32(tag + data))

    width, height = image.size
    stride = 4 * width
    raw = image.tobytes()
    rows = b"".join(b"\0" + raw[i:i + stride] for i in range(0, len(raw), stride))
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", compress(rows, 9))
            + chunk(b"IEND", b""))


def write_ico(path, icons):
    # Store the hand-tuned sizes independently. A 0 dimension means 256 pixels.
    directory = bytearray(pack("<HHH", 0, 1, len(icons)))
    frames = bytearray()
    for s, image in icons.items():
        data = png(image)
        offset = 6 + 16 * len(icons) + len(frames)
        directory.extend(pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset))
        frames.extend(data)
    path.write_bytes(directory + frames)
    with Image.open(path) as saved:
        assert saved.ico.sizes() == {(s, s) for s in icons}
        for s, expected in icons.items():
            assert saved.ico.getimage((s, s)).tobytes() == expected.tobytes()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--preview", type=Path)
    args = parser.parse_args()
    preview = Image.new("RGBA", (800, 344), "#f7f8fb")
    ImageDraw.Draw(preview).rectangle((0, 262, 799, 343), "#20232b")
    for column, (name, palette) in enumerate(PALETTES.items()):
        # Windows needs the larger frames in Explorer only. Keep tray states small.
        icons = {s: draw_icon(s, palette) for s in SIZES if name == "app" or s <= 64}
        write_ico(Path(__file__).with_name(name + ".ico"), icons)
        if not args.preview:
            continue
        center = 100 + 200 * column
        preview.alpha_composite(draw_icon(128, palette), (center - 64, 30))
        for x, s in [(-70, 16), (-33, 20), (8, 24), (58, 32)]:
            for y in (215, 301):
                preview.alpha_composite(icons[s], (center + x - s // 2, y - s // 2))
    if args.preview:
        preview.convert("RGB").save(args.preview)


if __name__ == "__main__":
    main()
