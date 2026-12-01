# Bluetooth Low Energy: GATT transparent-UART patterns

| | |
| --- | --- |
| Implemented in | `reyin-transport-ble` |
| References | Bluetooth Core Specification Vol 3 Part F (ATT) and Part G (GATT); Nordic "UART/Serial Port Emulation over BLE" (NUS) documentation; Microchip ISSC transparent UART documentation; vendor captures |

## Essentials

- **ATT MTU.** Default 23 bytes, so 20 bytes of payload per write. Clients request a larger MTU (Reyin targets 185; Apple platforms negotiate automatically, up to 185 or more). Payload per write = MTU − 3.
- **Write without response** is fast but unacknowledged; the OS stack provides limited flow control (e.g. `canSendWriteWithoutResponse` on iOS, `onCharacteristicWrite` callbacks on Android). Reyin paces writes and honours these signals.
- **Notifications/indications** carry printer replies; Reyin subscribes by writing the CCCD.
- **Connection parameters.** A shorter connection interval improves throughput; Android allows `requestConnectionPriority(HIGH)`. Reyin requests it while printing.

## Services table

| Service | Write | Notify | Notes |
| --- | --- | --- | --- |
| `000018f0-0000-1000-8000-00805f9b34fb` | `00002af1-0000-1000-8000-00805f9b34fb` | `00002af0-0000-1000-8000-00805f9b34fb` | Common on ESC/POS and TSPL printers |
| `0000ff00-0000-1000-8000-00805f9b34fb` | `0000ff02-…` | `0000ff01-…` or `0000ff03-…` | Phomemo and others (**Verify** per model) |
| `0000ffe0-0000-1000-8000-00805f9b34fb` | `0000ffe1-…` | `0000ffe1-…` | HM-10-style modules |
| `49535343-fe7d-4ae5-8fa9-9fafd205e455` | `49535343-8841-43f4-a8d4-ecbe34729bb3` | `49535343-1e4d-4bd9-ba61-23c647249616` | Microchip ISSC transparent UART |
| `6e400001-b5a3-f393-e0a9-e50e24dcca9e` | `6e400002-b5a3-f393-e0a9-e50e24dcca9e` | `6e400003-b5a3-f393-e0a9-e50e24dcca9e` | Nordic UART Service |
| `0000ae30-0000-1000-8000-00805f9b34fb` | `0000ae01-…` | `0000ae02-…` | Cat printers |
| `e7810a71-73ae-499d-8c15-faa9aef0c3f2` | `bef8d6c9-9c21-4c9e-b632-bd58c1009f9f` | same | Niimbot (**Verify**) |
| `38eb4a80-c570-11e3-9507-0002a5d5c51b` | `38eb4a82-c570-11e3-9507-0002a5d5c51b` | `38eb4a81-c570-11e3-9507-0002a5d5c51b` | Zebra "Parser" service for ZPL/CPCL (**Verify** against Zebra's BLE documentation) |

The `…` entries share the Bluetooth base UUID suffix `-0000-1000-8000-00805f9b34fb`.

## Auto-detection rules

1. Prefer a known service.
2. Otherwise, choose a service that has exactly one characteristic with `write` or `write-without-response` and one with `notify` or `indicate` (they may be the same characteristic).
3. Ignore standard services (Generic Access `0x1800`, Generic Attribute `0x1801`, Device Information `0x180A`, Battery `0x180F`), but read Device Information (model, serial, firmware) when present to fill `DeviceIds`.
