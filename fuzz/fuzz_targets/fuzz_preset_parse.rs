//! Fuzz target for the mapping preset file of `reyin-data` (F2): arbitrary
//! bytes into `MappingPreset::parse` and `migrate`, the canonical fixed point
//! and the in-memory store. `cargo +nightly fuzz run fuzz_preset_parse`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_data::{MappingPreset, MemoryPresetStore, MigrateCtx, PresetStore};

fuzz_target!(|data: &[u8]| {
    let ctx = MigrateCtx::new("fuzz", "Fuzz", "2026-11-17T00:00:00Z");
    if let Ok(p) = MappingPreset::migrate(data, &ctx) {
        // Whatever migrate accepts is a valid version 1 preset.
        assert!(p.validate().is_ok());
    }
    match MappingPreset::parse(data) {
        Ok(p) => {
            // Canonical form is a fixed point: parse(to_bytes(p)) == p and
            // to_bytes(parse(to_bytes(p))) == to_bytes(p).
            let bytes = p.to_bytes();
            let again = MappingPreset::parse(&bytes).expect("canonical bytes must parse");
            assert_eq!(again.to_bytes(), bytes);
            assert_eq!(again, p);
            let store = MemoryPresetStore::new();
            store.save(&p).expect("a parsed preset saves");
        }
        Err(e) => {
            assert!(e.code().starts_with("E-PRESET-"));
            // Errors never echo more than a short pointer and a fixed detail.
            assert!(e.to_string().chars().count() < 400);
        }
    }
});
