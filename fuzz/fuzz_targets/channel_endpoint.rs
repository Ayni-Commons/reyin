//! Fuzz the channel endpoint policy.
//!
//! Endpoint text comes from callers, pairing URIs and configuration files. The
//! policy must be total (never panic) and its decision must be self-consistent:
//! an accepted plaintext endpoint is a literal loopback address, an accepted pin
//! is never combined with plaintext, and the canonical URL it returns is accepted
//! again with the same decision. `cargo +nightly fuzz run channel_endpoint`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_channel::EndpointPolicy;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for pinned in [false, true] {
        if let Ok(endpoint) = EndpointPolicy::check_websocket(text, pinned) {
            if !endpoint.is_tls() {
                assert!(endpoint.is_loopback(), "plaintext accepted off loopback");
                assert!(!pinned, "a pin was accepted with a plaintext URL");
            }
            let again = EndpointPolicy::check_websocket(&endpoint.url(), pinned)
                .expect("the canonical URL must be accepted again");
            assert_eq!(again, endpoint, "the canonical URL changed the endpoint");
        }
        if let Ok(endpoint) = EndpointPolicy::check_http(text, pinned) {
            if !endpoint.is_tls() {
                assert!(endpoint.is_loopback());
            }
        }
    }
    let _ = EndpointPolicy::check_bind_text(text, false);
});
