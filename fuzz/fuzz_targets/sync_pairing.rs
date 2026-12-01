//! Fuzz sync pairing URIs and sealed workspace payloads.
//!
//! A pairing QR code is untrusted input (it may come from a display or a
//! camera), and the sealed payload it leads to is opened with attacker-shared
//! keys. This target parses arbitrary URIs, builds the joiner's join frame
//! when a URI is valid, and opens arbitrary sealed bytes. \`cargo +nightly fuzz
//! run sync_pairing\`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_sync::codec::Frame;
use reyin_sync::crypto::{DeviceKeys, open_workspace_payload_for_device};
use reyin_sync::ids::DeviceId;
use reyin_sync::pairing::{begin_join, parse_uri};

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(uri) = parse_uri(text) else {
        return;
    };

    // A valid URI must produce a join frame that round-trips the wire decoder.
    let (_joining, frame) = begin_join(&uri);
    if let Ok(encoded) = frame.encode() {
        match Frame::decode(&encoded) {
            Ok(decoded) => assert_eq!(decoded, frame),
            Err(error) => panic!("join frame failed to decode: {error}"),
        }
    }

    // Opening the sealed payload must be total for arbitrary sealed bytes.
    let keys = DeviceKeys::from_bytes([1u8; 32], [2u8; 32]);
    let _ = open_workspace_payload_for_device(
        &keys,
        &uri.admin_x25519,
        &uri.secret,
        DeviceId::random(),
        data,
    );
});
