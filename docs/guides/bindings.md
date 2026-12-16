# Bindings guide

Per-language entry guides: [C](binding-c.md), [Node.js](binding-node.md), [Python](binding-python.md), [Dart and Flutter](binding-dart.md) and [the mobile toolkit](binding-mobile.md). This page is the overview.

Three language bindings expose the same Reyin engine API on top of the Rust core:
Node.js (`npm` package), Python (`PyPI` wheel) and Dart/Flutter (`pub` package).
Each is built from this repository and none is published to a package registry yet;
each binding's own README (`bindings/node`, `bindings/python`, `bindings/dart/reyin`)
describes its API. No binding claims a physical printer, physical host-backend
evidence or a published package; the Dart package implements mobile host bridges,
but only simulator/simulator-mode evidence has been recorded.

All three bindings print on the in-process simulator; real transports require the
host hardware and have not been tested on physical printers. No native binary is committed:
each binding builds from source.

## Node.js

Package: `bindings/node` (CommonJS and native ESM), bundled `reyin` CLI.

~~~js
const reyin = require('reyin');

const manager = await reyin.Manager.create({ dataDir: '/tmp/reyin', simulator: true });
const printers = await manager.discover({ timeoutMs: 5000 });
const printer = await manager.printer(printers[0].id);

const job = await printer.submit(
  { bytes: pngBytes, format: 'png' },
  { copies: 1, mediaSize: { width: 50000, length: 30000 } },
);
console.log(await job.wait());   // { state: 'completed', ... }
await manager.close();           // printer/job handles then reject with E_CLOSED
~~~

The full documented API also covers events (bounded, lagging events skipped),
cancellation, `capabilities`/`status`, `applySettings`/`setMedia`, `renderPreview`,
`qr.fit`/`qr.toSvg` and the Document input variants. PDF is compiled in but **PDF input is off by default** (the renderer has no sandbox): a PDF job
is refused with `E_UNSUPPORTED_FORMAT` until the manager option is set (Python `pdf_input=True`,
Node `pdfInput: true`, Dart `ReyinConfig(pdfInput: true)`, C ABI `"pdf_input": true`). With it on,
macOS/iOS Node uses the CoreGraphics backend and the other bindings hayro. **Python, Node and Dart
render PDFs in-process**; their language bindings have no worker option yet. For
untrusted PDFs use the daemon or the worker-enabled CLI/C ABI. Binding worker
support is tracked as the follow-up package `embedders-bindings`. TypeScript declarations and `tsd`
checks ship with the package; the npm publication itself is maintainer-run.

## Python

Package: `bindings/python` (abi3 wheel, CPython 3.10+), typed asyncio and blocking
facades.

~~~python
import asyncio
import reyin

async def main() -> None:
    async with await reyin.Manager.create(data_dir="~/.reyin", simulator=True) as manager:
        printers = await manager.discover(timeout=5.0)
        printer = await manager.printer(printers[0].id)
        job = await printer.submit(
            reyin.Document.png("label.png"),
            reyin.PrintOptions(copies=2, darkness_pct=70),
        )
        async for event in job.events():
            print(event)
        print((await job.wait()).state)

asyncio.run(main())
~~~

The blocking facade (`reyin.sync.Manager`) exposes the same operations without an
event loop. Typed dataclasses, `.pyi` stubs and `py.typed` ship with the wheel and
strict mypy passes on the public API; structured QR payloads are under `reyin.qr`
and schema models under `reyin.schema`. Build the wheel locally with
`maturin build --release`; the package is not published on PyPI and the sdist is
workspace-bound (a documented packaging follow-up).

## Dart / Flutter

Package: `bindings/dart/reyin` (Flutter plugin over a curated JSON C ABI), plus the
pure-Dart `reyin_types` data classes.

~~~dart
final reyin = await Reyin.init(
  dataDir: tempDir.path,
  keyStore: appKeyStore,        // the app implements KeyStore
  config: const ReyinConfig(simulator: true),
);
final printers = await reyin.discover();
final printer = await reyin.printer(printers.first.id);
final preview = await reyin.renderer.layoutPreview(label, media);
final job = await printer.submit(Document.label(label), const PrintOptions());
await job.wait();
await reyin.dispose();
~~~

The package implements the editor contract: discovery,
events, jobs and control, settings/media, `Renderer.layoutPreview`, `Templates`
(check/form/resolve/importTable/builtins), `Qr` (validate/parse/fit/bestFit/verify/
toSvg/toPng), the local `IppServerHandle` (`setShared`), the full `SyncClient` and the
app-provided `KeyStore`. Android/iOS/macOS host bridges cover BLE, Android USB fd,
Classic SPP, NSD registration, permissions and lifecycle; desktop uses the Rust
transports. The public API matches reyin-editor's `reyin_fake` so the app can swap
implementations. It has not been tested with physical BLE/USB/SPP printers and is not
published on pub.dev.

## Shared notes

- `simulator: true` / `simulator=True` / `ReyinConfig(simulator: true)` injects the
  in-process ZPL simulator; omit it for real printers.
- Dispose/close child handles before the manager. Node rejects with `E_CLOSED` after
  close; Python raises `reyin.ReyinError`; Dart throws `ReyinException` with a stable
  `E_*` code.
- Event streams are bounded and live-only; lagged events are skipped, and job
  streams end with a terminal event.
- See each binding's README and type declarations for the full API surface and limits, and
  [binding parity](binding-parity.md) for which operation each binding offers and the shared
  error codes.
