# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the Open Soundcheck MT brand set (Crafted Audio family).
Text is set in Inter Display, then outlined by `rsvg-convert -f svg` so the SVGs need no fonts."""
import subprocess, pathlib, shutil
from icon import mark_parts

OUT = pathlib.Path("dist"); OUT.mkdir(exist_ok=True)
D = dict(bg="#1B1B1F", tile="#2A2A30", ring="#A06941", orange="#D98A50", cream="#F5EFE6", text="#F5EFE6", sub="#A9A39A")
L = dict(bg="#FFFFFF", tile="#1B1B1F", ring="#945B32", orange="#C8763A", cream="#F5EFE6", text="#1B1B1F", sub="#6B6760")
FONT = "Inter Display"

def mark(c, x, y, size, tile=True, rx_ratio=0.2):
    """OSMT mark in a rounded tile, top-left at (x, y), `size` px square."""
    s = size/1024
    m = mark_parts().replace("#A06941", c["ring"]).replace("#D98A50", c["orange"]).replace("#F5EFE6", c["cream"])
    t = f'<rect width="1024" height="1024" rx="{1024*rx_ratio}" fill="{c["tile"]}"/>' if tile else ""
    return f'<g transform="translate({x},{y}) scale({s})">{t}{m}</g>'

def crafted_mark(c, x, y, size):
    """Crafted Audio mark (vector redraw of crafted-audio-mark.png) in its tile."""
    s = size/1000
    bars = [(263,145,"cream"),(357,280,"cream"),(450,415,"orange"),(550,415,"orange"),(643,280,"cream"),(737,145,"cream")]
    b = "".join(f'<rect x="{cx-28.5}" y="{500-h/2}" width="57" height="{h}" rx="28.5" fill="{c[k]}"/>' for cx,h,k in bars)
    return (f'<g transform="translate({x},{y}) scale({s})"><rect width="1000" height="1000" rx="200" fill="{c["tile"]}"/>'
            f'<circle cx="500" cy="500" r="354" fill="none" stroke="{c["ring"]}" stroke-width="26"/>{b}</g>')

def wordmark(c, x, y, size, mt=True):
    mt_span = f'<tspan font-weight="900" fill="{c["orange"]}"> MT</tspan>' if mt else ""
    return (f'<text xml:space="preserve" x="{x}" y="{y}" font-family="{FONT}" font-size="{size}" fill="{c["text"]}" letter-spacing="{-0.02*size}">'
            f'<tspan font-weight="300">Open </tspan><tspan font-weight="900">Soundcheck</tspan>{mt_span}</text>')

def svg(w, h, body, bg=None, rx=0):
    b = f'<rect width="{w}" height="{h}" rx="{rx}" fill="{bg}"/>' if bg else ""
    return f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{b}{body}</svg>'

def emit(name, content, png_widths=()):
    raw = OUT/f".{name}.raw.svg"; raw.write_text(content)
    subprocess.run(["rsvg-convert", "-f", "svg", "-o", str(OUT/f"{name}.svg"), str(raw)], check=True)
    for w in png_widths:
        suffix = "" if len(png_widths) == 1 else f"-{w}"
        subprocess.run(["rsvg-convert", "-w", str(w), "-o", str(OUT/f"{name}{suffix}.png"), str(raw)], check=True)
    raw.unlink()

# 1. App icon (macOS/Windows/Linux) and bare mark
emit("app-icon", svg(1024, 1024, mark(D, 0, 0, 1024, rx_ratio=230/1024)), (1024, 512, 256, 128, 64, 32, 16))
emit("osmt-mark", svg(1024, 1024, mark(D, 0, 0, 1024, tile=False)), (1024,))

# 2. Primary lockups, same proportions as crafted-audio-dark/light.png (1760 x 720 family; wider for the longer name)
for c, name in ((D, "osmt-logo-dark"), (L, "osmt-logo-light")):
    body = (mark(c, 200, 228, 264, rx_ratio=0.2) +
            wordmark(c, 520, 384, 136) +
            f'<text xml:space="preserve" x="526" y="465" font-family="{FONT}" font-size="30" font-weight="400" letter-spacing="9" fill="{c["sub"]}">LIVE MULTITRACK RECORDER</text>')
    emit(name, svg(2080, 720, body, bg=c["bg"]), (2080,))

# 3. README banner (matches vst-craft-banner.png: 1280 x 320, rounded, endorsement line)
c = D
body = (mark(c, 72, 76, 168, rx_ratio=0.2) +
        wordmark(c, 284, 178, 84) +
        f'<text xml:space="preserve" x="288" y="232" font-family="{FONT}" font-size="22" fill="{c["text"]}"><tspan font-weight="800">Crafted</tspan><tspan font-weight="400"> Audio</tspan>'
        f'<tspan fill="{c["orange"]}" font-weight="700">  •  </tspan><tspan font-weight="400" fill="#CFC8BE">Multitrack recorder for live sound</tspan></text>')
emit("osmt-banner", svg(1280, 320, body, bg=c["bg"], rx=24), (1280,))

# 4. GitHub social preview (matches social-preview.png: 1280 x 640)
body = (crafted_mark(c, 120, 104, 72) +
        f'<text xml:space="preserve" x="212" y="152" font-family="{FONT}" font-size="34" fill="{c["text"]}"><tspan font-weight="800">Crafted</tspan><tspan font-weight="300"> Audio</tspan></text>' +
        mark(c, 120, 236, 150, rx_ratio=0.2) +
        f'<text xml:space="preserve" x="300" y="300" font-family="{FONT}" font-size="64" font-weight="300" letter-spacing="-1.3" fill="{c["text"]}">Open</text>'
        f'<text xml:space="preserve" x="296" y="378" font-family="{FONT}" font-size="84" font-weight="900" letter-spacing="-1.7" fill="{c["text"]}">Soundcheck<tspan fill="{c["orange"]}"> MT</tspan></text>' +
        f'<rect x="120" y="440" width="120" height="3" fill="{c["ring"]}"/>' +
        f'<text xml:space="preserve" x="120" y="500" font-family="{FONT}" font-size="30" font-weight="400" fill="#CFC8BE">Open-source multitrack recorder and virtual soundcheck</text>' +
        f'<text xml:space="preserve" x="120" y="545" font-family="{FONT}" font-size="30" font-weight="400" fill="#CFC8BE">Rust · ASIO · CoreAudio · ALSA/JACK · GPL-3.0</text>')
emit("social-preview", svg(1280, 640, body, bg=c["bg"]), (1280,))

# 5. Windows .ico
subprocess.run(["convert"] + [str(OUT/f"app-icon-{w}.png") for w in (256, 128, 64, 32, 16)] + [str(OUT/"app-icon.ico")], check=True)

# 6. Crafted Audio parent-brand files, copied unchanged
src = pathlib.Path("/home/claude/craftedaudio/vst_craft_installer/assets/brand")
ca = OUT/"crafted-audio"; ca.mkdir(exist_ok=True)
for f in ("crafted-audio-dark.png", "crafted-audio-light.png", "crafted-audio-mark.png"):
    shutil.copy(src/f, ca/f)
print("ok")
