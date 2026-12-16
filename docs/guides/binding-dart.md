# Dart and Flutter guide

For an app developer who prints from a Flutter app. The package is `reyin` in `bindings/dart/reyin`, with
the plain-Dart data classes in `reyin_types`. It is not on pub.dev yet (`publish_to: none`). It needs Dart
3.12 or later (`reyin_types` requires `^3.12.0`; the package's own pubspec says Dart `^3.4.0` and Flutter `>=3.10.0`, and the example app needs Dart `^3.13.5`). Use a Flutter release that ships Dart 3.12 or later. What each language offers is in [binding parity](binding-parity.md);
for a phone or tablet, read [the mobile toolkit](binding-mobile.md) too.

Commands below were run on 2026-12-11 on an Apple-silicon Mac (macOS, Rust 1.99.1); the short result is in the table next to each one.

## Install

The package is a thin layer over a Rust library, `reyin-dart-glue`, that you build first.

| Command | Result |
| --- | --- |
| `cd bindings/dart/reyin` | Ran: ok |
| `./build.sh` | Ran: finished with no error and left `libreyin_dart.dylib` in the folder. It uses `CARGO_TARGET_DIR` when you set it. |
| `export REYIN_DART_LIB_PATH="$PWD/libreyin_dart.dylib"` | Ran: ok. Use `.so` on Linux, `.dll` on Windows, or put the library beside the app. |

In your app, point `pubspec.yaml` at the folder (`reyin: { path: ... }`; also `reyin_types`).

## First print to the simulator

| Command | Result |
| --- | --- |
| `flutter test test/example_print_template_test.dart` | Ran: `All tests passed!` (the template example ends on the simulator with two labels; it runs on this computer, no phone needed). The first run downloads the Dart packages. |

~~~dart
final reyin = await Reyin.init(
  dataDir: appDir,
  keyStore: myKeyStore,                       // your app implements KeyStore
  config: const ReyinConfig(simulator: true), // omit for real printers
);
final printers = await reyin.discover();
final printer = await reyin.printer(printers.first.id);
final job = await printer.submit(
  Document.bytes(DocumentFormat.png, pngBytes),
  const PrintOptions(mediaSize: MediaSize(width: 50000, length: 40000)),  // micrometres
);
print(await job.info());
await reyin.dispose();
~~~

Dart has no `job.wait()`; read `job.info()` or listen to `job.events()`.

## Errors

Every failure throws `ReyinException` with `code` (an `ErrorCode` value), `message` and `retryable`. The names
are in the [error codes table](binding-parity.md#error-codes), for example `ErrorCode.unsupportedFormat`.
A code the Dart enum does not know arrives as `ErrorCode.internal`; a handle used after
`dispose()` fails with `ErrorCode.closed` (`E_CLOSED`).

~~~dart
try {
  await printer.submit(Document.bytes(DocumentFormat.pdf, pdfBytes));
} on ReyinException catch (error) {
  if (error.code == ErrorCode.unsupportedFormat) {
    // PDF input is off: ReyinConfig(pdfInput: true)
  } else { rethrow; }
}
~~~

## Limits

- Windows and Linux do not bundle the library yet; ship it beside the executable or set `REYIN_DART_LIB_PATH`.
- No version call and no job wait (parity follow-up 4).
- PDF input is off by default and runs in your process with no sandbox (AR-1).
- Not published; no physical BLE, USB or Bluetooth Classic printer was tried.

Next: [the mobile toolkit](binding-mobile.md), the package README (`bindings/dart/reyin/README.md`), and
[binding parity](binding-parity.md).
