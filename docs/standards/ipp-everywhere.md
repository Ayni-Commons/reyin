# IPP Everywhere (PWG 5100.14) and driverless client compatibility

| | |
| --- | --- |
| Implemented in | `reyin-ipp` |
| References | PWG 5100.14 IPP Everywhere v1.1; IPP Label Printing Extensions v1.0 (reg-ipplabel10-20200213) for label attributes; PWG 5101.1 Media Standardized Names; PWG 5100.7 Job Extensions; PWG 5100.17 IPP Everywhere Self-Certification; [PWG IPP pages](https://www.pwg.org/ipp/); [IANA IPP registry](https://www.iana.org/assignments/ipp-registrations/) |
| Claim | "Compatible with driverless printing" — **no** certification, no logo, no use of "IPP Everywhere printer" or "certified" |

## What it requires (summary)

1. IPP/2.0 with the operations listed in [ipp-core.md](ipp-core.md).
2. DNS-SD advertisement (`_ipp._tcp`, `_ipps._tcp`, subtype `_print`) with the standard TXT keys ([dns-sd-mdns.md](dns-sd-mdns.md)).
3. Document formats: `image/pwg-raster` and `image/jpeg` required; `application/pdf` recommended.
4. A defined set of printer description attributes so clients can build a print dialog with no driver.
5. Media described with PWG self-describing names and `media-col`.

## Label-printer specifics

| Topic | Reyin choice |
| --- | --- |
| Media names | PWG 5101.1 self-describing names, e.g. `oe_4x6-label_4x6in`, `om_62x100mm_62x100mm`, `custom_29x90mm_29x90mm`; continuous rolls as `roll_` names plus `media-size-supported` ranges (`x-dimension` fixed, `y-dimension` range) |
| Margins | `media-{top,bottom,left,right}-margin-supported = 0` (borderless) |
| `media-col-ready` | One entry per loaded roll, from the media assignment and printer-reported media |
| `media-source` | `main`, `main-roll`, `alternate-roll` for two-roll printers |
| `media-type` | `labels`, `labels-continuous`, `continuous`, `receipt` (PWG/IANA keywords; **Verify** each against the registry) |
| `media-tracking` | `web` (gap), `mark`, `continuous` |
| Darkness | `print-darkness` (−100…100 relative) and `printer-darkness-configured` (0…100) per IPPLABEL v1.0 (reg-ipplabel10-20200213) |
| Speed | `print-speed` in hundredths of millimetres per second |
| Label mode | `label-mode-supported` / `-configured` and `label-tear-offset-supported` / `-configured` (keywords: `applicator`, `cutter`, `cutter-delayed`, `kiosk`, `peel-off`, `peel-off-prepeel`, `rewind`, `rfid`, `tear-off`); **Verify** the exact registration status in the IANA registry |
| `printer-kind` | `label` (and `receipt` for receipt printers) — **Verify** keyword spelling against the IANA registry |
| Colour | `print-color-mode-supported = monochrome, bi-level, auto-monochrome`; PWG `black_1`, `sgray_8` raster types |

## Client compatibility notes

| Client | Behaviour to accommodate |
| --- | --- |
| iOS / iPadOS / macOS (AirPrint) | Requires `_universal._sub._ipp._tcp` / `_ipps._tcp`, `URF` TXT key and `urf-supported`; sends `image/urf` (or PDF); shows media from `media-col-ready` first. Small label sizes appear only if listed in `media-col-ready`/`media-col-database`. |
| Android (Default Print Service, Android 8+) | Uses `_ipp._tcp`; sends PWG raster; reads `media-col-database`; may ignore custom sizes not in the database. |
| ChromeOS | IPP Everywhere native; PWG raster or PDF. |
| Windows 10 21H2+ / 11 | IPP class driver; discovers via mDNS; prefers PDF when offered, else PWG raster; reads `media-col-database`. Verify the media list survives the Windows print dialog. |
| Linux (CUPS 2.2+, cups-browsed, CUPS 3 local server) | Creates queues automatically from DNS-SD; PWG raster or PDF. |

## Self-test with PWG tools

Reyin runs a hand-written local ipptool subset (Get-Printer-Attributes, Validate-Job, Print-Job, Get-Jobs, Create-Job plus Send-Document with last-document, Close-Job) as an opt-in gate. The PWG IPP Everywhere self-certification files and document tests are not vendored yet; full conformance is deferred.

## Attribute derivation

`reyin-ipp` builds printer attributes from `Capabilities`, the media assignments and `PrinterStatus`; the mapping table is in the crate source. `printer-state-reasons` are derived from `StateReason` with the RFC 8011 severity suffixes (`-error`, `-warning`, `-report`). Not every reason has a registered keyword, so the mapping is explicit:

| `StateReason` | `printer-state-reasons` keyword | `printer-state-message` |
| --- | --- | --- |
| `MediaEmpty` | `media-empty-error` | "Out of labels" |
| `MediaNeeded` | `media-needed-error` | "Load labels" |
| `MediaJam` | `media-jam-error` | "Label jam" |
| `MediaLow` | `media-low-warning` | "Labels running low" |
| `CoverOpen` | `cover-open-error` | "Print head open" |
| `MarkerSupplyEmpty` | `marker-supply-empty-error` | "Ribbon out" |
| `MarkerSupplyLow` | `marker-supply-low-warning` | "Ribbon low" |
| `Paused` | `paused` | "Paused at the printer" |
| `Offline` | `offline-report` | "Printer disconnected" |
| `HeadTooHot` | `other-warning` | "Print head cooling" |
| `CutterError` | `other-error` | "Cutter problem" |
| `MediaNotAuthorized` | `other-error` | "Labels not accepted by this printer" |
| `Other(text)` | `other-report` | the text |

Registered keywords marked here are standard RFC 8011 severity keywords; the darkness attributes are registered by IPPLABEL v1.0 (reg-ipplabel10-20200213). Verify media-low and offline against the IANA registry while implementing.
