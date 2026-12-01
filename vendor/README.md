# Narrow dependency patches

These are copies of the exact crates.io archives listed in [provenance.json](provenance.json), verified against the original Cargo.lock SHA-256 before copying. Package versions and upstream notices remain intact. The repository owns only the changes recorded below; these are not new upstream releases. `.cargo_vcs_info.json` retains upstream metadata (gtk3-macros reports a dirty upstream checkout; the registry archive hash is the byte-level authority). Cargo cache markers are omitted. `Cargo.toml.orig` remains the unmodified upstream source manifest; Cargo compiles the patched normalized `Cargo.toml`.

| Consumer | Local change | Reason |
| --- | --- | --- |
| selectors 0.24.0 | fxhash -> rustc-hash 2.1.3; three import sites | RUSTSEC-2025-0057 |
| pulp 0.22.3 | paste dependency aliases pastey 0.2.3 | RUSTSEC-2024-0436 |
| rav1e 0.8.1 | paste dependency aliases pastey 0.2.3 | RUSTSEC-2024-0436 |
| glib-macros 0.18.5 | proc-macro-error removed; existing Syn 2 emits structured errors | RUSTSEC-2024-0370 |
| gtk3-macros 0.18.2 | same Syn diagnostic migration | RUSTSEC-2024-0370 |

The replacement dependencies come from crates.io and are pinned by Cargo.lock. `pastey` documents alias-based migration; the GTK macro consumers use their existing Syn 2 dependency directly. No proc-macro-error replacement dependency is added (proc-macro-error2 also has RUSTSEC-2026-0173). Duplicate-watch diagnostics combine both source locations; the closure error expansion uses a block to preserve both in expression position. Selector hashing is internal, not a persistent hash format or cryptographic boundary. No image codecs/features are removed.

Root `[patch.crates-io]` applies to this workspace only. Cargo does not propagate root patches into downstream published crates. **Before publishing**, replace these patches with maintained upstream releases or a deliberately supported distribution strategy; do not claim downstream builds inherit them. Recheck upstream releases and remove each copy when compatible upstream dependencies pass the audit. No new advisory ignores are introduced.

Official advisory sources: [fxhash](https://rustsec.org/advisories/RUSTSEC-2025-0057.html), [paste](https://rustsec.org/advisories/RUSTSEC-2024-0436.html), [proc-macro-error](https://rustsec.org/advisories/RUSTSEC-2024-0370.html). Migration references: [pastey](https://docs.rs/pastey/0.2.3/pastey/), [rustc-hash](https://docs.rs/rustc-hash/2.1.3/rustc_hash/). Reviewed 2026-11-10.

## Exact local changes

Each diff is relative to the verified registry archive. All other retained files are unchanged.

- [selectors-0.24.0 local patch](patches/selectors-0.24.0.patch) — MPL-2.0; upstream https://github.com/servo/servo.

- [pulp-0.22.3 local patch](patches/pulp-0.22.3.patch) — MIT; upstream https://github.com/sarah-quinones/pulp/.

- [rav1e-0.8.1 local patch](patches/rav1e-0.8.1.patch) — BSD-2-Clause; upstream https://github.com/xiph/rav1e/.

- [glib-macros-0.18.5 local patch](patches/glib-macros-0.18.5.patch) — MIT; upstream https://github.com/gtk-rs/gtk-rs-core.

- [gtk3-macros-0.18.2 local patch](patches/gtk3-macros-0.18.2.patch) — MIT; upstream https://github.com/gtk-rs/gtk3-rs.

## Checks

Run `python3 scripts/check-vendor-diagnostics.py` (Python 3.11+ and rustup required, production dependencies cached). It explicitly selects the channel in `rust-toolchain.toml`, seeds temporary lockfiles from the workspace lock, verifies every active registry dependency version/checksum against it, and builds with `--locked --offline`. Unused optional dependencies may appear in an isolated package lock but are not compiled. It copies macro/selector packages into a temporary directory, retains production dependencies, omits native integration dev-dependencies in those temporary test copies only, runs 13 upstream/local unit tests and eight compile-failure fixtures. GTK fixture code supplies only a Cargo crate name; it never loads GTK or accesses devices. The existing upstream integration fixtures remain retained for Linux/platform validation. This host check is not a full Linux desktop build.

The added [MPL-2.0 text](MPL-2.0.txt) is the standard license from Mozilla (https://www.mozilla.org/media/MPL/2.0/index.815ca599c9df.txt); selectors' registry archive only carries per-file references. Modified selectors files remain MPL-2.0, including their retained notices. Source and exact patch are retained here for redistribution.
