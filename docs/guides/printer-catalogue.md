# Printer catalogue editing guide

The printer catalogue is user-editable. It has two layers:

1. **Device profiles** — crates/reyin-profiles/profiles/devices/**/*.toml.
   These are the runtime profiles (driver, media limits, match rules) that drive
   printing. A profile change is a runtime/behaviour change and needs review.

2. **Identification leads** — crates/reyin-profiles/profiles/identification-leads.toml.
   These are editable suggestions shown when Reyin cannot find an exact match.
   They are never automatic matches and never a hardware guarantee.

This guide covers layer 2.

## Add or edit a lead

A lead is one [[leads]] block:

    [[leads]]
    id = "example-brand-model"          # stable kebab-case id
    vendor = "Example Brand"             # claimed brand
    models = ["Model-A", "Model-B"]      # claimed model names
    profile_hint = "generic-tspl-203"    # suggested profile id, or "" if none
    confidence = "marketplace"           # see tiers below
    usb = [{ vid = 0x1234, pid = 0x5678, weak = true }]   # optional
    ieee1284 = [{ mfg = "Example Brand", mdl = "^Model" }] # optional
    bt_names = ["(?i)^Example"]          # optional Bluetooth-name regexes
    ble_services = ["0000ff00-0000-1000-8000-00805f9b34fb"] # optional
    sources = ["https://example.com/spec"]  # HTTPS, one per line
    claimed_specs = "4x6 label printer; USB."  # claimed category/functionality
    disclaimer = "Marketplace listing; confirm on the printer label." # required

### Fields

| Field | Required | Notes |
|---|---|---|
| id | yes | Lowercase letters, digits and hyphens; unique. |
| vendor | yes | Claimed brand, separate from any verified identity. |
| models | yes | Claimed model names, non-empty. |
| profile_hint | yes | Existing profile id, or "" for informational leads. |
| confidence | yes | One of the tiers below. |
| usb | optional | VID/PID plus optional product/manufacturer regexes. Use weak = true when the ID is shared. |
| ieee1284 | optional | MFG exact + MDL regex. |
| bt_names | optional | Bluetooth-name regexes; hints only. |
| ble_services | optional | Advertised service UUIDs; hints only. |
| sources | yes | HTTPS URLs; non-empty. |
| claimed_specs | yes | What the sources claim, for the confidence note. |
| disclaimer | yes | Shown to the user with the suggestion. |

## Confidence tiers

Higher tiers contribute a higher suggestion score, but every tier stays below
60/100, so a lead is never auto-selected and the user always sees the
disclaimer.

| Tier | Suggested score | Meaning |
|---|---|---|
| manufacturer-documented | 55 | A manufacturer page documents the model and identifiers. |
| documented-usb-id | 55 | A USB ID database or vendor document names the VID:PID. |
| source-excerpt-only | 45 | Only a primary-source excerpt supports it. |
| community-observation | 35 | A community observation supports it. |
| marketplace | 25 | A marketplace listing supports it. |
| claimed | 20 | An unverified family lead. |

## Validate

    cargo xtask check-profiles
    python3 scripts/printer_index.py --check

The first validates the TOML (ids, regexes, UUIDs, profile references); the
second ensures the generated printer index matches the data.

## Disclaimer contract

- A lead never establishes identity. It only adds a suggested model with the
  wording "not verified; confirm on the printer label or manual".
- USB serial numbers, IEEE-1284 SN, MAC/IP addresses and hostnames must not be
  committed. Serial numbers identify units, not models.
- Pairing PINs are conventions, not credentials or identity; never store them.
- Marketplace listings add coverage, not identity. Keep confidence =
  marketplace and never upgrade it without a vendor/USB-database source.
