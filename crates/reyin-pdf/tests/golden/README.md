# PDFium exact golden baselines

Each OS/architecture uses its own exact dimensions, black-dot count and SHA-256
index plus packed MSB-first rasters. Missing baselines fail; REYIN_BLESS=1 writes
only the executing target, and all generated output requires review. PDFium's
release alone does not identify identical native rasterization across targets.
Binary URLs and SHA-256 pins: ../../build/pdfium.lock (release chromium/8125).

- macos-aarch64: original reviewed macOS arm64 baselines, still pass locally and
  on macos-latest CI, 2026-11-02.
- linux-x86_64: actual rasters from CI run 41432900692 (ubuntu-latest), 2026-11-02.
  Both raster-only fixtures match macOS exactly. Differences in vector/carrier
  fixtures at 203/300 dpi are confined to their nonembedded Helvetica glyphs;
  borders and barcode-like vector bars match. Inspected bit differences and
  side-by-side previews before accepting. Carrier intentionally tests font
  substitution, so replacing it with embedded fonts would remove that coverage.

Font fallback is environment-dependent. A changed runner font image may require
investigation and intentional re-blessing; do not add tolerance or auto-bless.
On mismatch CI retains packed actuals, PBM previews and an index for inspection.

- hayro-0.9.0-macos-aarch64: hayro baselines blessed locally 2026-11-06.
  Keyed by the pinned hayro version + OS/arch; re-blessed on every hayro bump
  with review. hayro converts RGBA to grey with Rec.601 luma (never compared to
  PDFium), so these are independent of the PDFium baselines above; the hayro
  test runs only with the `hayro` feature and fails closed when the baseline
  directory is missing.

- windows-x86_64: actual rasters from runs 41432900692 and 41433840355,
  windows-latest, 2026-11-02; both runs produced identical bytes for all six
  cases. Raster-only fixtures and the 300dpi vector match macOS exactly.
  Remaining differences are glyph-edge pixels in the 203dpi vector and carrier
  text at both resolutions, without changes to borders/bars.

## Carrier goldens on Linux and Windows (2026-11-17)

The `carrier_4x6_on_letter` PDFium goldens for `linux-x86_64` and `windows-x86_64` were removed: they were rendered from an older fixture text and were stale. `pdfium_goldens_match` fails on those platforms for these two cases until they are re-blessed there (`REYIN_BLESS=1 cargo test -p reyin-pdf --test golden`, then review the rasters), which waits for the CI machines.
