//! Idempotency keys (spec section 6.4) and run ids.

use sha2::{Digest, Sha256};

use crate::ids::{FlowId, StepId};
use crate::ports::{IdemKey, RunId};

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Lower-case base32 (RFC 4648 alphabet, no padding) of `bytes`.
fn base32_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let (mut acc, mut bits) = (0_u32, 0_u32);
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((acc >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((acc << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The idempotency key of a step: `rf1-` and the first 20 bytes of
/// `SHA-256("reyin-flow-idem-v1" 0x00 flow 0x00 root 0x00 step)` in lower-case base32.
///
/// `root` is the event's dedupe key when it has one (so a duplicate delivery that slips
/// past dedupe retention yields the same key), otherwise the run id. Only ids and the
/// dedupe key go in: never a secret, never a payload value. The dedupe key is itself an
/// opaque delivery id or a digest, and it is hashed here, so the key leaks neither.
///
/// Returns `None` only if the result broke the key grammar, which cannot happen.
#[must_use]
pub fn idem_key(flow: &FlowId, root: &str, step: &StepId) -> Option<IdemKey> {
    let mut h = Sha256::new();
    h.update(b"reyin-flow-idem-v1");
    for part in [flow.as_str(), root, step.as_str()] {
        h.update([0_u8]);
        h.update(part.as_bytes());
    }
    let digest = h.finalize();
    IdemKey::parse(&format!("rf1-{}", base32_lower(&digest[..20])))
}

/// A fresh run id from the injected random source: `run-` and 32 hex digits.
pub(crate) fn new_run_id(rng: &dyn crate::ports::Rng) -> Option<RunId> {
    RunId::parse(&format!(
        "run-{:016x}{:016x}",
        rng.next_u64(),
        rng.next_u64()
    ))
}
