# "Cat printer" BLE protocol (community-documented)

| | |
| --- | --- |
| Implemented in | `reyin-driver-catprinter` |
| References | Community reverse-engineering notes (e.g. the NaitLee "Cat-Printer" project and related write-ups). Those projects use copyleft licenses; Reyin uses them as **protocol documentation only** and implements from this description. |
| Status | Every value below is **Verify** until confirmed with a lab GB03 / MX06 |

## Transport

BLE service `0xAE30`; write characteristic `0xAE01` (write without response); notify `0xAE02`. Some models also accept data on `0xAE03`.

## Framing

```text
0x51 0x78 | cmd | 0x00 | len | 0x00 | data[len] | crc8(data) | 0xFF
CRC-8: polynomial 0x07, init 0x00, no reflection (CRC-8/SMBUS)
```

## Commands

| Command | Code | Data |
| --- | --- | --- |
| Print line (raw) | 0xA2 | 48 bytes (384 dots, LSB-first per byte) |
| Print line (compressed) | 0xBF | run-length bytes (bit 7 = colour, bits 0–6 = length) |
| Feed paper | 0xA1 | 2 bytes, lines (LE) |
| Get device state | 0xA3 | 1 byte |
| Set quality | 0xA4 | 1 byte |
| Lattice start / end | 0xA6 | 11-byte fixed patterns |
| Set energy | 0xAF | 2 bytes |
| Set drawing mode | 0xBE | 1 byte (0 image, 1 text) |
| Set speed | 0xBD | 1 byte |
| Flow control notification | 0xAE | from printer: 0x10 = pause, 0x00 = resume |

## Notes

- Bit order within each byte is LSB-first (dot 0 = bit 0).
- The printer pauses data intake by notification; the driver must honour pause/resume or lines are lost.
