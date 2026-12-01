# Brother raster command set (QL and P-touch)

| | |
| --- | --- |
| Implemented in | `reyin-driver-brother-ql`, `reyin-driver-brother-pt`, `reyin-sim` |
| References | Brother "Software Developer's Manual — Raster Command Reference" for QL-800/810W/820NWB, QL-1100/1110NWB, PT-P700/P750W, PT-P710BT/P910BT (from Brother's developer site). |

## Command summary

| Command | Bytes | Purpose |
| --- | --- | --- |
| Invalidate | `00` × 200 (QL-5xx/7xx/8xx), × 400 (some models) | flush any partial command |
| Initialize | `1B 40` | reset mode settings |
| Status request | `1B 69 53` | 32-byte reply |
| Switch dynamic command mode | `1B 69 61 01` | raster mode |
| Print information | `1B 69 7A {n1…n10}` | n1 valid flags (the driver emits `0x07`: media type, width and length valid — **Verify**); n2 media type; n3 width mm; n4 length mm; n5–n8 raster lines (LE); n9 page (0 = first); n10 = 0 |
| Various mode | `1B 69 4D {n}` | bit 6 auto cut |
| Cut every | `1B 69 41 {n}` | cut each n labels |
| Expanded mode | `1B 69 4B {n}` | bit 3 cut at end; bit 6 high resolution (600 dpi); bit 0 two-colour (QL-8xx) |
| Margin | `1B 69 64 {nL nH}` | feed amount in dots; the driver emits 35 dots (≈3 mm at 300 dpi) for die-cut and a configurable feed margin (`feed_margin_dots`, default 35) for continuous — **Verify** |
| Compression | `4D 02` | TIFF PackBits on; `4D 00` off |
| Raster line | `67 00 {n} {data}` (QL) · `47 {nL} {nH} {data}` (P-touch, **Verify**) | n bytes follow |
| Zero raster line | `5A` | blank line |
| Print | `0C` | print (not last page) |
| Print with feed | `1A` | print last page and feed |

### Media type values (`ESC i z` n2)

`0x0A` continuous length tape, `0x0B` die-cut labels (QL). The driver sends length `0x00` for continuous tape (no fixed label length — **Verify**); P-touch: `0x00` none, `0x01` laminated, `0x03` non-laminated, `0x11` heat-shrink tube (**Verify** list per model).

## Status reply (32 bytes)

| Offset | Meaning |
| --- | --- |
| 0 | print head mark `0x80` |
| 1 | size `0x20` |
| 2 | Brother code `0x42` |
| 3 | series code |
| 4 | model code |
| 5 | `0x30` |
| 6 | `0x30` (or battery level on P-touch) |
| 7 | `0x00` |
| 8 | error information 1 |
| 9 | error information 2 |
| 10 | media width (mm) |
| 11 | media type |
| 12–14 | reserved / number of colours / fonts |
| 15 | mode |
| 16 | reserved |
| 17 | media length (mm) |
| 18 | status type: 0 reply, 1 printing completed, 2 error, 5 notification, 6 phase change |
| 19 | phase type: 0 receiving, 1 printing |
| 20–21 | phase number |
| 22 | notification number (cover open/closed etc.) |
| 23–31 | reserved / tape and text colours (P-touch) |

Error bits: see the driver source; **Verify** per model family. The driver maps them as listed there (error 1 bits 0/1/2/4/7, error 2 bits 0/4/6) and lists the bit table as a blocking hardware check; unknown bits never change the reported state, status type `0x02` forces `Stopped`.

## Printable area (QL, 300 dpi, 720-dot head)

The raster line is 90 bytes (720 dots). Each media width uses a sub-range of the head; the driver needs `left_margin_dots` and `printable_dots` per media. Values come from the reference's media table (e.g. 62 mm continuous: 696 printable dots; 29 mm: 306 dots; 12 mm: 106 dots) and are kept as data in `crates/reyin-profiles/profiles/brother-media.toml`. **Verify** every row against the reference. The driver centres the printable area (`left_margin = (head − printable) / 2`) and derives widths missing from the table as `round(width_mm × 300 / 25.4) − 36` dots (the three catalog rows satisfy this); both are blocking hardware checks.

## Line order and mirroring

Lines are sent in feed order. Within a line, the head's dot 0 is at the far edge relative to the label's reading left; the driver mirrors bits horizontally and places the label within `[left_margin, left_margin + printable)`.

## PackBits

Standard TIFF PackBits: header byte `n` in `0..=127` → copy next `n + 1` bytes literally; `n` in `-127..=-1` (as `i8`) → repeat next byte `1 − n` times; `-128` no-op. Each line is compressed independently; `g 00 {len}` carries the compressed length. The driver sends the `Z` shortcut for all-white lines and sends a line that does not shrink as PackBits literal runs (at most 128 bytes each, header `n − 1`; one run of 91 bytes for a 90-byte head), so in `M 02` mode every nonblank `g` row carries valid PackBits (literal form if the row does not shrink) that decodes to exactly one head line and no value byte is ever read as a run header. The plain `g 00 {head_bytes}` form is used only when compression is disabled, in which case this encoder omits `M 02`; this page makes no claim about the printer's reset default.

## P-touch printable-area table (128-pin, 180 dpi, TZe tape)

Source: Brother raster command reference for PT-H500/P700/E500 (vendor manual,
section 2.3.3/2.3.4). PT-P700/P710BT/E550W share the 128-pin 180 dpi command set.

| Tape | Printable width | Printable dots | Offset on tape (dots) |
| --- | --- | --- | --- |
| 3.5 mm | 3.40 mm | 24 | 0 |
| 6 mm | 5.90 mm | 42 / 32 on the 128-pin head | 5 |
| 9 mm | 9.00 mm | 64 / 50 | 7 |
| 12 mm | 11.90 mm | 84 / 70 | 7 |
| 18 mm | 18.10 mm | 128 / 112 | 8 |
| 24 mm | 24.00 mm | 170 / 128 | 21 |

The second number in the printable column is the portion of the row that fits
the 128-dot head; the 24 mm tape is wider than the head and is centred, so its
printable area starts at head dot 0.
