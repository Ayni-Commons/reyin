//! Fuzz sync ticket and JWKS parsing.
//!
//! The hub verifies compact EdDSA JWTs against a JWKS document; both are
//! attacker-controlled (a compromised or hostile hub can serve any JWKS, and
//! any peer can send a ticket). This target feeds arbitrary UTF-8 to the JWKS
//! parser and to \`TicketVerifier::verify\` with a fixed, valid key set, and
//! checks that nothing panics. \`cargo +nightly fuzz run sync_tickets\`.
#![no_main]

use std::sync::LazyLock;

use ed25519_dalek::SigningKey;
use libfuzzer_sys::fuzz_target;
use reyin_sync::ids::WorkspaceId;
use reyin_sync::tickets::TicketVerifier;

const NOW: i64 = 1_730_000_000;

fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let packed = (first << 16) | (second << 8) | third;
        out.push(ALPHABET[((packed >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((packed >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((packed >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(packed & 63) as usize] as char);
        }
    }
    out
}

static SIGNING_KEY: LazyLock<SigningKey> = LazyLock::new(|| SigningKey::from_bytes(&[9u8; 32]));

static VERIFIER: LazyLock<TicketVerifier> = LazyLock::new(|| {
    let jwks = format!(
        r#"{{"keys":[{{"kty":"OKP","crv":"Ed25519","kid":"k1","x":"{}"}}]}}"#,
        b64url(SIGNING_KEY.verifying_key().as_bytes())
    );
    TicketVerifier::from_jwks_json(&jwks, "hub.example").expect("fixed test JWKS is valid")
});

static WORKSPACE: LazyLock<WorkspaceId> =
    LazyLock::new(|| "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().expect("fixed ULID"));

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    // Arbitrary JWKS documents (fetched from the configured URL or refreshed).
    let _ = TicketVerifier::from_jwks_json(text, "hub.example");
    let _ = reyin_sync::jwks::JwksSource::parse(text);

    // Arbitrary compact tickets, verified at a fixed time against a valid key.
    let device = SIGNING_KEY.verifying_key().to_bytes();
    let _ = VERIFIER.verify(text, &device, NOW, Some(*WORKSPACE));
    let _ = VERIFIER.verify(text, &device, NOW, None);
});
