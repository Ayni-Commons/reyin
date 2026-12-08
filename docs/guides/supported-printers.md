# Supported printers

Browse the [printer model index](printer-index.md) for named models, generic profiles, evidence and contribution links.

What Reyin can print on, how a printer is recognised, and how far each result has been verified. This page is the compatibility list; `reyin-profiles` is the data it describes and each driver's standards page describes the protocol.

## Status levels

| Status | Meaning |
| --- | --- |
| **Verified** | Printed on real hardware by a person, recorded here with the date. |
| **Claimed** | Listed by a third-party source or inferred from a family; never printed by us. Safe to try, not safe to promise. |
| **Unsupported** | Known not to work, or no driver for its command language. |

Every hardware claim carries a source (see [Sources](#sources)). A claim without one is a bug in this page.

## Verified hardware

| Printer | Language | Link | Profile | Verified |
| --- | --- | --- | --- | --- |
| Generic 203 dpi label printer, brand "Coibeu" (USB `0416:5011`) | TSPL | USB | `generic-tspl-203-usb-0416-5011` | 2026-11-09, maintainer test: a label printed with default options. No per-check detail (orientation, density, gap, status) was recorded.[^usb-test] |

Maintainers have recorded successful Bluetooth printing on the TSPL printer; transport details and chip revision remain unconfirmed.[^bluetooth-status] That observation does not identify another device using the same factory name. The exact case-insensitive `BlueTooth Printer` name now only suggests the paced `generic-tspl-203-usb-0416-5011` profile for explicit setup, alongside generic alternatives including 58 mm/80 mm ESC/POS. It never selects TSPL or authorizes a probe by itself. USB rules and the explicitly selected profile's driver options/BLE pacing remain unchanged. Web Bluetooth still requires a separate BLE/Classic check on the device.

## How a printer is recognised

1. **USB vendor and product id, product and manufacturer strings**, then **Bluetooth name** and advertised services, against the profile catalog (`reyin-profiles`, matching algorithm). A catalog match scoring 60 or more is used as is. A rule that only names an id shared by unrelated printers is *weak* (score 50): it nominates a candidate but never decides. An explicit-choice Bluetooth-name hint scores 20 and cannot authorize probing; it does not strengthen BLE-service evidence.
2. Otherwise only compatible registered drivers with read-only probes are eligible: a recognized IEEE-1284 `CMD` language restricts them; absent that, weak identity rules nominate them, with the shared `0416:5011` family permitting TSPL and ESC/POS. Name hints alone authorize none. If a probe answers, its language selects a generic profile; if none answers, recognized CMD information still permits the generic-language fallback.
3. Without that evidence, the printer requires explicit setup. The guided flow offers ranked suggestions, known-model leads or manual hints (language, width and dpi); no choice takes effect until Apply. Empty probe eligibility opens no transport. See core policy and editor flow.

**The USB id does not identify the command language.** `0416:5011` (Winbond) is shared by many unrelated printers from the same OEM family: 58 mm and 80 mm receipt printers that speak ESC/POS, and a 110 mm label printer that speaks TSPL (see the table below).[^table] The TSPL profile for this id therefore requires a product string containing "label" for a full match (the reference printer reports "POS Label Printer"); the same id with any other product string, or none, is only a weak candidate. For such a device, identification then falls through to the read-only probes and, failing that, to "not recognised": receipt printers are no longer assumed to be TSPL.

## Profile policy and explicit model choices

Brand and model names in this ecosystem are mostly rebadges of the same OEM design, so a profile per name would be hundreds of near-identical files with nothing hardware-verified behind them. Reyin uses three tiers:

| Tier | What it is | When to add one |
| --- | --- | --- |
| **Family profile** | One profile per command language and stock width (for example "Generic TSPL 203 dpi", "Generic ESC/POS 58 mm"). It carries the driver options and ranges. | Always; this is what most printers use. |
| **Model profile** | A profile for one model, with its own id, USB/Bluetooth match rules and any quirks. | The model is **Verified**, or it differs from its family in something the driver needs (paper width, dpi, bitmap polarity, direction, gap, speed, status behaviour). |
| **Alias entry** | A row on this page mapping a brand and model name to a family profile, with its status. No profile file. | A name is reported to work like a family but nobody has printed on it. |

A printer keeps the family name ("Generic TSPL") unless a model profile matched.
Showing a reported model or brand name is a display feature and does not need
another device profile.

The profiles crate now exposes five explicit-choice family rows covering the
53 model names below through `model_picker_rows()`. Each row links to its
existing family profile and carries separate brand hints, claimed specifications
and provenance. These rows are **not model-specific profiles or discovery
matches**: the generated table cannot establish a particular brand/model
combination or device quirk. Applications must show the claim and ask the user
before resolving the chosen profile in their active catalog. The editor's guided picker offers these explicit model choices; a selection stays a draft until the user applies its profile.

## Family `0416:5011` (OEM family list, all Claimed)

All rows share USB `0416:5011`, 203 dpi, direct thermal, monochrome.

| Family | Models listed | Brands listed | Language | Paper | Speed | Links | Bluetooth name and pairing | Reyin profile |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **F1** 58 mm USB receipt | POS-5890K, ZJ-5890K, NT-5890K | Zjiang, Symcode, Netum, Superwin, Rongta | ESC/POS | 57.5 ± 0.5 mm | 90 mm/s | USB | none | `generic-escpos-58mm` (no USB match: id is ambiguous) |
| **F2** 58 mm portable Bluetooth receipt | ZJ-5802, POS-5802DD, POS-5802LD | Zjiang, Xprinter, Cashino, Hoin, Milestone | ESC/POS | 58 mm (roll up to 40 mm) | 70-90 mm/s | USB, Bluetooth (SPP) | "POS-5802", "Printer_58", "Bluetooth Printer"; PIN 0000 or 1234; SPP UUID 0x1101 | `generic-escpos-58mm` (no match rule yet) |
| **F3** 110 mm shipping label | ZJ-9200, POS-9200 | Zjiang, Officom, DKB24 | **TSPL**, also CPCL and ESC/POS | 110 ± 0.5 mm (4.33 in) | 160 mm/s | USB, Bluetooth, Ethernet | "ZJ-9200_BT", "Label Printer"; PIN 0000; SPP UUID 0x1101 | `generic-tspl-203-usb-0416-5011` |
| **F4** 80 mm receipt | POS-80, ZJ-8001, ZJ-8330 | Zjiang, Hoin, Xprinter (XP-80 series), CARAV POS | ESC/POS | 80 mm (3.15 in) | 200-250 mm/s | USB, LAN (RJ45), Bluetooth | "Printer_80", "POS80" | `generic-escpos-80mm` (no match rule yet) |
| **F5** 58 mm USB receipt (Xprinter) | XP-58IIH | Xprinter, DEKETE | ESC/POS | 58 mm | 90 mm/s | USB (native OS driver) | none | `generic-escpos-58mm` |

Notes:

- Only **F3** is a label printer. The verified reference printer is consistent with F3 (a TSPL label printer on this id) but its exact model is not known, so it is recorded as "Coibeu, generic" and not as a model in the table.
- F3 lists several command languages; TSPL is the one Reyin drives. CPCL and ESC/POS on the same printer are not used.
- **Bluetooth names and PINs are conventions listed by the source, not observations.** Generic printers often advertise a bare chip name; treat every name above as a hint for a match rule, to be confirmed on the real device before it goes into a profile.
- Ethernet and LAN family leads require a network address and a compatible profile. The Rust facade, CLI (`reyin add`/`reyin forget` and `setup apply`) and daemon/FFI control surfaces support manual registration; language-binding add/forget wrappers and app entry points remain follow-up work (see [Open work](#open-work)).

## Data quality

The source table is a brand-by-model-by-Bluetooth-name expansion: every listed brand is combined with every listed model, so a row such as "Rongta POS-5890K" shows that the combination was generated, not that the product exists. The same specification values repeat across brands. Family specifications, command languages and Bluetooth conventions are unverified leads from the same generated table. They do not establish any device's protocol or compatibility. Confirm a specific printer from its label/manual and an actual print result.[^table]

## Adding a printer

Use the [printer report template](../../.github/ISSUE_TEMPLATE/printer-model.md)
or contribute to the [model index](printer-index.md#contributing). Manufacturer
documentation can establish a documented entry before anyone prints on it.
Hardware-tested status additionally needs a dated report with exact variant,
connection, settings and observed results. No physical printer is required for a
documentation contribution.

Remove serial numbers, addresses, hostnames and label contents before attaching
logs or screenshots. A new catalog entry does not automatically create a match
rule or change a driver.

## Open work

- **Bluetooth transport acceptance**: service/characteristic details and printer-specific behavior still need validation on real hardware; web Bluetooth keeps its separate BLE/Classic check. The factory name itself is already handled by explicit setup.
- **Network printer entry points**: Rust async/blocking `add_manual` accepts an address and known profile, including TCP. The CLI exposes this as `reyin add`/`reyin forget` and `reyin setup list`/`apply` (with `inspect` reporting the transport address); the daemon and FFI expose the same lifecycle calls. Equivalent language-binding add/forget and app workflows remain follow-up work; see facade.
- Per-model **Verify** items of the TSPL driver (polarity, direction, gap, status) are tracked in `reyin-driver-tspl`.

## Sources

[^usb-test]: Maintainer test, 2026-11-09: a label printed from the Reyin editor over USB on the printer whose ids the editor displayed (`0416:5011`). Chip revision not stated.

[^table]: A compatibility table for the `0416:5011` USB id (92 rows, 2026-11-09), received by the maintainers. It was generated by combining brands with models and carries no vendor documents or part numbers, so it is a lead, not evidence. Chip revision not stated.

[^bluetooth-status]: Maintainer test, 2026-11-10: a print result reported by a maintainer. No independent hardware validation is claimed; this observation does not establish the protocol of other printers using the same name.
