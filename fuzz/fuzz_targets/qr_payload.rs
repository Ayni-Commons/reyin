#![no_main]

use libfuzzer_sys::fuzz_target;

// `Payload::parse` is the "paste an existing code" entry point: it must be total
// (no panics, no unbounded allocation) for arbitrary input.
fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };
    // Input length is bounded by the fuzzer; additionally cap pathological sizes
    // the parsers might quadratic-scan (all parsers here are linear, this is
    // defense in depth).
    if s.len() > 100_000 {
        return;
    }
    let payload = reyin_qr::Payload::parse(s);
    if let Some(p) = payload {
        // Serialization must also be total and bounded.
        let out = p.serialize();
        assert!(out.len() <= s.len().saturating_mul(4).saturating_add(256));
    }
});
