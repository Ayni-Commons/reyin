<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/icons/brand/reyin-lockup-dark.svg">
    <img src="packaging/icons/brand/reyin-lockup-light.svg" alt="reyin" width="320">
  </picture>
</h1>

**Design and print dot-perfect thermal labels.**

Reyin (热印, "heat print") is a set of free, open-source tools for creating, editing and printing thermal labels. Use the Reyin label editor to lay out a label and print it, starting from ready-made templates for common uses, or fill a whole batch from a spreadsheet. If you are a developer, use Reyin's libraries to add label design and printing to your own application.

[Português (Brasil)](README.pt-BR.md) · [Italiano](README.it.md)

> **This is an early alpha (`v0.1.0-alpha.4`).** Things work, but they are young: most printer behaviour has been tested on Reyin's built-in printer simulator rather than on real devices, and formats and interfaces may still change. [KNOWN-ISSUES.md](KNOWN-ISSUES.md) lists what we know about. Feedback and printer reports are very welcome.

## What Reyin does

- **Create and edit labels.** The Reyin label editor (`crates/reyin-editor-core`, `crates/reyin-editor-ui`) designs labels with text, barcodes, QR codes, images and shapes, from scratch or from built-in templates, and fills them from tabular data such as CSV files.
- **Print labels on thermal printers.** Reyin drives label printers that speak ZPL, TSPL, ESC/POS, EPL, CPCL and the Brother QL, Brother P-touch, DYMO LabelWriter and Niimbot protocols, over USB, Bluetooth and the network. The command-line tool `reyin` (`bins/reyin-cli`) and the local service `reyind` (`bins/reyind`) print single labels and batches.
- **Integrate label printing into other software.** The Rust library `reyin` (`crates/reyin`), the C interface (`crates/reyin-ffi`) and the bindings for Node.js, Python and Dart/Flutter (`bindings/`) give developers the renderer, the printer drivers, templates, QR codes and data merge.

Hardware coverage is uneven. The [supported printers](docs/guides/supported-printers.md) guide says what has been tried on a real device and what has only run against the simulator.

## Download, build and run

Reyin is distributed as source code. A release can also attach prebuilt binaries: an unsigned macOS app (see below), the Linux C library (`.so` with its header) and the Linux desktop editor. There are no installers, no signed binaries, no Windows binaries and no phone app files for this alpha. The Rust crates are published on crates.io from alpha.2 on (the release notes say whether this version is there); npm, PyPI and pub.dev packages are not published yet.

1. **Get the source.** Clone the repository. Once a release is published, its source archive can also be downloaded from the [releases page](https://github.com/Ayni-Commons/reyin/releases).

   ```sh
   git clone https://github.com/Ayni-Commons/reyin.git
   cd reyin
   ```

2. **Install Rust.** Use [rustup](https://rustup.rs/); the toolchain version is pinned in `rust-toolchain.toml` and is selected automatically.

3. **Build the command-line tool and print on the simulator** (no printer needed):

   ```sh
   cargo build --release --locked -p reyin-cli
   ./target/release/reyin --version
   ./target/release/reyin --sim discover
   ./target/release/reyin --sim print --wait --media 4x6 tests/fixtures/inputs/gradient_400x300.png
   ```

4. **Build the label editor** (desktop):

   ```sh
   cargo run --release --locked -p reyin-editor-ui --features desktop
   ```

   On Linux the build needs your distribution's development packages for WebKitGTK 4.1, GTK 3, libxdo, D-Bus, udev and OpenSSL. On Debian and Ubuntu (the list the release builds use, on Debian 12):

   ```sh
   sudo apt install build-essential pkg-config clang cmake libwebkit2gtk-4.1-dev libgtk-3-dev libxdo-dev libdbus-1-dev libudev-dev libssl-dev
   ```

[Getting started](docs/guides/getting-started.md) continues from here. Hosted continuous integration is not run for this repository at present; the checks are local, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Prebuilt Linux editor

The Linux editor attached to a release is built for x86_64 and aarch64 and needs glibc 2.35 or later and a graphical desktop session. It also needs three run-time libraries: WebKitGTK 4.1, GTK 3 and libxdo 3. Desktop installs often have the first two; minimal and server installs usually have none of them, and the GTK and WebKitGTK packages do not pull in libxdo. The Linux C library needs only glibc 2.34 or later.

### Linux cheat sheet

| Distribution | Install the run-time libraries |
|---|---|
| Debian 12 and 13, Ubuntu 22.04 and 24.04 | `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libxdo3` |
| Fedora 42 | `sudo dnf install webkit2gtk4.1 gtk3 libxdo` |
| Arch Linux, openSUSE Tumbleweed | Not supported by the prebuilt editor: they ship libxdo 4, and the editor needs libxdo 3. [Build from source](#download-build-and-run). |
| Debian 11, Ubuntu 20.04 and other systems with glibc older than 2.35 | Too old for the prebuilt editor. [Build from source](#download-build-and-run). |

On each supported system listed, the packages were installed and `ldd` found every library the editor and the C library need, on x86_64 and aarch64; the editor was also started on Debian 13. Other distributions and derivatives may name the packages differently.

```sh
# Check your glibc version (the first line must say 2.35 or later)
ldd --version

# Check the files you downloaded, in the folder that holds them and SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS

# Unpack and start (replace <version> and <arch> with the file's own)
tar -xzf reyin-editor-<version>-linux-<arch>.tar.gz
./reyin-editor-<version>-linux-<arch>/reyin-editor

# List any library that is still missing (no output means none is)
ldd ./reyin-editor-<version>-linux-<arch>/reyin-editor | grep "not found"
```

| If the editor stops with | Do this |
|---|---|
| `libxdo.so.3: cannot open shared object file` | Install `libxdo3` (Debian, Ubuntu) or `libxdo` (Fedora). |
| `libwebkit2gtk-4.1.so.0` or `libgtk-3.so.0: cannot open shared object file` | Install the WebKitGTK 4.1 and GTK 3 packages from the cheat sheet. |
| `` version `GLIBC_2.35' not found `` | The system is too old for the prebuilt editor; build from source. |
| `Failed to initialize GTK` | There is no graphical session. Start the editor from a desktop session. To try it on a machine without a screen, install `xvfb` (Debian, Ubuntu) or `xorg-x11-server-Xvfb` (Fedora) and run `xvfb-run -a ./reyin-editor-<version>-linux-<arch>/reyin-editor`. |

## Unsigned macOS build

The macOS app attached to a release is ad-hoc signed and **not notarized** by Apple, so it is labelled unsigned. Gatekeeper blocks its first launch.

1. Before you open it, check the download against the SHA-256 checksums published with the release: `shasum -a 256 <file>`.
2. Unzip the download, then move `Reyin.app` to `/Applications` and try to open it once.
3. Open **System Settings > Privacy & Security** and choose **Open Anyway** next to the message about Reyin. The exact wording and place vary between macOS versions.

This skips Gatekeeper's check, so do it only after the checksum matches. Alternatively, clear the quarantine attribute in Terminal: `xattr -dr com.apple.quarantine /Applications/Reyin.app`.

## Where to go next

| You want to | Read |
| --- | --- |
| Use the CLI, the Rust library, the bindings or the daemon | [Guides](docs/guides/README.md) and the [cheatsheet](docs/guides/reyin-cheatsheet.svg) |
| Understand the system | [Documentation index](docs/README.md) and the [architecture overview](docs/architecture/overview.md) |
| Understand a protocol or file format | [docs/standards/](docs/standards/README.md) |
| Find or report a printer model | [Printer index](docs/guides/printer-index.md) |
| Contribute | [CONTRIBUTING.md](CONTRIBUTING.md) |
| Report a security problem | [SECURITY.md](SECURITY.md) |

## Who makes Reyin

Reyin is created and maintained by **Fernando Sanjar Mazzilli** and published under the [Ayni Commons](https://github.com/Ayni-Commons) organization on GitHub. Say hello, ask a question or ask for permission at contato@mazzilli.io.

## Licence

Reyin's code is free to use, change and share under your choice of the [Apache License 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT). Copyright 2026 Fernando Sanjar Mazzilli. Printer profiles and built-in templates are public domain (CC0-1.0). Bundled fonts, icons and patched dependencies keep their own licences: see [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) and [LICENSING.md](LICENSING.md).

Unofficial translations, for information: licensing overview in [Português (Brasil)](LICENSING.pt-BR.md) and [Italiano](LICENSING.it.md); licence texts in [docs/licensing/](docs/licensing/README.md).

## The Reyin name and logo

You are welcome to say that your project works with Reyin, to write about it, and to share unchanged copies under the Reyin name. The name Reyin™, the logo and the app icon belong to Fernando Sanjar Mazzilli and are not covered by the code licences, so that people can always tell the official Reyin apart from other versions. If you publish your own modified version, please give it its own name and icon. Not sure whether your use is fine? Just ask at contato@mazzilli.io. Details: [TRADEMARKS.md](TRADEMARKS.md) ([Português](TRADEMARKS.pt-BR.md), [Italiano](TRADEMARKS.it.md)).
