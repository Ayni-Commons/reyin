//! Fuzz the sync CBOR wire decoder and the sealed workspace payload.
//!
//! Every frame in \`reyin_sync::codec\` is parsed from CBOR by
//! \`Frame::decode\`; this target drives that bounded decoder with arbitrary
//! bytes, checks the canonical re-encode round-trip, and exercises the sealed
//! workspace-payload decoder on arbitrary plaintext. \`cargo +nightly fuzz run
//! sync_frame\`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_sync::codec::Frame;
use reyin_sync::crypto::WorkspacePayload;

fuzz_target!(|data: &[u8]| {
    // The decoder is the hub/client boundary: any bytes may arrive.
    if let Ok(frame) = Frame::decode(data) {
        // A decoded frame must re-encode through the same bounded decoder.
        if let Ok(encoded) = frame.encode() {
            match Frame::decode(&encoded) {
                Ok(again) => assert_eq!(again, frame),
                Err(error) => panic!("re-encoded frame failed to decode: {error}"),
            }
        }
        let _ = frame.kind();
    }

    // The paired workspace payload is decoded after AEAD open; it is our own
    // fixed-size format and must reject wrong lengths without panicking.
    let _ = WorkspacePayload::decode(data);
});
