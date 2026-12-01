# Apple Raster (URF)

| | |
| --- | --- |
| Implemented in | `reyin-formats` (decoder), `reyin-ipp` (`urf-supported`, TXT `URF`) |
| References | No public Apple specification; the format is documented by the open-source community (CUPS `libcupsfilters` URF support, `ippsample`, and the `unirast` notes). Treat details here as **Verify** until checked against those implementations and captures from iOS. |

## What it is

The raster format AirPrint clients (iOS, iPadOS, macOS) send when the printer advertises `URF` support. Similar to PWG Raster, with a smaller header.

## Structure

```text
"UNIRAST\0"                8 bytes magic
page count                 4 bytes, big-endian (may be 0 = unknown)
repeat per page:
  bits per pixel           1 byte   (8 = grey, 24 = sRGB, 32 = CMYK/…)
  colour space             1 byte   (0 = sGray? 1 = sRGB … Verify)
  duplex mode              1 byte
  print quality            1 byte
  reserved                 4 bytes? (Verify — community docs give a 32-byte page header; the fields listed here sum to 28 + this gap)
  width                    4 bytes, big-endian, pixels
  height                   4 bytes, big-endian, pixels
  resolution               4 bytes, big-endian, dpi
  reserved                 8 bytes
  compressed page data     same line-repeat + run encoding as PWG Raster (see pwg-raster.md), fill = white
```

## `URF` capability string

Comma-separated tokens advertised in TXT `URF` and in `urf-supported`:

| Token | Meaning | Reyin |
| --- | --- | --- |
| `V1.4` | URF version | yes |
| `W8` | 8-bit grey | yes |
| `SRGB24` | 24-bit sRGB | yes |
| `RS203-300` | supported resolutions | from capabilities |
| `CP1` | copies supported | yes (**Verify**) |
| `IS1` | input slot / media | yes (**Verify**) |
| `MT1-…` | media types | omitted unless verified |
| `DM1` | duplex | no |

## How Reyin implements it

- Decoder mirrors the PWG decoder after the header; sRGB converted to grey (Rec. 601 luma).
- Header-size and field offsets are constants checked against fixtures captured from iOS 17 and macOS 14 printing to `reyind`.
- Fuzz target and size limits as for PWG.
