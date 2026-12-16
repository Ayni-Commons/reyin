# Getting started

Pick the row that sounds like you. Each path is short and ends with something that
runs. Nothing here needs a printer: the examples use Reyin's built-in printer
simulator.

| I want to… | Go to |
| --- | --- |
| Design a label and print it, with the Reyin editor | [Path 1: the editor](#path-1-the-editor) |
| Print labels from a spreadsheet or from a terminal | [Path 2: spreadsheet and terminal](#path-2-spreadsheet-and-terminal) |
| Share a label printer with other computers on my network | [Path 3: share a printer](#path-3-share-a-printer-on-the-network) |
| Print automatically, for example when an order is paid | [Path 4: automation](#path-4-automation) |
| Use Reyin from Rust code | [Path 5: Rust library](#path-5-rust-library) |
| Use Reyin from Node.js, Python or Dart | [Path 6: other languages](#path-6-nodejs-python-and-dart) |
| Use a real printer | [Using a real printer](#using-a-real-printer) |

Reyin is an alpha (`0.1.0-alpha.3`). The commands on the simulator paths were run on a
Mac. A step that says it was not run was not.

## Install the command-line tool

Paths 2, 3, 4 and 5 use the `reyin` command. Install it one of two ways.

**From crates.io.** You need Rust: install it with [rustup](https://rustup.rs/). The
version number is needed because this release is an alpha.

    cargo install reyin-cli --version 0.1.0-alpha.3 --locked

This puts `reyin` in `~/.cargo/bin`. To install somewhere else, add `--root DIR`; the
program is then `DIR/bin/reyin`.

**From source.** Clone the repository, then build:

    git clone https://github.com/Ayni-Commons/reyin.git
    cd reyin
    cargo build --release --locked -p reyin-cli

The program is `target/release/reyin`. The examples below write plain `reyin`; run
`export PATH="$PWD/target/release:$PATH"` once in the same terminal to make that work.

Check it:

    reyin --version
    reyin --help

The version line reads `reyin 0.1.0-alpha.3`. The help lists every command, among them
`discover`, `print`, `render`, `qr`, `template`, `batch`, `serve`, `setup` and `sim`.

## Try it without a printer

The simulator is a pretend printer inside the program. The `--sim` flag turns it on.
The `--data-dir` flag keeps this demo in its own folder, so it never mixes with
printers you may already have set up. Without it, a computer that already knows several
printers cannot tell which one you mean and stops (exit 2).

    reyin --sim --data-dir try-data discover
    reyin --sim --data-dir try-data status

Both print one line, a simulated Zebra ZD421, idle. Now make a label from a built-in
template, and print it:

    reyin template list
    reyin template new --from builtin:asset-tag --out tag.rylabel
    printf 'asset_id,owner\nAT-0001,Front desk\nAT-0002,Workshop\nAT-0003,Store room\n' > tags.csv
    reyin render tag.rylabel --data tags.csv --out tag.png
    reyin --sim --data-dir try-data print --wait tag.rylabel --data tags.csv
    reyin --sim --data-dir try-data jobs --all

`template list` shows twenty built-in templates. `template new` writes a label
document (a `.rylabel` file). `render` draws a picture of each label, `tag.png`,
`tag-0002.png` and `tag-0003.png`: open them to see the labels. `print` sends one label
per row of the spreadsheet to the simulator, and `--wait` holds until the job is done;
its output is the job id and `completed`. The exit codes, for a job that does not
finish well, are listed in [cli](cli.md#exit-codes).

You can also print a picture file. This one is in the repository, so it needs the
source checkout:

    reyin --sim --data-dir try-data print --wait --media 4x6 tests/fixtures/inputs/gradient_400x300.png

`--media WIDTHxLENGTH` is in inches and is needed when the file has no size of its own.

## Path 1: the editor

The Reyin editor is a desktop app: you lay out a label, fill in text, a QR code or a
barcode, and print it, starting from a ready-made template if you like. The [editor guide](editor.md) covers using it; this page only gets the app running.

**macOS (Apple silicon).** Download `Reyin-0.1.0-alpha.3-macos-arm64.zip` and
`SHA256SUMS` from the [releases page](https://github.com/Ayni-Commons/reyin/releases/tag/v0.1.0-alpha.3),
into one folder. Then, in that folder:

    shasum -a 256 -c SHA256SUMS --ignore-missing
    unzip Reyin-0.1.0-alpha.3-macos-arm64.zip

The first line must say `OK`. The app, `Reyin.app`, is signed only with an ad-hoc
signature and is not notarized by Apple, so macOS blocks its first start. Move it to
`/Applications`, try to open it once, then open System Settings, Privacy & Security,
and choose Open Anyway next to the message about Reyin. Do this only after the checksum
said `OK`. The other way is one command in Terminal, which removes the "downloaded from
the internet" mark:

    xattr -dr com.apple.quarantine /Applications/Reyin.app

What was tried for this page: the checksum, `unzip`, `codesign` (ad-hoc), `spctl`
(rejected) and `xattr` on a copy of the app. Moving the app to `/Applications`, Open
Anyway and launching it were not run.

**Linux.** The release has a tarball for x86_64 and for aarch64. It needs WebKitGTK 4.1,
GTK 3 and libxdo 3. The [README of the public repository](https://github.com/Ayni-Commons/reyin#readme) has a cheat sheet with the
install line for each supported distribution. These steps were not run here: this was
a Mac.

**From source.** This builds the editor from source:

    cargo run --release --locked -p reyin-editor-ui --features desktop

On Linux, install the build packages first; the [README of the public repository](https://github.com/Ayni-Commons/reyin#readme) lists
them. This build is large and was not run for this page.

## Path 2: spreadsheet and terminal

You have a spreadsheet, one row per label. First check that the CLI is installed, then
follow [Try it without a printer](#try-it-without-a-printer) to the end of the template
example. Then ask Reyin which template fits your columns, look at what would print, and
print:

    reyin --sim --data-dir try-data batch match tags.csv
    reyin --sim --data-dir try-data batch plan tags.csv --template tag.rylabel --accept-proposal
    reyin --sim --data-dir try-data batch run tags.csv --template tag.rylabel --accept-proposal --yes
    reyin --sim --data-dir try-data jobs --all

`match` ranks the templates and says which column feeds which variable. `plan` prints
what would happen and changes nothing. `run` prints the batch; its last line reads
`3 printed, 0 failed, 0 unknown, 0 skipped`, and `jobs --all` then shows the batch's
print job. Without `--yes`, `run` needs a terminal to confirm; with none it refuses
(exit 1). The confirmation question itself was not run here. `--yes` skips the question,
so use it in scripts only when you mean it. `--accept-proposal` uses the column match from `match` and works only when that
match is strong. For the other cases, `--mapping FILE` and `--preset ID`, and for
what to do when a batch pauses, see the [batch guide](batch.md) and the `batch` section of [cli](cli.md#batch).

A QR code on its own:

    reyin qr url url=https://reyin.net --out qr.svg --check

`--check` makes sure the symbol can be read back, including a small growth of the dots
when it is printed. Other formats (`wifi`, `vcard`, `email`, `sms`, `geo` and more) are
listed in `reyin qr --help`; each needs its own fields.

## Path 3: share a printer on the network

`reyin serve` makes a printer look like a standard network printer (IPP) to other
computers. Start it with the simulator, and in a second terminal look at it:

    reyin --sim --data-dir try-data serve --bind 127.0.0.1:8631
    curl http://127.0.0.1:8631/

The server prints `serving IPP on [127.0.0.1:8631]` and stays in the foreground until
you press Ctrl-C. The `curl` line returns a small web page that says "Printer is
accepting jobs." The address `127.0.0.1` can be reached only from this computer. This
mode is for trying things; it is not a public service. For a long-running setup see
[services](services.md) and [daemon](daemon.md).

## Path 4: automation

Automation (flows, such as "print a label when an order is paid") runs in the
background service `reyind`, not in the `reyin` command. Install it the same way as the
command:

    cargo install reyind --version 0.1.0-alpha.3 --locked

This was not run for this page. Then read [flows](flows.md) before you turn anything on:
it explains what a flow keeps, what happens after a restart and what needs your
approval. [daemon](daemon.md) covers the service itself.

## Path 5: Rust library

The Rust crate is `reyin`. In your own project:

    cargo add reyin@0.1.0-alpha.3 --features sim,blocking,drivers-zpl

To see a complete program, run the example from the source checkout:

    cargo run -p reyin --example sim-print --features "sim blocking drivers-zpl"

The example builds a manager with a simulated Zebra printer, prints one label and
checks that the job completed. When it works it prints `sim-print: 1 label printed on the simulator` and the exit code is 0.
Its code is `crates/reyin/examples/sim-print.rs`. The library API is in
[rust-library](rust-library.md).

## Path 6: Node.js, Python and Dart

The bindings are in the repository, in `bindings/`. They are not published to npm, PyPI
or pub.dev yet, so you build them from source. They expose the manager, printers and
jobs; the label renderer and templates are not in them. The steps for each language,
with their limits, are in [bindings](bindings.md). Those steps were not run for this
page.

## Using a real printer

On the Mac used for this page, no printer was connected. What was checked: on a
computer with no printer, `reyin setup inspect --transport usb` and
`reyin setup inspect --transport tcp` each print `no printers found`.

- `reyin setup inspect` lists the printers it finds and the profile it thinks fits each
  one. `reyin setup apply --transport KIND --address ADDRESS --profile ID` registers
  one. `reyin setup list` shows the registered printers.
- `reyin add` registers a printer by address when you already know it, for example
  `reyin add --transport tcp --address 10.0.0.5:9100 --profile zebra-zd421-203`.
- Which printers work, and how far each one has been tested, is in
  [supported-printers](supported-printers.md). A hardware report helps: see the
  [printer index](printer-index.md).
- On macOS, `reyin discover` and `reyin print` without `--sim` also look for
  Bluetooth printers. macOS ends a program that uses Bluetooth when the app that started
  it (a terminal, an editor, an agent) has no Bluetooth permission, so reyin checks it first
  in a short child process. If Bluetooth is not available, reyin prints one line
  (`reyin: Bluetooth skipped: ...`) with the reason and goes on with USB and TCP; with
  `--transport ble` alone it exits 5 with that reason. To use Bluetooth, run reyin from
  Terminal and allow it in System Settings, Privacy & Security, Bluetooth.

## Where next

- [cli](cli.md): every command, flag and exit code.
- [rust-library](rust-library.md): the library API.
- [bindings](bindings.md): Node.js, Python and Dart.
- [daemon](daemon.md) for `reyind`, [services](services.md) for IPP, sync and the
  connector, [flows](flows.md) for automation.
- [supported-printers](supported-printers.md): what has been tried on real devices.
