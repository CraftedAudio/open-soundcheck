# Open Soundcheck MT brand assets

| File | Use |
| --- | --- |
| `osmt-logo-dark.svg/.png`, `osmt-logo-light.svg/.png` | Primary logo lockup for dark / light backgrounds |
| `osmt-banner.svg/.png` | README header (1280 x 320) |
| `social-preview.svg/.png` | GitHub social preview (1280 x 640): repo Settings > Social preview |
| `crafted-audio/` | Crafted Audio parent-brand logos. **Not licensed under the GPL**: see [`TRADEMARKS.md`](../../TRADEMARKS.md) |
| `app-icon.svg`, `app-icon-{16..1024}.png`, `app-icon.ico`, `osmt-mark.svg/.png` | Alternative app icon (copper ring, lanes and playhead). **Not used**: the app ships `assets/icon-*` from `assets/make_icon.py` |
| `source/` | Scripts that generate everything (see below) |

The lockups (banner, logos, social preview) show the shipped app icon
(`assets/icon-1024.png`). They are the maintainer's final set and are used
as they are; the README banner is `osmt-banner.png`.

To rebuild them from scratch instead:

1. `python3 build.py` in `source/` (needs `rsvg-convert`, ImageMagick and
   the Inter Display font). It draws the alternative icon into the lockups.
   Line 77 copies the Crafted Audio logos from a path on the machine that
   first made this set; point it at `assets/brand/crafted-audio/`.
2. `python assets/brand/source/use_app_icon.py` from the repo root (needs
   Pillow) puts the shipped icon in its place. Its output matches the
   committed lockups except for slight differences in icon scaling.

Colours (shared with Crafted Audio): background #1B1B1F, tile #2A2A30, copper #A06941,
orange #D98A50, cream #F5EFE6. Light backgrounds: copper #945B32, orange #C8763A, text #1B1B1F.
Type: Inter Display Light + Black. SVG text is converted to outlines, so the SVGs need no fonts.

The Crafted Audio name and logo, wherever they appear (including the social
preview, the banner and the app's About window and top bar), are trademarks
of Crafted Audio. See [`TRADEMARKS.md`](../../TRADEMARKS.md).
