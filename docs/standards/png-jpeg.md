# PNG and JPEG input

| | |
| --- | --- |
| Implemented in | `reyin-formats`; also used by `reyin-render` for image elements and previews |
| References | PNG: [W3C PNG Specification (Third Edition)](https://www.w3.org/TR/png-3/) / ISO/IEC 15948; JPEG: ISO/IEC 10918-1 (ITU-T T.81), JFIF (ITU-T T.871), EXIF orientation tag (CIPA DC-008) |

## PNG

- All colour types (grey, grey+alpha, RGB, RGBA, palette), bit depths 1–16.
- Alpha composited over white (labels are white).
- `pHYs` chunk gives pixel density; if the unit is metres, `dpi = round(ppm × 0.0254)`; without `pHYs`, assume the job's target DPI for `Scaling::None`.
- `gAMA`/`iCCP` ignored (greyscale thresholding makes colour management irrelevant); sRGB → luma with Rec. 601 weights.
- Interlaced (Adam7) images are decoded fully within `Limits`.
- Output (previews): 1-bit or 8-bit grey PNG with `pHYs` set to the device DPI.

## JPEG

- Baseline and progressive; 8-bit; greyscale, YCbCr, CMYK/YCCK (Adobe APP14 transform).
- EXIF orientation (tag 0x0112) applied before fitting.
- JFIF density used like PNG `pHYs`.
- Arithmetic coding and 12-bit JPEG are rejected (`EUnsupportedFormat`).

## Limits (defaults)

| Limit | Value |
| --- | --- |
| Max pixels | 100 megapixels |
| Max dimension | 65 535 px |
| Max decoded bytes in memory | 64 MiB (streaming keeps actual use far lower) |
