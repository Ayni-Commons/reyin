# USB Printer Class 1.1 and IEEE 1284 Device ID

| | |
| --- | --- |
| Implemented in | `reyin-transport-usb` |
| References | USB-IF "Universal Serial Bus Device Class Definition for Printing Devices", version 1.1; IEEE 1284-2000 (Device ID string); USB-IF "IPP over USB" 1.0 (not used in v1) |

## Interface descriptor

| Field | Value |
| --- | --- |
| bInterfaceClass | `0x07` (printer) |
| bInterfaceSubClass | `0x01` (printers) |
| bInterfaceProtocol | `0x01` unidirectional, `0x02` bidirectional, `0x03` IEEE 1284.4 compatible bidirectional, `0x04` IPP over USB |

Reyin prefers protocol 2 or 3 when present, else 1 (write-only). Protocol 4 interfaces (IPP-USB) are skipped in v1.

## Class-specific requests

| Request | bmRequestType | bRequest | wValue | wIndex | Data |
| --- | --- | --- | --- | --- | --- |
| GET_DEVICE_ID | `0xA1` | 0 | configuration index | interface (high byte) / alternate setting (low byte) | 2-byte big-endian length (including itself) + ASCII ID |
| GET_PORT_STATUS | `0xA1` | 1 | 0 | interface | 1 byte: bit 3 Not Error, bit 4 Select, bit 5 Paper Empty |
| SOFT_RESET | `0x21` | 2 | 0 | interface | none |

## IEEE 1284 Device ID string

Semicolon-separated `KEY:value;` pairs. Keys are case-sensitive in practice but Reyin compares case-insensitively and accepts both long and short forms:

| Key (long / short) | Example |
| --- | --- |
| `MANUFACTURER` / `MFG` | `Zebra Technologies` |
| `MODEL` / `MDL` | `ZTC ZD421-203dpi ZPL` |
| `COMMAND SET` / `CMD` | `ZPL,EPL` |
| `CLASS` / `CLS` | `PRINTER` |
| `DESCRIPTION` / `DES` | free text |
| `SERIALNUMBER` / `SN` | some vendors |

`CMD` is used as a language hint when no profile matches (`ZPL`, `EPL`, `TSPL`, `ESC/POS` or `ESCPOS`, `CPCL`, `PTCBP` (Brother), …).

## Bulk transfers

- Writes are split into transfers of at most `chunk_bytes`, with at most two transfers queued. The current `TransportTuning` contract has no zero-length-packet quirk, so Reyin does not append a ZLP at packet boundaries.
- A write stall cancels queued writes and is cleared with CLEAR_FEATURE(ENDPOINT_HALT); the failed chunk is retried once. Each chunk timeout is 5 s plus 1 s per KiB, rounded up.
- Reads request eight maximum-size packets and report a timeout as `Ok(0)`.
