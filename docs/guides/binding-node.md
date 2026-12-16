# Node.js guide

For an app developer who prints from Node.js or Electron. The package is `reyin` in `bindings/node`
(CommonJS and native ESM, TypeScript declarations included). It is not on npm yet: you build it from this
repository. What each language offers is in [binding parity](binding-parity.md).

Commands below were run on 2026-12-11 on an Apple-silicon Mac (macOS, Rust 1.99.1); the short result is in the table next to each one.

## Install

You need Node.js 18.20 or later and the Rust toolchain.

| Command | Result |
| --- | --- |
| `cd bindings/node` | Ran: ok |
| `npm install` | Ran: installed the development packages, 0 vulnerabilities. npm warns that the optional `fsevents` install script is not approved; the build does not need it. |
| `npm run build` | Ran: built the addon and the `reyin` command, ending with `staged native/reyin`. |

Supported targets: macOS arm64, Linux x64 and arm64 (glibc), Windows x64 and arm64. Intel Macs and musl
Linux are not targets.

## First print to the simulator

| Command | Result |
| --- | --- |
| `node examples/print-to-simulator.js` | Ran: `printed 01M9HJFR9PDRECYDC2B82F27SE: completed` (the job id differs each run). |
| `node examples/print-template.js` | Ran: `template-print: 2 labels completed`. |

The same in a few lines:

~~~js
const reyin = require('reyin');

const manager = await reyin.Manager.create({ dataDir: '/tmp/reyin', simulator: true });
const printers = await manager.discover({ timeoutMs: 5000 });
const printer = await manager.printer(printers[0].id);
const job = await printer.submit(
  { path: 'label.png' },                      // or { bytes, format } or { label, data }
  { copies: 1, mediaSize: { width: 50000, length: 30000 } },   // micrometres: 50 x 30 mm
);
console.log(await job.wait());                // { state: 'completed', ... }
await manager.close();
~~~

Omit `simulator: true` to use real printers; `transports: ['usb', 'tcp']` limits which. The package also
installs the `reyin` command, for example `npx reyin --sim --json discover` (ran: `{"printers":[{"id":"usb-printer-cli-sim","name":"Zebra ZD421",...}]}`; `npx` finds the command only inside the package folder, since the package is not on npm).

## Errors

Every failure rejects with a `ReyinError` that has a `code` and a `retryable` flag. The codes are the
ones in the [error codes table](binding-parity.md#error-codes), plus `E_CLOSED` for a handle used after
`manager.close()`.

~~~js
try {
  await printer.submit({ path: 'label.pdf' });
} catch (error) {
  if (error instanceof reyin.ReyinError && error.code === 'E_UNSUPPORTED_FORMAT') {
    // PDF input is off: create the manager with pdfInput: true
  } else throw error;
}
~~~

An unknown option key, even a nested one, is refused with `E_UNSUPPORTED_OPTION`.

## Limits

- Node.js has no known-printers, job list, hold, release, resume, set-media or calibrate calls yet
  ([parity follow-up 1](binding-parity.md#follow-ups)); use the [CLI](cli.md) or [Python](binding-python.md) for those.
- PDF input is off by default and is parsed inside your process with no sandbox (AR-1).
- Not published on npm; no physical printer was tried.

Next: the package README (`bindings/node/README.md`) for the full API, and [binding parity](binding-parity.md).
