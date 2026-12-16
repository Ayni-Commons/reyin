# reyin (Node.js binding)

Print labels from Node.js (and Electron) on Linux, macOS and Windows through the
Reyin engine, with the `reyin` CLI bundled in the same package.

This package is built from the [reyin](https://github.com/Ayni-Commons/reyin) repository.
A build from this repository is a pre-release (`0.1.0-alpha.3`); the registry publication is a
maintainer step, so until the package appears on npm, build and pack it locally as shown below.

## Install (local build)

Requires Node.js 18.20+ and a Rust toolchain (the workspace pins 1.99.1 via
`rust-toolchain.toml`). From a checkout of reyin:

    cd bindings/node
    npm install
    npm run build          # builds the native addon and the bundled CLI

Then run the example on the in-process simulator:

    node examples/print-to-simulator.js
    node examples/print-template.js      # a template with two data-merge records

## Quick start

The package is CommonJS; native ESM `import` works too (it resolves through the
package exports map).

~~~js
const os = require('node:os');
const fs = require('node:fs');
const path = require('node:path');
const reyin = require('reyin');

async function main() {
  const manager = await reyin.Manager.create({
    dataDir: path.join(os.homedir(), '.reyin'),
    simulator: true,           // test convenience; omit for real printers
  });

  const printers = await manager.discover({ timeoutMs: 5000 });
  const printer = await manager.printer(printers[0].id);

  const png = await reyin.renderPreview(
    JSON.parse(fs.readFileSync('examples/hello-label.json', 'utf8')),
    JSON.parse(fs.readFileSync('examples/hello-media.json', 'utf8')),
    { dpi: 203 },
  );

  const job = await printer.submit(
    { bytes: png, format: 'png' },
    { copies: 1, mediaSize: { width: 50000, length: 30000 } },
  );
  console.log(await job.wait());       // { state: 'completed', ... }

  await manager.close();               // handles reject with E_CLOSED afterwards
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
~~~

ESM:

~~~js
import reyin, { Manager, ReyinError, qr, renderPreview } from 'reyin';
// or: import * as reyin from 'reyin';
~~~

`simulator: true` injects an in-process ZPL simulator instead of real
transports. On a machine with printers, omit it (all enabled transports are
used) or pass `transports: ['usb', 'tcp']` to limit them.

## API

The full contract is in `index.d.ts`. In short:

- `Manager.create({ dataDir, transports?, simulator? })` starts the engine.
- `manager.discover({ timeoutMs? })` returns `PrinterInfo` snapshots.
- `manager.printer(id)` returns a `Printer` with `info`, `capabilities()`,
  `status()` and `submit(document, options?)`.
- `manager.events()` and `job.events()` are `AsyncIterable<ReyinEvent>`.
- `job.info()`, `job.wait()`, `job.cancel()`.
- `reyin.renderPreview(label, media, options?)` returns the exact print raster
  as a PNG `Buffer` (the preview is the print, not a re-render).
- `reyin.qr.fit(payload, request)` and `reyin.qr.toSvg(symbol)` handle
  stand-alone QR codes; level L is allowed but may not scan reliably.
- Every failure throws/rejects a `ReyinError` with a stable `code` and
  `retryable` flag.

### Documents

`submit` accepts:

- `{ path: string, format?: DocumentFormat }` - a file on disk (format detected
  from the content when omitted);
- `{ bytes: Buffer, format: DocumentFormat }` - PNG, JPEG, PDF, PWG raster, URF,
  a label document, or raw printer commands (`{ raw: 'zpl' }`);
- `{ label: LabelDocument, data?: Record<string, unknown>[] }` - a label
  document, optionally with one data-merge record per label.

`PrintOptions` field names are camelCase and the types are generated from
`schemas/`; units are integer micrometres (`tearOffset: 1000` = 1 mm).
Unknown keys, including nested ones (`mediaSize`, `dither.threshold`,
`roll`, `resolution`), are rejected with `E_UNSUPPORTED_OPTION` instead of
being silently ignored.

PDF input is off by default: a PDF job is refused with `E_UNSUPPORTED_FORMAT`
until the manager is created with `pdfInput: true`, because PDF is parsed in your
process with no sandbox (a known limitation). With it on, PDF jobs use the system
CoreGraphics renderer on macOS/iOS and the built-in Rust renderer (`hayro`)
elsewhere; no PDFium library is needed. PDFium is
an opt-in backend of `reyin-pdf` and is not part of this package.

### Events and lifetime

Event streams are live and bounded: slow consumers skip lagged events instead of
buffering without limit, and there is no replay of events published before the
subscription. A job stream ends when the job reaches a terminal state (a
subscription made after that finishes within a small bounded grace). The manager
stream drains buffered events and ends when `manager.close()` is called.
`printer-status` events use the same documented `PrinterStatus` shape as
`printer.status()` and never expose diagnostic raw bytes.

After `manager.close()`, printer/job handles reject with `E_CLOSED`. A second
`close()` waits for the shutdown already in progress and then rejects with
`E_CLOSED`, so shutdown is never lost. `close()` waits up to five seconds for
in-flight operations; on timeout it rejects with `E_INTERNAL` and shutdown keeps
running in the background.

### Preview capability envelope

`renderPreview` has no printer, so it resolves the document's print defaults
against a documented synthetic envelope: all label modes, gap/mark/continuous
tracking, both print methods, darkness 0..100 (default 50), speed 10..100
(default 30), no tear/media offset adjustment, main/auto rolls, and continuous
stock up to 1 m. Values outside it reject with `E_UNSUPPORTED_OPTION`;
asset-backed elements are rejected until the shared asset-input contract lands.

## Bundled CLI

The platform package ships the `reyin` CLI and links it as an npm bin:

    npx reyin --sim --json discover
    npx reyin --sim --json print --media 2x1 --wait label.png

## Packaging

`npm run test:package` builds two local tarballs (the main `reyin`
package and the host `@reyin/<platform>` package with the addon and CLI),
installs them into a clean project (exercising npm optionalDependencies
resolution), and verifies the API, ESM import, the npm bin link, both packages'
LICENSE-APACHE, LICENSE-MIT and THIRD_PARTY_NOTICES, and the bundled example printing on the simulator.
Nothing is published; the manifests are marked private until the maintainer-run
release.

Supported targets: `darwin-arm64`, `linux-x64-gnu`, `linux-arm64-gnu`,
`win32-x64-msvc` and `win32-arm64-msvc`. Intel macOS is not a target, and musl Linux has no prebuilt package yet.

## Testing

    npm test            # build native addon + CLI, then vitest (simulator)
    npm run test:types  # tsd type tests against index.d.ts
    npm run check:types # tsc declaration check + tsd
    npm run test:package

The simulator is used everywhere; no physical printer is required. Hardware
behaviour is verified separately in the reyin interop record.
