//! Fuzz target for the flow definition file of `reyin-flow` (F3): arbitrary bytes into
//! `parse_flow_checked`. Accepted input must have canonical bytes that are a fixed point
//! with a stable hash; rejected input must give at most 100 issues with fixed short
//! messages and safe pointers, deterministically; no single allocation may exceed 1 MiB
//! (the file is at most 32 KiB). `cargo +nightly fuzz run fuzz_parse_flow`.
//!
//! Status: built and checked, but never run coverage-guided (the sanitizer build does not
//! link on the machine it was written on). The seed corpus is `fuzz/corpus/fuzz_parse_flow/`.
//!
//! The bounded stand-in that runs without a fuzzer is the test `fuzz_parse_flow` in
//! `crates/reyin-flow/tests/props.rs` (vectors, seed corpus and a seeded mutation round with
//! the same assertions) and `alloc_bound.rs`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_flow::{
    CapabilitySummary, canonical_bytes, definition_hash, limits, parse_flow, parse_flow_checked,
};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    reset();
    match parse_flow_checked(data) {
        Ok(p) => {
            let bytes = canonical_bytes(&p.def);
            let again = parse_flow(&bytes).expect("canonical bytes must parse");
            assert_eq!(canonical_bytes(&again), bytes);
            assert_eq!(definition_hash(&again), definition_hash(&p.def));
            let _ = CapabilitySummary::of(&p.def).hash();
        }
        Err(issues) => {
            assert!(!issues.is_empty() && issues.len() <= limits::MAX_ISSUES);
            for i in &issues {
                assert!(i.message.len() < 100 && i.pointer.len() < 450);
            }
            assert_eq!(parse_flow_checked(data).unwrap_err(), issues);
        }
    }
    assert!(
        max_request() <= 1024 * 1024,
        "a single allocation of {} bytes",
        max_request()
    );
});
