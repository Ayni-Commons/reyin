# QR Code (ISO/IEC 18004)

| | |
| --- | --- |
| Implemented in | `reyin-qr`, `reyin-render` |
| References | ISO/IEC 18004:2015 "QR Code bar code symbology specification"; ISO/IEC 15415 (2D print quality); AIM ITS/04-023 (ECI) |

## Symbol facts Reyin relies on

| Property | Value |
| --- | --- |
| Versions | 1–40; size = 17 + 4 × version modules per side |
| Quiet zone | 4 modules on every side (required) |
| Error correction | L ≈ 7 %, M ≈ 15 %, Q ≈ 25 %, H ≈ 30 % of codewords recoverable |
| Modes | numeric, alphanumeric (45 chars), byte, Kanji; mixed segments allowed |
| ECI | assignment 26 = UTF-8 |
| Masks | 8 patterns; the encoder picks the lowest penalty |

Anchor capacities (byte mode): version 1-M 14 bytes; 10-M 213 bytes; 40-L 2953; 40-M 2331; 40-Q 1663; 40-H 1273. The full table is computed by the encoder from the standard's codeword tables and tested against the published table.

## Reyin policy

- **Default ECC is M; L is allowed with a warning** (a dense payload at L gets larger modules, which scan better from a 203 dpi printer than a smaller-module M symbol). A request that does not fit at its level falls back to the strongest weaker level that fits, and a render at L or below the requested level carries a `QrLowErrorCorrection` warning; a module below the 0.4 mm floor carries `QrDense` (a safety net: the floor keeps it from occurring, and a 4-dot module at 203 dpi, 0.49 mm, does not warn). **The hard floor is 0.4 mm** (maintainer decision of 2026-11-16, after hardware prints: phones do not read smaller modules): a QR element below 400 µm fails validation, and a payload that cannot be drawn with modules of at least 400 µm in its frame does not fit (error), so the fix is a larger frame, a shorter payload, a lower ECC or a higher-resolution printer. At 203 dpi that means at least 4 dots per module (0.49 mm). Default M; Q suggested for handled labels; H for harsh environments or logo overlays.
- **Module size.** Whole dots per module, `n ≥ ceil(m_min × dpi / 25.4 mm)`, default and minimum `m_min` = 0.4 mm. At 203 dpi a dot is 0.125 mm, so n = 4 gives 0.49 mm modules (n = 3 would be 0.375 mm, below the floor); at 300 dpi n = 5 gives 0.42 mm; at 600 dpi n = 10.
- **Fit rule.** `(17 + 4v + 8) × n ≤ shortest side of the available area`, quiet zone included.
- **Print growth.** Thermal printing spreads dots. Verification decodes the rendered region as is — the production renderer does this for every drawn QR symbol at rasterization time, so the logo, rotation and offsets are exercised. It then stresses an ideal 1-bit module grid with ±1 dot of growth and its inverse morphology: the recovered grid must decode. It does not decode a directly grown image: at 3 dots per module a 1-dot dilation turns the finder's 1:1:3:1:1 run lengths into roughly 5:1:13:1:5, which no ratio-based detector (the ZXing-derived decoder included) accepts. At the enforced minimum of 3 dots per module the closing/opening is the identity on a clean grid, so this stress cannot detect real printer dot gain; it only rejects structure that is already broken. The production renderer's decode of the drawn raster is the check that covers logo, rotation and neighbouring ink.
- **Print quality.** For production use, ISO/IEC 15415 grade C or better is the target; Reyin's verifier approximates decodability, not a formal grade.

## Worked example

25.4 mm square at 203 dpi → 203 dots. n = 4 → `(25 + 4v) × 4 ≤ 203` → `v ≤ 6`. Version 6 at M holds 106 bytes (at L, 134).
