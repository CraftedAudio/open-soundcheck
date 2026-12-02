# Open Soundcheck MT brand assets

Put this folder's contents in `assets/brand/` in the repo.

| File | Use |
| --- | --- |
| `app-icon.svg`, `app-icon-{16..1024}.png` | App icon (macOS bundle, Linux .desktop, egui window icon) |
| `app-icon.ico` | Windows executable icon (16-256 px) |
| `osmt-mark.svg/.png` | Mark without the tile (transparent) |
| `osmt-logo-dark.svg/.png`, `osmt-logo-light.svg/.png` | Primary logo lockup for dark / light backgrounds |
| `osmt-banner.svg/.png` | README header (1280 x 320) |
| `social-preview.svg/.png` | GitHub social preview (1280 x 640): repo Settings > Social preview |
| `crafted-audio/` | Crafted Audio parent-brand logos, copied unchanged from VST_Craft_Installer |
| `source/` | Scripts that generate everything (`python3 build.py`, needs `rsvg-convert`, ImageMagick and the Inter Display font) |

Colours (shared with Crafted Audio): background #1B1B1F, tile #2A2A30, copper #A06941,
orange #D98A50, cream #F5EFE6. Light backgrounds: copper #945B32, orange #C8763A, text #1B1B1F.
Type: Inter Display Light + Black. SVG text is converted to outlines, so the SVGs need no fonts.

README header snippet:

```html
<p align="center">
  <img alt="Open Soundcheck MT" src="assets/brand/osmt-banner.png" width="640">
</p>
```
