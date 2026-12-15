# SPDX-License-Identifier: GPL-3.0-or-later
"""Builds the user manual, docs/manual/OpenSoundcheckMT-Manual.pdf.

    python docs/manual/build_manual.py <font dir>

<font dir> holds Inter (OFL, https://github.com/rsms/inter: Inter-Regular,
-Italic, -Light, -Medium, -SemiBold, -Bold, -Black .ttf) and DejaVuSansMono
(-Bold) .ttf. Images come from docs/manual/images (make_images.py) and
assets/. Needs ReportLab and Pillow.

The Crafted Audio name and logo are trademarks of Crafted Audio and not
covered by the GPL (TRADEMARKS.md).
"""
import re
import sys
import tempfile
from pathlib import Path

from PIL import Image as PILImage
from reportlab.lib import colors
from reportlab.lib.enums import TA_CENTER
from reportlab.lib.pagesizes import letter
from reportlab.lib.styles import ParagraphStyle
from reportlab.lib.units import inch
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import (BaseDocTemplate, CondPageBreak, Flowable, Frame, Image,
                                KeepTogether, NextPageTemplate, PageBreak, PageTemplate,
                                Paragraph, Spacer, Table, TableStyle)
from reportlab.platypus.tableofcontents import TableOfContents

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
IMG = HERE / "images"
OUT = HERE / "OpenSoundcheckMT-Manual.pdf"
VERSION = re.search(r'^version = "([^"]+)"', (REPO / "Cargo.toml").read_text(), re.M).group(1)
EDITION = "December 2026"

BG = colors.HexColor("#1B1B1F")
TILE = colors.HexColor("#2A2A30")
COPPER = colors.HexColor("#A06941")
COPPER_L = colors.HexColor("#945B32")  # copper on light backgrounds
ORANGE = colors.HexColor("#D98A50")
CREAM = colors.HexColor("#F5EFE6")
INK = colors.HexColor("#1B1B1F")
GREY = colors.HexColor("#6B6B73")
TIP_BG = colors.HexColor("#F8F1E8")
RULE = colors.HexColor("#E2D9CE")

PAGE_W, PAGE_H = letter
MARGIN = 0.8 * inch
CONTENT_W = PAGE_W - 2 * MARGIN


# ------------------------------------------------------------------ fonts

def register_fonts(d: Path):
    for name, file in [("Inter", "Inter-Regular"), ("Inter-Italic", "Inter-Italic"),
                       ("Inter-Light", "Inter-Light"), ("Inter-Medium", "Inter-Medium"),
                       ("Inter-SemiBold", "Inter-SemiBold"), ("Inter-Bold", "Inter-Bold"),
                       ("Inter-Black", "Inter-Black"), ("Mono", "DejaVuSansMono"),
                       ("Mono-Bold", "DejaVuSansMono-Bold")]:
        pdfmetrics.registerFont(TTFont(name, str(d / f"{file}.ttf")))
    pdfmetrics.registerFontFamily("Inter", normal="Inter", bold="Inter-SemiBold",
                                  italic="Inter-Italic", boldItalic="Inter-SemiBold")
    pdfmetrics.registerFontFamily("Mono", normal="Mono", bold="Mono-Bold",
                                  italic="Mono", boldItalic="Mono-Bold")


# ----------------------------------------------------------------- styles

def styles():
    s = {}
    s["body"] = ParagraphStyle("body", fontName="Inter", fontSize=10, leading=14.6,
                               textColor=INK, spaceAfter=6)
    s["small"] = ParagraphStyle("small", parent=s["body"], fontSize=8.5, leading=12,
                                textColor=GREY)
    s["caption"] = ParagraphStyle("caption", parent=s["small"], alignment=TA_CENTER,
                                  spaceBefore=3, spaceAfter=12)
    s["h1"] = ParagraphStyle("h1", fontName="Inter-Bold", fontSize=22, leading=27,
                             textColor=INK, spaceBefore=0, spaceAfter=4)
    s["kicker"] = ParagraphStyle("kicker", fontName="Inter-SemiBold", fontSize=9,
                                 leading=12, textColor=COPPER_L, spaceAfter=2)
    s["lead"] = ParagraphStyle("lead", parent=s["body"], fontName="Inter-Light",
                               fontSize=12.5, leading=18, textColor=INK, spaceAfter=12)
    s["h2"] = ParagraphStyle("h2", fontName="Inter-Bold", fontSize=13.5, leading=18,
                             textColor=INK, spaceBefore=12, spaceAfter=5,
                             keepWithNext=1)
    s["h3"] = ParagraphStyle("h3", fontName="Inter-SemiBold", fontSize=10.5, leading=14,
                             textColor=COPPER_L, spaceBefore=8, spaceAfter=3,
                             keepWithNext=1)
    s["bullet"] = ParagraphStyle("bullet", parent=s["body"], leftIndent=14,
                                 bulletIndent=3, spaceAfter=3)
    s["step"] = ParagraphStyle("step", parent=s["body"], leftIndent=20, bulletIndent=0,
                               spaceAfter=4, bulletFontName="Inter-Bold",
                               bulletColor=COPPER_L)
    s["cell"] = ParagraphStyle("cell", parent=s["body"], fontSize=9, leading=12.5,
                               spaceAfter=0)
    s["cellh"] = ParagraphStyle("cellh", parent=s["cell"], fontName="Inter-SemiBold",
                                textColor=CREAM)
    s["code"] = ParagraphStyle("code", fontName="Mono", fontSize=8.2, leading=11.5,
                               textColor=CREAM, leftIndent=8, rightIndent=8)
    s["toc1"] = ParagraphStyle("toc1", fontName="Inter-SemiBold", fontSize=11,
                               leading=20, textColor=INK)
    s["toc2"] = ParagraphStyle("toc2", fontName="Inter", fontSize=9.5, leading=15,
                               leftIndent=18, textColor=GREY)
    return s


ST = None  # set in main


# --------------------------------------------------------------- flowables

class Heading(Paragraph):
    """A heading that goes into the contents and the PDF outline."""

    def __init__(self, text, level, style, number=None):
        self.toc_text = f"{number}  {text}" if number else text
        self.toc_level = level
        label = (f'<font color="#945B32">{number}</font>&nbsp;&nbsp;{text}'
                 if number and level == 1 else text)
        super().__init__(label, style)


class Badge(Flowable):
    """An orange numbered circle, as on the window tour image."""

    def __init__(self, n, r=8.5):
        super().__init__()
        self.n, self.r = n, r
        self.width = self.height = 2 * r

    def draw(self):
        c = self.canv
        c.setFillColor(ORANGE)
        c.setStrokeColor(CREAM)
        c.setLineWidth(1.2)
        c.circle(self.r, self.r, self.r, fill=1, stroke=1)
        c.setFillColor(INK)
        c.setFont("Inter-Bold", 9.5)
        c.drawCentredString(self.r, self.r - 3.3, str(self.n))


class Rule(Flowable):
    def __init__(self, width=CONTENT_W, color=RULE, thickness=0.8, space=6):
        super().__init__()
        self.width, self.color, self.thickness, self.space = width, color, thickness, space
        self.height = space * 2

    def draw(self):
        self.canv.setStrokeColor(self.color)
        self.canv.setLineWidth(self.thickness)
        self.canv.line(0, self.space, self.width, self.space)


def p(text, style="body", keep=False):
    para = Paragraph(text, ST[style])
    para.keepWithNext = keep
    return para


def bullets(items, style="bullet"):
    return [Paragraph(t, ST[style], bulletText="•") for t in items]


def steps(items):
    return [Paragraph(t, ST["step"], bulletText=f"{i}.") for i, t in enumerate(items, 1)]


def picture(name, caption=None, width=CONTENT_W, border=True):
    path = IMG / f"{name}.png"
    w, h = PILImage.open(path).size
    width = min(width, CONTENT_W)
    img = Image(str(path), width=width, height=width * h / w)
    t = Table([[img]], colWidths=[width])
    t.setStyle(TableStyle([
        ("BOX", (0, 0), (-1, -1), 0.6 if border else 0, colors.HexColor("#3A3A42")),
        ("LEFTPADDING", (0, 0), (-1, -1), 0), ("RIGHTPADDING", (0, 0), (-1, -1), 0),
        ("TOPPADDING", (0, 0), (-1, -1), 0), ("BOTTOMPADDING", (0, 0), (-1, -1), 0),
    ]))
    parts = [Spacer(1, 4), t]
    if caption:
        parts.append(p(caption, "caption"))
    else:
        parts.append(Spacer(1, 10))
    return KeepTogether(parts)


def note(text, title="Tip", color=COPPER):
    inner = Paragraph(f'<font name="Inter-SemiBold" color="#945B32">{title}.</font> {text}',
                      ST["body"])
    t = Table([[inner]], colWidths=[CONTENT_W])
    t.setStyle(TableStyle([
        ("BACKGROUND", (0, 0), (-1, -1), TIP_BG),
        ("LINEBEFORE", (0, 0), (0, -1), 3, color),
        ("LEFTPADDING", (0, 0), (-1, -1), 10), ("RIGHTPADDING", (0, 0), (-1, -1), 10),
        ("TOPPADDING", (0, 0), (-1, -1), 7), ("BOTTOMPADDING", (0, 0), (-1, -1), 3),
    ]))
    return KeepTogether([Spacer(1, 2), t, Spacer(1, 8)])


def table(rows, widths, header=True, zebra=True):
    data = []
    for i, r in enumerate(rows):
        style = "cellh" if header and i == 0 else "cell"
        data.append([Paragraph(c, ST[style]) if isinstance(c, str) else c for c in r])
    t = Table(data, colWidths=widths, repeatRows=1 if header else 0)
    cmds = [
        ("VALIGN", (0, 0), (-1, -1), "TOP"),
        ("LEFTPADDING", (0, 0), (-1, -1), 6), ("RIGHTPADDING", (0, 0), (-1, -1), 6),
        ("TOPPADDING", (0, 0), (-1, -1), 4), ("BOTTOMPADDING", (0, 0), (-1, -1), 4),
        ("LINEBELOW", (0, 0), (-1, -1), 0.4, RULE),
    ]
    if header:
        cmds.append(("BACKGROUND", (0, 0), (-1, 0), TILE))
    if zebra:
        for i in range(1 if header else 0, len(rows)):
            if i % 2 == 0:
                cmds.append(("BACKGROUND", (0, i), (-1, i), colors.HexColor("#FAF6F1")))
    t.setStyle(TableStyle(cmds))
    return KeepTogether([t, Spacer(1, 10)]) if len(rows) < 14 else t


def code(text):
    lines = text.strip("\n").split("\n")
    esc = [l.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
           .replace(" ", "&nbsp;") for l in lines]
    para = Paragraph("<br/>".join(esc), ST["code"])
    t = Table([[para]], colWidths=[CONTENT_W])
    t.setStyle(TableStyle([
        ("BACKGROUND", (0, 0), (-1, -1), BG),
        ("TOPPADDING", (0, 0), (-1, -1), 7), ("BOTTOMPADDING", (0, 0), (-1, -1), 7),
    ]))
    return KeepTogether([t, Spacer(1, 10)])


def callouts(items):
    rows = [[Badge(n), Paragraph(f"<b>{title}</b>. {text}", ST["cell"])]
            for n, title, text in items]
    t = Table(rows, colWidths=[26, CONTENT_W - 26])
    t.setStyle(TableStyle([
        ("VALIGN", (0, 0), (-1, -1), "TOP"),
        ("LEFTPADDING", (0, 0), (-1, -1), 0), ("RIGHTPADDING", (0, 0), (-1, -1), 4),
        ("TOPPADDING", (0, 0), (-1, -1), 3), ("BOTTOMPADDING", (0, 0), (-1, -1), 5),
    ]))
    return t


def key(k):
    return (f'<font name="Mono-Bold" size="8.5" backColor="#EFE6DA">&nbsp;{k}&nbsp;</font>')


# ------------------------------------------------------------- document

class ManualDoc(BaseDocTemplate):
    def __init__(self, path, brand):
        super().__init__(str(path), pagesize=letter, leftMargin=MARGIN,
                         rightMargin=MARGIN, topMargin=MARGIN + 6, bottomMargin=MARGIN,
                         title="Open Soundcheck MT - User Manual",
                         author="Crafted Audio", subject=f"Version {VERSION}",
                         creator="docs/manual/build_manual.py")
        self.brand = brand
        self.section = ""
        frame = Frame(MARGIN, MARGIN, CONTENT_W, PAGE_H - 2 * MARGIN - 6, id="body",
                      leftPadding=0, rightPadding=0, topPadding=0, bottomPadding=0)
        self.addPageTemplates([
            PageTemplate("cover", frames=[frame], onPage=self.draw_cover),
            PageTemplate("content", frames=[frame], onPageEnd=self.draw_chrome),
        ])

    def beforeDocument(self):
        # multiBuild runs several passes; start each without a section so
        # the contents pages get no stale running header.
        self.section = ""

    def afterFlowable(self, f):
        if isinstance(f, Heading):
            key = f"h{id(f)}"
            self.canv.bookmarkPage(key)
            self.canv.addOutlineEntry(f.toc_text, key, level=f.toc_level - 1)
            self.notify("TOCEntry", (f.toc_level - 1, f.toc_text, self.page, key))
            if f.toc_level == 1:
                self.section = f.toc_text

    def draw_cover(self, c, doc):
        b = self.brand
        c.saveState()
        c.setFillColor(BG)
        c.rect(0, 0, PAGE_W, PAGE_H, fill=1, stroke=0)
        # Logo lockup.
        w = PAGE_W - 2 * MARGIN
        lw, lh = b["logo_size"]
        h = w * lh / lw
        c.drawImage(b["logo"], MARGIN, PAGE_H - 0.9 * inch - h, w, h)
        y = PAGE_H - 0.9 * inch - h - 0.5 * inch
        c.setFillColor(CREAM)
        c.setFont("Inter-Light", 30)
        c.drawString(MARGIN, y, "User Manual")
        c.setFont("Inter", 11)
        c.setFillColor(ORANGE)
        c.drawString(MARGIN, y - 22, f"Version {VERSION}  ·  {EDITION}")
        # Hero screenshot with a thin copper frame.
        hw, hh = b["hero_size"]
        iw = PAGE_W - 2 * MARGIN
        ih = iw * hh / hw
        iy = y - 0.55 * inch - ih
        c.setStrokeColor(COPPER)
        c.setLineWidth(1)
        c.drawImage(b["hero"], MARGIN, iy, iw, ih)
        c.rect(MARGIN, iy, iw, ih, fill=0, stroke=1)
        c.setFillColor(colors.HexColor("#A8A29A"))
        c.setFont("Inter", 9)
        c.drawString(MARGIN, iy - 16,
                     "Recording an 18-track band: live waveforms, markers per song and a "
                     "meter on every lane.")
        # Crafted Audio lockup.
        cw, ch = b["ca_size"]
        h2 = 0.62 * inch
        w2 = h2 * cw / ch
        c.drawImage(b["ca"], MARGIN - 4, 0.75 * inch, w2, h2, mask="auto")
        c.setFillColor(colors.HexColor("#8C867E"))
        c.setFont("Inter", 8.5)
        c.drawRightString(PAGE_W - MARGIN, 0.75 * inch + h2 / 2 + 6,
                          "Free software under the GNU GPL v3 or later")
        c.drawRightString(PAGE_W - MARGIN, 0.75 * inch + h2 / 2 - 7,
                          "github.com/CraftedAudio/open-soundcheck")
        c.restoreState()

    def draw_chrome(self, c, doc):
        b = self.brand
        c.saveState()
        top = PAGE_H - MARGIN + 18
        c.drawImage(b["icon"], MARGIN, top - 3, 13, 13, mask="auto")
        c.setFont("Inter-SemiBold", 8)
        c.setFillColor(INK)
        c.drawString(MARGIN + 19, top, "Open Soundcheck MT")
        c.setFont("Inter", 8)
        c.setFillColor(GREY)
        c.drawString(MARGIN + 19 + pdfmetrics.stringWidth("Open Soundcheck MT ",
                                                          "Inter-SemiBold", 8),
                     top, "User Manual")
        if self.section:
            c.drawRightString(PAGE_W - MARGIN, top, self.section)
        c.setStrokeColor(RULE)
        c.setLineWidth(0.6)
        c.line(MARGIN, top - 7, PAGE_W - MARGIN, top - 7)
        # Footer: Crafted Audio mark, page number.
        fy = MARGIN - 30
        c.line(MARGIN, fy + 16, PAGE_W - MARGIN, fy + 16)
        c.drawImage(b["mark"], MARGIN, fy - 3, 12, 12, mask="auto")
        c.setFont("Inter", 7.5)
        c.setFillColor(GREY)
        c.drawString(MARGIN + 17, fy, "Crafted Audio")
        c.setFont("Inter-SemiBold", 8.5)
        c.setFillColor(INK)
        c.drawRightString(PAGE_W - MARGIN, fy, str(doc.page))
        c.restoreState()


# ---------------------------------------------------------------- content

def chapter(story, number, title, kicker, lead=None):
    story.append(CondPageBreak(2.2 * inch))
    parts = [p(kicker.upper(), "kicker"), Heading(title, 1, ST["h1"], number),
             Rule(space=4)]
    if lead:
        parts.append(p(lead, "lead"))
    # The chapter title never sits alone at the bottom of a page.
    for part in parts:
        part.keepWithNext = True
    story.extend(parts)


def h2(story, title):
    story.append(Heading(title, 2, ST["h2"]))


def keep_headings_with_pictures(story):
    """ReportLab's keepWithNext skips KeepTogether blocks (pictures), so a
    heading right before a picture could end a page alone. Join such runs
    into one block."""
    out, run = [], []
    for f in story:
        # Headings carry keepWithNext on their style, not on themselves.
        kwn = getattr(f, "keepWithNext", None) or getattr(
            getattr(f, "style", None), "keepWithNext", False)
        if kwn and not isinstance(f, KeepTogether):
            run.append(f)
            continue
        if run and isinstance(f, KeepTogether):
            out.append(KeepTogether(run + f._content))
        else:
            out += run + [f]
        run = []
    return out + run


def content():
    s = []
    W = CONTENT_W

    # 1 ----------------------------------------------------------------
    chapter(s, 1, "Welcome", "Introduction",
            "Open Soundcheck MT records every channel of your console to its own file "
            "during the show, and plays those files back into the console the next day, "
            "so you can soundcheck without the band.")
    s += [p("It is a multitrack recorder and player for live sound, made for the front-of-"
            "house or monitor engineer with a laptop connected to the console over Dante, "
            "MADI or USB. It is not a DAW: there is no editing or plug-ins, and its mixer "
            "only feeds a stereo mix for your headphones. It does two jobs and is built "
            "to do them reliably at the desk:")]
    s += bullets([
        "<b>Capture the show.</b> Pick the device, arm all tracks, press Record. Every "
        "armed track is written to its own mono WAV file, and nothing that was recorded "
        "is ever lost or overwritten.",
        "<b>Virtual soundcheck.</b> Open the recording, press Play, and each track goes "
        "back out to the console channel it came from, sample-aligned. Loop a song, "
        "mute or solo tracks, and tune the mix with the band's real performance.",
    ])
    h2(s, "Highlights")
    s += bullets([
        "Records 64 and more channels at 48 kHz, 24-bit, for hours, with a dropout "
        "counter that should always read 0.",
        "Plain mono Broadcast WAV files, one per track per take, that open in Reaper, "
        "Pro Tools, Logic and any other DAW and line up by their time stamps.",
        "Gapless <b>Splice</b>: start a new take on every track at one exact sample "
        "without stopping, e.g. between songs. Optional automatic splice by time or "
        "file size.",
        "Markers for songs and moments, a waveform lane for every track, track colors "
        "and lane order to group the band the way you think about it.",
        "Auto-markers: song starts and ends marked by level, so nobody has to watch the "
        "transport during the show.",
        "Track names and colors from the console (Behringer X32/M32 and Wing, Yamaha TF, "
        "QL, CL, DM3 and DM7, Allen &amp; Heath dLive and Avantis) or from a CSV file, "
        "read-only.",
        "A meter bridge for the line check, labeled with each track's name and channel.",
        "A mixer with a stereo mix for headphones or a second output: check the "
        "recording while it runs, or listen to the playback without the PA. Section "
        "mixes per song, and the console's faders, mutes and pans read in with one click.",
        "Select a song (or any range), loop it, and export it as stems: one file per "
        "track, sample-exact, ready for a mix or for the artist. Or export a Reaper or "
        "DAWproject session with every take in place and the rough mix.",
        "Built not to lose audio: file headers are updated every 5 seconds, the session "
        "is autosaved every 10 seconds, and after a crash the recording is recovered. "
        "A backup copy can be written to a second drive at the same time.",
        "A setlist with <b>Go</b>: song markers named in order, and how far ahead or "
        "behind the set the show is running. Tap tempo in the app and on the phone.",
        "Backing tracks and a click on <b>play tracks</b> (and, if you like, recorded "
        "with the show), sent to the console while "
        "everything else records, started on each song's marker.",
        "Remote control from a phone or an OSC controller: transport, markers, record "
        "and splice from the stage or the monitor desk.",
        "Bounce the stereo mix to MP3, FLAC or WAV, one file per song, loudness-"
        "normalized, and share it with the band's phones from a download-only page.",
        "A show report after every recording, and a Big clock for a second monitor or "
        "a phone across the room.",
        "<b>Preflight</b> before doors: device, signal, drives, memory, power and "
        "console checked with one button.",
        "<b>Scheduled recording</b>: the show arms itself, starts on the first note "
        "and stops after the last, into a dated folder, every night of a run.",
        "Windows (ASIO), macOS and Linux. Free and open source under the GNU GPL.",
    ])
    h2(s, "New in version 0.9")
    s += bullets([
        "<b>Channel strips</b> for the stereo mix and bounces: each track can have a "
        "<b>Light</b> strip (filters, four-band EQ, compressor and gate) or an "
        "<b>S-Channel</b> strip (five modules in any order and a limiter), with "
        "factory and user presets, copy and paste. The recording, the device outputs "
        "and the console never hear them (chapter 12).",
        "The stereo mix is now summed on its own thread, so strips never touch the "
        "audio callbacks. Preflight adds a <b>Strips</b> check of their load "
        "(chapter 7).",
        "<b>Console channels from console…</b> now also reads a Behringer X32 or Midas "
        "M32's routing (card outputs, input blocks, User In/Out and direct outs) to "
        "set each track's console channel; experimental until confirmed on a real "
        "console (chapter 10).",
        "Files saved by 0.9 are still format version 2; version 0.8 opens them and "
        "plays without the strips.",
    ])
    h2(s, "New in version 0.8")
    s += bullets([
        "<b>Preflight</b>: one button checks the device, the armed tracks and their "
        "signal, both drives (time for the show, write speed, file system), memory, "
        "power, the console's names and the play tracks' media, with a report in "
        "<i>Reports/</i>. It also runs from the phone and the command line, and a "
        "failure shows on the Big clock (chapter 7).",
        "<b>Scheduled recording</b>: the show arms at a set time (Preflight, device, "
        "pre-roll), starts at a time or on the first signal, and can stop after "
        "silence, into a dated folder; with a countdown in the transport, on the Big "
        "clock and on the phone, which can Skip today (chapter 6).",
        "Files saved by 0.8 are still format version 2, and version 0.7 opens them.",
    ])
    h2(s, "New in version 0.7")
    s += bullets([
        "<b>Bounce mix</b>: the stereo mix rendered from the recorded files, faster than "
        "real time, as one file for the show, the selection, each song or each "
        "section; MP3, FLAC or WAV, tagged, and normalized to −16 LUFS by default "
        "(chapter 14).",
        "<b>Share to phones</b>: a Files page where the band downloads the bounces and "
        "show reports with a share code that controls nothing (chapter 15).",
        "<b>Show report</b>: after each recording, a page with every track's peak, "
        "average level, clipping and signal, the takes, the setlist's timing and any "
        "dropouts or backup problems (chapter 6).",
        "<b>Big clock</b>: state, recording time, time of day, song, set and next song "
        "in large type, in its own window and read-only on a phone (chapters 6 and 15).",
        "Files saved by 0.7 are still format version 2, and version 0.6 opens them "
        "(without the level statistics, which it ignores).",
        "<b>0.7.1</b>: a <b>console channel</b> per track, for consoles whose recorder "
        "channels do not follow their channel strips, and <b>Console channels from "
        "Wing…</b>, which reads it from a Behringer Wing's routing (chapter 10).",
        "<b>0.7.2</b>: Wing names and colors come from each strip's input source when "
        "the strip is linked to it, as the console shows them; play tracks find their "
        "Wing strip from the USB input they play into; setlist BPM and other number "
        "fields take typed values on Enter.",
    ])
    h2(s, "New in version 0.6")
    s += bullets([
        "<b>Mixer</b>: a strip per track with level, pan, mute and polarity, group "
        "moves and meters. It feeds only the stereo mix: the device outputs, the "
        "recording and the files never change (chapter 12).",
        "<b>Stereo mix</b> to headphones or a second output: the live inputs while "
        "recording, or the playback without sending anything to the console, with a "
        "safety limiter and clock correction (chapter 12).",
        "<b>Section mixes</b>: a mix per setlist song or marker section, switched at "
        "each marker's exact sample in playback (chapter 12).",
        "<b>Grab mix</b> reads every input's fader, mute and pan from an X32/M32, Wing "
        "or Yamaha console, with a preview; read-only as always (chapter 10).",
        "The playback <b>trims are gone</b>: record tracks always play to the console at "
        "unity, and play tracks have a <b>send level</b> instead. A 0.5 show keeps its "
        "play tracks' trims as send levels and its polarity in the mix.",
        "<b>Export for DAW</b> includes the mix: volume, pan, mute and polarity, and in "
        "Reaper the section mixes as envelopes (chapter 14).",
        "<b>Pre-roll</b> is on in new shows, 30 seconds. It keeps nothing until an "
        "input has a signal, and changing the device clears it (chapter 6).",
        "Files saved by 0.6 are still format version 2, and version 0.5 opens them "
        "(without the mix and section mixes, which it ignores).",
    ])
    h2(s, "New in version 0.5")
    s += bullets([
        "<b>Playback trims and polarity</b> per track, for channels whose gain changed "
        "since the show; files are never changed (replaced in 0.6 by the mixer and send levels).",
        "<b>Pre-roll</b>: Record starts up to 60 seconds earlier, so a late press still "
        "has the downbeat; after Stop it fills again for the next take (chapter 6).",
        "<b>Marker edits while recording</b>: rename and delete markers during the "
        "show, in the app and on the phone (chapter 6).",
        "<b>Section tempo</b>: markers carry a BPM and time signature, filled by tap "
        "tempo (chapter 8).",
        "<b>MIDI program changes</b> place markers, song starts or Go; MIDI is only "
        "read, never sent (chapter 10).",
        "<b>Export for DAW</b>: a Reaper or DAWproject session with every take in "
        "place, track names, colors, trims, markers and the tempo map (chapter 14).",
        "The phone page has pages: <i>Show</i> and <i>Playback</i>, with the tap pad "
        "on its own (chapter 15).",
        "Files saved by 0.5 are still format version 2, and version 0.4 opens them "
        "(without the trims, pre-roll and marker tempos, which it ignores).",
    ])
    h2(s, "New in version 0.4")
    s += bullets([
        "<b>Backup copy</b>: a second, complete copy of every recording on another "
        "drive, written while recording; a slow, full or unplugged backup drive never "
        "stops the main recording (chapter 6).",
        "<b>Print play tracks</b>: record what a play track sends (stems, the click) "
        "as files next to the recorded tracks, sample-aligned (chapter 9).",
        "<b>Allen &amp; Heath dLive and Avantis</b>: track names and colors, and "
        "markers on scene recalls (chapter 10).",
        "BPMs are shown and saved as whole numbers.",
        "Files saved by 0.4 are still format version 2, and version 0.3 opens them "
        "(without the backup, print and Allen &amp; Heath settings, which it ignores).",
    ])
    h2(s, "New in version 0.3")
    s += bullets([
        "<b>Auto-markers</b> mark song starts and ends by level (chapter 6).",
        "<b>Setlist, Go and pacing</b>, with tap tempo (chapter 8).",
        "<b>Play tracks</b> for backing tracks, and a <b>click</b> that follows each "
        "song's tempo (chapter 9).",
        "<b>Console connection</b>: track names and colors, and markers on scene "
        "recalls (chapter 10).",
        "Show files and recording folders saved by 0.3 use format version 2. Version "
        "0.3 opens older files; versions 0.1 and 0.2 cannot open files saved by 0.3.",
    ])
    h2(s, "About this manual")
    s.append(p("Chapter 3 tours the window; chapter 4 explains the few ideas the app is "
               "built on (shows, recording folders, takes). Chapters 5 to 7 follow a "
               "typical day: set up, record the show, line check. Chapters 8 to 10 add "
               "the setlist, backing tracks and click, and the console connection; "
               "chapters 11 to 14 cover the virtual soundcheck, the mixer and stereo mix, "
               "and exporting and bouncing songs, and "
               "chapter 15 the remote and sharing with phones. The rest is reference."))
    s.append(note("The screenshots were made with the app's built-in <b>Fake</b> test "
                  "device playing a synthesized 18-track band, so the device bar reads "
                  "<i>Fake</i> where yours shows your interface or Dante Virtual "
                  "Soundcard.", "Note"))

    # 2 ----------------------------------------------------------------
    chapter(s, 2, "Installing", "Getting started")
    h2(s, "What you need")
    s.append(table([
        ["System", "Audio", "Notes"],
        ["Windows 10 or 11, 64-bit", "ASIO (default), WASAPI as a fallback",
         "Install your interface's ASIO driver. Dante Virtual Soundcard, RME, "
         "Focusrite, console USB cards and others provide one."],
        ["macOS 12 or later (Apple silicon and Intel)", "Core Audio",
         "Allow microphone access when macOS asks; it is how apps read audio inputs."],
        ["Linux x64 (Ubuntu 22.04 or later)", "ALSA (JACK optional)", "Runs as an AppImage."],
    ], [1.75 * inch, 1.65 * inch, W - 3.4 * inch]))
    s.append(p("Record to a fast internal or USB 3 SSD with plenty of free space. One "
               "track at 48 kHz, 24-bit uses about 0.52 GB per hour, so 32 tracks need "
               "about 17 GB per hour and 64 tracks about 33 GB per hour (see "
               "chapter 17)."))
    h2(s, "Install")
    s.append(Paragraph("Windows", ST["h3"]))
    s += steps([
        "Unzip <b>OpenSoundcheckMT-&lt;version&gt;-windows-x64.zip</b> to a folder, "
        "e.g. <i>C:\\Program Files\\Open Soundcheck MT</i>.",
        "Start <b>Open Soundcheck MT.exe</b>. If Windows SmartScreen says it protected "
        "your PC, choose <i>More info</i>, then <i>Run anyway</i>.",
    ])
    s.append(Paragraph("macOS", ST["h3"]))
    s += steps([
        "Unzip the download and drag <b>Open Soundcheck MT.app</b> to <i>Applications</i>.",
        "Start it. When macOS asks for microphone access, click <i>OK</i>; without it "
        "the inputs stay silent. (Later: <i>System Settings → Privacy &amp; Security → "
        "Microphone</i>.)",
    ])
    s.append(Paragraph("Linux", ST["h3"]))
    s += steps([
        "Make the AppImage executable: <font name=\"Mono\" size=\"8.5\">chmod +x "
        "OpenSoundcheckMT-*.AppImage</font>.",
        "Run it. Your user needs access to the audio devices (usually the "
        "<i>audio</i> group).",
    ])
    s.append(p("Each package also contains <b>osmt-cli</b>, the command-line tool "
               "(chapter 18), this manual, and the license files. The manual opens from "
               "<b>Help → User manual (PDF)</b>."))

    # 3 ----------------------------------------------------------------
    chapter(s, 3, "A tour of the window", "Getting started",
            "Everything happens in one window. The numbers match the list below.")
    s.append(picture("tour", "The main window while recording the third song of a set."))
    s.append(callouts([
        (1, "Menu bar", "<i>File</i> (shows, recording folders, export, bounce), "
         "<i>View</i> (with the Big clock), "
         "<i>Options</i> (auto-splice, auto-markers, console, remote, backup, MIDI, "
         "stereo mix) and <i>Help</i>. The buttons switch between the track lanes, the "
         "meter bridge, the mixer and the show editor. The Crafted Audio mark at "
         "the right opens <i>About</i>."),
        (2, "Device bar", "Audio host, device, sample rate and buffer size, and how many "
         "tracks the device can serve (chapter 5)."),
        (3, "Transport", "Record (with pre-roll), Stop, Splice, Marker and auto-markers, "
         "navigation, Play and Loop; the position, current take, the Big clock button, "
         "recording time, disk time left (and the backup's, when on) and the dropout "
         "counter."),
        (4, "Setlist bar", "The setlist, Go, the current song with its time against the "
         "target and ahead/behind, tap tempo, Set section, and the click (chapter 8)."),
        (5, "Lanes toolbar", "The row above the lanes: arm all, lane selection and color, "
         "zoom, Follow and Snap, the time selection and the export buttons."),
        (6, "Ruler", "Time, markers (yellow flags; auto-markers in cyan) and the time selection. Click to move "
         "the playhead; drag to select."),
        (7, "Lane headers", "Track number, name, channel, record arm (R), mute (M), "
         "solo (S) and a meter for every track."),
        (8, "Track lanes", "One waveform lane per track on a shared timeline. Takes line "
         "up end to end; thin lines mark splices."),
        (9, "Takes and markers", "Make and open the show report, pick which take plays, "
         "name takes, and jump to, rename or delete markers."),
        (10, "Status bar", "The recording folder and the latest message. Export, bounce "
         "and report progress appear here too, and <i>Remote on</i> or <i>Share on</i> "
         "when they are."),
    ]))

    # 4 ----------------------------------------------------------------
    chapter(s, 4, "Key ideas", "Getting started",
            "A few ideas explain how the app behaves. They take two minutes to read and "
            "save a lot of guessing at the desk.")
    h2(s, "Show and recording folder")
    s.append(p("Open Soundcheck MT keeps <b>what</b> you record separate from "
               "<b>where</b> it is recorded:"))
    s.append(table([
        ["", "Show (.osmt file)", "Recording folder"],
        ["Holds", "Track count, track names, channel numbers, colors, lane order, "
         "sample format.", "The audio files of one recording, its takes and markers "
         "(session.json), exports."],
        ["Lifetime", "Reusable for the whole tour.", "One per show night (or per day)."],
        ["Made with", "<i>File → New show</i>, the show editor, <i>Save show</i>.",
         "<i>File → New recording folder…</i>"],
    ], [0.9 * inch, (W - 0.9 * inch) / 2, (W - 0.9 * inch) / 2]))
    s.append(p("A recording folder keeps a copy of the show it was recorded with. When "
               "you open the folder later, that show comes back with it. To play the "
               "recording into a console with a different channel layout, open another "
               "show afterwards: tracks keep their recorded audio and play on the new "
               "show's channel numbers."))
    h2(s, "Tracks and channels")
    s += bullets([
        "A show has 1 to 256 tracks, independent of the device. A track's <b>number</b> "
        "is its position in the show; its <b>channel</b> is the device input it records "
        "from and the output it plays back to.",
        "New tracks are named Track-01, Track-02… and get the next free channel. "
        "Clearing a name brings the default back.",
        "Two tracks may share a channel (the toolbar warns you). A track whose channel "
        "is higher than the device has is <b>unavailable</b>, marked <b>N/A</b>: it is "
        "not recorded or played, but keeps its channel number for the next device.",
    ])
    h2(s, "Takes and splices")
    s += bullets([
        "Every Record and every <b>Splice</b> starts a new <b>take</b>, numbered 001, "
        "002, 003… for the whole recording folder. Numbers only go up and are never "
        "reused.",
        "All tracks recording in a take share its number and start time, so a take is "
        "one moment of the show across every track.",
        "Takes sit end to end on one timeline. A splice is gapless: the split happens "
        "at one exact sample on all tracks and nothing is lost, so the takes join back "
        "into the complete show.",
    ])
    h2(s, "Your audio is safe")
    s += bullets([
        "The app never opens an existing recording for writing and never deletes one.",
        "Every file's header is updated every 5 seconds, so even a power cut leaves "
        "playable files; the session is autosaved every 10 seconds.",
        "If the app or the computer stops while recording, the next start offers to "
        "recover the recording (chapter 6).",
        "When the disk gets low the app warns at 30 minutes left and stops cleanly "
        "before the disk is full.",
    ])

    # 5 ----------------------------------------------------------------
    chapter(s, 5, "Setting up", "Before the show")
    h2(s, "Choose the audio device")
    s.append(picture("bars", "Menu bar, device bar, transport and setlist bar."))
    s += bullets([
        "<b>Host</b>: the audio system. On Windows choose <b>ASIO</b> (the default when "
        "an ASIO driver is installed); WASAPI is a fallback. <b>Fake</b> is a 64-channel "
        "test device that needs no hardware.",
        "<b>Device</b>: your interface, card or Dante Virtual Soundcard. <b>Rescan</b> "
        "finds devices connected after the start.",
        "<b>Rate</b>: the sample rate of the show. If the device cannot run at the "
        "show's rate, the show switches to one the device supports. A recording folder "
        "that already has takes keeps its rate.",
        "<b>Buffer</b>: <i>Driver</i> uses the driver's setting, which is right for ASIO. "
        "A larger buffer is more robust; latency does not matter for recording.",
        "<b>Control panel</b> (ASIO only) opens the driver's own settings. If a change "
        "there resets the driver, the app reopens the device by itself.",
    ])
    s.append(p("The text at the right shows the channel counts and how many of the "
               "show's tracks are available. The last device is remembered for the next "
               "start."))
    h2(s, "Build the show")
    s.append(p("Open the show editor with the <b>Show editor</b> button. Set the number "
               "of tracks and click <b>Apply</b>, then name each track and set its "
               "channel. Click a color swatch to color a track (or every selected "
               "track)."))
    s.append(picture("show-editor", "The show editor with an 18-track input list.",
                     width=4.6 * inch))
    s += bullets([
        "<b>Paste names…</b> takes one name per line, e.g. copied from the console or a "
        "spreadsheet: line 1 names track 1, and so on.",
        "<b>Import names…</b> takes names, colors and channel numbers from the console "
        "or a CSV file (chapter 10).",
        "<b>Format</b>: 24-bit PCM (the default) or 32-bit float.",
        "Lowering the track count removes tracks from the end, after asking. Existing "
        "names and channels never change when you add tracks.",
        "Save with <i>File → Save show</i> (or <i>Save show as…</i>). The title bar shows "
        "* while there are unsaved changes.",
    ])
    h2(s, "Arrange the lanes")
    s.append(picture("lane-headers", "Lane headers: drag handle, number, name, channel, "
                     "R / M / S and a meter.", width=2.6 * inch))
    s += bullets([
        "<b>Reorder</b>: drag a lane by the grip at its left edge. Lane order is only how lanes are "
        "shown; track numbers, names, channels and file names do not change. "
        "<i>Reset lane order</i> puts them back in track order.",
        "<b>Select</b>: click a header; Shift-click selects a range and Ctrl-click "
        "(Cmd-click on a Mac) adds or removes one.",
        "<b>Color</b>: click the strip at a header's left edge, right-click the header, "
        "or use <i>Color…</i>. The color applies to the whole selection: 16 presets, a "
        "custom color, or none.",
        "Names and channels can also be edited right in the header.",
    ])

    # 6 ----------------------------------------------------------------
    chapter(s, 6, "Recording a show", "Show time",
            "Set up once, then press Record. During the show you only add markers and, "
            "if you like, splices.")
    s.append(picture("hero", "Recording take 003: the third song draws live while "
                     "takes 001 and 002 sit to its left."))
    s += steps([
        "Open your show: <i>File → Open show…</i> or <i>Recent shows</i>.",
        "Choose where tonight's audio goes: <i>File → New recording folder…</i> and pick "
        "an empty folder, e.g. <i>2026-12-05 Riverside Hall</i> on your recording SSD.",
        "Check the inputs on the meter bridge (chapter 7).",
        "Arm the tracks: <b>Arm all</b>, or <b>R</b> on each lane.",
        "Press <b>Record</b>. The button lights, the time turns red and the title bar "
        "shows ● REC.",
        "During the show press " + key("M") + " for a marker at each song, and "
        + key("S") + " to splice if you want separate takes. Keep an eye on <i>Disk</i> "
        "and <i>Dropouts</i>.",
        "To stop, <b>hold Stop for 1 second</b> or double-click it. A single click does "
        "nothing, so a stray click cannot end the recording.",
    ])
    s.append(picture("transport", "Transport while recording: take 003, 46 seconds in, "
                     "plenty of disk, no dropouts."))
    h2(s, "While recording")
    s += bullets([
        "Arming, names, channels and the track count are locked, because the take's "
        "files are already named. Colors, lane order, mute and solo still work.",
        "Markers can be renamed, deleted and given a tempo while recording, in the "
        "takes and markers panel (chapter 11) or from the phone, so a marker dropped in "
        "a rush gets its proper name during the show. A marker in the take being "
        "recorded gets the new name in its WAV files too; one in an earlier take "
        "changes in the session only, since finished files are never reopened.",
        "<b>Dropouts</b> counts audio frames the computer could not take from the device "
        "in time. It should stay 0. If it does not, the missing frames are filled with "
        "silence so every track stays in sync; see chapter 19.",
        "Quitting while recording asks first, then stops cleanly.",
    ])
    h2(s, "Pre-roll")
    s.append(p("Pressed Record a moment after the downbeat? With <b>Pre-roll</b> on, the "
               "take starts before the press anyway. While the device is running and you "
               "are not recording, the last few seconds of every available record track "
               "(armed or not, so arming just before Record still works) are kept in "
               "memory; Record then starts the take that much earlier."))
    s += bullets([
        "A new show has pre-roll on, 30 seconds. Click <b>Pre-roll</b> next to Record "
        "to switch it off or on (30 seconds); right-click it to set the length, 1 to 60 "
        "seconds. It is saved in the show. Shows made before version 0.6 keep their "
        "setting (off unless you switched it on).",
        "Nothing is kept until an input has a signal. If the cable is not plugged in "
        "yet, or the wrong device is selected, the button says <b>no signal</b> and no "
        "memory is used, so the take never starts with half a minute of silence. The "
        "first sound on any record track starts the pre-roll.",
        "Choosing another device (or sample rate or buffer size) clears the pre-roll: "
        "audio from the wrong device never ends up in a take.",
        "If the device has been running for less time than that, the take starts at "
        "the oldest audio kept.",
        "After <b>Stop</b> it fills again at once, so in rehearsal you can stop during "
        "the breaks to save disk space: the next Record gets the audio since the stop, "
        "up to the full pre-roll (never audio that is already in a take).",
        "Only the first take of a recording has a pre-roll; a splice never does. The "
        "position and the REC time count from the take's start, so just after the "
        "press they already show the pre-roll.",
        "The backup copy, auto-markers (a song start inside the pre-roll is found) and "
        "printed play tracks include it. Play tracks still start when Record is "
        "pressed, so a printed track is silent in the pre-roll.",
        "Memory: 4 bytes per sample, e.g. 64 tracks for 30 seconds at 48 kHz use about "
        "369 MB (shown when you hover over the button). A setting that would need more "
        "than 1 GiB is shortened to fit, with a notice.",
        "Record from the phone or OSC is pre-rolled the same way.",
    ])
    h2(s, "Splice and auto-splice")
    s.append(p("<b>Splice</b> (" + key("S") + ") closes the current take and continues "
               "in a new one on every track, at one exact sample, without stopping. Use "
               "it between songs or sets to get smaller files. <i>Options</i> can splice "
               "automatically every N minutes or when files reach N GB; it is off by "
               "default and takes effect at the next recording."))
    h2(s, "Auto-markers")
    s.append(p("With <b>Auto</b> on (transport bar, or " + key("Shift") + " + " + key("M")
               + "), the app marks songs by itself while recording. After a silence, the "
               "point where the level rises gets a song start marker, named from the "
               "setlist if the show has one, else <i>Song 1</i>, <i>Song 2</i>…; "
               "when the music stops and the silence lasts long enough, a <i>Song 1 end</i> "
               "marker goes back to where the silence began. Auto-markers are cyan on the "
               "ruler and tagged <i>auto</i> in the markers panel; rename them like any "
               "other marker."))
    s += bullets([
        "Right-click <b>Auto</b>, or <i>Options → Auto-markers…</i>, for the settings: "
        "threshold (default −50 dBFS), how long a silence must be (default 10 seconds), "
        "the minimum sound that starts a song (0.5 seconds, so a drum hit does not), "
        "song ends on or off, and which tracks to listen to (all armed tracks, or the "
        "ones you choose, e.g. the vocals and the overheads).",
        "A recording that starts in the middle of a song waits for the first silence.",
        "Pressing " + key("M") + " (or a remote or console scene marker) at a song start "
        "counts as that song's start, so it is not marked twice; its end is still marked.",
        "An end found after a splice belongs to the take before it. It is saved in the "
        "session, but not in that take's WAV files, which are already closed.",
        "The settings are saved in the show. A change while recording restarts the "
        "detector, which then waits for silence again.",
        "Stage noise or a loud audience between songs can keep the level above the "
        "threshold: raise the threshold, or listen only to close-miked tracks.",
    ])
    h2(s, "Backup copy on a second drive")
    s.append(p("<i>Options → Backup…</i> writes a second, complete copy of every "
               "recording while it is made, for example to a second SSD. Tick "
               "<b>Backup copy on</b> and choose the backup folder. It is a setting of "
               "this computer, not of the show, and it is off until you switch it on."))
    s += bullets([
        "Each recording folder gets a folder with the same name inside the backup "
        "folder, with its own <i>session.json</i>, <i>Audio</i> take folders and "
        "<i>Recovery</i>, so it opens on its own if the main drive is lost. Both copies "
        "have the same take numbers, file names and markers.",
        "The backup is written by its own thread from a 10-second buffer, a moment "
        "after the main copy. The status bar shows <b>Backup: OK</b>, <b>behind</b> "
        "(the backup drive is falling behind) or <b>stopped</b>, and the time left on "
        "the backup drive next to <i>Disk</i>.",
        "A slow, full, unplugged or failing backup drive stops only the backup: its "
        "files are closed and stay playable, a warning tells you why, and the main "
        "recording carries on without a dropout. The next recording starts a fresh "
        "backup. The backup stops when its drive has less than 1 minute left.",
        "After Stop, the backup may need a few seconds to write its last audio; the "
        "status bar shows <b>Backup: finishing</b> meanwhile. Quitting waits for it.",
        "The backup folder must not be inside the recording folder, and a backup is "
        "never written into a folder that holds a different recording.",
        "Waveform peak files are only written in the main copy; the backup's are made "
        "when you open it.",
    ])
    h2(s, "The show report")
    s.append(p("When a recording stops, the app writes a <b>show report</b> into the "
               "recording folder's <i>Reports</i> folder: one web page, "
               "<i>Show report 2026-12-05 23-12.html</i>, that opens in any browser, "
               "prints on one or two pages and needs no internet. <b>Open report</b> in "
               "the takes and markers panel opens the newest one."))
    s.append(picture("report", "The top of a show report: nothing to warn about, the "
                     "recording, its takes, the setlist's timing and the markers.",
                     width=4.4 * inch))
    s += bullets([
        "At the top, anything that needs a look: tracks that <b>clipped</b> (two or "
        "more samples in a row at full scale) and tracks with <b>no signal</b> (never "
        "above −60 dBFS), e.g. a channel that was never patched. Otherwise it says "
        "<i>No warnings</i>.",
        "The recording: folder, device, sample rate and format, start and stop times, "
        "length, takes and splices, dropouts, and whether the backup copy is complete.",
        "The setlist: each song's planned and actual length, and how far ahead or "
        "behind the set was at its start.",
        "Every marker, and a table of every recorded track with its peak, average "
        "level, clipped runs and signal. A printed play track that sent nothing shows "
        "<i>silent</i>, which is not a warning.",
        "The levels are measured by the disk writer while it records, so the report is "
        "ready a moment after Stop. They are kept with each take in "
        "<i>session.json</i>.",
        "<b>Make report</b> writes a new report for the open recording folder at any "
        "time, also for recordings made before version 0.7: their files are measured "
        "first, with the progress and <i>Cancel report</i> in the status bar. Dropouts "
        "and the backup's result are only known to the report written at Stop.",
        "A report never replaces another; a second one in the same minute gets "
        "<i>2</i> added to its name. Nothing else is written.",
    ])
    h2(s, "Big clock")
    s.append(p("<i>View → Big clock</i>, or <b>Big clock</b> in the transport, opens the "
               "clock in its own window. Move it to a second monitor or a screen on the "
               "desk, make it as large as you like, or full screen: the text grows with "
               "the window. It reopens where you left it."))
    s.append(picture("big-clock", "The Big clock while recording, with a setlist.",
                     width=4.6 * inch))
    s += bullets([
        "<b>State and time</b>: <i>REC</i> in a red frame while recording, <i>PLAY</i> "
        "in green during playback, <i>STOP</i> in grey. The time is the same as the "
        "transport's: the recording time (counting the pre-roll), the playhead, or "
        "where it stopped.",
        "<b>Time of day</b>, 24-hour, or 12-hour with <i>12-hour time of day</i> in "
        "<i>View → Big clock lines</i>.",
        "With a setlist: <b>Song</b>, its time against its target (orange once past "
        "it), <b>Set</b> ahead or behind (orange when behind) and <b>Next</b>, with "
        "<i>(waits for Go)</i> when the next song starts only with Go.",
        "A <b>warning</b> line only when something needs you, the most serious first: "
        "disk time under 30 minutes (main or backup drive), dropouts, the backup "
        "stopped, pre-roll waiting for a signal, play-track underruns.",
        "A <b>Preflight</b> line in red when the last Preflight failed, naming the "
        "failed checks, until the next Preflight or Record (chapter 7).",
        "A <b>Schedule</b> line with a schedule: when it arms, <i>Armed</i> with the "
        "countdown or <i>waiting for signal</i>, and how the silence stop stands.",
        "Right-click the clock (or <i>View → Big clock lines</i>) to switch lines on "
        "or off. Double-click or " + key("F11") + " for full screen; " + key("Esc")
        + " leaves it.",
        "The clock only shows: keys pressed in its window never reach the recorder, so "
        "nothing can be started or stopped from it. Closing it changes nothing else.",
        "The phone has the same clock, read-only (chapter 15).",
    ])
    h2(s, "Scheduled recording")
    s.append(p("A show can record itself: open it, leave the computer on, and the "
               "recording starts with the first note and stops after the last. Set it "
               "in the <b>Show editor → Schedule</b>; it is saved in the show. Record "
               "and Stop by hand always work."))
    s.append(table([
        ["Setting", "What it does"],
        ["Days", "Every day the show is open, or one date."],
        ["Arm at", "Opens the device if needed, runs Preflight (chapter 7) and starts "
         "the pre-roll (at least 10 seconds). Recordings go into a new folder "
         "<i>&lt;yyyy-mm-dd&gt; &lt;show name&gt;</i> inside the <b>recordings "
         "folder</b> (<i>Options → Recordings folder for schedules…</i>, a setting of "
         "this computer; by default next to your last recording folder)."],
        ["Start", "<b>At a time</b>, or <b>on the first signal</b>: when an armed track "
         "stays at or above the <b>level</b> (−40 dBFS by default) for half a second. "
         "With a <b>latest start</b>, it starts then even without a signal. The "
         "pre-roll puts the first notes in the take."],
        ["Stop", "<b>By hand</b>, or <b>after N minutes of silence</b> (1 to 60), "
         "counted <b>not before</b> a time: silence is every armed track below the "
         "auto-marker threshold (chapter 6)."],
    ], [1.2 * inch, CONTENT_W - 1.2 * inch]))
    s.append(picture("schedule", "The Schedule part of the Show editor: on one date, arm at 19:30, "
                     "start on the first signal (at the latest at 20:00), stop after 10 "
                     "minutes of silence from 22:30.", width=3.9 * inch))
    s += bullets([
        "The transport shows the schedule: when it arms, <b>Armed</b> with the "
        "countdown or <i>waiting for signal</i>, and while it records how the silence "
        "stop stands. The Big clock and the phone show the same line.",
        "<b>Skip today</b> (transport or phone) disarms until tomorrow. During a "
        "scheduled recording it only cancels the schedule's stop: it never stops a "
        "recording.",
        "The schedule only stops a recording it started. Press Record yourself while "
        "it is armed and the recording is yours: it is never stopped by the schedule. "
        "Stopping a scheduled recording by hand ends the schedule for that day.",
        "If the app was closed or the computer asleep at the start time, it arms when "
        "it comes back but does not start by itself: the transport says the start was "
        "missed, and you press Record. Opened after the day's last time, it waits for "
        "the next day.",
        "Changes to the schedule apply at once, also while armed.",
        "While armed and while recording, the computer is kept awake (the screen may "
        "still turn off). The app keeps running the schedule when its window is "
        "minimized. Locking the screen is fine; do not let the computer sleep or shut "
        "down by hand.",
        "The app's messages and the show report list the arming, the start (and the "
        "track that started it) and the stop.",
        "From the command line: <i>osmt-cli record --schedule</i> (chapter 18).",
    ])
    h2(s, "After a crash")
    s.append(p("If the app or the computer stopped during a recording, the next start "
               "shows <b>Recover recordings?</b> for that folder. <i>Recover and open</i> "
               "rebuilds the session from the audio files; nothing is deleted. Opening "
               "such a folder later recovers it the same way. A backup copy is "
               "recovered the same way when you open it."))

    # 7 ----------------------------------------------------------------
    chapter(s, 7, "Line check", "Before doors",
            "The meter bridge shows every track at once, labeled with its name and "
            "channel, so a missing or clipping input stands out.")
    s.append(picture("meter-bridge", "Meter bridge during the show. Toms and backing "
                     "vocals are quiet between fills and choruses."))
    s += bullets([
        "Switch with the <b>Meter bridge</b> button (or <i>View</i>).",
        "Each meter shows the peak level with a hold line, and the level in dBFS below "
        "it. Clips stay marked until you press <b>Reset clips</b>.",
        "Unavailable tracks are shown as such, so a track patched above the device's "
        "channel count is easy to spot.",
        "Meters show the inputs while idle or recording, and each track's playback level "
        "while playing.",
    ])
    h2(s, "Preflight")
    s.append(p("<b>Preflight</b> checks everything the show depends on in about 20 "
               "seconds, without recording. Press <b>Preflight</b> in the transport (or "
               "in the Takes panel) and then <b>Run Preflight</b>. With no recording "
               "folder open, it asks for one first: the report goes into it."))
    s.append(table([
        ["Check", "What it looks at"],
        ["Device", "The device opens at the show's sample rate. On Windows, a host "
         "other than ASIO is a warning."],
        ["Tracks", "Armed tracks above the device's channel count fail: they would not "
         "be recorded."],
        ["Signal", "Listens to the armed tracks (10 seconds, set with <i>Listen for</i>; "
         "kept in the show). A track that never reaches −60 dBFS or that clips is a "
         "warning, listed by name."],
        ["Main drive, Backup drive", "Free space against the planned show (the "
         "setlist's targets and changeovers, else 3 hours): less fails, less than 1.5 "
         "times is a warning. A 10-second write test at 3 times the recording's data "
         "rate. FAT32 fails (no file over 4 GB); a network drive, or the backup on the "
         "main drive, is a warning."],
        ["Memory", "Room for the pre-roll fails if missing; less than 1 GB to spare is "
         "a warning."],
        ["Power", "On battery is a warning; so is a computer that cannot be kept "
         "awake."],
        ["Console", "If a console is set in the show: it answers, and its names match "
         "the tracks' (differences are a warning)."],
        ["Media", "Every play track's media file and the click are there and readable; "
         "a missing one fails."],
        ["Stereo mix, MIDI, Ports", "When they are on: the stereo-mix device and MIDI "
         "input are connected, and the remote's and sharing's ports are open."],
        ["Strips", "When a track's channel strip is on (chapter 12): the strips' "
         "estimated load against the cores the stereo mix may use (half the "
         "computer's, up to 8). Above 70 % is a warning: the stereo mix might drop "
         "frames, never the recording."],
    ], [1.5 * inch, CONTENT_W - 1.5 * inch]))
    s.append(picture("preflight", "Preflight on the demo show: two warnings, a device "
                     "that is not ASIO and a backup copy on the same drive as the "
                     "recording.",
                     width=3.9 * inch))
    s += bullets([
        "Each check is <b>passed</b> (green), <b>warning</b> (amber) or <b>failed</b> "
        "(red), with its reason and, for the signal, the tracks concerned. The "
        "Preflight button takes the color of the result.",
        "The report, <i>Reports/Preflight &lt;date time&gt;.html</i>, holds the same with "
        "every track's level. <b>Open report</b> shows the newest; the next show "
        "report links to it.",
        "The write test uses only a temporary file in <i>Recovery/</i> and removes it. "
        "Nothing is written to <i>Audio/</i>, and nothing about the show changes "
        "except the listening time if you set it.",
        "Preflight never runs while recording, and never holds up Record: pressing "
        "Record while it runs cancels it at once. The result stays shown until the "
        "next Preflight or Record.",
        "A failure also shows on the Big clock (chapter 6) and on the phone, which "
        "can run Preflight too (chapter 15). From the command line: "
        "<i>osmt-cli preflight</i> (chapter 18).",
    ])

    # 8 ----------------------------------------------------------------
    chapter(s, 8, "Setlist, Go and pacing", "Show time",
            "Give the app the night's setlist and it names your song markers, starts "
            "each song's backing tracks and click, and tells you whether the show is "
            "running ahead or behind.")
    h2(s, "Setlist and Go")
    s.append(p("A setlist names your song markers and tells you how the show is doing "
               "against the plan. Open it with the <b>Setlist</b> button under the transport, or "
               "<i>View → Setlist</i>. It is saved in the show."))
    s += bullets([
        "<b>Add song</b>, or <b>Paste list…</b> with one song per line: just the name, "
        "or <i>name</i>, <i>m:ss</i> and <i>BPM</i> separated by tabs (a copy from a "
        "spreadsheet works) or semicolons.",
        "For each song: name, target duration (m:ss), BPM, time signature (default "
        "4/4) and <b>Auto</b> (an auto-marker may start this song; otherwise it waits "
        "for Go). Use the up and down arrows to reorder and × to remove. <b>Changeover</b> is the planned "
        "time between songs.",
        "While recording, every song start takes the next song's name: a <b>Go</b>, an "
        "auto-marker start, or, with auto-markers on, a marker you add, a remote marker "
        "or a console scene recall that starts a song. With auto-markers off, only Go "
        "moves through the setlist; other markers keep their own names. When the setlist "
        "is used up, song starts are named <i>Song N</i> again.",
        "<b>Go</b> (" + key("G") + ", or the phone, or OSC) places the next song's start "
        "marker at once. It works only while recording and while there is a next song. "
        "A second Go within 2 seconds is ignored, so a double press cannot skip a song.",
        "The next song is the one after the last song started. To play songs out of "
        "order (an encore, a cut song) choose another one under <b>Next</b> in the "
        "Setlist window or on the phone; <b>Follow the setlist</b> goes back to the "
        "order. A pick is used once.",
    ])
    s.append(picture("setlist", "The Setlist window: target time, BPM, time signature, "
                     "Auto and Next for each song."))
    s.append(p("Under the transport you see the song playing, its time against its "
               "target (red once it runs over), its BPM, how far <b>ahead or behind</b> the "
               "set the show is, and the next song. The plan starts when the first song "
               "starts; each song's planned start adds the targets and changeovers of the "
               "songs before it (songs without a target count as 0, skipped songs still "
               "count). <i>1:20 behind</i> means this song started 1 minute 20 later than "
               "planned, or the current song is running that much over its target."))
    s.append(picture("setlist-bar", "The setlist bar while recording: Closer started by "
                     "Go, 37 seconds into its 1:25 target and on time; a tap run against "
                     "the section's tempo, and the click at 142 BPM."))
    h2(s, "Tap tempo")
    s.append(p("Press <b>Tap</b> (or " + key("T") + ") along with the band, at least 4 "
               "times. The BPM is the average of the last taps (up to 8) and is shown "
               "next to the current song's BPM with the difference, e.g. <i>124 BPM "
               "(song 128, −4)</i>. BPMs are shown and saved as whole numbers. A pause of over 2 seconds starts over. "
               "<b>Save</b> stores the tapped BPM as the song's BPM (the current song, or "
               "the next one before the first song); <b>Use for click</b> gives it to the "
               "click from its next beat. On the phone, taps are timed on the phone itself, "
               "so a slow network does not change the result."))
    h2(s, "Section tempo")
    s.append(p("Markers can carry a tempo: the BPM and time signature of the section that "
               "starts there. A song start for a setlist song takes the song's BPM when it "
               "is placed. Tap tempo works on the <b>current section</b>, the latest marker "
               "before the record position (or the playhead):"))
    s += bullets([
        "When a tap run ends (2 seconds after the last tap) and the section has no "
        "tempo yet, the tapped BPM is stored on its marker.",
        "If the section already has a tempo, nothing changes: the tapped BPM is shown "
        "against it, e.g. <i>124 BPM (section 128, −4)</i>. Press <b>Set section</b> to "
        "store it. The button waits until you stop tapping.",
        "Tapping never adds a marker, so checking a song's tempo a few times, a few BPM "
        "apart, leaves the markers as they are.",
        "Set, change or clear a marker's tempo with its <font name='Mono'>♩</font> "
        "button in the takes and markers panel. The DAW export uses the marker tempos "
        "for its tempo map.",
    ])

    # 9 ----------------------------------------------------------------
    chapter(s, 9, "Backing tracks and click", "Show time",
            "Play tracks send stems, a walk-in or a click to the console while every "
            "other track records.")
    h2(s, "Play tracks")
    s.append(p("A <b>play track</b> sends audio files (stems, a walk-in, a backing "
               "track) to its channel instead of recording one: to the console, a "
               "monitor feed or in-ears. Right-click a lane header and choose <b>Make play "
               "track</b>, or set <i>Mode</i> to <i>Play</i> in the show editor. Its header "
               "shows a blue <b>P</b> instead of the record button. Play tracks are never "
               "armed or recorded."))
    s.append(picture("play-tracks", "Two play tracks above the band: a click track and a "
                     "keys stem tied to the song Closer, which started on its Go marker."))
    s += bullets([
        "<b>Add audio.</b> Save the show first: audio files are copied into a "
        "<i>&lt;show name&gt; Media</i> folder next to the show file, so the show "
        "folder is complete on its own. Click <b>+ Audio</b> on the lane, or drop a "
        "file on it (WAV, AIFF, FLAC, MP3, Ogg Vorbis, AAC/M4A). Choose <b>Fixed</b> "
        "(seconds from the record start) or <b>Tied to</b> a setlist song plus an "
        "offset, and one channel of the file or a mono mix. The file is converted to "
        "mono 32-bit float at the show's sample rate in the background (progress in "
        "the status bar). The original is never changed, and an existing media file "
        "is never overwritten: a second copy becomes <i>Intro Stem 2.wav</i>.",
        "<b>While recording</b>, fixed segments play at their time from the moment you "
        "press Record, on exact samples, every time you record. Splices do not "
        "interrupt them; stopping the recording stops them. What a play track sends is "
        "not recorded, unless you print it (below).",
        "<b>Tied segments</b> start on their song's start marker plus their offset: "
        "press <b>Go</b> and they start at once, on that exact sample. A marker you add, "
        "a remote marker or a console scene recall that starts a song starts them too; "
        "an auto-marker only if the song's <b>Auto</b> box is ticked, and then a moment "
        "after the song began: the part already gone is skipped, so they stay in time. "
        "A song played twice plays its segments twice. The first 3 seconds of every "
        "tied segment are kept in memory so they can start at once (up to 256 MB; "
        "above that, the next song's are loaded first, and the app says so). Up to 32 "
        "can sound at once.",
        "<b>On the lane</b>, each segment is drawn as a waveform with its name and "
        "time. A tied segment whose song has not started yet is hatched at the "
        "song's planned start. Fixed segments that overlap show a warning: their audio "
        "is summed, and a sum that clips is limited to full scale and counted "
        "(<i>Play limited</i> in the transport).",
        "<b>Send level.</b> Each play track has a send level (−24 to +24 dB, default "
        "0 dB): what the console gets on its output. Set it on the strip in the "
        "<i>Mixer</i> (chapter 12) or in the show editor; double-click to type a value, "
        "right-click for 0 dB. It is never read from the console and is not part of a "
        "section mix. A 0.5 show's playback trim on a play track becomes its send level.",
        "<b>Moving segments.</b> Drag a segment; the tooltip shows the change, e.g. "
        "<i>offset +0.120 s (was +0.000 s)</i>. Click one and nudge it with "
        + key("Left") + " / " + key("Right") + " (10 ms, with " + key("Shift") + " 1 ms). "
        "Right-click to type the time or offset, tie it to a song, make it fixed, or "
        "remove it (the media file is kept). Moves change the show; save it to keep "
        "them.",
        "<b>Lock.</b> The lock button on a play track's header stops segments from "
        "being moved, added or removed by hand; tied segments still start on their "
        "song. While recording, every segment is locked.",
        "<b>Lining up after a show.</b> Open the recording, unlock the play track, "
        "play it back with the band and slide the segment until it sits right: "
        "playback uses the segment's current position at once. Save the show, and "
        "lock the track again.",
        "<b>Play offset</b> (show editor, in ms) shifts all play tracks in playback "
        "only, if the round trip through the console makes them sound early or late "
        "against the recorded band.",
        "If the media folder is not found (the show moved), the lanes show a warning "
        "with <b>Locate media folder…</b>: choose the folder that holds the "
        "<i>… Media</i> folder.",
        "<i>Play underruns</i> in the transport counts play-track samples sent as "
        "silence because the disk fell behind. It should stay 0, and it never "
        "affects the recording.",
        "<b>A click track</b>: make a play track (it may have no audio) and choose it "
        "under <i>Setlist → Click</i> (see Click below).",
    ])
    h2(s, "Click")
    s.append(p("The click is a metronome on a play track of your choice (above), for the "
               "drummer's in-ears or a monitor mix. Open the Setlist window and, under "
               "<b>Click</b>, choose its <b>Track</b>, the <b>Sound</b> (beep, woodblock, "
               "cowbell, stick or hi-hat, all made by the app), <b>Accent beat 1</b> (a "
               "higher, louder first beat of each bar) and the <b>Level</b>. These are saved "
               "in the show; whether the click is on is not, so a show never starts "
               "clicking by itself."))
    s += bullets([
        "Switch it on and off with the <b>Click</b> button in the Setlist window, "
        + key("C") + ", the phone or OSC. It plays while recording and while stopped "
        "(to practise or count the band in by hand), not in playback of a recording: "
        "playing back switches it off.",
        "Switched on, it uses the current song's BPM and time signature, else the next "
        "song's, else the last tempo used, else 120 BPM in 4/4, with beat 1 at once.",
        "While it is on, every song start (Go, or a marker that starts a song) whose "
        "song has a BPM sets that tempo and time signature, with <b>beat 1 exactly on "
        "the marker</b>. A song without a BPM keeps the tempo. An auto-marker is found "
        "a moment after the song began; the click then joins the song's beat where it "
        "is now.",
        "A tempo set by hand (<b>Use for click</b>, the phone's <b>Use tapped "
        "tempo</b>, or <i>/osmt/tempo</i>) takes over at the next beat and keeps "
        "counting the bar.",
        "The click is mixed into its play track on top of any audio there and follows "
        "the track's mute. There is no count-in.",
    ])
    h2(s, "Printing play tracks")
    s.append(p("A play track can also be <b>printed</b>: while recording, what it sends is "
               "written to a file in each take, like a recorded track, for mixing in a "
               "DAW or exporting stems later. Click <b>Print</b> on the play track's lane "
               "header, or tick <i>Print</i> next to its mode in the show editor. It is "
               "saved in the show and is off until you switch it on."))
    s += bullets([
        "The file is what the track sends: its segments and the click at its send "
        "level, after the limiter and <b>before mute</b>, so muting the click in the room still prints "
        "it. Silence the track sent (a play underrun) is printed as silence.",
        "Each printed sample sits on the same sample as the recorded tracks around it, "
        "through splices; the file is <i>&lt;track name&gt;_&lt;take&gt;.wav</i> in the "
        "take folder, and its BWF description ends in <i>printed play track</i>. It "
        "goes into the backup copy too, and counts as a recording track for disk time.",
        "While recording, the button shows <b>PRINT</b> in red; printing can be changed "
        "only when stopped. A play track whose channel is not on the device is not "
        "printed.",
        "Playback of a recording still plays the play track's segments from where they "
        "are now, not the printed file, so moving a segment afterwards is heard at "
        "once. The printed files are there for the DAW and for <i>Export</i>.",
        "If the play output stops sending while recording (its stream failed), the "
        "printed file continues as silence after about a quarter of a second, and the "
        "recording carries on untouched.",
    ])

    # 10 ---------------------------------------------------------------
    chapter(s, 10, "Console connection", "Show time",
            "Read the track names, colors and mix from the console, and mark each scene "
            "recall while recording. The app only reads: it never changes anything on "
            "the console.")
    h2(s, "Track names from the console")
    s.append(p("<i>Tracks → Import names…</i> fills in track names and colors from a CSV "
               "file, a pasted table, or the console itself. A preview shows each console "
               "channel, the track it goes to and what changes; nothing changes until you "
               "click <b>Apply</b>. Importing is locked while recording."))
    s += bullets([
        "<b>The console</b>: set it up once under <i>Options → Console…</i>: the console "
        "type and its IP address, then <b>Test connection</b>. Supported: Behringer "
        "X32 and Midas M32, Behringer Wing, Yamaha TF, QL, CL, DM3 and DM7 (allow "
        "external control on the Yamaha), and Allen &amp; Heath dLive (firmware 2.0 or "
        "later; use the MixRack's address) and Avantis (1.10 or later). The app only "
        "<i>reads</i>: it sends queries and "
        "never changes anything on the console. Names and colors are confirmed on a "
        "Yamaha TF; the other consoles are experimental until they have been checked "
        "on each model.",
        "<b>Allen &amp; Heath</b>: also set the console's <b>MIDI channel</b> to the base "
        "channel under <i>Utility → Control → MIDI</i> on the console (factory setting: "
        "1 on dLive, 12 on Avantis). The app uses the unencrypted port 51325. dLive "
        "reads inputs 1–128, Avantis 1–64. Allen &amp; Heath SQ is not supported: "
        "export a CSV from it instead.",
        "<b>CSV or paste</b>: one row per channel, <i>channel,name,color</i> (color is "
        "optional), separated by commas, semicolons or tabs, as most consoles and "
        "spreadsheets export. A first row of headings is skipped; rows that cannot be "
        "used are listed in the preview. Colors are <i>#RRGGBB</i> or a name such as "
        "red, blue or light gray.",
        "<b>Which track</b>: by default console channel 5 goes to the track on channel 5, "
        "or to every track whose console channel is set to 5 (see <i>Console channel per "
        "track</i> below), and channel numbers stay. <i>Tracks in order</i> instead gives "
        "row 1 to track 1, row 2 to track 2…, and each track takes the row's channel "
        "number.",
        "<b>Add tracks</b> adds a track for every console channel that has none, on that "
        "channel. Existing tracks, lane order and track numbers never change.",
        "Console colors become the nearest of the 16 track colors. A channel with no "
        "name or no color on the console leaves the track's name or color as it is "
        "(untick <i>Keep names where the console has none</i> to reset those names).",
        "<i>Options → Console</i> is saved in the show.",
    ])
    h2(s, "Console channel per track")
    s.append(p("The recorder's channel 5 is not always the console's channel strip 5. Most "
               "digital consoles route their recording outputs separately from the strips: "
               "USB or card output 5 may carry an input that is mixed on strip 12, or one "
               "that is on no strip at all. This is the case on the Behringer Wing, the "
               "Behringer X32 and Midas M32 (card routing and User Outs), Allen &amp; Heath "
               "dLive and Avantis (socket and output patching), Allen &amp; Heath SQ and Qu "
               "(USB patching) and Yamaha consoles with Dante patching. The show editor's "
               "<b>Console</b> column says which strip each track's name, color and fader "
               "come from."))
    s += bullets([
        "<b>Same as channel</b> (the default, shown grey): the strip with the track's "
        "channel number, as before.",
        "<b>Console channel N</b>: that strip. Two tracks can share one strip, such as "
        "the left and right of a stereo strip; a grab then gives both its level and "
        "mute and leaves each track's pan as it is.",
        "<b>None</b>: the track is on no fader. Name imports and grabs leave it alone.",
        "<b>Console channels from console…</b> (show editor; Options → Console set to "
        "a Wing or an X32/M32) reads the console's routing and fills the column for "
        "you. On a <b>Wing</b>, the track on "
        "channel N is recorded from USB output N; its strip is the one that mixes the "
        "same source (main or alt input, whichever is selected; stereo strips count "
        "both sources), or the strip a User Signal on that output taps. A source on "
        "several strips asks you to pick one; a source on no strip gives <i>None</i>. "
        "The preview shows each track's console channel before and after; nothing "
        "changes until you click <b>Apply</b>. Read-only, like everything the app does "
        "with a console. Aux strips are not included. A play track plays into USB "
        "input N, so its strip is the one whose input is that USB input.",
        "On an <b>X32 or M32</b> (0.9; firmware 4.0 or later), the track on channel N "
        "is recorded from card output N (1–32). Its strip is the one whose direct out "
        "that output carries (through Outputs 1–16, P16, Aux outputs or a User Out), "
        "or else the strip whose source is the same input, followed through the input "
        "blocks and User Ins; a play track plays into card input N. A strip on Aux k is "
        "taken to mix Aux In k (the console's default). Experimental until confirmed "
        "on a real X32 or M32.",
        "<b>Other consoles</b>: only the Wing's and X32/M32's routing can be read. On "
        "a dLive, Avantis or any other console, set the column by hand from the "
        "console's routing or patch screens. The Allen &amp; Heath protocol cannot "
        "report the patch, so dLive and Avantis always need the column set by hand "
        "when their patch differs from the strip order.",
        "If you re-patch the console, read the routing again.",
        "The console channels are saved in the show; version 0.7.0 and older ignore them.",
    ])
    h2(s, "Markers from scene recalls")
    s.append(p("If you recall a scene on the console at each song, the app can mark it for "
               "you. In <i>Options → Console…</i> set the console and its address, then tick "
               "<b>Markers on scene recall</b>. While recording, each scene recalled on the "
               "console places a marker named after the scene (<i>Scene 12</i> if it has no "
               "name). Console markers are violet on the ruler and tagged <i>console</i> in "
               "the markers panel."))
    s += bullets([
        "The connection stays open while the option is on: the status bar shows "
        "<b>Console</b> in green when connected and <b>Console: lost</b> in red when the "
        "console cannot be reached. The app keeps trying and reconnects by itself; "
        "recording is never affected. Click the item to open the Console window.",
        "When not recording, a recall is only noted in the log.",
        "Like the name import, the app only listens and asks: it never changes "
        "anything on the console. Works with X32/M32, Wing, Yamaha TF, QL, CL, DM3 "
        "and DM7, and Allen &amp; Heath dLive and Avantis (experimental until checked on "
        "each; not yet confirmed on the TF either).",
        "Allen &amp; Heath consoles do not send scene names, so their markers are named "
        "<i>Scene N</i> (scenes 1 to 500, from all four banks).",
        "A scene recall at a song start counts as the start of that song for "
        "auto-markers.",
    ])
    h2(s, "Grab the mix")
    s.append(p("<b>Grab mix</b> in the Mixer (chapter 12) reads every input channel's "
               "fader, mute and pan from an X32/M32, Wing or Yamaha console set up under "
               "<i>Options → Console…</i>, and shows what would change before anything "
               "does."))
    s.append(picture("grab", "A grab preview: old → new for each track; channel 9 did "
                     "not answer.", width=4.6 * inch))
    s += bullets([
        "It goes into the base mix, or with section mixes on into the section you are "
        "editing. <b>Grab</b> in the Setlist window's Mix column fills one song's mix: "
        "recall that song's scene on the console first, since the app never recalls a "
        "scene.",
        "Channels map to tracks as in the name import: each track's console channel "
        "(normally the track on that channel), or tracks in order. The preview lists each track's level, pan and mute as old → "
        "new, channels that did not answer (left unchanged) and channels without a "
        "track. Nothing changes until you click <b>Apply</b>; <b>Read again</b> reads "
        "once more.",
        "Only level, pan and mute are read. Polarity, DCAs and the main-LR assignment "
        "are not; play tracks keep their send level.",
        "Faders below −90 dB count as off and above +10 dB as +10 dB. The faders are read "
        "once per grab, never on a timer. Allen &amp; Heath consoles have no "
        "documented fader queries, so they cannot be grabbed.",
        "While recording, a section's grab goes into <i>session.json</i> only.",
    ])
    h2(s, "Markers from MIDI program changes")
    s.append(p("Many consoles, playback rigs and foot controllers send a MIDI program change "
               "at each song or scene. In <i>Options → MIDI…</i> tick <b>MIDI markers on</b>, "
               "pick the <b>input port</b> (e.g. a USB MIDI interface) and the <b>MIDI "
               "channel</b> (1 to 16, or all). While recording, each program change on that "
               "channel does what you chose:"))
    s += bullets([
        "<b>Marker</b> (default): a marker named <i>Program N</i> (programs count from 1), "
        "to rename later.",
        "<b>Song start</b>: a song start marker named after the next setlist song. Its "
        "tied segments start only if the song is set to start by itself, like with "
        "auto-markers.",
        "<b>Go</b>: the same as pressing Go (chapter 8). A second program change within "
        "2 seconds is ignored, like a double press.",
    ])
    s += bullets([
        "Only program changes are used; bank select and everything else is ignored. "
        "When not recording, nothing happens.",
        "The app only listens: it never sends MIDI.",
        "The status bar shows <b>MIDI</b> in green while the port is open and <b>MIDI: "
        "lost</b> in red when it goes away (e.g. the interface was unplugged). It opens "
        "the port again by itself when it returns; recording is never affected.",
        "MIDI markers are tagged <i>MIDI</i> in the markers panel. In the files they are "
        "remote (or Go) markers, so version 0.4 still opens the recording.",
        "The setting belongs to this computer, not to the show.",
    ])

    # 11 ---------------------------------------------------------------
    chapter(s, 11, "Virtual soundcheck", "The next day",
            "Play the show back into the console, channel for channel, and mix with the "
            "band's real performance.")
    s.append(picture("soundcheck", "Playing back with the ballad selected and looping."))
    s += steps([
        "Route the interface outputs to the console inputs (on many consoles a "
        "<i>virtual soundcheck</i> switch swaps the input source per channel).",
        "<i>File → Open recording folder…</i> and pick the show's folder. Its show, takes "
        "and markers load, and waveforms appear.",
        "Different console or patch? Open or edit a show with the new channel numbers: "
        "each track plays on its <b>current</b> channel.",
        "Press " + key("Space") + " to play and pause. Click the ruler or a lane to move "
        "the playhead; " + key("Home") + " goes to the start and "
        + key("PgUp") + " / " + key("PgDn") + " jump between markers.",
        "Use <b>M</b> and <b>S</b> on the lanes to mute or solo tracks. They act "
        "instantly and only affect playback.",
        "Every record track plays to the console at unity, exactly as it was recorded: "
        "fix level differences on the console, as you would with the band. Play tracks "
        "play at their <b>send level</b> (chapter 9).",
        "No PA, or working on headphones? Switch on the <b>stereo mix</b> (chapter 12): "
        "the playback goes to your headphones instead of the console.",
        "Loop a song to work on it (chapter 13).",
    ])
    h2(s, "Takes and markers panel")
    s.append(picture("takes-panel", "Takes named after the songs; markers with their "
                     "times.", width=2.9 * inch))
    s += bullets([
        "<i>All takes, end to end</i> plays the whole show across splices. Pick one take "
        "to play only that part.",
        "Type a name next to a take, e.g. the song. Click a marker's time to go there; "
        "rename it in its field, set its section tempo with <font name='Mono'>♩</font>, "
        "or delete it with <font name='Mono'>✖</font>. This works while recording too.",
        "With the playhead on a take, " + key("M") + " adds a marker there too.",
    ])
    s.append(note("Output channels above the device's output count cannot play; those "
                  "tracks show N/A, like unavailable inputs."))

    # 12 ---------------------------------------------------------------
    chapter(s, 12, "Mixer and stereo mix", "Listening",
            "A rough mix of every track, for your headphones or a second output: check "
            "the recording while it runs, or listen to the playback without the PA.")
    s.append(picture("mixer", "The Mixer view: a strip per track, the master and the "
                     "stereo mix switch."))
    s.append(p("Press <b>Mixer</b> in the menu bar (or <i>View → Mixer</i>). Each track "
               "has a strip, in lane order and in its color:"))
    s += bullets([
        "<b>Fader</b>: off, −60 to +10 dB, finer near 0 dB like a console. Drag, "
        "hold " + key("Shift") + " for fine moves, double-click for 0 dB, or type a "
        "value. With several strips selected, the faders move together and keep "
        "their offsets.",
        "<b>Pan</b> (constant power, −3 dB in the centre; double-click to centre), "
        "<b>mute</b>, <b>Ø</b> polarity and <b>S</b> solo (the same as the lane's S).",
        "A meter after the fader. Play tracks also have their <b>send level</b> "
        "(chapter 9).",
        "The <b>master</b> fader and meters, with a <b>LIMIT</b> light when the safety "
        "limiter turns the stereo mix down. <b>Reset clips</b> clears the clip lights.",
    ])
    s.append(note("The mix feeds <b>only the stereo mix</b>. Record tracks always play to "
                  "the device outputs at unity and play tracks at their send level, "
                  "whatever the faders say; the recording and the files never change. "
                  "The mix is saved in the show."))
    h2(s, "Stereo mix output")
    s.append(picture("stereo", "Options → Stereo mix.", width=3.9 * inch))
    s += steps([
        "<i>Options → Stereo mix…</i>: pick <b>another output device</b> (e.g. the "
        "computer's headphone jack) or <b>a pair of the main device's outputs</b>, and "
        "the channels. On Windows with an ASIO interface, pick a WASAPI device or a "
        "pair of the interface's own outputs: only one ASIO driver runs at a time.",
        "Press <b>Stereo mix</b> in the transport or in the Mixer. It is off each time "
        "the app starts.",
    ])
    s += bullets([
        "<b>While recording</b> you hear the live inputs and the play tracks. The device "
        "outputs are never muted: the band still gets the click and the backing "
        "tracks. Live inputs arrive about 20 to 50 ms late, fine for checking a "
        "recording, not for performing to.",
        "<b>In playback</b> the recording plays to the stereo mix <i>instead of</i> the "
        "console: work on headphones without the PA.",
        "A second device runs on its own clock; the app corrects the drift and the "
        "rate. The Stereo mix window shows the latency and the correction.",
        "If the stereo-mix device stops, is unplugged or cannot keep up, only the stereo "
        "mix stops, with a warning, and it starts again when the device returns. "
        "Recording, the device outputs and the files are not affected.",
        "Lane M and S are listening switches: with the stereo mix on they act on it; "
        "the strip's mute belongs to the mix itself. The stereo mix is never recorded.",
    ])
    h2(s, "Section mixes")
    s.append(p("A song often needs its own balance. Tick <b>Section mixes</b> in the "
               "Mixer: each marker can then carry a mix, and in playback the stereo mix "
               "switches at each such marker, on its exact sample."))
    s += bullets([
        "The Mixer shows which section you are editing: the base mix before the first "
        "marker, or <i>section \"Ballad\"</i> from that marker on. A change to a section "
        "without its own mix first copies the mix in effect, then changes it; later "
        "sections without a mix follow the one before.",
        "Setlist songs can have a mix too (the <i>Mix</i> column in the Setlist "
        "window). A song start, by Go, auto-marker, MIDI or hand, copies its song's mix "
        "to the marker.",
        "<b>Save to song</b> copies the current section's mix to its setlist song in "
        "the show, so the next show starts from it. Nothing else changes the setlist.",
        "Edits while recording go into <i>session.json</i> only; no recording file is "
        "ever touched.",
        "Off, the base mix applies everywhere, and the section mixes are kept for "
        "later.",
    ])
    h2(s, "Grab the mix from the console")
    s.append(p("<b>Grab mix</b> in the Mixer reads the console's input faders, mutes and "
               "pans (chapter 10) into the base mix, or into the current section with "
               "section mixes on. <b>Grab</b> in the Setlist window's Mix column fills "
               "that song's mix: recall the song's scene on the console first."))

    h2(s, "Channel strips")
    s.append(p("Each track can have a <b>channel strip</b> for the stereo mix: the "
               "high-pass, EQ, compressor and gate you would use on a console, so the "
               "headphone mix and the bounces you hand the band sound finished. The "
               "button under a strip's mute, Ø and solo shows <b>Off</b>, "
               "<b>Light</b> or <b>S-Ch</b>: click it to open the strip editor, or "
               "right-click it to choose the type, copy, paste or reset."))
    s.append(table([
        ["Strip", "What it has", "Cost"],
        ["Off", "Nothing: the track plays as it is. The default.", "None"],
        ["Light", "High- and low-pass filters, a four-band EQ (shelves or bells at "
         "the ends, two mid bells), a compressor/limiter and an expander/gate, with "
         "routing switches: dynamics before or after the EQ, filters ahead of the "
         "dynamics, the EQ in the side chain for de-essing.", "Small: about 250 "
         "tracks per core"],
        ["S-Channel", "Five modules in any order: <b>Pre</b> (filters with slope and "
         "resonance, Thump, saturation), <b>Gate</b>, <b>De-esser</b> (two bands), "
         "<b>EQ</b> (four bands) and <b>Compressor</b> (four types, side-chain EQ); "
         "then input and output gain and a limiter.", "About five times Light: "
         "40 to 75 tracks per core"],
    ], [1.0 * inch, CONTENT_W - 2.4 * inch, 1.4 * inch]))
    s.append(picture("strip", "The strip editor: the singer's S-Channel strip with "
                     "the Lead Vocal preset, its EQ curve, module order and meters."))
    s.append(picture("strip-light", "A Light strip with the Toms preset.",
                     width=4.6 * inch))
    s += bullets([
        "<b>Where it sounds</b>: only in the stereo mix and in bounces (chapter 14), "
        "before the fader, pan, polarity and mute. Never on the device outputs, a "
        "play track's send level, the recorded or printed files, DAW exports or the "
        "console.",
        "<b>The editor</b> shows the EQ curve, gain-reduction meters for each part and "
        "the strip's input and output. The meters move while the stereo mix is on. "
        "In an S-Channel strip, <b>drag a module</b> in the Order row onto another "
        "place to change the order. Changes apply at once, also while recording: "
        "they change the show, never the recording.",
        "<b>Switching type</b>: Off keeps the settings, so switching back restores "
        "them. Switching between Light and S-Channel asks first and starts from the "
        "new type's defaults.",
        "<b>Presets</b>: the factory presets for each type (vocals, drums, bass, "
        "guitars, keys and more), and your own: type a name and <b>Save preset</b> "
        "(the same name replaces it); rename or delete them under <i>User "
        "presets</i>. User presets are kept with the app's settings, one file per "
        "type, not in the show, so every show can use them.",
        "<b>Copy</b>, <b>Paste</b> and <b>Reset</b> act on the selected tracks when "
        "the track is selected, else on that track. Pasting over a strip of the "
        "other type asks first.",
        "One strip per track for the whole show: section mixes and a console grab "
        "never change it. S-Channel strips delay their track by about 2 ms; the other "
        "tracks in the stereo mix wait for it, and bounces line up exactly.",
        "If the computer cannot keep up, the stereo mix drops frames, shown in the "
        "Stereo mix window; the recording and the device outputs never notice. "
        "Preflight's Strips check warns beforehand (chapter 7).",
    ])
    s.append(note("Phones and OSC have no strip controls: strips are set in the app. "
                  "<i>osmt-cli bounce --no-strips</i> bounces without them."))

    # 13 ---------------------------------------------------------------
    chapter(s, 13, "Selecting and looping", "Working with songs")
    s.append(picture("selection", "A selection from the Ballad marker to the Closer "
                     "marker, looping. The white line is the playhead."))
    s += bullets([
        "<b>Drag on the ruler</b> to select a time range across all tracks. A click "
        "still just moves the playhead.",
        "<b>Drag a selection edge</b> to move it; the cursor changes over an edge.",
        "With <b>Snap</b> on (toolbar), edges snap to markers close by.",
        "<b>Double-click</b> on the ruler between two markers to select that section, "
        "e.g. one song.",
        key("I") + " and " + key("O") + " set the start and end at the playhead; "
        + key("Esc") + " clears the selection.",
        "The toolbar shows the selection's start, end and length.",
    ])
    s.append(p(key("L") + " or the <b>Loop</b> button loops the selection; with no "
               "selection it loops the section between the markers around the playhead. "
               "Press it again to stop looping. While a loop matches the selection, "
               "adjusting the selection moves the loop with it. Loops are seamless and "
               "may span splices."))

    # 14 ---------------------------------------------------------------
    chapter(s, 14, "Exporting and bouncing", "Working with songs",
            "Export a song, or every song at once, as a set of stems for a mix, a "
            "release or the artist; or bounce the mix to a stereo file for the band.")
    h2(s, "Export the selection")
    s += steps([
        "Select the range (chapter 13), e.g. double-click between two markers.",
        "Click <b>Export…</b> in the toolbar (or <i>File → Export selection…</i>).",
        "Check the name: it defaults to the marker at the selection start, otherwise "
        "<i>Export 001</i>, <i>Export 002</i>…",
        "Click <b>Export</b>. Progress shows in the status bar, with <i>Cancel export</i>.",
    ])
    s.append(picture("export-selection", "Export one song.", width=3.9 * inch))
    h2(s, "Export every section")
    s.append(p("<b>Export sections…</b> exports each marker-to-marker section into its "
               "own folder, named after its marker: from each marker to the next, the "
               "last one to the end of the recording. Anything before the first marker "
               "(the line check, for example) is not included."))
    s.append(picture("export-sections", "One folder per song.", width=3.9 * inch))
    h2(s, "What you get")
    s.append(code("""
2026-12-05 Riverside Hall/
  Exports/
    Ballad/
      Kick In_Ballad.wav
      Kick Out_Ballad.wav
      ...
      Lead Vox_Ballad.wav
"""))
    s += bullets([
        "One mono WAV per track that has audio in the range, named "
        "<i>&lt;track name&gt;_&lt;export name&gt;.wav</i>. Mute and solo do not apply.",
        "Sample-exact, in the recording's format, even across splices. Where a track has "
        "no audio inside the range, the stem holds silence, so all stems have the same "
        "length.",
        "Each stem's time stamp is its original position in the show, so stems line up "
        "with each other, and with the original takes, in a DAW. Markers inside the "
        "range are kept.",
        "Your recordings are only read. An export never writes into an existing folder: "
        "a second export of <i>Ballad</i> goes to <i>Ballad 2</i>.",
        "Export cannot start during a recording, and starting a recording cancels a "
        "running export (the show comes first). A cancelled export removes its unfinished "
        "folder.",
    ])
    h2(s, "Export for DAW")
    s.append(p("<i>File → Export for DAW…</i> writes a session for a DAW with the whole "
               "recording in place: a <b>Reaper</b> project (<i>.RPP</i>, Reaper 6 and "
               "later) or a <b>DAWproject</b> file (<i>.dawproject</i>, opened by Bitwig "
               "Studio, Studio One, Cubase, Nuendo and others). It goes into "
               "<i>Exports/</i>, named after the recording folder."))
    s.append(picture("export-daw", "Export for DAW.", width=3.9 * inch))
    s += bullets([
        "One track per track with audio, recorded and printed play tracks, in your lane "
        "order, with its name and color.",
        "<b>Include the mix</b> (on by default, remembered) sets each track's volume, "
        "pan, mute and polarity from the base mix (chapter 12). Polarity is set in "
        "Reaper; DAWproject has no polarity switch, so the track's comment says it. "
        "Play tracks' send levels are not part of the mix and are not written.",
        "In Reaper, with section mixes on, a level, pan or mute that changes between "
        "sections becomes an envelope that steps at each marker with a mix, on its "
        "exact time. DAWproject gets the base mix only.",
        "Untick <b>Include the mix</b> for a flat session: every track at 0 dB, "
        "centred, unmuted, with no envelopes.",
        "Every take sits at its exact sample, splices end to end, so the songs play "
        "straight through.",
        "Markers keep their names. In Reaper, a song start with its song end also "
        "becomes a region.",
        "The tempo map comes from the markers' tempos (chapter 8): each marker with a "
        "BPM is a tempo and time-signature change. Before the first one its tempo "
        "applies; without any, 120 BPM 4/4.",
        "The audio is referenced, not copied (<i>../Audio/T001/Kick In_001.wav</i>), so "
        "move or copy the whole recording folder, never the project alone.",
        "In <i>Export…</i> and <i>Export sections…</i>, tick <b>Also write a DAW "
        "project</b> for a project next to each set of stems, with the stems at the "
        "start and the markers, tempo and section mixes of that range.",
        "A project never overwrites a file: a second export gets <i>2</i> added to its "
        "name. Pro Tools and Logic have no open session format: import the WAVs, which "
        "line up by their time stamps.",
    ])
    h2(s, "Bounce the mix")
    s.append(p("<i>File → Bounce mix…</i> (or <b>Bounce…</b> in the lanes toolbar) "
               "renders the stereo mix (chapter 12) from the recorded files into "
               "stereo files the band can play anywhere. It runs in the background, "
               "much faster than real time, and needs no audio device."))
    s.append(picture("bounce", "Bounce mix: one MP3 per song, normalized to −16 LUFS.",
                     width=3.6 * inch))
    s += steps([
        "Choose what to bounce: <b>the whole recording</b> (one file), <b>the "
        "selection</b>, <b>one file per song</b> or <b>one file per marker-to-marker "
        "section</b>. Each choice shows how many files it makes.",
        "Choose the <b>format</b>: MP3 (128 to 320 kbps, 256 by default), FLAC or WAV "
        "(both 24-bit).",
        "Leave <b>Normalize to</b> on for files at an even loudness (below), and tick "
        "<b>Include the click</b> only if the band wants to hear it.",
        "Click <b>Bounce</b>. The progress shows in the status bar, with <i>Cancel "
        "bounce</i>.",
    ])
    s.append(picture("bounce-done", "When it is done: each file's length, loudness and "
                     "peak, and with Share on, the QR code for the band's phones.",
                     width=4.2 * inch))
    s += bullets([
        "It sounds like playback with the stereo mix on: the mix's levels, pans, mutes "
        "and polarity, the master, and the section mixes, switching at each marker. "
        "Lane mute and solo are for listening and do not apply, so a soloed lane never "
        "spoils a bounce. Splices join seamlessly.",
        "<b>One file per song</b> runs from each song's start marker to its end "
        "marker (else to the next song), named and numbered from the setlist: "
        "<i>01 Opener.mp3</i>, <i>02 Ballad.mp3</i>…",
        "<b>Normalize</b> measures each file and sets it to the target loudness "
        "(−16 LUFS by default; −14 suits streaming services, and anything from −23 "
        "to −9 can be set), with a true-peak limiter that keeps it at or under −1 "
        "dBTP. Without it, the master level and the stereo mix's safety limiter apply, "
        "as you hear it.",
        "The click is bounced from its printed file (chapter 9), so it is only "
        "possible where the click was printed.",
        "Files are tagged with the song (or section), the show and the date. MP3s carry "
        "a LAME header, so players that read it play the songs gaplessly. A recording "
        "above 48 kHz is bounced to MP3 at 48 kHz; FLAC and WAV keep the recording's "
        "rate.",
        "Everything goes into a new folder, <i>Exports/Mix 2026-12-05 23-40/</i>. "
        "Files are written as <i>.part</i> and renamed when complete, and Cancel "
        "removes only the unfinished one. Nothing is overwritten and the recording is "
        "only read.",
        "Bouncing waits until the recording stops, and pressing Record cancels a "
        "running bounce: the show comes first.",
        "<b>Open folder</b> shows the files. With Share on (chapter 15) the band "
        "downloads them to their phones straight away.",
    ])

    # 15 ---------------------------------------------------------------
    chapter(s, 15, "Remote control", "From the stage",
            "Run the transport, drop markers, record and splice from a phone or an OSC "
            "controller, e.g. while you walk the room or stand at the monitor desk; "
            "show the clock on a phone, and share the bounces with the band.")
    s.append(p("The remote is <b>off</b> until you switch it on, and while it is off the "
               "app opens no network port. Mute, solo, arming, track settings, recording "
               "folders and export stay at the computer."))
    h2(s, "Switch it on")
    s += steps([
        "Choose <b>Options → Remote control…</b> and tick <b>Remote on</b>. The first "
        "time, the app makes a 4-digit PIN.",
        "Windows and macOS may ask whether the app may use the network. Allow it for "
        "private networks, or phones cannot connect.",
        "The status bar shows <b>Remote on</b> in green. Click it to open the window "
        "again.",
    ])
    s.append(picture("remote", "Options → Remote control, with the phone's QR code.",
                     width=3.7 * inch))
    s.append(p("The setting is remembered: if the remote was on when you quit, it is on "
               "again at the next start."))
    h2(s, "Connect a phone")
    s += steps([
        "Join the phone to the same network as the computer (the venue or console "
        "Wi-Fi, not a guest network that keeps devices apart).",
        "Scan the QR code with the phone's camera and open the link. The code contains "
        "the PIN, so the phone logs in at once and remembers it.",
        "Or type the address shown under <b>Phone</b> (e.g. "
        "<i>http://192.168.1.20:8010</i>) into the phone's browser and enter the PIN.",
    ])
    s.append(p("If the computer is on several networks (Dante, the console network, "
               "Wi-Fi), pick the phone's network under <b>Network</b>; the address and "
               "the QR code follow your choice."))
    s.append(picture("phone", "The Show page while recording.", width=2.5 * inch))
    s += bullets([
        "The top shows the mode, the position, the take, recording time, disk time "
        "left, the backup (when on) and dropouts, about four times a second.",
        "Below it, the page bar switches between <b>Show</b> and <b>Playback</b>. "
        "When recording starts, the phone switches to Show by itself.",
        "When the app refuses a command (no recording folder, nothing armed), the "
        "phone shows why for a few seconds.",
        "<i>Not connected</i> means the phone cannot reach the computer: check the "
        "network and that the remote is still on.",
    ])
    s.append(p("<b>Show</b> holds what you need during a show, on one screen:"))
    s += bullets([
        "With a setlist, a card shows the song playing, its time against its target, "
        "ahead or behind the set, the BPM and the next song. Pick another next song "
        "from the list; <i>Waiting for Go</i> means the next song will not start by "
        "itself.",
        "<b>Go</b> starts the next song (chapter 8). <b>Marker</b> drops a marker at "
        "once, without a name. The line under them shows the last marker; "
        "<b>Rename</b> opens a box to give it its proper name (saved with OK).",
        "<b>Record</b> and <b>Splice</b> work at once: they never lose audio. "
        "<b>Stop</b> stops a recording only when you <b>hold it for 1 second</b>; a "
        "tap does nothing.",
        "<b>Click</b> switches the click on and off and shows its tempo; "
        "<b>Auto-markers</b> switches auto-markers (chapter 6) on and off.",
        "<b>Preflight</b> shows the last result (passed, warnings or failed, with the "
        "checks that need a look) and <b>Run</b> starts one, as the app's button does "
        "(chapter 7). It is greyed out while recording.",
        "With a schedule, <b>Schedule</b> shows its state and line, and <b>Skip "
        "today</b> (after a confirmation) skips the rest of today; it never stops a "
        "recording (chapter 6).",
        "At the bottom, on its own, the <b>TAP</b> pad works like the app's tap tempo; "
        "the phone times the taps and sends only the BPM. Nothing else sits next to "
        "it, so a stray touch while tapping cannot press another button. Under it, "
        "<b>Set section</b> and <b>For click</b> (give the tapped BPM to the click) "
        "only turn on once you stop tapping.",
    ])
    s.append(picture("phone-playback", "The Playback page during the virtual "
                     "soundcheck.", width=2.5 * inch))
    s.append(p("<b>Playback</b> is for the virtual soundcheck:"))
    s += bullets([
        "<b>Start</b>, <b>Prev</b>, <b>Next</b>, <b>Play</b> and <b>Loop</b> work like "
        "the buttons in the app; they are off while recording (during playback, a tap "
        "on Stop pauses).",
        "Type a name and tap <b>Add</b> to drop a named marker, or leave the name "
        "empty for <i>Marker N</i>.",
        "Tap a marker in the list to go there, rename it, or delete it (asks first). "
        "Renaming and deleting also work while recording.",
    ])
    h2(s, "OSC controllers")
    s.append(p("TouchOSC, Bitfocus Companion or a console's OSC output can send these "
               "messages to the computer's address on UDP port 9010:"))
    s.append(table([
        ["Message", "Action"],
        ["/osmt/play, /osmt/pause, /osmt/toggle", "Play, pause, play/pause"],
        ["/osmt/start", "Go to the start"],
        ["/osmt/marker/prev, /osmt/marker/next", "Previous / next marker"],
        ["/osmt/loop", "Loop on / off (selection, else the section around the playhead)"],
        ["/osmt/marker [name]", "Add a marker, with an optional name"],
        ["/osmt/record", "Record"],
        ["/osmt/splice", "Splice"],
        ["/osmt/record/stop 1", "Stop recording. Without the 1 it is ignored, and the "
         "sender is told so."],
        ["/osmt/automark/on, /osmt/automark/off", "Auto-markers on / off"],
        ["/osmt/go", "Go: start the next song now"],
        ["/osmt/song/next 3", "Make song 3 of the setlist the next song"],
        ["/osmt/tap", "One tap of tap tempo (timed when it arrives, so less precise "
         "than the phone)"],
        ["/osmt/click/on, /osmt/click/off", "Click on / off"],
        ["/osmt/tempo 126.5", "Click tempo in BPM, from the next beat"],
        ["/osmt/tempo/section 124", "Set the current section's tempo (BPM)"],
        ["/osmt/schedule/skip 1", "Skip today's schedule (v0.8). Without the 1 it "
         "is ignored. Never stops a recording."],
        ["/osmt/status", "One status reply"],
        ["/osmt/subscribe", "Status updates for 60 seconds; send it again to renew"],
    ], [2.6 * inch, W - 2.6 * inch]))
    s += bullets([
        "Buttons that send 1 when pressed and 0 when released run once: a message "
        "whose only value is 0 is a release and is ignored.",
        "Replies go to the address and port the message came from, as "
        "<i>/osmt/status/...</i> messages: <i>mode</i>, <i>position</i>, <i>take</i>, "
        "<i>recording</i>, <i>disk</i>, <i>backup</i> (off, ok, behind or stopped), "
        "<i>backupdisk</i> (the backup drive's time), <i>dropouts</i>, <i>loop</i>, <i>automark</i>, <i>show</i>, "
        "<i>song</i>, <i>next</i>, <i>songtime</i>, <i>target</i>, <i>ahead</i> (seconds, "
        "negative = behind), <i>pacing</i> (as text), <i>bpm</i>, <i>tap</i>, "
        "<i>click</i> (1 = on), <i>clicktempo</i>, <i>waitgo</i>, <i>section</i> (the "
        "current section's marker name, BPM and time signature), <i>message</i> (why a command was refused), <i>markers</i> and one "
        "<i>marker</i> per marker. Times and BPMs are −1 when there is none.",
    ])
    h2(s, "Safety")
    s += bullets([
        "The phone page needs the PIN. After 5 wrong PINs, that phone is refused for 60 "
        "seconds. <b>New PIN</b> logs every phone out.",
        "<b>OSC has no PIN</b>: anyone on the network who knows the port can start and "
        "stop recordings. Switch the remote on only on a network you trust, and off when "
        "you do not need it.",
        "Every remote action is listed in the status line and the log with the sender's "
        "address, e.g. <i>Remote (phone 192.168.1.23): Splice.</i>",
        "Ports can be changed under <b>Ports</b> if 8010 or 9010 is taken. If a port is "
        "in use, the status bar shows <i>Remote: error</i>; the app keeps working.",
    ])
    h2(s, "Share files with the band")
    s.append(p("After the show, the band can take the bounces and the show report home "
               "on their phones. In <i>Options → Remote control</i>, tick <b>Share "
               "files to phones</b>. It works with the remote off: only the web page "
               "starts, OSC stays closed, and the status bar shows <b>Share on</b>."))
    s.append(picture("share", "Share files to phones: the Files page's address and "
                     "QR code, the Clock page and the share code.", width=4.2 * inch))
    s += bullets([
        "The band scans the QR code (also in the <i>Bounce finished</i> window) and the "
        "<b>Files</b> page opens: each bounce folder with its files, sizes and lengths, "
        "and the show reports, newest first. Tap a file to download it, or "
        "<b>Download all</b> for a bounce folder as one zip.",
        "The <b>share code</b> (six letters and digits, in the QR code) is not the "
        "remote's PIN: it downloads files and shows the Clock page, and nothing else. "
        "No transport, no markers, no commands. <b>New code</b> makes another, and "
        "phones must scan again.",
        "Only files the app made are offered: the bounces in <i>Exports</i> and the "
        "reports in <i>Reports</i>. Nothing else in the folder can be reached, and a "
        "file still being written is never listed.",
        "Nothing is downloaded while recording: the page says so, and pressing Record "
        "stops downloads in progress, so the network and the disk are the show's.",
        "Each download is listed in the status line and the log with the phone's "
        "address. Five wrong codes lock a phone out for 60 seconds, as with the PIN.",
    ])
    h2(s, "The Clock page")
    s.append(p("The Big clock (chapter 6) is also on the phone, for the drummer, the "
               "stage manager or the monitor engineer. Open <i>/clock</i> on the app's "
               "address (e.g. <i>http://192.168.1.20:8010/clock</i>), tap <b>Clock</b> "
               "at the top of the phone page or the Files page, or copy the link from "
               "the Remote control window."))
    s.append(picture("phone-clock", "The Clock page on a phone held sideways.",
                     width=4.2 * inch))
    s += bullets([
        "It opens with the remote's PIN or with the share code. Give the share code to "
        "anyone who only needs to see the clock: it gives no control of the recorder.",
        "The same lines as the Big clock, about four times a second. The page has no "
        "buttons at all.",
        "Hold the phone sideways. The page asks the phone to keep the screen on, which "
        "current Safari and Chrome do; otherwise switch off auto-lock while you need it.",
        "The phone always shows every line that applies; 12-hour or 24-hour time "
        "follows the app's setting.",
    ])

    # 16 ---------------------------------------------------------------
    chapter(s, 16, "Keyboard shortcuts", "Reference")
    s.append(p("Shortcuts work whenever no text field is being edited.", "body", keep=True))
    s.append(table([
        ["Key", "Action"],
        [key("Space"), "Play / pause"],
        [key("S"), "Splice (while recording)"],
        [key("M"), "Add a marker at the playhead"],
        [key("Shift") + " + " + key("M"), "Auto-markers on / off"],
        [key("G"), "Go: start the next song of the setlist (while recording)"],
        [key("T"), "Tap tempo"],
        [key("C"), "Click on / off"],
        [key("Left") + " / " + key("Right"), "Nudge the selected play-track segment by "
         "10 ms (with " + key("Shift") + ": 1 ms)"],
        [key("Home"), "Go to the start"],
        [key("PgUp") + " / " + key("PgDn"), "Previous / next marker"],
        [key("L"), "Loop the selection, or the section between markers; again to stop"],
        [key("I") + " / " + key("O"), "Selection start / end at the playhead"],
        [key("Esc"), "Clear the time selection"],
        ["Ctrl + mouse wheel", "Zoom the timeline"],
        ["Shift + mouse wheel", "Scroll the timeline"],
        ["Hold Stop 1 s, or double-click", "Stop recording"],
        [key("F11") + " or double-click", "Big clock: full screen on / off (" + key("Esc")
         + " leaves it)"],
    ], [2.1 * inch, W - 2.1 * inch]))

    # 17 ---------------------------------------------------------------
    chapter(s, 17, "Files and formats", "Reference")
    h2(s, "The recording folder")
    s.append(code("""
2026-12-05 Riverside Hall/
  session.json              takes, markers, a copy of the show
  Audio/
    T001/  Kick In_001.wav  Kick Out_001.wav  ...
    T002/  Kick In_002.wav  ...
  Exports/                  stems, DAW projects and bounces you make
    Mix 2026-12-05 23-40/   01 Opener.mp3  02 Ballad.mp3  ...
  Reports/                  Show report 2026-12-05 23-12.html
  Peaks/                    waveform cache, rebuilt when missing
  Recovery/                 autosave while recording

Backup/2026-12-05 Riverside Hall/   the backup copy (Options → Backup), same layout
"""))
    h2(s, "Audio files")
    s += bullets([
        "Mono Broadcast WAV (BWF), 24-bit PCM or 32-bit float, one file per track per "
        "take. Files over 4 GB switch to RF64 automatically.",
        "The BWF time reference holds each take's position, so DAWs line files up; the "
        "description holds the track name and take number. Markers are stored as WAV "
        "cue points too.",
        "File names are <i>&lt;track name&gt;_&lt;take&gt;.wav</i>. Characters not allowed "
        "on some systems (/ \\ : * ? \" &lt; &gt; |) become a dash, and two tracks with "
        "the same name become <i>Vocal_001.wav</i> and <i>Vocal 2_001.wav</i>.",
        "A printed play track (chapter 9) records like any track, e.g. "
        "<i>Click_001.wav</i>.",
        "<i>session.json</i> and <i>.osmt</i> show files are plain JSON, format "
        "version 2 since 0.3 (older files open and are saved as version 2). The show "
        "holds the mix and the songs' mixes; <i>session.json</i> holds the markers' "
        "section mixes and, since 0.7, each take file's level statistics for the show "
        "report. The "
        "<i>Peaks</i> folder only speeds up waveforms and can be deleted.",
        "Play-track media lives next to the show file in <i>&lt;show name&gt; Media/</i> "
        "(mono 32-bit float WAVs, with its own <i>Peaks</i> cache). The show refers to "
        "them by that relative path; <i>session.json</i> notes where the show was, so "
        "playback finds them.",
        "A track's channel strip (0.9) is saved in the show with the mix, in plain "
        "words such as <i>hpf_hz</i>. User strip presets are app settings: "
        "<i>strip-presets-light.json</i> and <i>strip-presets-s-channel.json</i> next "
        "to the app's <i>settings.json</i>.",
    ])
    h2(s, "Disk space per hour")
    s.append(table([
        ["Tracks", "48 kHz, 24-bit", "48 kHz, 32-bit float", "96 kHz, 24-bit"],
        ["1", "0.52 GB", "0.69 GB", "1.04 GB"],
        ["16", "8.3 GB", "11.1 GB", "16.6 GB"],
        ["32", "16.6 GB", "22.1 GB", "33.2 GB"],
        ["64", "33.2 GB", "44.2 GB", "66.4 GB"],
        ["128", "66.4 GB", "88.5 GB", "133 GB"],
    ], [1.0 * inch] + [(W - 1.0 * inch) / 3] * 3))
    s.append(p("The transport shows how much recording time the free space holds for "
               "the armed tracks."))
    h2(s, "Settings and log")
    s.append(p("Settings (last device, recent shows and folders, auto-splice, remote "
               "and Share, backup folder, MIDI, stereo-mix output, DAW export and "
               "bounce choices, the Big clock's place and lines) are kept "
               "in your user configuration folder under <i>Open Soundcheck MT</i>. The "
               "log of the last run is <i>osmt.log</i> in the app's local data folder: on "
               "Windows <i>%LOCALAPPDATA%\\CraftedAudio\\Open Soundcheck MT\\data</i>, on "
               "macOS under <i>~/Library/Application Support</i>, on Linux under "
               "<i>~/.local/share</i>."))

    # 18 ---------------------------------------------------------------
    chapter(s, 18, "Command-line tool", "Reference",
            "osmt-cli does the same jobs without a window, for scripts, headless "
            "machines and quick checks.")
    s.append(code("""
osmt-cli devices                          hosts, devices, channels, rates
osmt-cli meter --device "Dante"           live text meter bridge
osmt-cli record --show MyTour.osmt --out "D:/Shows/2026-12-05" --auto-splice-min 10 --click
osmt-cli record --show MyTour.osmt --out "D:/Shows/2026-12-05" --backup "E:/Backup"
osmt-cli record --show MyTour.osmt --out "D:/Shows/2026-12-05" --pre-roll 10
osmt-cli midi-inputs                      MIDI input ports
osmt-cli record --show MyTour.osmt --out "D:/Shows/2026-12-05" --midi-in "USB MIDI" --midi-action go
osmt-cli play --folder "D:/Shows/2026-12-05" --loop 1:00-2:30
osmt-cli play --folder "D:/Shows/2026-12-05" --stereo-out default
osmt-cli record --show MyTour.osmt --out "D:/Shows/2026-12-05" --stereo-out main:31
osmt-cli export --folder "D:/Shows/2026-12-05" --sections
osmt-cli export --folder "D:/Shows/2026-12-05" --range 12:30-17:05 --name "Song 3"
osmt-cli export --folder "D:/Shows/2026-12-05" --daw reaper
osmt-cli export --folder "D:/Shows/2026-12-05" --daw dawproject --no-mix
osmt-cli bounce --folder "D:/Shows/2026-12-05" --songs
osmt-cli bounce --folder "D:/Shows/2026-12-05" --range 12:30-17:05 --format flac --no-normalize
osmt-cli report --folder "D:/Shows/2026-12-05"
osmt-cli preflight --show MyTour.osmt --out "D:/Shows/2026-12-05" --backup "E:/Backup"
osmt-cli record --show MyTour.osmt --out "D:/Shows" --schedule
osmt-cli console-mix --kind yamaha --address 192.168.1.60 --show MyTour.osmt --save
osmt-cli wing-routing --address 192.168.1.55 --show MyTour.osmt --save
osmt-cli console-names --kind x32 --address 192.168.1.50 --csv > channels.csv
osmt-cli console-watch --kind yamaha --address 192.168.1.60
osmt-cli console-names --kind avantis --address 192.168.1.70 --midi-channel 12
osmt-cli media-info "Intro Stem.flac"
osmt-cli media-convert "Intro Stem.flac" --show MyTour.osmt --track 40 --at 0
"""))
    s += bullets([
        "<b>preflight</b>: the app's Preflight (chapter 7) with the same device "
        "options as <i>record</i>; <i>--listen S</i> sets the listening time. It prints "
        "each check, writes the report into <i>Reports/</i>, and exits with 1 if a "
        "check failed, so a script can stop before recording.",
        "<b>record --schedule</b>: waits for the show's schedule and records each day "
        "into a dated folder inside <i>--out</i>, as the app does (chapter 6). While "
        "armed, Enter records at once and <i>stop</i> quits.",
        "In <b>record</b>, Ctrl+C while recording only reminds you to type "
        "<i>stop</i>; the recording goes on. Before recording, Ctrl+C quits.",
        "<b>record</b>: type <i>s</i> + Enter to splice, <i>m Song 2</i> + Enter for a "
        "marker, <i>g</i> for Go (the next setlist song, with its tied segments), "
        "<i>c</i> to switch the click on or off, <i>stop</i> + Enter to stop. "
        "<i>--click</i> starts with the click on. <i>--backup FOLDER</i> writes a backup "
        "copy into <i>FOLDER/&lt;recording folder name&gt;</i>; the status line shows its "
        "state, and after stop it waits for the backup to finish. <i>--pre-roll S</i> "
        "(or a pre-roll saved in the show) listens first: press Enter to record, and the "
        "take starts up to S seconds earlier (from the first sound if the inputs were "
        "silent until then); <i>--pre-roll 0</i> switches the show's pre-roll off, e.g. "
        "for a new show, which has 30 seconds. <i>--midi-in PORT</i> places markers from program changes, with "
        "<i>--midi-channel N</i> and <i>--midi-action</i> marker, song-start or go. "
        "Running it again on the same folder adds takes.",
        "<b>play</b>: Enter or <i>p</i> play/pause, <i>0</i> start, <i>n</i>/<i>b</i> "
        "next/previous marker, <i>l</i> loop, <i>seek 1:23</i>, <i>mute 3</i>, "
        "<i>solo 3</i>, <i>q</i> quit. <i>--show</i> plays into another console's "
        "channel layout.",
        "<b>export</b>: <i>--range A-B</i>, <i>--take N</i> or <i>--sections</i>, with "
        "<i>--name</i> for the folder. <i>--daw reaper</i> or <i>--daw dawproject</i> "
        "alone writes a project for the whole recording; with a range, take or sections "
        "it also writes one next to each set of stems. The mix is included unless "
        "<i>--no-mix</i> is given.",
        "<b>bounce</b>: the stereo mix of the whole recording, or <i>--songs</i>, "
        "<i>--sections</i> or <i>--range A-B</i>; <i>--format mp3</i> (default), "
        "<i>flac</i> or <i>wav</i>; <i>--bitrate</i> 128 to 320 (default 256); "
        "<i>--lufs -16</i> or <i>--no-normalize</i>; <i>--click</i> includes the "
        "printed click; <i>--no-strips</i> leaves the channel strips out. Files go "
        "into a new <i>Exports/Mix …</i> folder.",
        "<b>report</b>: writes a show report for any recording folder into "
        "<i>Reports/</i>, measuring older recordings' files first. <b>record</b> "
        "writes one by itself when it stops.",
        "<b>--stereo-out DEVICE[:LEFT]</b> on <b>play</b> and <b>record</b>: the stereo "
        "mix of the show's mix on another device (a number or name), <i>default</i> "
        "(the computer's output) or <i>main</i> (a pair of the main device's outputs). "
        "In play it replaces the device outputs; in record it is a headphone mix next "
        "to them. With section mixes on in the show, it switches at each marker.",
        "<b>console-mix</b>: reads every input's fader, mute and pan from an X32/M32, "
        "Wing or Yamaha console. With <i>--show</i> it lists what would change in the "
        "show's base mix (<i>--track-order</i> for tracks in order), and <i>--save</i> "
        "applies it.",
        "<b>wing-routing</b>: reads which Behringer Wing channel strip feeds each USB "
        "output. With <i>--show</i> it lists each track's console channel before and "
        "after, and <i>--save</i> saves them in the show.",
        "<b>console-watch</b>: prints each scene recall, and when the console drops "
        "off and comes back, until Enter.",
        "<b>media-convert</b>: converts a file for a play track into the show's media "
        "folder (<i>--channel N</i> or a mono mix); with <i>--track</i> and <i>--at "
        "SECONDS</i> or <i>--song ID --offset S</i> it also adds the segment and saves "
        "the show. <b>record</b> plays the show's play tracks; <b>play</b> plays them "
        "too.",
        "<b>console-names</b>: reads the channel names and colors from an X32/M32 "
        "(<i>x32</i>), Wing (<i>wing</i>), Yamaha (<i>yamaha</i>), dLive (<i>dlive</i>) "
        "or Avantis (<i>avantis</i>); <i>--csv</i> writes a list for <i>Import "
        "names…</i>. For Allen &amp; Heath, <i>--midi-channel N</i> sets the console's "
        "base MIDI channel (default 1 for dLive, 12 for Avantis); console-watch takes "
        "it too.",
        "<b>meter</b>, <b>record</b> and <b>play</b> take <i>--host</i> and "
        "<i>--device</i>; <i>--host fake</i> needs no hardware. "
        "<i>osmt-cli help &lt;command&gt;</i> lists all options.",
    ])

    # 19 ---------------------------------------------------------------
    chapter(s, 19, "Troubleshooting", "Reference")
    rows = [
        ["Problem", "What to do"],
        ["No ASIO device in the list", "Install the interface's ASIO driver and click "
         "<b>Rescan</b>. Close other programs that hold the ASIO driver; most drivers "
         "serve one program at a time."],
        ["Inputs are silent on macOS", "Allow microphone access: <i>System Settings → "
         "Privacy &amp; Security → Microphone</i>, then restart the app."],
        ["The sample rate changed by itself", "The device does not support the show's "
         "rate, so the show switched to one it does. Set the device (or its control "
         "panel) to the rate you want."],
        ["<i>Dropouts</i> is not 0", "The computer did not keep up with the device. Use "
         "a larger buffer, record to an SSD, close other programs, and turn off power "
         "saving. The recording stays in sync: missing frames are silence."],
        ["<b>Backup: stopped</b>", "The backup drive was too slow, full, unplugged or "
         "failed; the message says which. The main recording is complete. Use a faster "
         "or emptier drive; the next recording starts a new backup."],
        ["<i>Underruns</i> during playback", "The disk did not deliver audio fast "
         "enough. Play from a faster disk or a larger buffer."],
        ["A track shows N/A", "Its channel is higher than the device's channel count. "
         "Lower the channel number or use a device with more channels."],
        ["The device stopped after changing driver settings", "When not recording, the "
         "app reopens the device by itself; press Play again. While recording it only "
         "warns, so the take is never touched."],
        ["Recording into a folder is refused", "The folder's takes were recorded at "
         "another sample rate. Set the device to that rate or start a new recording "
         "folder."],
        ["The phone shows <i>Not connected</i> or never loads", "Check that the remote "
         "is on and the phone is on the computer's network (not a guest Wi-Fi). Allow "
         "the app through the firewall: on Windows, <i>Windows Security → Firewall → "
         "Allow an app</i>. Pick the right network in the Remote window."],
        ["Auto-markers mark too much or nothing", "Too much: raise the threshold or "
         "the minimum sound, or listen only to close-miked tracks. Nothing: lower the "
         "threshold, or shorten the silence if the band plays songs back to back. "
         "Nothing is marked until the first silence after Record."],
        ["The console does not answer", "Check the IP address and that the computer is "
         "on the console's network. X32/M32: remote control on, UDP port 10023. Wing: "
         "UDP port 2223. Yamaha: external control allowed, TCP port 49280. Allen &amp; "
         "Heath: TCP port 51325 (dLive: the MixRack's address) and the same MIDI channel "
         "as on the console. A firewall "
         "may block the replies. If it still fails, export a CSV channel list from the "
         "console and import that."],
        ["<i>Console: lost</i> in the status bar", "The console stopped answering "
         "(network cable, Wi-Fi, console restarted). The app retries every few seconds "
         "and reconnects by itself; recordings are not affected. X32/M32: only four "
         "programs can follow its changes at once; close another remote app."],
        ["The stereo mix stopped", "The stereo-mix device stopped, was unplugged or "
         "could not keep up; the app starts it again when the device returns. Recording "
         "and the console outputs are not affected. On Windows with ASIO, use a WASAPI "
         "device or a pair of the interface's outputs."],
        ["No sound in the stereo mix", "Check that <b>Stereo mix</b> is on in the "
         "transport (it is off at each start), the master fader and the strips' mutes, "
         "and the output pair under <i>Options → Stereo mix</i>."],
        ["Grab mix: <i>no answer</i> from channels", "The console did not answer for "
         "those channels within a second; they keep their mix. <b>Read again</b>, or "
         "check the network. Channels beyond the console's inputs never answer."],
        ["<i>Remote: error</i> in the status bar", "Another program uses the port. "
         "Change it under <i>Options → Remote control → Ports</i>."],
        ["<i>Bounce mix…</i> is greyed out", "Stop the recording first, and open a "
         "recording folder that has takes. Only one bounce runs at a time."],
        ["A bounce with the click is refused", "The click is bounced from its printed "
         "file. Switch on <b>Print</b> on the click's play track (chapter 9) for the "
         "next show, or untick <i>Include the click</i>."],
        ["The band's phones cannot open the Files page", "Check that <b>Share on</b> "
         "shows in the status bar and the phones are on the computer's network (not a "
         "guest Wi-Fi), and allow the app through the firewall. After <i>New code</i>, "
         "phones must scan the QR code again."],
        ["The Files page says downloads are paused", "A recording is running. "
         "Downloads work again when it stops."],
        ["The report shows <i>No signal</i> on a track", "That input never reached "
         "−60 dBFS: check the patch, the cable and the console's direct out for that "
         "channel before the next show."],
        ["The phone's screen turns off on the Clock page", "The browser could not keep "
         "it on (older phones, or low-power mode). Switch off auto-lock while you need "
         "the clock."],
    ]
    s.append(table(rows, [1.9 * inch, W - 1.9 * inch]))
    s.append(p("If something else goes wrong, the log (chapter 17) usually says why. "
               "Please report problems at github.com/CraftedAudio/open-soundcheck."))

    # 20 ---------------------------------------------------------------
    chapter(s, 20, "About", "Reference")
    s.append(picture("about", None, width=3.4 * inch))
    s.append(p(f"<b>Open Soundcheck MT</b> version {VERSION}, by Crafted Audio. "
               "Copyright © Crafted Audio and contributors."))
    s.append(p("Open Soundcheck MT is free software: you can redistribute it and/or "
               "modify it under the terms of the GNU General Public License as published "
               "by the Free Software Foundation, either version 3 of the License, or (at "
               "your option) any later version. It comes with ABSOLUTELY NO WARRANTY. "
               "The source code is at github.com/CraftedAudio/open-soundcheck."))
    s.append(p("The Crafted Audio name and logo are trademarks of Crafted Audio and are "
               "not licensed under the GPL; see TRADEMARKS.md. ASIO is a trademark and "
               "software of Steinberg Media Technologies GmbH. Other names are "
               "trademarks of their owners."))
    s.append(p("This manual is part of Open Soundcheck MT and is licensed under the GPL "
               "as well, except for the Crafted Audio name and logo. It is set in Inter "
               "(SIL Open Font License) and DejaVu Sans Mono.", "small"))
    return s


# ------------------------------------------------------------------- main

def brand_images(tmp: Path):
    """Crops the brand lockups (dark versions) to their content."""
    def crop(src, box, name):
        im = PILImage.open(src).convert("RGBA").crop(box)
        out = tmp / name
        im.save(out)
        return str(out), im.size
    logo, logo_size = crop(REPO / "assets/brand/osmt-logo-dark.png",
                           (190, 220, 1910, 500), "logo.png")
    ca, ca_size = crop(REPO / "assets/brand/crafted-audio/crafted-audio-dark.png",
                       (245, 222, 1515, 498), "ca.png")
    hero = IMG / "hero.png"
    return {
        "logo": logo, "logo_size": logo_size,
        "ca": ca, "ca_size": ca_size,
        "hero": str(hero), "hero_size": PILImage.open(hero).size,
        "icon": str(REPO / "assets/icon-64.png"),
        "mark": str(REPO / "assets/brand/crafted-audio/crafted-audio-mark.png"),
    }


def main(font_dir: Path):
    global ST
    register_fonts(font_dir)
    ST = styles()
    with tempfile.TemporaryDirectory() as tmp:
        doc = ManualDoc(OUT, brand_images(Path(tmp)))
        toc = TableOfContents()
        toc.levelStyles = [ST["toc1"], ST["toc2"]]
        toc.dotsMinLevel = 0
        story = [Spacer(1, 1), NextPageTemplate("content"), PageBreak(),
                 p("CONTENTS", "kicker"), Paragraph("Contents", ST["h1"]), Rule(space=4),
                 toc, PageBreak()]
        story += keep_headings_with_pictures(content())
        doc.multiBuild(story)
    print("wrote", OUT)


if __name__ == "__main__":
    main(Path(sys.argv[1]))
