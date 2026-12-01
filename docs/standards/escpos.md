# ESC/POS

| | |
| --- | --- |
| Implemented in | `reyin-driver-escpos`, `reyin-sim` |
| Reference | Epson "ESC/POS Command Reference" (TM series, available from Epson's developer site). Vendor clones implement subsets and extensions. |

## Commands Reyin uses

| Command | Bytes | Purpose |
| --- | --- | --- |
| `ESC @` | `1B 40` | initialize |
| `GS v 0` | `1D 76 30 m xL xH yL yH d…` | print raster bit image; m = 0 normal, 1 double width, 2 double height, 3 quadruple; x = bytes per row; y = rows |
| `GS ( L` / `GS 8 L` | `1D 28 4C pL pH m fn …` | graphics data store/print (function 112 store, 50 print) |
| `ESC J n` | `1B 4A n` | feed n motion units |
| `GS V m [n]` | `1D 56 m [n]` | cut: m = 0/48 full, 1/49 partial, 65/66 feed and cut |
| `GS FF` | `1D 0C` | feed to next label start (label-capable models) |
| `DLE EOT n` | `10 04 n` | real-time status: n = 1 printer, 2 offline cause, 3 error cause, 4 paper roll sensor |
| `GS I n` | `1D 49 n` | printer ID (n = 65 firmware, 66 maker, 67 model; model-dependent) |

## Real-time status bits (Epson baseline)

| Query | Bit | Meaning |
| --- | --- | --- |
| `DLE EOT 1` | 3 | offline |
| `DLE EOT 2` | 2 | cover open |
| `DLE EOT 2` | 5 | stopped by paper end |
| `DLE EOT 3` | 3 | auto-cutter error |
| `DLE EOT 4` | 2–3 | paper near end |
| `DLE EOT 4` | 5–6 | paper end |

Bits 1 and 4 are fixed to 1 and bit 7 to 0 in every status byte; the parser validates this pattern to detect non-ESC/POS replies.

## Vendor variants

### Phomemo (M110, M120, M220, M02, D30, Q30 families)

Observed sequence (community captures; **Verify** every byte with a lab M110 before release):

```text
ESC N 0D {speed}           print speed
ESC N 04 {density}         density
1F 11 {media type}         0x0A = gap labels, 0x0B = continuous, 0x26 = black mark
GS v 0 …                   raster
1F F0 05 00 / 1F F0 03 00  feed to gap / end of job
```

Implemented by `reyin-driver-escpos`: density, media type and the feed/end bytes above; the density value comes from the profile's `DarknessRange`, so the native scale is profile data, not a hardcoded range. The speed command (`ESC N 0D`) is **not emitted** — its value range is unverified; it lands with the lab captures.

Status notifications arrive on the notify characteristic (`1A …` frames with paper/cover/battery state; **Verify**).

### Generic BLE ESC/POS

Most no-brand 58 mm printers accept only `ESC @`, `GS v 0`, `ESC J`, `ESC d`; many ignore `DLE EOT`. Band height ≤ 255 rows and small chunks with pacing are required; profile values cover this.
