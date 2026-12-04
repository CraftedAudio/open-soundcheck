# SPDX-License-Identifier: GPL-3.0-or-later
"""Turns the raw app screenshots into the manual's images.

The screenshots come from the real app, driven by
`crates/osmt-app/examples/manual_shots.rs` (2000 x 1250 px, 125 % scale):

    cargo run --release -p osmt-app --example manual_shots -- <work dir> <shots dir>
    python docs/manual/make_images.py <shots dir> <inter font dir>

Writes docs/manual/images/ (full shots, crops, the annotated window tour)
and assets/screenshots/hero.png for the README. Needs Pillow.
"""
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
OUT = HERE / "images"
REPO = HERE.parent.parent
ORANGE = (217, 138, 80)
INK = (27, 27, 31)
CREAM = (245, 239, 230)

# Crops (left, top, right, bottom) in screenshot pixels.
CROPS = {
    "bars": ("hero", (0, 0, 2000, 104)),
    "transport": ("hero", (0, 62, 1440, 104)),
    "lane-headers": ("soundcheck", (0, 172, 430, 482)),
    "selection": ("soundcheck", (420, 100, 1625, 640)),
    "takes-panel": ("soundcheck", (1626, 100, 2000, 390)),
    "meter-bridge": ("meter-bridge", (0, 100, 1440, 470)),
    "show-editor": ("show-editor", (14, 22, 800, 718)),
    "export-selection": ("export-selection", (700, 516, 1300, 732)),
    "export-sections": ("export-sections", (700, 494, 1300, 752)),
    "about": ("about", (812, 18, 1346, 384)),
    "remote": ("remote", (18, 24, 596, 738)),
}

# Window tour: number -> centre of its badge on the hero shot.
CALLOUTS = {
    1: (640, 16),
    2: (1462, 46),
    3: (1462, 82),
    4: (300, 156),
    5: (1530, 156),
    6: (330, 206),
    7: (1500, 600),
    8: (1960, 118),
    9: (1700, 1222),
}


def badge(draw, xy, n, font):
    x, y = xy
    r = 24
    draw.ellipse((x - r, y - r, x + r, y + r), fill=ORANGE, outline=CREAM, width=4)
    draw.text((x, y + 1), str(n), fill=INK, font=font, anchor="mm")


def main(shots: Path, fonts: Path):
    OUT.mkdir(exist_ok=True)
    full = {}
    for name in ["hero", "soundcheck", "meter-bridge", "show-editor",
                 "export-selection", "export-sections", "about", "remote"]:
        src = shots / f"{name}.png"
        if not src.exists():
            src = shots / f"{name}.ppm"
        full[name] = Image.open(src).convert("RGB")

    # Full-window shots, scaled for print (about 190 dpi across the page).
    for name in ["hero", "soundcheck", "meter-bridge"]:
        full[name].resize((1600, 1000), Image.LANCZOS).save(
            OUT / f"{name}.png", optimize=True)

    for out, (src, box) in CROPS.items():
        full[src].crop(box).save(OUT / f"{out}.png", optimize=True)

    font = ImageFont.truetype(str(fonts / "Inter-Bold.ttf"), 28)
    tour = full["hero"].copy()
    d = ImageDraw.Draw(tour)
    for n, xy in CALLOUTS.items():
        badge(d, xy, n, font)
    tour.resize((1600, 1000), Image.LANCZOS).save(OUT / "tour.png", optimize=True)

    # The phone page (FR-17), shot separately from the remote demo:
    #   cargo run -p osmt-remote --example remote_demo -- 0427 --local
    # then Record from the page, and a 500 x 640 px browser window at 2x.
    phone = shots / "phone.png"
    if phone.exists():
        Image.open(phone).convert("RGB").save(OUT / "phone.png", optimize=True)

    readme = REPO / "assets" / "screenshots"
    readme.mkdir(parents=True, exist_ok=True)
    full["hero"].resize((1600, 1000), Image.LANCZOS).save(
        readme / "hero.png", optimize=True)
    print("images written to", OUT, "and", readme)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
