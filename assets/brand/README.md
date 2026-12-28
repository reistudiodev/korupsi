# Korupsi brand

**The mark — "Shifted Line":** a block of code with one line pushed out of
place. It is the "corruption" in the name, and the shape of a plug-in
connector: the editor is built from plugins.

## Colours

The app and its icon use a **neon gradient on near-black**.

| Role | HEX | Use |
|---|---|---|
| Neon start | `#A855F7` | Gradient, top left |
| Neon end | `#EC4899` | Gradient, bottom right |
| Night | `#0F0E17` | App icon tile, app canvas |
| Night edge | `#272536` | Hairline around the dark tile, app borders |
| White | `#FFFFFF` | The shifted line on the icon |
| Violet text | `#C084FC` | Accent for text and lines on dark (7.2:1) |
| Violet fill | `#9333EA` | Filled controls: white labels stay readable (5.4:1) |

The app's palettes are in `apps/macos/Sources/KorupsiMac/Theme.swift`; the
in-app logo is `BrandMark.swift`.

All brand files now use the neon colors consistently.

## Files

| File | Use |
|---|---|
| `korupsi-symbol.svg` | Master, two colours, for light backgrounds |
| `korupsi-symbol-reversed.svg` | On dark backgrounds |
| `korupsi-symbol-black.svg` | One colour (print, embossing, stamps) |
| `korupsi-wordmark.svg` | The name alone (constructed letterforms, no font needed) |
| `korupsi-lockup-horizontal.svg` / `-reversed.svg` | Symbol + name side by side: headers, README, website |
| `korupsi-lockup-stacked.svg` / `-reversed.svg` | Symbol above name: square spaces, splash, social avatars with room |
| `app-icon.svg`, `app-icon-1024.png` | macOS app icon: neon block on the dark tile (primary) |
| `app-icon-dark.svg`, `app-icon-dark-1024.png` | App icon, neon tile with a dark block (dev build) |
| `Korupsi.icns` | App icon for `Korupsi.app` (16–1024 px); `scripts/bundle-app.sh` copies it in |
| `KorupsiDev.icns` | The neon-tile icon for `KorupsiDev.app`, so the two apps differ in the Dock |
| `exports/` | Favicons, web icons (`favicon.ico`, PNG sizes, `site.webmanifest`, `head-snippet.html`), black, white and mono SVGs |

## Rules

- **Clear space:** at least the height of the shifted line on every side.
- **Minimum size:** 16 px on screen (the favicon); 6 mm in print.
- **Backgrounds:** two colours on white/Paper; reversed on Ink or darker;
  one colour (black or white) on photos and busy backgrounds.
- **Don't** recolour the parts, swap the colours, add shadows or any
  gradient other than the neon, rotate or mirror the mark (the line always shifts to the right), move the
  line back into the block, or outline it.

## Wordmark

Lowercase geometric letters drawn as paths: stroke 20 on a 100-unit
x-height (the same weight as the shifted line), square tittle on the i.
In the horizontal lockup the x-height is half the symbol's height and sits
on its centre line, 40 units after the tab. The k–o pair is kerned 10 units
tighter. Never retype the name in a font next to the symbol: use the files.

## Geometry

The symbol: 256-unit grid, block 168 × 176 with 32-unit corner radius; the
line is 32 units tall, centred, shifted right by 32.
