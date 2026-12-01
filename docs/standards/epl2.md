# EPL2 (Eltron Programming Language)

| | |
| --- | --- |
| Implemented in | `reyin-driver-epl`, `reyin-sim` |
| Reference | Zebra "ELTRON Programming Language (EPL2) Programming Guide", part 14245L-003 Rev. A (2013), [zebra.com](https://www.zebra.com/content/dam/support-dam/en/documentation/unrestricted/guide/software/epl2-pm-en.pdf). Page numbers below refer to it. |

Commands end with LF (`0A`); CR is ignored and cannot replace LF (p. 23). All command and alpha parameters are case-sensitive (p. 22).

## Commands Reyin uses

| Command | Syntax | Purpose | Reference |
| --- | --- | --- | --- |
| `N` | `N` | clear image buffer | p. 122 |
| `q` | `qp1` | label width in dots; centers the image buffer as (print head width − label width) / 2 | p. 137 |
| `Q` | `Qp1,p2[±p3]` | form length (dots, 0–65535), gap (dots; 16–240 at 203 dpi, 18–240 at 300 dpi) or `B{n}` black line; `Q{len},0` continuous; p3 offset is required in black-line mode and positive-only otherwise | p. 139–141 |
| `S` | `Sp1` | speed select, model-table code: 2824 → 1 = 1.5, 2 = 2.0, 3 = 2.5 ips; 2844 → 2 = 2.0, 3 = 3.0, 4 = 4.0 ips; GK420/GX420/GX430 → 2 = 2.0 … 5 = 5.0 ips | p. 144 |
| `D` | `Dp1` | density 0–15 (0 lightest, 15 darkest; 2844 default 10) | p. 88 |
| `Z` | `ZT` / `ZB` | print orientation top / bottom | p. 170 |
| `O` | `O[C[p1],D,P,L,S,F]` | hardware options: `C[n]` cutter (n labels per cut, 1–255, or `b` batch), `D` direct thermal, `P` label-taken (peel) sensor, `L` feed button, `S` reverse gap sensor, `F` feed-button mode. **Each `O` command replaces the whole option set** — a bare `O` disables all options | p. 132 |
| `GW` | `GWp1,p2,p3,p4,DATA` | direct graphic write: x (dots), y (dots), width in bytes, length in lines; DATA is exactly p3 × p4 raw bytes immediately after the fourth comma | p. 110 |
| `P` | `Pp1[,p2]` | print p1 label sets (1–65535), p2 copies of each label; `P` does not clear the image buffer (only `N` does), so repeated `P` reprints the current page | p. 135, p. 122 |
| `UQ` | `UQ` | configuration inquiry: the printer sends its configuration printout line by line in ASCII; the content and line count vary per printer and options (same printout as the final phase of AutoSense, the dump-mode printout, or the `U` printout) | p. 158 |
| `U` | `U` | print the configuration label | p. 148 |
| `xa` | `xa` | AutoSense: detect label and gap length and set sensor levels; does not enter dump mode or print the configuration label | p. 167 |
| `OEPL1` | `OEPL1` | switch to EPL1 line mode; `ESC EPL2` CR/LF returns to page mode | p. 134 |

## Graphic data polarity

In EPL2 `GW` data a **0 bit prints a dot** on this printer family (zero-is-black); the driver inverts `RasterBand` bytes accordingly (option `bitmap_polarity`, default `zero-is-black`). Confirmed against the `reyin-sim` EPL emulation (which inverts every `GW` payload byte before drawing) and against the reference EPL2 implementation in [lprint](https://github.com/michaelrsweet/lprint) (Apache-2.0), which renders white as `0xFF` and is used with real LP 2844 hardware. A printer-capture double-check remains a hardware task.

## Status

There is no universal EPL2 status query. Serial `US` error reporting (NACK + error number, ACK per printed label, `-07`/`Pnnn` on paper or ribbon out) exists but needs a bidirectional link (p. 159); it is not implemented in the driver. Recovery relies on transport errors and USB port status.
