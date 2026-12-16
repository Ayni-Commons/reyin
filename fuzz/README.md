# Fuzz targets

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for every parser of
untrusted input in the workspace. Each target is a separate binary under
`fuzz_targets/` and is listed in `Cargo.toml`; `fuzz/` is a standalone Cargo
workspace with its own `Cargo.lock`.

## Running

Build all targets without running them:

    cargo check --manifest-path fuzz/Cargo.toml --bins

Smoke one target. cargo-fuzz needs the nightly sanitizer flags and the AddressSanitizer
runtime, so use a rustup nightly toolchain with its `bin/` directory first on `PATH`
(`rustup toolchain install nightly`):

    export PATH="$HOME/.rustup/toolchains/nightly-aarch64-apple-darwin/bin:$PATH"
    cargo fuzz run <target> -- -runs=2000 -rss_limit_mb=4096 -timeout=10

The path above is the macOS (Apple silicon) name; `rustup toolchain list` shows yours. The
route that does not work on macOS is a stable Homebrew Rust with `RUSTC_BOOTSTRAP=1`: that
toolchain ships no ASan runtime, so every target fails to link with
`library 'rustc-stable_rt.asan' not found`. Homebrew's `cargo` also ignores `+nightly`, which
is why the nightly `bin/` must come first on `PATH` instead.

A timed local campaign uses `-max_total_time=<seconds>` instead of `-runs`.
cargo-fuzz builds every target with AddressSanitizer by default. Corpus and
crash artifacts are written under `fuzz/corpus/<target>/` and
`fuzz/artifacts/<target>/`; both are gitignored. Add a seed from a real trace
only when it contains no personal data.

## Targets

| Area | Targets |
| --- | --- |
| Connector relay | `connect_frame` (strict frame decoder and every typed parser), `connect_offer` (job-offer parse, policy, decryption, E2E open) |
| Sync | `sync_frame` (CBOR frames and sealed workspace payload), `sync_pairing` (pairing URI and sealed payload), `sync_item` (Automerge item documents and incremental changes, through the product's `guard_decoder`: panics from outside the workspace are left to the guard; inputs the loader refuses are skipped by the product's own check) |
| Formats | `png`, `jpeg`, `pwg`, `urf` |
| PDF | `pdf` (worker protocol decoder, plus PDFium open/render when available) |
| IPP | `ipp_request` |
| Templates | `templates_csv`, `templates_expr` |
| Data readers | `fuzz_csv` (random encodings and options), `fuzz_json`, `fuzz_ndjson` (`reyin-data`), `fuzz_preset_parse` (mapping preset file), `fuzz_interpolate`, `fuzz_condition_eval`, `fuzz_encode_path_value` (flow language evaluators in `reyin-flow`: built and checked, never run coverage-guided, no seed corpus; `crates/reyin-flow/tests/lang.rs`, `conditions.rs` and `lang_alloc.rs` are the bounded stand-in; a coverage-guided run is a pre-release gate, not a claim), `fuzz_parse_flow` (flow definition file: canonical fixed point, bounded issues and allocations; built and checked, not yet run coverage-guided (no coverage-guided result is claimed; that run stays an open item); seed corpus `fuzz/corpus/fuzz_parse_flow/` (the valid, canonical, invalid and invalid_extra vectors, committed with `git add -f` because the corpus folder is ignored); the stable-toolchain test `fuzz_parse_flow` in `crates/reyin-flow/tests/props.rs` replays the vectors and the seed corpus and a bounded, seeded mutation round with the same assertions, and `alloc_bound.rs` bounds allocations), `fuzz_pack_parse` (label pack file: canonical fixed point and the key-material rule), `fuzz_pack_expand` (pack grouping and expansion under the pack limits); XLSX (feature `xlsx`): `fuzz_xlsx_zip` (archive layer), `fuzz_xlsx_xml` (XML module, structure-aware generator), `fuzz_xlsx_reader` (whole workbook), `fuzz_xlsx_numfmt` (classifier against an independent reference), `fuzz_xlsx_cellref` (references against an independent parse); each fails on a panic, a timeout or a single allocation over 8 MiB (`reyin-alloc-probe`); shared generator `fuzz/xlsx_gen.rs` |
| QR | `qr_payload` |
| Store/FFI | `ffi_host_codec`, `ffi_label_admission` |
| Drivers | `zpl_*`, `tspl_*`, `epl_*`, `cpcl_*`, `escpos_*`, `brother_ql_*`, `brother_pt_*`, `dymo_status`, `niimbot_*` probe/status/packet targets |
| Driver gate (DRV-6, DRV-8) | `fuzz_<driver>_value` and `fuzz_<driver>_raster_only` for `zpl`, `epl`, `cpcl`, `tspl`, `escpos`, `dymo`, `brother_ql`, `niimbot`: a hostile value (as raster content and as job title) or any raster changes only the graphic block of the job, checked with the same code as the driver tests (`tests/corpus/gate.rs`, corpus `tests/corpus/hostile-values.json`; shared rigs in `fuzz/driver_rig.rs`). The property is raster-only output, not escaping correctness; emulator runs carry no firmware coverage |
| Raw allow-list (DRV-10) | `fuzz_zpl_raw`, `fuzz_dymo_raw`, `fuzz_epl_raw`, `fuzz_cpcl_raw`, `fuzz_tspl_raw`, `fuzz_escpos_raw`: a raw payload in either scope never panics or allocates over 8 MiB (`reyin-alloc-probe`), gets a deterministic verdict, an accepted payload holds none of the denied commands (checked by an independent scanner in `fuzz/raw_rig.rs`), and an accepted fragment stays accepted once framed as a job (ZPL, CPCL) or read as one (EPL, TSPL, ESC/POS); built and run bounded, not coverage-guided; the corpus `tests/corpus/hostile-raw.json` and the driver tests carry the stand-in; no firmware coverage |
| Smoke | `smoke` (workspace harness sanity check) |

The fuzzing campaign, per-target times, retained crash fixes and the
coverage/waiver record live in
the maintainers' release records.
