# PDF input

| | |
| --- | --- |
| Implemented in | `reyin-pdf` |
| References | ISO 32000-2:2020 (PDF 2.0), ISO 32000-1:2008 (PDF 1.7); [hayro](https://github.com/lauren-labs/hayro) as the default renderer (Rust; some dependencies use `unsafe`), with [PDFium](https://pdfium.googlesource.com/pdfium/) as an opt-in fallback |

## Scope

Reyin renders PDF pages to greyscale at device resolution. It does not edit, sign or create PDFs.

| Feature | Supported |
| --- | --- |
| PDF 1.0–2.0 page content (text, vector, images) | yes |
| Embedded fonts (Type 1, TrueType, CFF, Type 3) | yes |
| Non-embedded fonts | substituted with bundled fonts |
| Encryption (RC4, AES-128, AES-256) | yes, with the user password supplied in the job; a missing or wrong password fails with `E_AUTH` |
| Annotations | rendered when they have appearance streams; the print flag is honoured by the PDFium backend (`FPDF_PRINTING`). The Apple (CoreGraphics) and Android (`PdfRenderer`) system backends do not render annotations |
| AcroForm / XFA forms | flattened appearance only; XFA dynamic forms not supported |
| JavaScript, launch actions, embedded files, external links | ignored |
| Optional content (layers) | rendered with print visibility |
| Page boxes | CropBox defines the page; `/Rotate` applied |

## Page size

PDF units are points (1/72 in). Page size in micrometres = `pt × 25 400 / 72`. "Matches media" = both dimensions within 1 mm, in either orientation; the comparison is against the printable raster (see the `reyin-pdf` source).

## Security

PDF parsing is the largest attack surface in Reyin. Mitigations: PDFium is fuzzed upstream; Reyin enforces page and size limits (500 pages default, 64 megapixels per rendered page at the target DPI); PDF input is off by default in every host and needs an explicit switch (a maintainer decision of 2026-12-10); the default renderer is hayro (Rust, not fully memory-safe: some of its dependencies use `unsafe` and SIMD code); PDFium is used only when an operator enables the opt-in fallback, and `reyind` then renders it in a same-UID child process (crash isolation only, not a sandbox; see the PDF entry of `KNOWN-ISSUES.md`; mechanism in `reyin-pdf::worker`). The PDFium binary is pinned with a checksum in `build/pdfium.lock` and fetched only for builds that enable the feature.
