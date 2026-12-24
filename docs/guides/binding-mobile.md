# Mobile toolkit guide

For an app developer who puts Reyin on a phone or tablet. The toolkit for iOS and Android is the
[Dart and Flutter package](binding-dart.md) plus the native glue it ships: the Rust library
`reyin-dart-glue` and the platform plugins (Android: USB, Bluetooth Classic and BLE, network service
discovery; Apple: CoreBluetooth and NetService). Read the Dart guide first for the code. This page adds what a
phone needs. The mobile editor app is a different thing and is not covered here: see the
[mobile editor guide](mobile-editor.md) for what it does and what was tried. The editor app asks Android
for far less than the plugin's list below: the network permission and the two Bluetooth ones ("Nearby
devices"), and no location permission.

Commands below were run on 2026-12-11 on an Apple-silicon Mac (macOS, Rust 1.99.1); the short result is in the table next to each one. The iOS framework build, the Android library build and the example's integration tests ran; the result is beside each. No physical phone or tablet was used for any of them.

## Install

| Command | Result |
| --- | --- |
| `scripts/build-ios-xcframework.sh` (from the repository root) | Ran: wrote `ios/reyin_dart.xcframework` with the slices `ios-arm64` and `ios-arm64-simulator`. Needs full Xcode and a Rust toolchain that has `aarch64-apple-ios` and `aarch64-apple-ios-sim`; if `cargo` is one without them (for example Homebrew's), set `CARGO` to the rustup one and put its folder first in `PATH`. |
| `ANDROID_NDK_HOME=/path/to/ndk scripts/build-android-jnilibs.sh` (from the repository root; `tool/build_mobile.sh android` in `bindings/dart/reyin` runs it as a debug build for both ABIs) | Ran with NDK r28: wrote `android/src/main/jniLibs/arm64-v8a/libreyin_dart.so`, and the example's integration tests passed on an Android 15 arm64 emulator. Needs a Rust toolchain with `aarch64-linux-android` (rustup's cargo first on `PATH`). |

The iOS slices are arm64 only, so Intel Mac simulators are not supported. Delete `example/ios/Pods` after you change the podspec.

## First print to the simulator

The Reyin simulator is in the engine; it needs no phone hardware. Run the integration tests on a device or emulator:

| Command | Result |
| --- | --- |
| `cd bindings/dart/reyin/example`, then `flutter test integration_test/reyin_test.dart -d <device>` | Ran: passed on an iPhone 17 simulator and on an Android 15 arm64 emulator. |
| in the same `example` folder, `flutter test integration_test/host_routing_test.dart -d <device>` | Ran: passed on an iPhone 17 simulator and on an Android 15 arm64 emulator. |

In your app, use `ReyinConfig(simulator: true)` as in the [Dart guide](binding-dart.md#first-print-to-the-simulator).

## Permissions and errors

Add what the platform needs, then handle `ErrorCode.permissionRequired` (`E_PERMISSION_REQUIRED`) when
Bluetooth is refused. Other codes are in [binding parity](binding-parity.md#error-codes).

- iOS `Info.plist`: `NSBluetoothAlwaysUsageDescription`, `NSLocalNetworkUsageDescription`, and
  `NSBonjourServices` with `_ipp._tcp`, `_ipps._tcp`, `_pdl-datastream._tcp`, `_printer._tcp`.
- Android (the plugin manifest declares these): `BLUETOOTH_SCAN` and `BLUETOOTH_CONNECT` (Android 12 and later),
  `BLUETOOTH` and `BLUETOOTH_ADMIN` (up to Android 11), `ACCESS_FINE_LOCATION`, `INTERNET`, `ACCESS_NETWORK_STATE`,
  `ACCESS_WIFI_STATE`, `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_CONNECTED_DEVICE`, `POST_NOTIFICATIONS`, and the
  optional USB host feature. The user pairs Classic printers in system settings first, and the OS asks for each USB device.

## Limits

- Evidence is simulator and emulator only: the integration tests ran on an Android API 35 arm64 emulator, an iOS
  simulator and macOS. No physical Bluetooth, USB or Classic printer has been tried on a phone.
- No physical Android or iOS device was used for this page. The package is not on pub.dev.
- A sandboxed macOS app cannot yet use the data directory (the journal syncs parent folders).

Next: [Dart and Flutter](binding-dart.md), [binding parity](binding-parity.md).
