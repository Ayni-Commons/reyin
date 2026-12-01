# ZPL II (Zebra Programming Language)

| | |
| --- | --- |
| Implemented in | `reyin-driver-zpl`, `reyin-sim` (emulator), ZPL preview interpreter (import, see [reyin-file-formats.md](reyin-file-formats.md)) |
| Reference | Zebra "ZPL II Programming Guide" (current edition from zebra.com). Vendor manual; do not commit copies to the repository. |

## Language model

- Format commands start with `^`, control commands with `~` (both can be changed with `^CC`/`~CT`; Reyin assumes the default prefixes and never changes them).
- A label format is `^XA` … `^XZ`. Control commands (`~…`) act immediately, outside formats.
- Commands are two letters plus comma-separated parameters; whitespace outside fields is ignored.

## Commands Reyin emits

| Command | Purpose | Notes |
| --- | --- | --- |
| `^XA` / `^XZ` | start / end format | one per page |
| `^PW n` | print width, dots | ≤ head width |
| `^LL n` | label length, dots | continuous: page length |
| `^LH x,y` | label home | `0,0` |
| `^LT n` | label top | −120…120 dots (firmware dependent; **Verify** range per model) |
| `^LS n` | label shift | −9999…9999 |
| `^MN a` | media tracking | `N` continuous, `Y` web (gap), `M` mark, `A` auto (not used) |
| `^MT a` | media type | `T` thermal transfer, `D` direct thermal |
| `^MM a,b` | print mode | `T` tear-off, `P` peel-off, `R` rewind, `A` applicator, `C` cutter, `D` delayed cutter, `K` kiosk; `b` = prepeel `Y/N` |
| `^PR p,s,b` | print, slew, backfeed speed | ips; model limits from profile |
| `^MD n` | darkness adjustment relative to `~SD` | −30…30 |
| `~SD nn` | set darkness | `00`–`30` |
| `~TA nnn` | tear-off adjust | −120…120 dots, three digits with sign |
| `^PO a` | print orientation | `N` |
| `^FO x,y` | field origin | per band |
| `^GFa,b,c,d,data` | graphic field | `a` = `A` (ASCII hex / compressed) or `B` (binary); `b` = total bytes; `c` = total bytes (graphic field count); `d` = bytes per row |
| `^FS` | field separator | |
| `^PQ q,p,r,o` | quantity | q copies, p pause count 0, r replicates 1, o override pause `Y` |
| `^JUS` | save settings | inside a format |
| `~JC` | media calibration | |
| `~JA` | cancel all | |
| `~HS` | host status | three-line reply |
| `~HI` | host identification | one-line reply |
| `~HQES` | host query error status | newer firmware |

## Graphic data encodings

- **Hex:** two hex digits per byte, 1 bits print black.
- **ACS (Alternative Compression Scheme):** repeat counts `G`=1 … `Y`=19, `g`=20, `h`=40 … `z`=400 (sums for other counts) before a hex digit; `,` fills the rest of the row with `0`; `!` fills with `1`; `:` repeats the previous row. This applies to `~DG`/`~DB` stored graphics, **not** to `^GF` fields.
- **Z64:** the field kind is `A` (there is no `Z64` field kind); the data is `:Z64:` + base64(zlib-deflate(binary data)) + `:` + CRC as 4 hex digits. The CRC is CRC-16-CCITT computed over the base64 text (**Verify** the exact CRC variant — initial value and reflection — against the guide and a printer before release). The simulator also decodes a `:B64:` data prefix inside an `A` field for fixtures; the driver does not emit it.

## `~HS` reply

Three strings, each `STX … ETX CR LF`, comma-separated fields:

| String | Field (1-based) | Meaning |
| --- | --- | --- |
| 1 | 1 | communication settings |
| 1 | 2 | paper out flag (1 = out) |
| 1 | 3 | pause flag |
| 1 | 4 | label length (dots) |
| 1 | 5 | number of formats in receive buffer |
| 1 | 6 | buffer full flag |
| 1 | … | diagnostic, partial format, unused, corrupt RAM, under/over temperature |
| 2 | 1 | function settings |
| 2 | 3 | head up flag |
| 2 | 4 | ribbon out flag |
| 2 | 5 | thermal transfer mode flag |
| 2 | 6 | print mode |
| 2 | 7 | print width mode |
| 2 | 8 | label waiting flag (peel-off) |
| 2 | 9 | labels remaining in batch |
| 2 | 10 | format while printing flag |
| 2 | 11 | number of graphic images stored |
| 3 | 1 | password; 2 = static RAM installed |

**Verify** the field order against the current guide and captures from the lab printers; the parser is table-driven so corrections are data changes.

## `~HI` reply

`STX model,version,dots/mm,memory,options ETX` — dots/mm 6 = 152 dpi, 8 = 203 dpi, 12 = 300 dpi, 24 = 600 dpi.

## Raw passthrough rules

Raw ZPL, a raw job or a `RawPassthrough` body, is parsed against an allow-list of print-content commands and refused whole when anything is not on it (DRV-10): no `~` command anywhere, no `^PQ`, no stored-format or graphic commands (`^DF ^XF ^IS ^ID` and the like), no media, darkness or configuration commands (`^MD ^MN ^MT ^MM ^JU ^JZ` and the like), no network commands, no prefix changes (`^CC ^CT`), and no incomplete command. A raw job must be `^XA`..`^XZ` formats; an element body may not contain `^XA`, `^XZ` or page geometry. The driver rejects violations with `E_UNSUPPORTED_OPTION` (kind and byte offset). The list is in the `reyin-driver-zpl` source.

## Recovery feed

`~PH` feeds one blank label after the current format finishes or while paused.
The engine clears an interrupted queue with `~JA` before feeding and does not
count this blank advance as job progress. Source: Zebra ZPL II Programming Guide,
“^PH ~PH – Slew to Home Position”, p. 316,
https://www.zebra.com/content/dam/support-dam/en/documentation/unrestricted/guide/software/zpl-zbi2-pg-en.pdf.
Applies to ZPL II; hardware behavior on ZD421 remains unverified (no chip-revision
claim). The simulator records the blank advance as a separate timeline event.
