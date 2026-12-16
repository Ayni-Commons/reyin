# reyin — Dart/Flutter package

The full Reyin API for Flutter apps on Android, iOS, macOS, Windows and Linux:
discovery, printing, media and settings, events, the exact 1-bit label preview,
templates and data merge, QR payloads and exports, the in-app IPP server and
encrypted workspace sync.

The public Dart API is the editor contract: its types, fields and method signatures
match the contract's fake implementation (`reyin_fake`); extra implementation helpers
are `@internal`, so an app can swap the fake for this package. The package ships
`test/contract_test.dart`, which references every public contract type and member
(only the `@internal` wire plumbing is excluded). The QR payload parsers are a
clean-room implementation of reyin-core's `qr-payload-formats.md` specification. All
12 files under `lib/src/api` were re-authored clean-room from reyin-core's specs and
Rust wire shapes; a literal-source similarity check against reyin_fake reports zero
shared non-declarative body blocks.
No implementation code from the former Flutter editor is used in the package, including the example and test
helpers. The api tree and implementation helpers were re-authored and checked with
the same literal-source similarity tool; the closure scan found one remaining
switch body (job-id extraction), which is now a type-keyed accessor table pinned by
test/event_mapping_test.dart.

Under the hood the package is a thin Dart layer over the curated JSON C ABI in
`bindings/dart/rust` (crate `reyin-dart-glue`). That crate owns the Rust engine and
the mobile host hooks; the platform plugins implement only what Rust cannot do
alone (Android USB/SPP descriptors, BLE, NSD; Apple CoreBluetooth and NetService).

## Quick start

    final reyin = await Reyin.init(dataDir: appDir, keyStore: myKeyStore);
    final printers = await reyin.discover();
    final printer = await reyin.printer(printers.first.id);
    final job = await printer.submit(
      Document.bytes(DocumentFormat.png, pngBytes),
      const PrintOptions(mediaSize: MediaSize(width: 50000, length: 40000)),
    );
    final info = await job.info();
    await reyin.dispose();

`ReyinConfig(simulator: true)` selects the deterministic simulator used by tests and
examples; the real package otherwise uses the host backends on Android/iOS and the
system transports on desktop.

The template example (`example/lib/print_template.dart`) prints a template with two records
on the simulator; `flutter test test/example_print_template_test.dart` runs it.

## Building the native glue

Desktop (host platform):

    ./build.sh
    export REYIN_DART_LIB_PATH="$PWD/libreyin_dart.dylib"   # or place it beside the app

Android/iOS/macOS (prebuilt for the plugin):

    ANDROID_NDK_HOME=/path/to/ndk ./tool/build_mobile.sh android   # debug build, arm64-v8a and x86_64
    ./tool/build_mobile.sh ios        # debug XCFramework; same as scripts/build-ios-xcframework.sh
    ./tool/build_mobile.sh macos

iOS: `scripts/build-ios-xcframework.sh` (from the repository root) builds the glue for
`aarch64-apple-ios` and `aarch64-apple-ios-sim` and packs both slices as
`ios/reyin_dart.xcframework`, which the podspec vendors. It needs full Xcode (set
`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points at the
Command Line Tools) and a cargo whose toolchain has both targets (`CARGO=...` picks one).
`PROFILE=debug` is faster; the release slices are stripped of local symbols (about
34 MiB for the device slice, 33 MiB for the simulator slice). The slices are arm64 only, so the podspec's `user_target_xcconfig` also
excludes `x86_64` from the consuming app's simulator builds: Intel-Mac simulators are
unsupported, and an app that sets its own `EXCLUDED_ARCHS` must add
`EXCLUDED_ARCHS[sdk=iphonesimulator*]=x86_64` itself. The XCFramework is git-ignored; after
changing the podspec, delete `example/ios/Pods` so Flutter re-runs `pod install`.

Android: `scripts/build-android-jnilibs.sh` (from the repository root) builds the glue with
the NDK for `aarch64-linux-android` and writes `android/src/main/jniLibs/arm64-v8a/libreyin_dart.so`,
which the Android Gradle plugin packs into the app. Set `ANDROID_NDK_HOME` (the Flutter Gradle
plugin pins NDK r28; r27 also builds, and the script passes `-Wl,-z,max-page-size=16384` so the
library suits 16 KB pages) and use a cargo whose toolchain has the Rust target: put rustup's cargo
first on `PATH` (a Homebrew `rustc` has no Android std) or set `CARGO=...`. `ABIS="arm64-v8a x86_64"` adds the Intel emulator; `PROFILE=debug` is faster; both
profiles are stripped. The library is git-ignored. On the emulator the host is `10.0.2.2`. Then, with an emulator running:

    cd example && flutter test integration_test -d emulator-5554

Windows/Linux: run `build.sh` on that host. Flutter desktop does not yet bundle the
library automatically for these two targets; ship it beside the executable or set
`REYIN_DART_LIB_PATH` (open limitation, see the spec).

## Tests

    REYIN_DART_LIB_PATH=$PWD/libreyin_dart.dylib flutter test

The suite covers the editor contract (all public contract types/members), a dedicated
QR payload suite (serialize/parse equality for every parseable format, wire round-trip
for app-store/raw, malformed input, engine acceptance; also run under positive-offset timezones), the host-bridge routing (mocked MethodChannel: DNS-SD prefix, BLE ops, base64
write payloads, cancellation including a registration result that is settled by the
platform cancel path) and
simulator end-to-end printing.

On-device/emulator:

    flutter test integration_test/reyin_test.dart -d <device>
    flutter test integration_test/host_routing_test.dart -d <device>

The integration tests ran both on an Android API 35 arm64 emulator, an iOS 27 iPhone 17
simulator and the macOS desktop device. These runs exercise the Dart/FFI bridge and
the mocked host channel; they do not exercise physical BLE/USB/SPP hardware (those runs
need real devices and are still owed). Windows/Linux and physical-device printing are not executed here.

macOS note: the example Debug build is unsandboxed because the core journal fsyncs
data-directory ancestors, which App Sandbox rejects. Solve that before shipping a sandboxed macOS
app.

## Platform requirements

Android (declared in the plugin manifest):

- BLUETOOTH_SCAN + BLUETOOTH_CONNECT (Android 12+), legacy BLUETOOTH/BLUETOOTH_ADMIN
- ACCESS_FINE_LOCATION (BLE scanning on older Android)
- INTERNET + ACCESS_NETWORK_STATE/WIFI_STATE for TCP and the IPP server
- FOREGROUND_SERVICE + FOREGROUND_SERVICE_CONNECTED_DEVICE + POST_NOTIFICATIONS
- USB host feature; the plugin requests per-device access through UsbManager and the
  user must pair Classic SPP printers in system settings first

iOS (Info.plist):

- NSBluetoothAlwaysUsageDescription, NSLocalNetworkUsageDescription
- NSBonjourServices: `_ipp._tcp`, `_ipps._tcp`, `_pdl-datastream._tcp`, `_printer._tcp`
- UIBackgroundModes: bluetooth-central when printing in the background

macOS:

- NSBluetoothAlwaysUsageDescription, NSLocalNetworkUsageDescription and
  NSBonjourServices as above; sandbox entitlements
  com.apple.security.device.bluetooth plus network client/server.

BLE permission failures surface as `E_PERMISSION_REQUIRED`. Android USB access is
granted per device by the OS and Classic SPP requires system pairing; those prompts
are OS-driven, not Reyin errors.

## Secrets and limits

`Document.label(secrets:)` values are decoded into zeroizing intermediate buffers and
kept only in memory; secret labels are never journaled or spooled. The plain
`serde_json` copy built for the engine call and the engine's own record/document
copies are not zeroized (documented limit in the spec).

Limits: 64 KiB config, 96 MiB argument JSON (64 MiB documents plus base64 overhead),
64 MiB decoded byte payloads, 96 MiB returned rasters/PNGs.
