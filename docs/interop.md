# Platform and client support

This page separates software checks from tests with physical devices. **Unverified** means that no passing test on real hardware or on that platform's runtime is claimed. The USB and BLE transport test suites run against mocks; the only real-device results are the maintainer prints listed in [supported printers](guides/supported-printers.md).

| OS | USB (`reyin-transport-usb`) | Bluetooth Classic | BLE | TCP/raw 9100 |
| --- | --- | --- | --- | --- |
| Linux | `x86_64-unknown-linux-gnu` compile check passes; udev permissions, runtime behavior, and hardware **unverified** | `bluer` shim written against BlueZ D-Bus APIs; **not compile-checked** here (`libdbus-sys` needs a cross C toolchain for the target, which is not installed); runtime and hardware **unverified** | `btleplug` backend is cfg-gated for Linux but not compile-checked here; runtime and hardware **unverified** | **Unverified** |
| macOS | Host mock/unit and doc tests pass; physical printer **unverified** | Host mock/unit and doc tests pass; IOBluetooth shim compiles natively; discovery/open/link-loss behavior against a real printer **unverified** | Host mock/unit and doc tests pass; `btleplug` path compiles; physical printer **unverified** | **Unverified** |
| Windows | `x86_64-pc-windows-gnu` compile check passes; WinUSB and write-only USBPRINT runtime/hardware **unverified** | `x86_64-pc-windows-gnu` compile check passes (Winsock `AF_BTH` + Win32 Bluetooth enumeration); runtime and hardware **unverified** | `btleplug` backend is cfg-gated for Windows but not compile-checked here; runtime and hardware **unverified** | **Unverified** |
| Android | `aarch64-linux-android` compile checks pass with and without feature `android`; USB host permission, owned-fd I/O, and hardware **unverified** | `aarch64-linux-android` compile checks pass with and without feature `android` (registered-socket-fd backend); `BLUETOOTH_CONNECT` flow and hardware **unverified** | `HostBackend` path (no `btleplug` linked) checked locally for `aarch64-linux-android`, not in CI; runtime and hardware **unverified** | **Unverified** |
| iOS | Arbitrary USB device access unsupported | Not supported (SPP is MFi-only): discovery returns empty, `open` returns `Unsupported` | `HostBackend` path compiles as part of the crate (checked locally, not in CI); runtime and hardware **unverified** | **Unverified** |

The passing macOS TCP tests exercise address parsing, chunking, transparent reconnect on printer-initiated close (state stays `Up`), connect-failure mapping, read timeouts and EOF, `soft_reset`, close semantics, and error mapping through mock, unit, and loopback tests, plus a manual `examples/send` run against `reyin-sim --emulator zpl --listen 127.0.0.1:9100` (payload accepted; `~HS` answered with the ZPL status reply). They do not establish compatibility with physical network printers.

The passing USB macOS tests exercise discovery filters, address and IEEE-1284 parsing, class-request encoding through a mock, chunking, two-transfer queueing, timeouts, stall recovery, reads, error mapping, disconnect state, and close behavior. They do not establish device compatibility or the ≥ 1 MB/s hardware throughput criterion.

The passing BLE macOS tests exercise service-table loading, channel selection (known service, auto-detect, overrides, Verify-row fallback), ATT chunking and pacing math, write-without-response flow control through a bounded-window mock, notification ring-buffer bounds, read draining and timeouts, resubscribe and reconnect resets, disconnect/error mapping, the write/close race, and close idempotence through `BleBackend`, `HostBackend`, and `MockBackend`. They do not establish device compatibility or the ≥ 1 MB transfer-without-dropped-bytes hardware criterion.

The passing Bluetooth Classic macOS tests exercise address parsing and stable `bt:` address formatting, SPP/CoD discovery filtering and RFCOMM channel-range validation, write chunking into 512–990 byte chunks with optional inter-chunk pacing, read buffering across caller buffers, `soft_reset` as close+reopen, permission/gone error mapping, link-state transitions, and idempotent close. The IOBluetooth, Winsock and Android shims additionally receive per-target compile checks as noted above; they do not establish radio runtime behavior, SDP resolution against a real printer, or the 5 s link-loss detection criterion.

## Linux build prerequisites

`reyin-transport-bt-classic` builds `bluer` on Linux, whose `libdbus-sys` build script needs the system D-Bus development headers. Install them before building or testing on Linux:

```sh
sudo apt-get install libdbus-1-dev pkg-config   # Debian/Ubuntu; dnf install dbus-devel pkgconf on Fedora
```

## Client interoperability matrix

The automated checks pass against the in-process IPP server and the ZPL
simulator: raw IPP Get-Printer-Attributes, Validate-Job with image/png,
Get-Jobs, Print-Job with a PNG document, Cancel-Job without a job-id (exact
bad-request 0x0400) and an unknown
operation (exact server-error 0x0501) are exercised by
crates/reyin/tests/ipp_client_interop.rs (run with cargo test -p reyin --test
ipp_client_interop --features ipp-server,sim). This is software behaviour, not a
physical-client claim.

Physical clients need real devices and have not been run: every row below
must record the exact OS/client version, printer type/emulation, result and any
workaround.

| Client | OS / version | Printer type | Result | Evidence |
| --- | --- | --- | --- | --- |
| iPhone / iPad native print | iOS | IPP Everywhere simulated / real | Not run - real hardware required | none |
| Android print service | Android | IPP Everywhere simulated / real | Not run - real hardware required | none |
| Windows Add Printer | Windows | IPP / driverless | Not run - real hardware required | none |
| macOS Add Printer | macOS | IPP Everywhere | Not run - real hardware required | none |
| Chromebook printing | ChromeOS | IPP | Not run - real hardware required | none |
| Linux CUPS client | Ubuntu 24.04 / CUPS 2.4 | IPP Everywhere | Not run - real hardware required | none |

The official PWG ipp-everywhere and ipp-2.0 conformance suites have not been run
against this release.
