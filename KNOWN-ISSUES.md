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

### Dependency advisory RUSTSEC-2026-0620 (open, under review)

The dependency tree contains `curve25519-dalek` 4.1.3, which is named by advisory RUSTSEC-2026-0620. The advisory concerns that crate's AVX-512 code path on x86-64, which can compute wrong results for some operations.

Our current reading is that this code path is compiled only with a nightly Rust compiler, while this repository pins a stable toolchain in `rust-toolchain.toml`, so builds made with the pinned toolchain should not contain it. This reading has not been confirmed by a test on AVX-512 hardware. The fixed release of the crate is a major version that also requires major updates of related crates, and that migration has not been done.

Until it is, `cargo deny check` reports this advisory. If you build with a nightly compiler for an x86-64 processor with AVX-512, treat signature verification as affected.

### Other open security work

The threat model lists protections that are designed but not built yet. Do not assume a protection exists unless a guide in `docs/guides/` describes it as built. Notable limits:

- PDF input is not sandboxed. Source comments and build checks call this limit AR-1. The optional PDFium fallback of developer builds runs in a worker process under the same user, which isolates crashes and nothing more. Treat PDFs from untrusted sources with care.
- The daemon's network features (webhooks, remote control, the IPP queue beyond the local machine) are meant for the local machine or a trusted network. Read the [daemon guide](docs/guides/daemon.md) before you change the defaults.

## Hardware and platforms

- Most drivers are verified against the simulator only. Real-device results exist for a small number of printers: see [supported printers](docs/guides/supported-printers.md).
- Evidence from real machines is still thin, on Windows and Linux in particular.
- Tests for printer protocols the maintainers have no hardware for are known to be missing. Reports with real devices are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## Project

- Nothing is published to crates.io, npm, PyPI or pub.dev yet. Build from source.
- No signed binaries or installers are provided.
- Interfaces, command-line options and file formats can change between alpha releases without a migration path.
- Hosted continuous integration is not run at present. Releases are checked with the local commands in `scripts/ci-local.sh`.
