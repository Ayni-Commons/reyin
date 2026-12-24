# Architecture overview

Reyin is a Cargo workspace of small crates in nine layers. Each crate depends on crates in its own layer or in a layer below it, with the three exceptions listed under the table. Apps import the `reyin` facade (Rust) or a binding (Dart, Node.js, Python, C); the daemon and CLI use the same public API.

<a href="../diagrams/svg/component.svg"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../diagrams/svg/component-dark.svg">
  <img src="../diagrams/svg/component.svg" alt="Component diagram">
</picture></a>

<a href="../diagrams/svg/component-bindings.svg"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="../diagrams/svg/component-bindings-dark.svg">
  <img src="../diagrams/svg/component-bindings.svg" alt="Apps, bindings and tools">
</picture></a>

## Layers

| Layer | Crates | Role |
| --- | --- | --- |
| Editor (Dioxus) | `reyin-editor-core`, `reyin-target`, `reyin-editor-ui`, `reyin-mobile-host` | The editor state, UI components, target abstraction and the native host of the mobile app |
| Bindings and tools | `reyin` (facade), `reyin-ffi`, Dart/Node/Python bindings, `reyind`, `reyin-cli` | Public surfaces |
| Automation and batch | `reyin-data`, `reyin-batch`, `reyin-flow`, `reyin-hooks` | Tabular input and label packs, batch planning and the batch runner, automation flows, inbound webhooks, polling and the guarded outbound client |
| Services | `reyin-core`, `reyin-ipp`, `reyin-sync`, `reyin-connect` | Jobs and recovery, driverless printing, multi-device sync, outbound connection to a remote print relay |
| Channel policy and local-start proof | `reyin-channel`, `reyin-local-origin` | The endpoint policy, TLS 1.3 builders and the one certificate pin module that every network crate uses; the unforgeable proof that a person started a batch from a local file. Neither depends on any Reyin crate except `reyin-model` |
| Content | `reyin-render`, `reyin-templates`, `reyin-qr`, `reyin-formats`, `reyin-pdf` | Turn documents into 1-bit rasters |
| Drivers | `reyin-driver-*`, `reyin-profiles` | Turn rasters into printer languages; printer data |
| Transports | `reyin-transport-usb`, `-bt-classic`, `-ble`, `-tcp`, `reyin-sim` | Move bytes |
| Foundation | `reyin-model`, `reyin-paths` | Shared types and traits (the contract); the one rule that names the data folder |

The Dioxus editor (state, UI, target abstraction) lives in this workspace above the bindings layer.

Normal (non-dev) dependencies of the Automation and batch layer, from the `Cargo.toml` files: `reyin-data` uses `reyin-model` only; `reyin-flow` uses `reyin-model` only; `reyin-hooks` uses `reyin-flow`, `reyin-channel` and `reyin-model`; `reyin-batch` uses `reyin-data`, `reyin-templates`, `reyin-qr` and `reyin-model`, and `reyin-core` behind its `core` feature. `reyin-channel` uses `reyin-model` only, and `reyin-local-origin` has no Reyin dependency at all. `reyin-core`, `reyin-ipp`, `reyin-sync` and `reyin-connect` use `reyin-channel` or `reyin-local-origin` from the row below them, which is why those two crates sit in their own row below Services and not in the Automation row. In the Foundation row, `reyin-paths` has no Reyin dependency either (on Windows only, `dirs`); `reyin-core` uses it, and so does the editor's native build.

Three normal edges still point up the table, so "own layer or below" has exactly these exceptions: `reyin-templates` has an optional edge to `reyin-data` (feature `import-compat`, the deprecated `import` shim), `reyin-transport-ble` uses `reyin-profiles`, and `reyin-connect` uses the `reyin` facade. Dev-dependencies are not counted: `reyin-data` uses `reyin-templates` and `reyin-flow` in its tests only.

## Main design choices

| Choice | Reason |
| --- | --- |
| Drivers are pure (`«pure»`: raster + options → bytes, bytes → status) | Testable with golden files and no hardware; reusable over any transport |
| One actor task per printer | No locks across awaits; jobs on different printers run in parallel |
| Everything streams in bands | A 2 m continuous label never sits in memory |
| Journal before first byte; confirm per label | Jobs survive crashes, power loss and unplugging without silent duplicates |
| The preview is the print | The editor shows the exact 1-bit raster from `reyin-render` |
| QR codes never below ECC M; whole-dot modules; decode-verify before print | Codes that print are codes that scan |
| E2E-encrypted CRDT sync, hub as store-and-forward | Offline-first multi-device use; a rented VPS or SaaS cannot read customer data |
| Data, not code, for printer models | New printers need a TOML profile, not a release |
| MIT OR Apache-2.0 code, CC0 data, permissive third-party assets | Any app can embed Reyin |

## State ownership

This page records layers and design choices; each crate's own state is owned in its crate page. The one shared rule it names:

| Concept | Single owner | Who reads it, through which interface | Existing equivalents searched | Second owner |
| --- | --- | --- | --- | --- |
| Which folder is the data folder (the flag, else `REYIN_DATA_DIR`, else the platform default) | `reyin-paths` (its crate page) | `reyin-cli` through `reyin_core::paths`; the editor's native build directly | `rg -n "REYIN_DATA_DIR\|var/lib/reyin" bins/ crates/` finds the rule itself, `reyin-cli`'s flag text, `reyind`'s `config.rs`, the service's packaging files (example configuration, container file, systemd unit) and tests; no other program resolves the folder | `reyind` still resolves its own folder: the configuration file's `data_dir` (default: its own copy of the service default), then `REYIN_DATA_DIR`, then its `--data-dir` flag; in service mode it refuses the variable and the flag and takes the folder from the configuration file only. A test in `reyind` pins its default to the rule's answer on Linux and macOS (Windows differs until the service builds there), and an editor test checks that the service still reads the same variable; the copy and these reads go when the service asks the rule itself |

## Where to go next

- Each standard and format: [docs/standards/](../standards/README.md)
- Building and using it: [docs/guides/](../guides/README.md)
- Known security limits: [KNOWN-ISSUES.md](../../KNOWN-ISSUES.md)
