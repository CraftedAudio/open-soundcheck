# SPDX-License-Identifier: GPL-3.0-or-later
"""Turns the raw app screenshots into the manual's images.

The screenshots come from the real app, driven by
`crates/osmt-app/examples/manual_shots.rs` (2000 x 1250 px, 125 % scale):

    cargo run --release -p osmt-app --example manual_shots -- <work dir> <shots dir>
    cargo run --release -p osmt-app --example manual_shots -- <work dir 2> <shots dir> readme
    python docs/manual/make_images.py <shots dir> <inter font dir>

The second run is the README scenario (setlist, play tracks, click); a few
of the manual's pictures are cut from it. The phone pages (phone-show.png,
phone-playback.png, phone-clock.png) are browser shots into the same folder,
as described in assets/screenshots/make_readme_images.py; report.png is a
browser shot (1000 x 1400 CSS px at 1.5x) of the show report the README run
writes into its recording folder's Reports/. Run from a neutral folder: the
status bar shows the work dir's path.

Writes docs/manual/images/ (full shots, crops, the annotated window tour).
The README's screenshots come from assets/screenshots/make_readme_images.py.
Needs Pillow.
"""
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
OUT = HERE / "images"
ORANGE = (217, 138, 80)
INK = (27, 27, 31)
CREAM = (245, 239, 230)

# Crops (left, top, right, bottom) in screenshot pixels.
CROPS = {
    "bars": ("hero", (0, 0, 2000, 134)),
    "transport": ("hero", (0, 62, 2000, 134)),
    "lane-headers": ("soundcheck", (0, 175, 425, 508)),
    "selection": ("soundcheck", (470, 140, 1615, 660)),
    "takes-panel": ("soundcheck", (1620, 135, 2000, 420)),
    "meter-bridge": ("meter-bridge", (0, 140, 1410, 495)),
    "show-editor": ("show-editor", (14, 22, 798, 718)),
    "export-selection": ("export-selection", (704, 506, 1294, 746)),
    "export-sections": ("export-sections", (704, 484, 1294, 768)),
    "about": ("about", (812, 18, 1342, 382)),
    "remote": ("remote", (16, 22, 598, 600)),
    # From the README scenario's shots.
    "setlist": ("readme-setlist", (18, 20, 1062, 306)),
    "setlist-bar": ("readme-hero", (0, 98, 1545, 136)),
    "play-tracks": ("readme-hero", (0, 170, 1540, 360)),
    "export-daw": ("readme-export-daw", (704, 482, 1296, 768)),
    "mixer": ("readme-mixer", (0, 140, 1536, 1040)),
    "stereo": ("readme-stereo", (18, 26, 572, 430)),
    "grab": ("readme-grab", (18, 448, 798, 1100)),
    "bounce": ("readme-bounce", (18, 20, 572, 470)),
    "bounce-done": ("readme-bounce-done", (18, 20, 672, 500)),
    "share": ("readme-share", (18, 236, 672, 744)),
    "big-clock": ("readme-clock", (18, 20, 922, 526)),
    "preflight": ("readme-preflight", (18, 20, 722, 756)),
    "schedule": ("readme-schedule", (744, 160, 1642, 456)),
    "strip": ("readme-strip", (20, 450, 920, 1222)),
    "strip-light": ("readme-strip-light", (20, 450, 920, 1222)),
}

# Window tour: number -> centre of its badge on the hero shot.
CALLOUTS = {
    1: (790, 16),
    2: (1462, 46),
    3: (1960, 112),
    4: (420, 117),
    5: (1388, 157),
    6: (1520, 186),
    7: (330, 222),
    8: (1500, 600),
    9: (1960, 190),
    10: (1700, 1222),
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
                 "export-selection", "export-sections", "about", "remote",
                 "readme-hero", "readme-setlist", "readme-export-daw", "readme-mixer",
                 "readme-stereo", "readme-grab", "readme-bounce", "readme-bounce-done",
                 "readme-share", "readme-clock", "readme-preflight", "readme-schedule",
                 "readme-strip", "readme-strip-light"]:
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

    # The phone pages (FR-17): Show while recording, and Playback.
    # Without new browser shots, the committed images are kept.
    for src, out in [("phone-show", "phone"), ("phone-playback", "phone-playback")]:
        if not (shots / f"{src}.png").exists():
            print("kept", out, "(no", src + ".png)")
            continue
        img = Image.open(shots / f"{src}.png").convert("RGB").crop((0, 0, 1000, 1500))
        img.resize((500, 750), Image.LANCZOS).save(OUT / f"{out}.png", optimize=True)

    # The phone's Clock page (844 x 390 CSS px at 2x) and the top of the
    # show report (1000 px wide at 1.5x), both browser shots.
    for src, out, box, size in [
        ("phone-clock", "phone-clock", None, (844, 390)),
        ("report", "report", (225, 0, 1275, 1160), (700, 773)),
    ]:
        if not (shots / f"{src}.png").exists():
            print("kept", out, "(no", src + ".png)")
            continue
        img = Image.open(shots / f"{src}.png").convert("RGB")
        if box:
            img = img.crop(box)
        img.resize(size, Image.LANCZOS).save(OUT / f"{out}.png", optimize=True)

    print("images written to", OUT)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
