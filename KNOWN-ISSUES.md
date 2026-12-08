# Known issues in the alpha

This page lists limitations that are known, open and worth knowing before you use Reyin. It is curated by hand and is not a complete list of every defect.

## Security

### Same-user access to the daemon in the default mode (threat T142, High, open)

**Any program that runs as the same operating-system user as `reyind` can read the daemon's data directory and its control token, and can then drive the daemon.**

In the default single-user desktop mode the data directory, the control socket and the control token all belong to the person who runs `reyind`. Their permissions keep other users of the machine out. They do not keep out malware, or any other program, running as that same person. Such a program can read the token, call the control interface (start prints and batch runs, subject to the confirmation rules), and read what the daemon stores, for example orders received by webhook and secret files that the user can read. The daemon's secrets are not kept in the operating system's keychain: they come from the environment or from a file only the user can read.

This cannot be fixed inside the default mode, because the operating system does not separate programs of one user from each other. It is rated High and is **not accepted**: it stays open.

What exists today:

- On Linux, an opt-in **service-user mode** runs `reyind` under its own system account, so a program running as you cannot read the daemon's data. See the [service-user guide](docs/guides/service-user.md). It has been checked in a container lab, not yet on a full real host. Programs of a person who is allowed to use the service can still read the group-readable control token and call the control interface; that residual is also open.
- Further hardening of the Linux service unit (a system-call filter and a device allow list) is planned.
- macOS and Windows have no equivalent mode yet.

What to do: do not run the daemon under an account that also runs software you do not trust; do not expose its ports beyond the machine unless you have read the [daemon guide](docs/guides/daemon.md); on Linux servers prefer the service-user mode.

### Dependency advisory RUSTSEC-2026-0620 (resolved by upgrade)

Advisory RUSTSEC-2026-0620 names the AVX-512 code path of `curve25519-dalek` (all versions up to 5.0.0), which can compute wrong results for some operations on an attacker-chosen point. Earlier alpha builds contained version 4.1.3 through the signature and key-exchange crates `ed25519-dalek` 2 and `x25519-dalek` 2, and for 4.1.3 the advisory text says that code path needs a nightly compiler together with AVX-512 support in the CPU; the shipped builds use the pinned stable toolchain. Nightly-built fuzz and sanitizer runs could have used it; they are not shipped. From 5.x the AVX-512 code can also be compiled on a stable compiler when the AVX-512 target features are enabled (for example `-C target-cpu=native`); in 5.1.0 that is the patched code.

The dependency tree now uses `ed25519-dalek` 3.0.0, `x25519-dalek` 3.0.0 and `curve25519-dalek` 5.1.0, the patched release, and `cargo deny check` reports no advisory. The tests pass with the new versions; the AVX-512 path itself has not been exercised on AVX-512 hardware.

### Other open security work

The threat model lists protections that are designed but not built yet. Do not assume a protection exists unless a guide in `docs/guides/` describes it as built. Notable limits:

- PDF input is not sandboxed. Source comments and build checks call this limit AR-1. The optional PDFium fallback of developer builds runs in a worker process under the same user, which isolates crashes and nothing more. Treat PDFs from untrusted sources with care.
- The daemon's network features (webhooks, remote control, the IPP queue beyond the local machine) are meant for the local machine or a trusted network. Read the [daemon guide](docs/guides/daemon.md) before you change the defaults.
- With the default settings, the IPP print server accepts only printer addresses that use `localhost`, `127.0.0.1` or `[::1]`; another name for this computer, such as its network name, is refused. Use one of the three, as the [daemon guide](docs/guides/daemon.md) shows.

## Editor

- Bluetooth printers saved in Settings are not offered in the batch printer list, because batch runs do not print over Bluetooth yet. Network printers saved in Settings are offered.
- The prebuilt Linux editor needs libxdo 3. Arch Linux and openSUSE Tumbleweed ship libxdo 4, so the prebuilt editor does not start there; build it from source. See the Linux cheat sheet in the [README](README.md#linux-cheat-sheet).

## Hardware and platforms

- Most drivers are verified against the simulator only. Real-device results exist for a small number of printers: see [supported printers](docs/guides/supported-printers.md).
- Evidence from real machines is still thin, on Windows and Linux in particular.
- Tests for printer protocols the maintainers have no hardware for are known to be missing. Reports with real devices are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## Project

- npm, PyPI and pub.dev packages are not published yet; build those bindings from source. The Rust crates are prepared for crates.io from this alpha on.
- No signed binaries or installers are provided.
- Interfaces, command-line options and file formats can change between alpha releases without a migration path.
- The dependency audit records (`cargo vet`, in `supply-chain/`) are incomplete: unreviewed crates are listed as exemptions, and exemptions for crates that parse untrusted input or do cryptography are waiting for a maintainer decision. `cargo vet --locked` does not pass until then.
- Hosted continuous integration is not run at present. Releases are checked with the local commands in `scripts/ci-local.sh`.
