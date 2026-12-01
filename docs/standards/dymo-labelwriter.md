# DYMO LabelWriter protocols

| | |
| --- | --- |
| Implemented in | `reyin-driver-dymo`, `reyin-sim` (`dymo-lw4`) |
| References | DYMO "LabelWriter 450 Series Printers Technical Reference Manual"; DYMO "LabelWriter 550 Series Technical Reference" (from DYMO's developer program). |

## LabelWriter 4xx

| Command | Bytes | Purpose |
| --- | --- | --- |
| Reset | `1B 40` (ESC @) | reset |
| Dot tab | `1B 42 n` (ESC B) | skip n bytes at the start of each line |
| Bytes per line | `1B 44 n` (ESC D) | line width in bytes (max 84 for 672-dot heads at 300 dpi; 4XL: 156) |
| Label length | `1B 4C nH nL` (ESC L) | max lines before top-of-form; continuous: large value |
| Form feed | `1B 45` (ESC E) | advance to next label's top-of-form |
| Short form feed | `1B 47` (ESC G) | advance to print position of next label |
| Text mode | `1B 68` (ESC h) | 300×300 dpi |
| Graphics mode | `1B 69` (ESC i) | 300×600 dpi |
| Density | `1B 63` light, `1B 64` medium, `1B 65` normal, `1B 67` dark | |
| Status | `1B 41` (ESC A) | 1-byte status |
| Roll select (Twin Turbo) | `1B 71 n` (ESC q) | n = `0x30` auto? / `0x31` left / `0x32` right (**Verify**) |
| Raster line | `16 data…` (SYN) | uncompressed line of `bytes per line` bytes |
| Compressed line | `17 data…` (ETB) | run-length: each byte = colour bit (bit 7) + run length (bits 0–6) + 1 (**Verify**) |

Status byte (**Verify** bit numbering): bit 0 busy (or ready), bit 5 paper out, bit 6 top-of-form, bit 7 error.

## LabelWriter 5xx

A new command set with job start/end, per-label headers (width, height, density, resolution), and status replies that include label counts read from the NFC tag of genuine DYMO rolls. The printer refuses to print on rolls without a valid tag; Reyin surfaces this as `media-not-authorized` and never attempts to bypass it.

Every command and reply layout for 5xx must be implemented from the LW 550 technical reference and checked on a lab LW 550 before release. Until then, this section is intentionally not more specific.
