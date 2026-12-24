# Narrow dependency patches

These are copies of the exact crates.io archives listed in [provenance.json](provenance.json), verified against the original Cargo.lock SHA-256 before copying. Package versions and upstream notices remain intact. The repository owns only the changes recorded below; these are not new upstream releases. `.cargo_vcs_info.json` retains upstream metadata (gtk3-macros reports a dirty upstream checkout; the registry archive hash is the byte-level authority). Cargo cache markers are omitted. `Cargo.toml.orig` remains the unmodified upstream source manifest; Cargo compiles the patched normalized `Cargo.toml`.

| Consumer | Local change | Reason |
| --- | --- | --- |
| selectors 0.24.0 | fxhash -> rustc-hash 2.1.3; three import sites | RUSTSEC-2025-0057 |
| pulp 0.22.3 | paste dependency aliases pastey 0.2.3 | RUSTSEC-2024-0436 |
| rav1e 0.8.1 | paste dependency aliases pastey 0.2.3 | RUSTSEC-2024-0436 |
| glib-macros 0.18.5 | proc-macro-error removed; existing Syn 2 emits structured errors | RUSTSEC-2024-0370 |
| gtk3-macros 0.18.2 | same Syn diagnostic migration | RUSTSEC-2024-0370 |
| dioxus-desktop 0.7.10 | `tao` 0.34 moves under `cfg(not(target_os = "ios"))` and `tao` 0.37.1 (locked at the reviewed 0.37.3) is added for `target_os = "ios"`, the dependency part of DioxusLabs/dioxus#5893; the two `webbrowser::open` calls (the page's `browser_open` message and external-link navigations) are compiled out on iOS and Android; `devtools` is removed from the default features (a build asks for it by name) | iOS 27 SDK: an app without the UIScene life cycle is killed at launch, and `tao` 0.34 has no scene code ([design](../docs/crates/reyin-editor-ui.md#dioxus-version-decision), register row MOB-01); the browser calls bypass the app's URL check (T171); with `devtools` on, a debug build dials a developer server at `127.0.0.1:8080` at start and accepts templates, a shutdown or a patch library from whatever answers, and any app on a phone can listen there, so only the editor's `web` and `desktop` features turn it back on ([design](../docs/crates/reyin-editor-ui.md#build-and-the-mobile-feature)) |
| tao 0.34.8 | the Android event loop delivers the queued `EventLoopProxy` events after every poll, not only when the poll reported a wake: a backport of tauri-apps/tao#1304 (released in `tao` 0.37.0) to the copy the Android, macOS, Linux and Windows builds use; only `src/platform_impl/android/mod.rs` changes | When an Android activity event (the app coming back to the front) or an input event was ready together with a wake, the loop saw only the event and the wake was lost. An answer from the native host given as the app came back (the Bluetooth permission question, the file picker, the save window) then reached Rust but the page was not updated until the next touch or the next unrelated wake, about 20 s later for the Bluetooth permission |

The replacement dependencies come from crates.io and are pinned by Cargo.lock. `pastey` documents alias-based migration; the GTK macro consumers use their existing Syn 2 dependency directly. No proc-macro-error replacement dependency is added (proc-macro-error2 also has RUSTSEC-2026-0173). Duplicate-watch diagnostics combine both source locations; the closure error expansion uses a block to preserve both in expression position. Selector hashing is internal, not a persistent hash format or cryptographic boundary. No image codecs/features are removed.

The dioxus-desktop copy is not an advisory fix. It changes the framework's dependencies on iOS only: `cargo tree` shows `tao` 0.34.8 for macOS, Linux, Windows and Android and 0.37.3 for iOS, and nothing of it is in the browser build. Its `provenance.json` entry records the upstream pull request (open at its head `e1a1c681` when copied), the reviewed `tao` pin with its lock checksum, and `"archive_check": "required"`. The default-features change is in `Cargo.toml` only: `dioxus` turns its `desktop` and `mobile` features on with the framework's default features, so without it no consumer could leave `devtools` out (`cargo tree -e features` shows the feature only where a consumer names it). Remove the copy when a `dioxus` 0.7 release contains #5893 and lets an app leave `devtools` out, or move to `dioxus` 0.8.0 stable in its own package (register row MOB-01).

The tao copy is not an advisory fix either. It changes Android behaviour only (the file it patches is compiled for Android alone); `tao` 0.37.3 of the iOS build already contains the upstream change. No 0.34 release carries it. Its `provenance.json` entry records the upstream pull request and merge commit and `"archive_check": "required"`. Remove the copy when the Android build moves to a `tao` release that contains #1304 (0.37.0 or later), with the framework move of register row MOB-01.

Root `[patch.crates-io]` applies to this workspace only. Cargo does not propagate root patches into downstream published crates. **Before publishing**, replace these patches with maintained upstream releases or a deliberately supported distribution strategy; do not claim downstream builds inherit them. Recheck upstream releases and remove each copy when compatible upstream dependencies pass the audit. No new advisory ignores are introduced.

Official advisory sources: [fxhash](https://rustsec.org/advisories/RUSTSEC-2025-0057.html), [paste](https://rustsec.org/advisories/RUSTSEC-2024-0436.html), [proc-macro-error](https://rustsec.org/advisories/RUSTSEC-2024-0370.html). Migration references: [pastey](https://docs.rs/pastey/0.2.3/pastey/), [rustc-hash](https://docs.rs/rustc-hash/2.1.3/rustc_hash/). Reviewed 2026-11-10.

## Exact local changes

Each diff is relative to the verified registry archive. All other retained files are unchanged.

- [selectors-0.24.0 local patch](patches/selectors-0.24.0.patch) — MPL-2.0; upstream https://github.com/servo/servo.

- [pulp-0.22.3 local patch](patches/pulp-0.22.3.patch) — MIT; upstream https://github.com/sarah-quinones/pulp/.

- [rav1e-0.8.1 local patch](patches/rav1e-0.8.1.patch) — BSD-2-Clause; upstream https://github.com/xiph/rav1e/.

- [glib-macros-0.18.5 local patch](patches/glib-macros-0.18.5.patch) — MIT; upstream https://github.com/gtk-rs/gtk-rs-core.

- [gtk3-macros-0.18.2 local patch](patches/gtk3-macros-0.18.2.patch) — MIT; upstream https://github.com/gtk-rs/gtk3-rs.

- [dioxus-desktop-0.7.10 local patch](patches/dioxus-desktop-0.7.10.patch) — MIT OR Apache-2.0; upstream https://github.com/DioxusLabs/dioxus (`packages/desktop`).

- [tao-0.34.8 local patch](patches/tao-0.34.8.patch) — Apache-2.0; upstream https://github.com/tauri-apps/tao.

## Checks

Run `python3 scripts/check-vendor-diagnostics.py` (Python 3.11.4+ and rustup required, production dependencies cached). It first checks every copy against its source: the crates.io archive in the local Cargo registry cache must have the SHA-256 in `provenance.json`, the archive with its patch from `patches/` applied must have the same files with the same content as the copy (file modes and empty directories are not compared), and each reviewed pin must be in `Cargo.lock` with its checksum. Cargo never fetches the archive of a patched crate, so a copy whose archive is not cached is reported and skipped, except one marked `"archive_check": "required"` (dioxus-desktop), which fails and prints the `curl` command that fetches the archive from `static.crates.io` into the cache (the check then verifies its SHA-256). `--copies-only` runs this step alone, without a cargo build; `scripts/ci-local.sh vendor` runs it. It explicitly selects the channel in `rust-toolchain.toml`, seeds temporary lockfiles from the workspace lock, verifies every active registry dependency version/checksum against it, and builds with `--locked --offline`. Unused optional dependencies may appear in an isolated package lock but are not compiled. It copies macro/selector packages into a temporary directory, retains production dependencies, omits native integration dev-dependencies in those temporary test copies only, runs 13 upstream/local unit tests and eight compile-failure fixtures. GTK fixture code supplies only a Cargo crate name; it never loads GTK or accesses devices. The existing upstream integration fixtures remain retained for Linux/platform validation. This host check is not a full Linux desktop build.

The added [MPL-2.0 text](MPL-2.0.txt) is the standard license from Mozilla (https://www.mozilla.org/media/MPL/2.0/index.815ca599c9df.txt); selectors' registry archive only carries per-file references. Modified selectors files remain MPL-2.0, including their retained notices. Source and exact patch are retained here for redistribution.
