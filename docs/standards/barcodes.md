# Linear and 2D barcodes (other than QR)

| | |
| --- | --- |
| Implemented in | `reyin-render` (encoders via `rxing`, drawing on the dot grid) |
| References | ISO/IEC 15417 (Code 128), GS1 General Specifications (GS1-128, EAN/UPC, ITF-14, GS1 DataMatrix, Application Identifiers), ISO/IEC 15420 (EAN/UPC), ISO/IEC 16388 (Code 39), ISO/IEC 16390 (ITF), ANSI/AIM BC3 (Codabar), ISO/IEC 16022 (Data Matrix), ISO/IEC 15438 (PDF417), ISO/IEC 24778 (Aztec), ISO/IEC 15416 (linear print quality) |

## Symbologies

| Symbology | Data | Quiet zone | Reyin rules |
| --- | --- | --- | --- |
| Code 128 | full ASCII; subsets A/B/C auto-switched for shortest output | 10 X each side | check character always added |
| GS1-128 | GS1 element strings with FNC1 | 10 X | AIs validated (length, check digits); human-readable with parentheses |
| EAN-13 / EAN-8 | 12/7 digits + check | 11 X left, 7 X right (EAN-13) | check digit computed or verified |
| UPC-A / UPC-E | 11 digits + check / compressed | 9 X | |
| Code 39 | `0-9 A-Z - . space $ / + %` | 10 X | optional mod-43 check; wide/narrow ratio 3:1 |
| ITF-14 | 13 digits + check | 10 X | bearer bars optional (frame) |
| Codabar | `0-9 - $ : / . +` with start/stop A–D | 10 X | |
| Data Matrix | ECC 200, square or rectangular; GS1 mode | 1 X | |
| PDF417 | text/byte/numeric compaction; ECC level 2–8 | 2 X | rows/columns auto unless pinned |
| Aztec | compact or full-range; ECC % | none required | |

## Printing rules (thermal)

- **X dimension in whole dots.** At 203 dpi, 1 dot = 0.125 mm. Retail EAN/UPC nominal X is 0.33 mm (magnification 100 %); at 203 dpi the nearest is 3 dots = 0.375 mm (≈ 114 %). The renderer reports the effective magnification.
- **Bar width reduction.** None by default (thermal printers grow dots less than inkjet); profile `bar_width_reduction_dots` can subtract 0–1 dot from bars for printers that bleed.
- **Orientation.** Picket-fence (bars parallel to feed) prints sharpest on thermal heads; ladder orientation may blur at high speed. The editor warns for ladder orientation above 4 ips.
- **Height.** Minimum heights per GS1 for retail symbols; others ≥ 15 % of width or 6.35 mm, whichever is larger (warning only).
- **Human-readable text** uses the bundled OCR-B-style font below the bars.
