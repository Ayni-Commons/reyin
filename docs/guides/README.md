# Reyin guides

How to build, run and interact with Reyin. These guides describe what is implemented today;
where a command or binding function is not available yet, the guide says so.

| Guide | What it covers |
| --- | --- |
| [getting-started](getting-started.md) | Where to begin, by what you want to do: the editor, a spreadsheet, a shared printer, automation, Rust, other languages; install and a first print on the simulator |
| [editor](editor.md) | The Reyin editor: start from a template, edit text, variables, dates, counters and QR codes, print, the queue, paper out, what the web build cannot do |
| [mobile-editor](mobile-editor.md) | The iPhone, iPad and Android editor apps on simulators and an emulator: what they do, which connections were tried, what is lost when Android ends the app, and the limits (no physical device, no printing to a real printer from a phone, no app file attached) |
| [label-format](label-format.md) | The label file: write one by hand, which `schemaVersion` to use, what 1.x keeps, embedding the editor or reading the format |
| [batch](batch.md) | One label per row of a spreadsheet, in the editor and with `reyin batch`: map columns, check, print, pause and resume |
| [cli](cli.md) | The reyin command: commands, flags, JSON, exit codes; `reyin batch`, `reyin flow`, `reyin hooks`, `reyin automation` |
| [rust-library](rust-library.md) | The reyin facade: features, blocking API, async API, examples |
| [bindings](bindings.md) | Node.js, Python and Dart/Flutter bindings and their limits |
| [binding-c](binding-c.md) | The C ABI: build the library, first print to the simulator, status numbers and error codes |
| [binding-node](binding-node.md) | Node.js: build, first print to the simulator, errors, limits |
| [binding-python](binding-python.md) | Python: build the wheel, first print to the simulator, errors, limits |
| [binding-dart](binding-dart.md) | Dart and Flutter: build the native library, first print to the simulator, errors, limits |
| [binding-mobile](binding-mobile.md) | The mobile toolkit (Flutter on iOS and Android): native builds, permissions, what was tested |
| [binding-parity](binding-parity.md) | Which operation each binding and the C ABI offers, and the error codes they share |
| [daemon](daemon.md) | Who needs reyind, running it yourself, reyind modes, configuration, admin socket, PDF worker, webhook orders at rest, the open same-user risk (T142) |
| [service-user](service-user.md) | Linux service-user mode, in short, then: install, join, leave, migrate and uninstall with `reyin-service`, the files and directory modes, refusals, what stays open |
| [services](services.md) | IPP server, sync/hub, connector and tickets |
| [flows](flows.md) | What a flow is, one worked example, then the first-run notes: the QR content notice, what is kept, restarts, schedules |
| [supported-printers](supported-printers.md) | Which printers work, how they are recognised, and how far each result has been verified |

Prerequisites: Rust 1.97 or later (the repository's toolchain file pins 1.99.1), Node 18+ for the Node
binding, Python 3.10+ for the Python binding, Flutter for the Dart/Flutter plugin.
No physical printer or hardware is required; every example uses the simulator or
fixture data.

Status and limits that recur throughout the guides:

- The Cat printer driver is blocked until a hardware capture exists; do not expect a cat-printer example.
- Node/Python/Dart expose the Manager/Printer/Job core only.
- The connector subcommands (`reyind connect enrol|run|status`) exist, but they are not proven against a live relay.
- PDF input is off by default in every host; when turned on, PDF rendering runs in a same-UID worker in the daemon and CLI (crash isolation, not a sandbox) and in-process in the bindings (AR-1).
- This is an alpha. The Rust crates are on crates.io (the release notes name the latest version there); the npm, PyPI and
  pub.dev packages are not published, and nothing is signed or notarized (the macOS app
  is ad-hoc signed). Results on Windows, Linux and real hardware are limited (see
  supported-printers).

- [Printer model index](printer-index.md) — named models, generic profiles, evidence and contribution workflow.
