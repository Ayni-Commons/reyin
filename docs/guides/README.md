# Reyin guides

How to build, run and interact with Reyin. These guides describe what is implemented today;
where a command or binding function is not available yet, the guide says so.

| Guide | What it covers |
| --- | --- |
| [getting-started](getting-started.md) | Toolchain, build, simulator, first print |
| [cli](cli.md) | The reyin command: commands, flags, JSON, exit codes; `reyin batch`, `reyin flow`, `reyin hooks`, `reyin automation` |
| [rust-library](rust-library.md) | The reyin facade: features, blocking API, async API, examples |
| [bindings](bindings.md) | Node.js, Python and Dart/Flutter bindings and their limits |
| [daemon](daemon.md) | reyind modes, configuration, admin socket, PDF worker, webhook orders at rest, the open same-user risk (T142) |
| [service-user](service-user.md) | Linux service-user mode: install, join, leave, migrate and uninstall with `reyin-service`, the files and directory modes, refusals, what stays open |
| [services](services.md) | IPP server, sync/hub, connector and tickets |
| [flows](flows.md) | First-run guide for automation flows: the QR content notice, what is kept, restarts, schedules |
| [supported-printers](supported-printers.md) | Which printers work, how they are recognised, and how far each result has been verified |

The batch and automation crates have no guide of their own yet; their API documentation (`cargo doc --open`) describes them.

Prerequisites: Rust 1.97+ (pinned in rust-toolchain.toml), Node 18+ for the Node
binding, Python 3.10+ for the Python binding, Flutter for the Dart/Flutter plugin.
No physical printer or hardware is required; every example uses the simulator or
fixture data.

Status and limits that recur throughout the guides:

- The Cat printer driver is blocked until a hardware capture exists; do not expect a cat-printer example.
- CLI render/qr/profile/template/daemon/sim commands and several print options are
  not available yet.
- Node/Python/Dart expose the Manager/Printer/Job core only.
- The connector daemon subcommands (reyind connect ...) exit 10 and are not wired.
- PDF rendering runs in a same-UID worker (crash isolation, not a sandbox).
- This is an alpha: nothing is published to package registries and nothing is signed;
  results on Windows, Linux and real hardware are limited (see supported-printers).

- [Printer model index](printer-index.md) — named models, generic profiles, evidence and contribution workflow.
