//! Fuzz target for the label pack file of `reyin-data` (LP1): arbitrary bytes
//! into `LabelPack::parse` and `migrate`, the canonical fixed point, the
//! in-memory store and the key-material rule. Accepted input must never match
//! a key-material shape (LP-828). `cargo +nightly fuzz run fuzz_pack_parse`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_data::MigrateCtx;
use reyin_data::pack::{LabelPack, MemoryPackStore, PackStore, key_material_shape};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// Every string of a JSON value, keys included.
fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                strings(x, out);
            }
        }
        _ => {}
    }
}

fuzz_target!(|data: &[u8]| {
    reset();
    let ctx = MigrateCtx::new("fuzz", "Fuzz", "2026-11-18T00:00:00Z");
    if let Ok(p) = LabelPack::migrate(data, &ctx) {
        // Whatever migrate accepts is a valid version 1 pack.
        assert!(p.validate().is_ok());
    }
    match LabelPack::parse(data) {
        Ok(p) => {
            // Canonical form is a fixed point.
            let bytes = p.to_bytes();
            let again = LabelPack::parse(&bytes).expect("canonical bytes must parse");
            assert_eq!(again.to_bytes(), bytes);
            assert_eq!(again, p);
            assert_eq!(again.digest(), p.digest());
            // LP-828: no string of an accepted file matches a key-material shape.
            // The input is not read as JSON by a second parser: the canonical bytes are.
            let v: serde_json::Value =
                serde_json::from_slice(&bytes).expect("canonical bytes are JSON");
            let mut all = Vec::new();
            strings(&v, &mut all);
            for s in &all {
                assert!(
                    key_material_shape(s).is_none(),
                    "an accepted pack holds key material"
                );
            }
            // A store keeps what it accepts, in canonical form (reserved ids are refused).
            let store = MemoryPackStore::new();
            match store.save(&p) {
                Ok(()) => {}
                Err(e) => assert!(p.id.starts_with("builtin-"), "{e}"),
            }
        }
        Err(e) => {
            assert!(e.code().starts_with("E-PACK-"));
            // Errors never echo more than a short pointer and a fixed detail.
            assert!(e.to_string().chars().count() < 400);
        }
    }
    // The file is at most 512 KiB: no single allocation of the parser exceeds 8 MiB.
    assert!(
        max_request() <= 8 * 1024 * 1024,
        "a single allocation of {} bytes",
        max_request()
    );
});
