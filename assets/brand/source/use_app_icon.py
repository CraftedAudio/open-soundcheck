# SPDX-License-Identifier: GPL-3.0-or-later
"""Puts the shipped app icon (assets/icon-1024.png, from assets/make_icon.py)
into the brand lockups in place of the alternative icon that build.py draws.

Run from the repo root after build.py (needs Pillow):
    python assets/brand/source/use_app_icon.py

SVGs: the 14 shapes of the alternative icon (tile, ring, 10 lanes, playhead,
dot) are replaced by an embedded PNG of the app icon. PNGs: the old tile is
painted over with the background and the app icon is drawn in its place.
The Crafted Audio mark in the social preview is left as it is.
"""
import base64
import io
import pathlib
import re

from PIL import Image

ROOT = pathlib.Path(__file__).resolve().parents[3]
BRAND = ROOT / "assets" / "brand"
ICON = Image.open(ROOT / "assets" / "icon-1024.png").convert("RGBA")
# The icon's tile inside the 1024 px image (transparent margin around it).
TILE = ICON.getchannel("A").getbbox()
TILE_W = TILE[2] - TILE[0]
ICON_SHAPES = 14  # tile + ring + 10 lanes + playhead + dot
NUM = re.compile(r"-?\d+(?:\.\d+)?")
ELEMENT = re.compile(r"<(?:path|rect)\b[^>]*/>")
LOCKUPS = ["osmt-banner", "osmt-logo-dark", "osmt-logo-light", "social-preview"]


def bbox(el: str):
    m = re.search(r'transform="matrix\(([^)]*)\)"', el)
    a, b, c, d, e, f = map(float, m.group(1).split(",")) if m else (1, 0, 0, 1, 0, 0)
    dm = re.search(r' d="([^"]*)"', el)
    if dm:
        n = list(map(float, NUM.findall(dm.group(1))))
        pts = list(zip(n[0::2], n[1::2]))
    else:
        g = {k: float(v) for k, v in re.findall(r'\b(x|y|width|height)="(-?[\d.]+)"', el)}
        x, y = g.get("x", 0), g.get("y", 0)
        pts = [(x, y), (x + g["width"], y + g["height"])]
    pts = [(a * x + c * y + e, b * x + d * y + f) for x, y in pts]
    xs, ys = [p[0] for p in pts], [p[1] for p in pts]
    return min(xs), min(ys), max(xs), max(ys)


def inside(inner, outer, slack=1.0):
    return (inner[0] >= outer[0] - slack and inner[1] >= outer[1] - slack
            and inner[2] <= outer[2] + slack and inner[3] <= outer[3] + slack)


def find_icon(svg: str):
    """Returns (start, end, tile bbox) of the alternative icon's shapes."""
    els = list(ELEMENT.finditer(svg))
    for i, el in enumerate(els[: len(els) - ICON_SHAPES + 1]):
        box = bbox(el.group(0))
        w, h = box[2] - box[0], box[3] - box[1]
        if not 40 < w < 1000 or abs(w - h) > 1:
            continue
        group = els[i + 1 : i + ICON_SHAPES]
        nxt = els[i + ICON_SHAPES] if i + ICON_SHAPES < len(els) else None
        if all(inside(bbox(g.group(0)), box) for g in group) and (
            nxt is None or not inside(bbox(nxt.group(0)), box)
        ):
            return el.start(), group[-1].end(), box
    raise SystemExit("alternative icon not found")


def placement(box):
    """Position and size of the full 1024 px icon so its tile fills `box`."""
    scale = (box[2] - box[0]) / TILE_W
    return box[0] - TILE[0] * scale, box[1] - TILE[1] * scale, 1024 * scale


def icon_png(size: int) -> bytes:
    buf = io.BytesIO()
    ICON.resize((size, size), Image.LANCZOS).save(buf, "PNG", optimize=True)
    return buf.getvalue()


def main():
    for name in LOCKUPS:
        svg_path = BRAND / f"{name}.svg"
        svg = svg_path.read_text(encoding="utf-8")
        start, end, box = find_icon(svg)
        x, y, size = placement(box)
        # Embed at 2x the drawn size, so the SVG stays sharp on HiDPI screens.
        data = base64.b64encode(icon_png(min(1024, round(size * 2)))).decode()
        image = (f'<image x="{x:.3f}" y="{y:.3f}" width="{size:.3f}" height="{size:.3f}" '
                 f'xlink:href="data:image/png;base64,{data}"/>')
        svg_path.write_text(svg[:start] + image + svg[end:], encoding="utf-8", newline="\n")

        png_path = BRAND / f"{name}.png"
        png = Image.open(png_path)
        mode = png.mode
        png = png.convert("RGBA")
        k = png.width / float(re.search(r'width="([\d.]+)"', svg).group(1))
        bx = [v * k for v in box]
        bg = png.getpixel((int(bx[0]) - 6, int((bx[1] + bx[3]) / 2)))
        png.paste(bg, (int(bx[0]) - 2, int(bx[1]) - 2, int(bx[2]) + 3, int(bx[3]) + 3))
        px, py, ps = (v * k for v in (x, y, size))
        icon = ICON.resize((round(ps), round(ps)), Image.LANCZOS)
        png.alpha_composite(icon, (round(px), round(py)))
        png.convert(mode).save(png_path, optimize=True)
        print(f"{name}: icon at {[round(v) for v in box]}")


if __name__ == "__main__":
    main()
