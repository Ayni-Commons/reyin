//! Fuzz job-offer parsing, policy checks, decryption and E2E opening.
#![no_main]

use libfuzzer_sys::fuzz_target;

use ed25519_dalek::SigningKey;
use reyin_connect::keys::DeviceKeys;
use reyin_connect::offer::{JobKind, JobOffer};
use reyin_connect::policy::{LocalPolicy, ServerPolicy};
use reyin_model::driver::Driver;

fuzz_target!(|data: &[u8]| {
    let Ok(value) = reyin_connect::codec::decode_strict(data) else {
        return;
    };
    let Ok(offer) = JobOffer::parse(&value) else {
        return;
    };
    let server = ServerPolicy {
        exposed: vec![offer.printer_uid.clone()],
        allow_raw: true,
        allow_native: true,
        allow_remote_settings: false,
        max_payload_mib: 64,
        require_confirm_reprint: false,
    };
    let effective = LocalPolicy::default().effective(&server);
    let _ = offer.check_policy(&effective, 1_000);
    let _ = offer.requires_confirmation(&effective);
    let keys = DeviceKeys::from_bytes([1u8; 32], [2u8; 32]);
    let sender = SigningKey::from_bytes(&[3u8; 32]);
    let _ = offer.decrypt(&keys, "connector");
    if offer.kind == JobKind::Raw {
        let payload = [0x5eu8, 0x5e, 0x4a, 0x55];
        // Use the same ZPL sample filter as the offer regression test.
        let zpl = reyin_driver_zpl::ZplDriver.raw_filter(&reyin_model::testing::test_profile());
        let _ = offer.filter_raw_payload(zpl, &payload);
    }
    if offer.kind == JobKind::E2e {
        let _ = offer.open_e2e(&keys, "connector", &sender.verifying_key(), 1_000);
    }
});
