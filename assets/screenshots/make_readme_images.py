# SPDX-License-Identifier: GPL-3.0-or-later
"""Makes the README's screenshots from the real app.

The app is driven by the manual's screenshot script in its README scenario
(a fuller show: setlist, Go, pre-roll, auto-markers, backup, click and a
backing track, a base mix and section mixes), which saves 2000 x 1250 px shots:

    cargo build --release -p osmt-app --example manual_shots
    cd <empty work dir>          # the status bar shows the folder path
    <repo>/target/release/examples/manual_shots Shows shots readme
    python <repo>/assets/screenshots/make_readme_images.py shots

The two phone pages are browser shots of the real page, served by the
remote demo, saved into the same folder as phone-show.png and
phone-playback.png (500 x 1000 CSS px at 2x, headless Edge or Chrome):

    cargo run -p osmt-remote --example remote_demo -- 0427 --local
    cargo run -p osmt-remote --example osc_send -- --to 127.0.0.1:9010 /osmt/play
    msedge --headless=new --window-size=500,1000 --force-device-scale-factor=2
        --virtual-time-budget=4000 --screenshot=shots/phone-playback.png
        "http://127.0.0.1:8010/#pin=0427&page=playback"
    (then /osmt/record, and the same with page=show into phone-show.png)

The manual's Clock page shot is the same, landscape (MSYS_NO_PATHCONV=1 for
osc_send in Git Bash; --time sets the clock's time of day):

    remote_demo -- 0427 --local --time 21:14, then /osmt/record
    msedge --headless=new --window-size=844,390 --force-device-scale-factor=2
        --screenshot=shots/phone-clock.png "http://127.0.0.1:8010/clock#pin=0427"

Writes the PNGs next to this script. Needs Pillow.
"""
import sys
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent

# name -> (shot, crop box in shot pixels or None for the whole window,
#          width to scale to or None)
IMAGES = {
    "hero": ("readme-hero", None, 1600),
    "toolbar": ("readme-hero", (0, 62, 2000, 134), None),
    "play-tracks": ("readme-hero", (0, 170, 1540, 360), 1200),
    "lane-headers": ("readme-soundcheck", (0, 205, 425, 665), None),
    "setlist": ("readme-setlist", (20, 22, 1060, 302), None),
    "meter-bridge": ("readme-meters", (0, 140, 1482, 490), 1200),
    "soundcheck": ("readme-soundcheck", None, 1600),
    "export-daw": ("readme-export-daw", (704, 482, 1296, 768), None),
    "mixer": ("readme-mixer", (0, 140, 1536, 1040), 1200),
    "bounce": ("readme-bounce", (18, 20, 572, 470), None),
    "preflight": ("readme-preflight", (18, 20, 722, 756), None),
    "strip": ("readme-strip", (20, 450, 920, 1222), None),
    "phone-show": ("phone-show", (0, 0, 1000, 1500), 500),
    "phone-playback": ("phone-playback", (0, 0, 1000, 1500), 500),
}


def load(shots: Path, name: str) -> Image.Image:
    for ext in ("png", "ppm"):
        p = shots / f"{name}.{ext}"
        if p.exists():
            return Image.open(p).convert("RGB")
    raise SystemExit(f"missing {name} in {shots}")


def main(shots: Path):
    cache = {}
    for out, (shot, box, width) in IMAGES.items():
        if shot.startswith("phone-") and not any(
            (shots / f"{shot}.{e}").exists() for e in ("png", "ppm")
        ):
            print("kept", out, "(no browser shot)")
            continue
        img = cache.setdefault(shot, load(shots, shot))
        if box:
            img = img.crop(box)
        if width and img.width != width:
            img = img.resize((width, round(img.height * width / img.width)), Image.LANCZOS)
        img.save(HERE / f"{out}.png", optimize=True)
        print("wrote", out, img.size)


if __name__ == "__main__":
    main(Path(sys.argv[1]))
