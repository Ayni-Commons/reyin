# TSPL / TSPL2 (TSC Printer Language)

| | |
| --- | --- |
| Implemented in | `reyin-driver-tspl`, `reyin-sim` |
| Reference | TSC "TSPL/TSPL2 Programming Manual" (tscprinters.com). Many compatible printers implement a subset; behaviour differences are profile quirks. |

## Language model

Line-oriented ASCII commands terminated by CR LF; binary payloads follow specific commands (`BITMAP`, `DOWNLOAD`). Settings persist in the printer once sent.

## Commands Reyin emits

| Command | Syntax | Notes |
| --- | --- | --- |
| `SIZE` | `SIZE w mm,h mm` (or inches without unit, or `dot`) | label size |
| `GAP` | `GAP m mm,n mm` | gap height, offset; `GAP 0,0` = continuous |
| `BLINE` | `BLINE m mm,n mm` | black mark height, offset |
| `OFFSET` | `OFFSET m mm` | tear/peel stop offset |
| `SHIFT` | `SHIFT [x,] y` | print position adjustment in dots |
| `SPEED` | `SPEED n` | ips, model-specific allowed values |
| `DENSITY` | `DENSITY n` | 0–15 |
| `DIRECTION` | `DIRECTION n[,m]` | 0/1, mirror; the driver options `direction` and `mirror` set them (default 0,0) |
| `REFERENCE` | `REFERENCE x,y` | origin |
| `SET TEAR` / `SET PEEL` / `SET CUTTER` | `SET TEAR ON`, `SET PEEL ON`, `SET CUTTER BATCH|OFF|n` | label mode |
| `CODEPAGE` | `CODEPAGE {name}` | text codepage (raw passthrough text); **Verify** on TSPL1-only firmware |
| `CLS` | `CLS` | clear image buffer |
| `BITMAP` | `BITMAP x,y,width_bytes,height,mode,data` | mode 0 overwrite, 1 OR, 2 XOR; binary data |
| `PRINT` | `PRINT m[,n]` | m sets, n copies per set |
| `SELFTEST` | | prints config |
| `GAPDETECT`, `BLINEDETECT`, `AUTODETECT` | | calibration |

## Bitmap polarity

Most TSPL firmware prints a dot for **0** bits in `BITMAP` data and leaves **1** bits white. Some compatibles invert this. The driver defaults to `zero-is-black` and profiles override per model. **Verify** on every new profile with the fixture checkerboard.

## Immediate commands and status

| Command | Bytes | Reply |
| --- | --- | --- |
| Status | `ESC ! ?` = `1B 21 3F` | 1 byte bitfield (table in the driver source) |
| Model name | `~!T` | ASCII, CR-terminated |
| Code page | `~!I` | ASCII |
| Odometer | `~!@` | ASCII (where supported) |
| Reset | `ESC ! R` | none |

Immediate commands are processed even while the printer is busy (they bypass the buffer) on most models; **Verify** per model whether polling during printing is safe (profile quirk `status_only_when_idle`).

## Units and formatting

Numbers use `.` as decimal separator regardless of host locale. Millimetre values are emitted with one decimal; the driver rounds dot-derived values to the nearest 0.1 mm and compensates with `SHIFT` when exact dot alignment matters.
