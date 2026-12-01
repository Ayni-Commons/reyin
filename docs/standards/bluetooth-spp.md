# Bluetooth Classic: Serial Port Profile (SPP) over RFCOMM

| | |
| --- | --- |
| Implemented in | `reyin-transport-bt-classic` |
| References | Bluetooth SIG "Serial Port Profile 1.2"; Bluetooth Core Specification (RFCOMM, L2CAP, SDP); Bluetooth Assigned Numbers |

## Essentials

- SPP emulates a serial cable over RFCOMM. The printer registers an SDP record with service class UUID `0x1101` (`00001101-0000-1000-8000-00805F9B34FB`) and an RFCOMM channel number (1–30).
- Pairing (and optional PIN/SSP) is handled by the OS. Reyin only connects to paired devices; it never stores link keys.
- Class of Device: major class `Imaging` (0x06) with minor bit "Printer" identifies printers that do not advertise names clearly.
- Throughput: typically 20–100 KB/s; RFCOMM provides credit-based flow control, so pacing is usually unnecessary, but some printers need `chunk_delay_ms` (profile).

## Reyin behaviour

1. Resolve the RFCOMM channel through SDP on first connect; cache per device; re-resolve on connect failure.
2. Treat the link as a byte stream; drivers frame their own messages.
3. ACL disconnect or socket error → `LinkState::Down`.
4. iOS: SPP is available only to MFi-certified accessories through the External Accessory framework; Reyin does not support it on iOS.
