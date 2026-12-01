# Test fixtures

Shared test data for every crate. Load it with the `reyin-fixtures` dev-dependency
(`reyin_fixtures::raster("checkerboard_384x128")`, `reyin_fixtures::input("gradient_400x300.png")`);
every load is checked against the SHA-256 recorded here, so a changed file fails loudly.

| Folder | Contents |
| --- | --- |
| `rasters/` | 1-bit rasters as PNG (to look at) and packed `.bin` (MSB-first, 1 = black, stride `ceil(width/8)`), indexed in `index.json` |
| `inputs/` | Input documents: PNG (grey, RGBA, palette, grey+alpha, 16-bit, interlaced), JPEG (baseline, progressive, CMYK), PDF (hand-written vector, two-page raster), PWG Raster (black 1-bit 203 dpi, sGray 8-bit 300 dpi) and Apple raster (URF); `manifest.json` lists every file with its hash and the tool versions |
| `inputs/hostile/` | Malformed samples every parser must reject without panicking or allocating from header values: truncated PNG and PWG, a PNG header and an internally consistent PWG header claiming huge dimensions, a fake PDF, an empty file |
| `tools/` | `reyin-test.ppd`, a minimal printer description used only to drive cups-filters |
| `traces/` | Captured device traffic (see below) |
| `golden/` | Per-crate golden outputs live in each crate's own `tests/golden/` |

## Raster fixtures

| Name | Size | Why |
| --- | --- | --- |
| `checkerboard_384x128` | 384×128 | 8×8 squares; byte-boundary and compression tests (58 mm head at 203 dpi) |
| `lines_1px_384x200` | 384×200 | single-dot lines; off-by-one detection |
| `text_384x96` | 384×96 | small bitmap text |
| `full_black_384x64`, `empty_384x64` | 384×64 | extremes (heat limits, blank-row skipping) |
| `label_4x6_300dpi_1200x1800` | 1200×1800 | full shipping label at 300 dpi |
| `ql_696x240` | 696×240 | Brother QL 62 mm width |
| `escpos_576x200` | 576×200 | ESC/POS and CPCL 80 mm (3 in) heads |
| `dymo_672x160` | 672×160 | DYMO LabelWriter head |
| `ql_head_720x160` | 720×160 | Brother QL full head width |
| `pt_tape_128x400` | 128×400 | Brother P-touch 24 mm tape |
| `odd_203x37` | 203×37 | width not a multiple of 8; padding bits must stay white |

## Regenerating

```sh
sudo apt-get install cups-filters     # imagetoraster, rastertopwg (cups-filters 2.x)
python3 -m pip install -r scripts/gen-fixtures.requirements.txt   # pinned Pillow
python3 -I scripts/gen-fixtures.py
```

The generator is deterministic (fixed PDF dates, Pillow's built-in bitmap font): two runs with the same tools give identical bytes. Bytes are only reproducible with the tool versions recorded in `inputs/manifest.json` (Python, Pillow, zlib, libjpeg, cups-filters); other versions may change encoder output, which is why every file is hash-checked.

The PWG and URF samples are produced by an independent encoder (OpenPrinting cups-filters), so our decoders are not tested against our own encoder. The plan named CUPS `ipptransform`; Ubuntu's CUPS 2.4 does not ship it, so the same conversion is done by `imagetoraster` + `rastertopwg` with `tools/reyin-test.ppd`. Versions used are recorded in `inputs/manifest.json`. Review the diff after regenerating: unexpected changes in existing files mean a tool changed.

## Captured device traces

`traces/<vendor>-<model>-<transport>/` holds raw byte captures (USB pcap, BLE HCI snoop logs, TCP streams) used to verify protocols.

**Redaction guide** — before committing a trace:

1. Capture only test labels printed for the capture (synthetic names and addresses, never real orders, passwords or Wi-Fi keys).
2. Remove or overwrite serial numbers, MAC and Bluetooth addresses, Wi-Fi SSIDs, IP addresses and host names (replace with `00:11:22:33:44:55`, `SN-REDACTED`, `192.0.2.10`).
3. Strip capture metadata that names the capturing machine or user.
4. Add a `README.md` in the trace folder: device model and firmware, transport, what was printed, capture tool and version, what was redacted.
5. Never commit vendor manuals or vendor software output that is not your own capture.
