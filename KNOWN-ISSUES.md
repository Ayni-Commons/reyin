# Known issues in the alpha

This page lists limitations that are known, open and worth knowing before you use Reyin. It is curated by hand and is not a complete list of every defect.

Every item below has a **status** and a **source**. Statuses: *open* (known, not fixed), *reduced* (partly fixed, the rest is open), *off by default* (the risky feature is switched off until you turn it on), *not tested* (no result exists yet), *resolved* (kept for the record). A risk rated High is never marked as accepted: it stays open until it is fixed or its position is decided by the maintainers in public.

## Security

### Same-user access to the daemon in the default mode (threat T142, High, open, reduced)

**Any program that runs as the same operating-system user as `reyind` can read the daemon's data directory and its control token, and can then drive the daemon.**

In the default single-user desktop mode the data directory, the control socket and the control token all belong to the person who runs `reyind`. Their permissions keep other users of the machine out. They do not keep out malware, or any other program, running as that same person. Such a program can read the token, call the control interface (start prints and batch runs, subject to the confirmation rules), and read what the daemon stores, for example orders received by webhook and secret files that the user can read. Apart from the macOS control token described below, the daemon's secrets are not kept in the operating system's keychain: they come from the environment or from a file only the user can read.

Status: open and reduced; not accepted. A maintainer decision on its position for the beta release is pending. Source: the [daemon guide](docs/guides/daemon.md#same-user-access-in-the-default-mode-t142).

This cannot be fixed inside the default mode, because the operating system does not separate programs of one user from each other. It is rated High and is **not accepted**: it stays open.

What exists today:

- On macOS, `reyind` keeps the control token in your login keychain instead of a file in the data directory, so a program that only reads your files does not find it, and another program that asks the keychain for it gets the system's prompt. A program you allow, a program that takes the daemon's socket before it starts, and the rest of the data directory are not covered; the [daemon guide](docs/guides/daemon.md#same-user-access-in-the-default-mode-t142) lists what stays open.
- On Linux, the packaged service runs `reyind` in the **service-user mode**, under its own system account, so a program running as you cannot read the daemon's data. See the [service-user guide](docs/guides/service-user.md). It has been checked in a container lab, not yet on a full real host. Programs of a person who is allowed to use the service can still read the group-readable control token and call the control interface; that residual is also open.
- Further hardening of the Linux service unit (a system-call filter and a device allow list) is planned.
- macOS and Windows have no service-user mode; Windows has no control channel yet.

What to do: do not run the daemon under an account that also runs software you do not trust; do not expose its ports beyond the machine unless you have read the [daemon guide](docs/guides/daemon.md); on Linux servers prefer the service-user mode.

### Dependency advisory RUSTSEC-2026-0620 (resolved by upgrade)

Status: resolved. Source: the advisory text and `cargo deny check`.

Advisory RUSTSEC-2026-0620 names the AVX-512 code path of `curve25519-dalek` (all versions up to 5.0.0), which can compute wrong results for some operations on an attacker-chosen point. Earlier alpha builds contained version 4.1.3 through the signature and key-exchange crates `ed25519-dalek` 2 and `x25519-dalek` 2, and for 4.1.3 the advisory text says that code path needs a nightly compiler together with AVX-512 support in the CPU; the shipped builds use the pinned stable toolchain. Nightly-built fuzz and sanitizer runs could have used it; they are not shipped. From 5.x the AVX-512 code can also be compiled on a stable compiler when the AVX-512 target features are enabled (for example `-C target-cpu=native`); in 5.1.0 that is the patched code.

The dependency tree now uses `ed25519-dalek` 3.0.0, `x25519-dalek` 3.0.0 and `curve25519-dalek` 5.1.0, the patched release, and `cargo deny check` reports no advisory. The tests pass with the new versions; the AVX-512 path itself has not been exercised on AVX-512 hardware.

### PDF input is not sandboxed (threat AR-1, High, off by default)

Status: off by default; the High risk stays open for anyone who turns PDF input on, and a maintainer decision on its position for the beta release is pending. It is not accepted. Source: the [daemon guide](docs/guides/daemon.md) and the [PDF standard](docs/standards/pdf.md).

PDF input is not sandboxed, so it is off by default. Source comments and build checks call this limit AR-1. The daemon, the CLI, the C ABI and the bindings refuse PDF files until you turn PDF input on (`[pdf] input = true` or `REYIN_PDF_INPUT=1` for `reyind`, `--pdf-input` for `reyin`, `pdf_input` / `pdfInput` for the bindings); IPP clients then print through PWG or URF raster. When it is on, the hayro renderer (written in Rust, but some of its dependencies use `unsafe` code) runs in a worker process under the same user in the daemon and the CLI, and in your own process in the bindings and the app; the optional PDFium fallback of developer builds runs in the same kind of worker. That isolates crashes and nothing more. Turn PDF input on only for PDFs you trust. A sandboxed worker is planned and not built.

### Other open security work

Status: open. Source: the threat model, which lists the protections that are designed and not built yet.

The threat model lists protections that are designed but not built yet. Do not assume a protection exists unless a guide in `docs/guides/` describes it as built. Notable limits:

- The daemon's network features (webhooks, remote control, the IPP queue beyond the local machine) are meant for the local machine or a trusted network. Read the [daemon guide](docs/guides/daemon.md) before you change the defaults.
- With the default settings, the IPP print server accepts only printer addresses that use `localhost`, `127.0.0.1` or `[::1]`; another name for this computer, such as its network name, is refused. Use one of the three, as the [daemon guide](docs/guides/daemon.md) shows.
- Status reduced (Low): Printer connections over the raw TCP transport are limited to this computer's own addresses and private or link-local network addresses, checked again when the connection is made, so a saved printer record that was edited by hand, synced or imported cannot point it at a public address. A loopback address is accepted only on the usual printer ports. A printer on a public address is refused. The link itself is still plaintext, as described in the threat model. Source: the threat model.
- Status mitigated, investigating: malformed sync data could stop the sync worker; now contained. A stored sync item that cannot be read is skipped when the workspace opens and the client is told, instead of the open failing. Not every build is covered by the guard yet.

### Other open security findings (Medium and Low)

Status: open or investigating; none is a critical flaw. Source: the threat model.

- **Printer links are not encrypted.** Labels sent to a printer over raw TCP (port 9100), LPD or plain `ipp` can be read or altered by anyone on the network path, and any machine that can reach the printer's port can print. The editor on a phone does the same to local-network addresses. What to do: use a trusted network, prefer `ipps` where the printer offers it, and do not send sensitive labels over a plaintext link. Encrypted links and a refusal of sensitive jobs over plaintext are designed and not built.
- **Other computers on the local network.** A computer on the same network can send print requests to an IPP queue that is open beyond this machine, and can pretend to be a printer by copying its mDNS announcement. What to do: keep the IPP queue on the local machine (the default) and check a printer's address before you print sensitive labels.
- **Bluetooth.** A nearby device can pretend to be a printer, and the traffic between a computer and a Bluetooth or serial printer can be sniffed. What to do: pair printers in a place you trust.
- **Sync workspace key.** The sync client keeps the workspace key unwrapped in the metadata of its local SQLite database; anyone who can read that file can read the key. What to do: keep the data folder private, as for the other secrets.
- **Daemon privileges.** `reyind` runs with the rights of the account that starts it, and a flaw in a parser of untrusted input would run with those rights. On Linux the service-user mode narrows this; see above.
- **Mobile editor.** The editor's framework delivers edits over a WebSocket on `127.0.0.1` at a random port, protected by a long key, so another app on the same phone could try to connect to it; the app sandbox limits this. The framework could also open the system browser for a link past the page's content security policy; a patch removes that on iOS, and it is not yet confirmed on a real phone.
- **Patched dependencies.** Six dependencies are patched inside this repository: five are patched for three security advisories, and one patch changes only how an iOS-only dependency is chosen and fixes no advisory. A program that uses the Reyin crates from crates.io does not receive these patches and builds the upstream crates as published.
- **Testing.** Fuzz targets exist but have not been run for the planned one hour each on the maintainers' machine, and not every protection in the threat model has a test of its own.

## Editor

Status: open, Low unless noted.

- The Date element cannot be bound to a data variable: it always prints today's date. What to do: put the date in a Text element as `{{date key "pattern"}}` and give the label a Date variable; a bound value wins over the variable's rule.
- A popup that opens near the edge of the Properties panel can be clipped by the panel. What to do: scroll the panel or widen it, then open the popup again.
- In the web editor, a connection that drops before the print server answers can leave it unclear whether the print server received the label. What to do: look at the print server's queue before you send it again.
- Bluetooth printers saved in Settings are not offered in the batch printer list, because batch runs do not print over Bluetooth yet. Network printers saved in Settings are offered.
- The prebuilt Linux editor needs libxdo 3. Arch Linux and openSUSE Tumbleweed ship libxdo 4, so the prebuilt editor does not start there; build it from source. See the Linux cheat sheet in the [README](README.md#linux-cheat-sheet).

### Label format

Status: the format is frozen as format 1 and these limits are open. Source: the [label format guide](docs/guides/label-format.md).

- The reader ignores a key it does not know, although the JSON Schema forbids unknown keys. A misspelt key is dropped without a warning the next time the label is saved.
- A frame of zero height passes validation in the library, but `reyin render` refuses it.
- There is no migration framework yet. The one migration that exists (the QR module floor) is described in the guide.

## Printing

Status: open.

- Most printer drivers are verified against the simulator only. Real-device results exist for a small number of printers: see [supported printers](docs/guides/supported-printers.md). Reports with real devices are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Tests for protocols the maintainers have no hardware for are known to be missing.
- Brother P-touch: unattended printing of values from batch files, webhooks or polling has been checked only on the emulator, never on a printer. The line format is taken from the vendor manual and could differ on real firmware, so print quality, and in the worst case the framing, may be wrong. What to do: try it on a test roll first, and report what you see.
- Raw-command jobs sent without a person at the keyboard are checked before they print, and a line that ends in an accented letter (for example `Café` before a line break in ESC/POS or CPCL) is refused. This is a known cost of the check. What to do: print such labels from the editor, or tell us how it affects you.
- After a hard stop in the middle of a job (power cut or cable pulled) with the printer still powered, the next label may have printed even though it was not counted. What to do: look at the roll, then choose to resume from the first unconfirmed label (which can print one label twice) or cancel the job.
- In a paused batch, releasing a connection can need a second try if the run reaches its print limit again before the confirmation arrives.
- `reyin batch run` can cut its refusal message short when the data directory path is very long, so the text may end before it says that the daemon holds the directory. The refusal itself is correct. What to do: use a shorter data directory path.
- Flows: a run that was already started when an older automation database was upgraded is not stopped by the upgrade; its flow is disabled, but the run can resume. What to do: cancel it with `flow cancel`. Two clients that edit or confirm the same flow at the same moment can overwrite each other's draft or confirmation; the editor re-reads the flow first, which makes this rare.

## Mobile

Status: open.

- **Android is not part of this release.** A build script exists for the Flutter plugin's Android native library, but it has not yet been run on an emulator or a device by the maintainers. The editor and Bluetooth printing on Android have not been built or run, and are not offered. Do not plan on Android for this release.
- Status not tested: the iOS editor was checked on simulators only: no physical iPhone or iPad run exists, and no printing over Bluetooth from a phone has been tried with a real printer (not tested). The Bluetooth bridge was tried with simulated radios.
- Status not tested: the dual-screen iPhone Duo simulator, in its three hinge postures, has not been checked.
- The Flutter plugin's iOS library supports Apple-silicon simulators and devices only; Intel-Mac simulators are not supported.
- Batch runs do not print over Bluetooth from a phone yet.

## Language bindings

Status: open, Low. Source: the [binding parity guide](docs/guides/binding-parity.md).

- Python: a call on a closed manager raises `ReyinError` with the code `E_INTERNAL`, where Node.js reports `E_CLOSED` and the C interface reports an invalid handle. A Python program cannot tell this misuse from an engine fault by the code alone.
- Node.js: an engine error code outside the declared `ErrorCode` type would reach the caller unchanged. No Node.js call returns one today; C and Dart report such codes as `E_INTERNAL`.
- Node.js does not offer every operation that the C interface does: the parity guide lists what is missing (about ten calls).
- Flutter on Windows and Linux does not bundle the native library: ship it beside the executable or set `REYIN_DART_LIB_PATH`.

## Release and install

- Status open (not published): build the bindings from source. The Rust crates are on crates.io from alpha.2 on. Source: the Node.js, Python and Dart binding READMEs under `bindings/`.
  - npm: the package is prepared and checked on macOS arm64 only. The Linux and Windows platform packages are not built yet, and nothing is on the registry. For a release pack, `node scripts/pack.js --npm-release` (in `bindings/node`) drops `"private": true` from the packed manifests; a normal pack keeps it.
  - PyPI: the wheel and source package pass `twine check` on macOS; the wheels for other platforms are not built yet, and the policy for Intel Macs is not settled.
  - pub.dev: the Dart package is not ready to publish. The Flutter plugin's native library is built from source (an XCFramework script for iOS, an NDK script for Android that has not yet been run on a device) and is not yet bundled in the package, and `reyin_types` must be published before `reyin`.
- Status open: no signed binaries or installers are provided, and no Windows binaries. The macOS app is ad-hoc signed and not notarized; Gatekeeper blocks its first launch (the README explains how to open it after checking the checksum).
- Status open: evidence from real machines is still thin, on Windows and Linux in particular.
- Status open: interfaces, command-line options and file formats can change between alpha releases without a migration path.
- Status open: the dependency audit records (`cargo vet`, in `supply-chain/`) are incomplete: unreviewed crates are listed as exemptions, and the exemptions for crates that parse untrusted input or do cryptography have been read in part; the ones not read in full stay exempt.
- Status open: hosted continuous integration is not run at present. Releases are checked with the local commands in `scripts/ci-local.sh`.
