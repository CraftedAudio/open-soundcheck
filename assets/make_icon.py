# SPDX-License-Identifier: GPL-3.0-or-later
"""Draws the Open Soundcheck MT app icon (the icon's source).

Run: python assets/make_icon.py  (needs Pillow). Writes assets/icon-<n>.png
for n in 32, 64, 128, 256, 512, 1024 and assets/icon.ico.
"""

import math
from pathlib import Path

from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent
BIG = 2048  # drawn large, scaled down for smooth edges

BG = (30, 34, 40, 255)
LANE = (44, 50, 58, 255)
WAVES = [(90, 200, 120), (80, 170, 230), (240, 190, 70), (200, 120, 230)]
RED = (225, 50, 50, 255)


def draw() -> Image.Image:
    img = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    m = BIG * 0.06
    d.rounded_rectangle([m, m, BIG - m, BIG - m], radius=BIG * 0.2, fill=BG)

    # Four track lanes with waveforms.
    left, right = BIG * 0.17, BIG * 0.83
    top, lane_h, gap = BIG * 0.2, BIG * 0.13, BIG * 0.035
    for i, color in enumerate(WAVES):
        y0 = top + i * (lane_h + gap)
        d.rounded_rectangle(
            [left, y0, right, y0 + lane_h], radius=lane_h * 0.25, fill=LANE
        )
        mid = y0 + lane_h / 2
        bars = 46
        step = (right - left - lane_h * 0.4) / bars
        for b in range(bars):
            x = left + lane_h * 0.2 + b * step
            env = 0.25 + 0.75 * abs(math.sin(b * 0.23 + i * 1.3)) * (
                0.6 + 0.4 * math.sin(b * 0.71 + i)
            )
            h = lane_h * 0.42 * max(0.12, env)
            d.rectangle([x, mid - h, x + step * 0.55, mid + h], fill=color + (255,))

    # Record dot, bottom right.
    r = BIG * 0.11
    cx, cy = BIG * 0.74, BIG * 0.8
    d.ellipse([cx - r * 1.18, cy - r * 1.18, cx + r * 1.18, cy + r * 1.18], fill=BG)
    d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=RED)
    return img


def main() -> None:
    img = draw()
    sizes = [32, 64, 128, 256, 512, 1024]
    for n in sizes:
        img.resize((n, n), Image.LANCZOS).save(OUT / f"icon-{n}.png")
    img.resize((256, 256), Image.LANCZOS).save(
        OUT / "icon.ico", sizes=[(16, 16), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    )


if __name__ == "__main__":
    main()
