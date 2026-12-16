# Reyin icons (Peel)

The application icon is **Peel**: one label with one corner folded back in vermilion, no wordmark. These
are finished assets copied one way from the Reyin brand design source (kept outside this repository) with a
[manifest](MANIFEST.md); do not edit them here. The artwork is a brand asset (see Licence below).

**Grounds.** The desktop bundle and window icons always use the light "paper" ground
(`#F6F4ED`), whatever the system theme: `macos/Reyin.icns`, `windows/Reyin.ico` and `windows/msix/`,
`linux/hicolor/`, `linux/window-icon-256.png` and the embedded `window-icon-256.rgba`. The iOS "any" icon, the
Android launcher, adaptive and store icons and the web files that cannot switch by theme are on paper too.
The ink ground (`#20241F`) is used only where a context has a dark variant: `ios/AppIcon-1024-dark.png`,
`ios/AppIcon-1024-tinted.png` (grayscale) and the dark half of `favicon.svg`. The colours in
`site.webmanifest` are unchanged (ink): they colour browser chrome, not the icon.

**Small sizes.** 128 px and larger use the artwork unchanged, except that the Linux and Windows files draw the light tile's edge darker and wider (`#8E9488`, 3.11:1 on white), because those platforms draw no shadow (S8). 64 px and smaller use a larger label and flap
and a one-pixel tile edge; 16 px is fitted to the pixel grid. On macOS the tile sits at 824 of 1024 with a
soft shadow, which keeps the light tile visible on a white Finder window.

| Folder | For |
|---|---|
| `macos/Reyin.icns` | the macOS app bundle |
| `windows/Reyin.ico`, `windows/msix/` | the Windows executable, installer and store tiles |
| `linux/hicolor/`, `linux/window-icon-256.png` | desktop entry and packages |
| `ios/` | the iOS asset catalog (any, dark, tinted) |
| `android/` | launcher, adaptive icon (foreground, monochrome, background) and the store icon |
| `brand/reyin-lockup-{light,dark}.svg` | the marketing lockup (Peel tile and the wordmark `reyin`) for light and dark pages; the public README title |
| `../crates/reyin-editor-ui/public/` | web favicon, apple-touch icon, icons for a future web app manifest and `site.webmanifest` (icons only: no `start_url` or `display`, so not yet an installable PWA; paths assume the site root) |
| `../crates/reyin-editor-ui/assets/window-icon-256.rgba` | the desktop window icon, embedded at build time |

The flap is the brand vermilion `#C23B22` on the paper tile and `#CB3E24` on the ink tile, where the brand
tone would reach only 2.96:1 against the ground; `#CB3E24` reaches 3.19:1, which meets the 3:1 contrast guideline
for graphics. On the paper tile the flap and the ink label meet at 2.96:1 along the two fold edges; the long edge
of the flap meets the paper at 4.84:1.

## What is wired today

- The desktop editor sets its window icon from the embedded RGBA (`app_icon.rs`). On macOS the Dock icon comes from `Reyin.icns` once the app is bundled; a plain `cargo run` keeps the default Dock icon (not verified on a Mac window).
- The macOS release bundle (identifier `net.reyin.macos`, ad-hoc signed, not notarized) is made by `scripts/bundle-macos-release.sh`, which runs `cargo xtask release-check bundle`.
- The web page's `index.html` carries an inline SVG favicon (light or dark tile by browser theme) and links
  to the files in `public/`. Those files are served at the site root only if the web build copies
  `public/` there; the theme colour meta tag is fixed to the dark ink tone; this is not yet checked with `dx build`.

## Not wired yet

- Installer configuration (`dx bundle`) and the Windows manifest.
- iOS and Android app projects (none exist).
- **Licence:** these files are brand assets, not under the code licences: see
  `LICENSES/LicenseRef-Reyin-Brand.txt` and `REUSE.toml`.
