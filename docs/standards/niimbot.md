# Niimbot BLE protocol (community-documented)

| | |
| --- | --- |
| Implemented in | `reyin-driver-niimbot`, `reyin-sim` |
| References | Community projects documenting the protocol: [niimprint](https://github.com/kjy00302/niimprint) and [NiimBlue](https://github.com/MultiMote/niimblue). Use them as **protocol documentation only**; Reyin's implementation is written from this description, not by copying their code. The [NIIMBOT Community Wiki protocol page](https://printers.niim.blue/interfacing/proto/) documents packet layouts, response codes and error codes in detail and is the reference for the values below. |
| Status | Values match the community documentation cited above; every value marked **Verify** is still pending confirmation against a lab B1 and D110 |

## Transport

BLE GATT. Service `e7810a71-73ae-499d-8c15-faa9aef0c3f2`, characteristic `bef8d6c9-9c21-4c9e-b632-bd58c1009f9f` (write without response + notify). Some models also expose a Classic SPP channel.

## Framing

```text
0x55 0x55 | cmd (1) | len (1) | data (len) | checksum (1) | 0xAA 0xAA
checksum = cmd ^ len ^ data[0] ^ … ^ data[len-1]
```

Replies use the same framing. Firmware response codes are request-specific (for example `0x03` → `0x04`, `0xA3` → `0xB3`, `0x40` + key → `0x41..=0x4F`); the Reyin simulator echoes the request code, and `reyin-driver-niimbot` accepts either.

## Commands (request codes)

| Name | Code | Data | Notes |
| --- | --- | --- | --- |
| GET_INFO | 0x40 | 1 byte key (e.g. density, label type, battery, device type, software/hardware version, serial) | reply code is key-dependent (0x41–0x4F) |
| GET_RFID | 0x1A | 1 byte | loaded label info (UUID, barcode, size, total/used); reply 0x1B |
| HEARTBEAT | 0xDC | 1 byte (0x01 Advanced1; 0x03 asks for PrinterInfo) | replies 0xDD/0xD9/0xDE/0xDF carry lid, paper, battery state; layout per generation (**Verify** on hardware) |
| SET_LABEL_TYPE | 0x23 | 1 byte | 1 gap, 2 black, 3 continuous/transparent (**Verify**) |
| SET_LABEL_DENSITY | 0x21 | 1 byte | 1–3 (D series) or 1–5 (B series) |
| START_PRINT | 0x01 | 1 byte (v1: `01`) / 7 bytes (v2: total pages u16, 4× zero, page colour) / 9 bytes on the newest firmware (**Verify**) | |
| END_PRINT | 0xF3 | 1 byte | |
| START_PAGE_PRINT | 0x03 | 1 byte | |
| END_PAGE_PRINT | 0xE3 | 1 byte | |
| SET_DIMENSION | 0x13 | rows (2), cols (2) [+ copies (2) v2] | rows = page length, cols = head width in dots |
| SET_QUANTITY | 0x15 | 2 bytes | v2 only |
| GET_PRINT_STATUS | 0xA3 | 1 byte | reply: pages-completed u16, print/feed progress, optional error code (10-byte payload) |
| ALLOW_PRINT_CLEAR | 0x20 | 1 byte | |
| IMAGE_DATA | 0x85 | row (2) + bit-count header (3–4) + repeat (1) + row bytes | one packet per row in the driver; the simulator also accepts several rows per packet |
| IMAGE_EMPTY_ROWS | 0x84 | row (2) + count (1) | blank rows |
| IMAGE_REPEAT_ROW | 0x83 | row (2) + count (1) | repeats the given row count times |

## Image row bit counts (C1 C2 C3, split mode)

The black-pixel counts divide the row into three equal chunks of `printhead_width / 8 / 3` bytes; each count is the black-bit sum of one chunk, capped at 255. Heads whose byte width is not divisible by 3 (e.g. a 64-dot head, 8 bytes per row) cannot be split evenly; the community documentation notes the printer prints correctly with all three count bytes `0x00`, so drivers may send zero counts for such heads (**Verify** on hardware).

## Sequence

See the driver source (job flow). Replies are awaited for each control command; image row packets (`0x83`/`0x84`/`0x85`) are one-way — the community documentation marks them "no response expected" — so no ack is consumed between rows. A baseline `GET_PRINT_STATUS` after `START_PRINT` anchors the page counter for per-label confirmation.

## Heartbeat reply layouts (community-documented, **Verify** on hardware)

- `0xDD` Advanced1, 10-byte payload (D110): `[8 bytes skipped] lid_closed charge_level` — lid byte 0 = closed.
- `0xDD` Advanced1, 13-byte (B1) or 19-byte payload: `… lid_closed charge_level paper_inserted(0 = inserted) paper_rfid(1 = ok)`.
- `0xDD` Advanced1, 20-byte payload: `… paper_inserted(0 = inserted) paper_rfid(1 = ok)` in the last two bytes only; the lid/charge positions for this variant are not given in the community payload diagram (the model table lists them as parsed, positions **Verify** on hardware).
- `0xD9` Advanced2, ≥ 9-byte payload (protocol version ≥ 3): `charge lid_closed paper_inserted(0 = inserted) paper_rfid(0 = ok) ribbon …`.
- Some model IDs invert the lid byte (community-documented list); the driver does not special-case them.

## Printer error codes (0xDB announcements and print-status errors)

`0x01` cover open, `0x02` lack of paper, `0x03` low battery, `0x07` overheat, `0x08` paper-out exception, `0x0D` no ribbon, `0x10` wrong paper; the full table is on the community wiki page cited above.

## Generation differences

Newer firmware (B1, B21 recent) uses extended `START_PRINT` (7 or 9 bytes) and `SET_DIMENSION` payloads (6+ bytes with copies). The driver selects v1/v2 from `GET_INFO` software version during discovery, with the profile able to force it via `driver_options.protocol_generation`.
