# Changelog

All notable changes to Reyin are listed here, newest first. Each release has its own section. Reyin is in alpha: interfaces, command-line options and file formats can change between alpha releases without a migration path. What is known to be missing or limited is in [KNOWN-ISSUES.md](KNOWN-ISSUES.md).

## Unreleased

Nothing yet.

## v0.1.0-alpha.2

The second public pre-release. It fixes the problems found by the security and accessibility reviews of the first alpha, moves the multi-tenant parts of the sync hub out of this repository, and prepares the crates for publication on crates.io.

### Breaking changes

- **Sync hub.** The multi-tenant hub, the PostgreSQL hub store and ticket verification by JWKS are no longer part of this repository. A hub run by `reyind` serves one workspace, stores its data in SQLite and admits devices by its signed device roster. A `postgres://` or `postgresql://` hub database, and the removed `[hub]` options such as `auth_jwks`, now stop `reyind` at start with a clear message that does not repeat the database address. In `reyin-channel`, `ChannelKind::Jwks` is gone. Tools that run a hub elsewhere can reuse the hub's connection checks, which are now public in a narrow form.

### Security

- **IPP listener.** The local IPP print queue now refuses requests that come from a web page (any `Origin` header) or that ask for a name it does not accept for this computer (by default `localhost`, `127.0.0.1` and `[::1]`), before it reads them. This closes a path where a page that won a DNS rebinding race could print, cancel and list jobs.
- **Dependencies.** The signature and key-exchange crates moved to `ed25519-dalek` 3 and `x25519-dalek` 3, with `curve25519-dalek` 5.1.0, past advisory RUSTSEC-2026-0620. See [KNOWN-ISSUES.md](KNOWN-ISSUES.md).
- **Local print server.** `reyin-server` checks the `Host` header on every route, so only loopback names reach it.

### Editor

- **Screen readers.** Every element on the label has a name a screen reader can speak (kind, text, layer, locked), the elements are reachable with Tab and the arrow keys without changing the selection (Space or Enter selects the focused element, Shift with an arrow key extends the selection), and the Properties panel says "Editing 1 of N" when several elements are selected.
- **Saved printers.** Printers saved in Settings can be chosen in the batch printer list and on the Print screen.
- **Batch errors.** A file whose rows are all refused now lists each row with its reason, and a paused batch says how to continue it. After paper out, "Continue printing" resumes the held job.
- **Toolbar.** The toolbar stays on one row: items can be shown or hidden, a compact mode shortens them, and what does not fit goes into a "More" menu.
- **Web and phones.** The web editor's first screen says which features need the desktop app. On iPhone and iPad the page no longer zooms when a text box takes focus, and a print server address is no longer capitalised by the keyboard.
- **Fixes.** Multiline variables keep their line breaks; checkboxes keep their size; the queue summary writes each count once; the print preview no longer drops pixel rows of small text.

### Printing and templates

- **Conditional elements.** An element whose print condition holds is now drawn; before, every conditional element was dropped from filled-in labels.
- **IPP default media.** A job sent over IPP without a media size uses the queue's default media, and a refused or failed job reports why.
- **Demo printers.** `reyin-server` lists its simulated printers at `GET /printers`, and the web Print screen offers them by name.

### Packages

- **Licence fields.** The npm, PyPI, CocoaPods and Dart package manifests say `MIT OR Apache-2.0`, the same licence as the code.
- **crates.io readiness.** Each publishable crate now builds on its own, as crates.io builds it; `reyin-core` no longer needs its `render` feature to compile. The crates are prepared for publication on crates.io, and the release notes say whether this version is published there; npm, PyPI and pub.dev packages are not published yet.
- **Versions.** `scripts/check-versions.py` keeps the binding versions equal to the workspace version.

### Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md) now describes how changes are reviewed, how releases are made and how contributions are brought into the project.
- The README, in all three languages, has a Linux cheat sheet: the run-time libraries the prebuilt Linux editor needs on Debian, Ubuntu and Fedora (`libxdo3` among them), the systems it does not support, the build packages, and what to do when the editor does not start. Thanks to [@suirindo](https://github.com/suirindo) for reporting the missing `libxdo3` in the [first alpha's feedback issue](https://github.com/Ayni-Commons/reyin/issues/1).
- The guides were brought up to date with the changes above.

### Attached to the release

The same kinds of files as v0.1.0-alpha.1: the macOS app for Apple silicon (ad-hoc signed, not notarized), the Linux desktop editor and the Linux C library for the architectures listed on the release page, the source archive and `SHA256SUMS`.

## v0.1.0-alpha.1 (2026-12-01)

The first public release, published as a pre-release. It is distributed as source code, with some prebuilt binaries attached to the release page.

### What is in it

- **Label editor.** A desktop editor for laying out labels with text, barcodes, QR codes, images and shapes, starting from built-in templates or from scratch, and filling labels from tabular data such as CSV files.
- **Printing.** Drivers for label printers that speak ZPL, TSPL, ESC/POS, EPL and CPCL, and the Brother QL, Brother P-touch, DYMO LabelWriter and Niimbot protocols, over USB, Bluetooth and the network, plus a built-in printer simulator that needs no hardware.
- **Command-line tool.** `reyin` prints single labels and batches.
- **Local service.** `reyind` is a small service that listens for print requests on the local machine.
- **Libraries.** A Rust library (`reyin`), a C interface (`reyin-ffi`) and bindings for Node.js, Python and Dart/Flutter, giving developers the renderer, the printer drivers, templates, QR codes and data merge.
- **Printer profiles and templates.** Built-in printer profiles and label templates, released as public domain (CC0-1.0).
- **Documentation.** Guides, the printer index, protocol and file format notes, and the architecture overview in `docs/`. The licensing overview and the README are also available in Português (Brasil) and Italiano, as unofficial translations.

### Attached to the release

- An unsigned macOS app for Apple silicon (arm64), ad-hoc signed and not notarized. Gatekeeper blocks its first launch; the README explains how to open it after checking the checksum.
- The Linux desktop editor for x86_64 and aarch64.
- The Linux C library, with its header, for x86_64 and aarch64.
- The source archive.
- `SHA256SUMS`, with the checksums of the files above.

### Known limits

- Most printer behaviour has been tested on the built-in simulator rather than on real devices. The [supported printers](docs/guides/supported-printers.md) guide says what has been tried on hardware.
- No installers, no signed binaries and no Windows binaries.
- Nothing is published to crates.io, npm, PyPI or pub.dev yet; build from source.
- Hosted continuous integration is not run for this repository at present; the checks are local, see [CONTRIBUTING.md](CONTRIBUTING.md).
- One security limit is open and described in full in [KNOWN-ISSUES.md](KNOWN-ISSUES.md): in the default mode, any program running as the same operating-system user as `reyind` can read its data and control token and drive it.
