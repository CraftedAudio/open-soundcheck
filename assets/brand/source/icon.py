# SPDX-License-Identifier: GPL-3.0-or-later
# Open Soundcheck MT app icon: Crafted Audio tile + copper ring; multitrack lanes split by an orange playhead.
BG, TILE, RING, ORANGE, CREAM = "#1B1B1F", "#2A2A30", "#A06941", "#D98A50", "#F5EFE6"

def mark_parts(variant="final"):
    """Lanes = tracks (Crafted's waveform bars turned on their side); cream = recorded,
    copper = still to come; orange playhead with a record-dot head splits them."""
    p = [f'<circle cx="512" cy="512" r="368" fill="none" stroke="{RING}" stroke-width="28"/>']
    h, gap = 56, 36
    y0 = 512 - (5*h + 4*gap)/2
    lanes = [(-196, 226), (-280, 250), (-252, 298), (-298, 196), (-168, 238)]
    ph, g = 560, 26
    for i, (a, b) in enumerate(lanes):
        y = y0 + i*(h+gap)
        x1, x2 = 512+a, 512+b
        p.append(f'<rect x="{x1}" y="{y}" width="{ph-g-x1}" height="{h}" rx="{h/2}" fill="{CREAM}"/>')
        p.append(f'<rect x="{ph+g}" y="{y}" width="{x2-ph-g}" height="{h}" rx="{h/2}" fill="{RING}" fill-opacity="0.6"/>')
    top, bot = y0-62, y0+5*h+4*gap+62
    p.append(f'<rect x="{ph-13}" y="{top}" width="26" height="{bot-top}" rx="13" fill="{ORANGE}"/>')
    p.append(f'<circle cx="{ph}" cy="{top}" r="34" fill="{ORANGE}"/>')
    return "".join(p)

def icon_svg(size=1024, variant="final", tile=True):
    bg = f'<rect width="1024" height="1024" rx="230" fill="{BG}"/>' if tile else ""
    return f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 1024 1024">{bg}{mark_parts(variant)}</svg>'

if __name__ == "__main__":
    open("out/draft-icon-final.svg","w").write(icon_svg())
