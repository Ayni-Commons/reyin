//! Secrets in pack plans (LP1 section 21): the keyed MAC, the round trip through the
//! code, the check of a supplied value, and the wiping of resolved labels.
//!
//! Nothing here writes anything, logs anything or returns a value in an error.

use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use reyin_data::pack::SecretText;
use reyin_model::label::{Element, LabelDocument};
use reyin_model::units::{Dots, Dpi};
use sha2::Sha256;
use zeroize::Zeroize as _;

use crate::BatchError;

/// The in-process keyed MAC of the secrets of a plan (LP-822). Compare with
/// [`SecretMac::matches`]. It exists in memory only: no `Serialize`, no `Clone`, and a
/// `Debug` that shows nothing. The key is random per process and never stored.
pub struct SecretMac([u8; 32]);

impl SecretMac {
    /// Whether two MACs are equal, in time that does not depend on where they differ.
    pub fn matches(&self, other: &SecretMac) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl std::fmt::Debug for SecretMac {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretMac([redacted])")
    }
}

impl Drop for SecretMac {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

fn process_key() -> Result<&'static [u8; 32], BatchError> {
    static KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).ok().map(|()| k)
    })
    .as_ref()
    .ok_or_else(|| BatchError::Pack("the operating system gave no random bytes".into()))
}

/// A MAC over the plan digest and the secrets, each part length-prefixed.
pub(crate) fn mac_of(
    digest: &str,
    parts: &[(String, String, &str)],
) -> Result<SecretMac, BatchError> {
    let key = process_key()?;
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key)
        .map_err(|_| BatchError::Pack("the MAC key is not usable".into()))?;
    let put = |m: &mut Hmac<Sha256>, b: &[u8]| {
        m.update(&(b.len() as u64).to_le_bytes());
        m.update(b);
    };
    put(&mut m, digest.as_bytes());
    for (member, key, value) in parts {
        put(&mut m, member.as_bytes());
        put(&mut m, key.as_bytes());
        put(&mut m, value.as_bytes());
    }
    let out = m.finalize().into_bytes();
    let mut a = [0u8; 32];
    a.copy_from_slice(&out);
    Ok(SecretMac(a))
}

/// Why a supplied value cannot be used.
pub(crate) fn value_is_valid(value: &SecretText, multiline: bool) -> bool {
    let v = value.expose();
    !v.is_empty()
        && v.chars().all(|c| match c {
            '\n' => multiline,
            '\t' => true,
            c => !c.is_control() && c != '\u{2028}' && c != '\u{2029}',
        })
}

/// Constant-time comparison of two byte strings.
fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().max(b.len());
    let mut diff = u8::from(a.len() != b.len());
    for i in 0..n {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The result of reading a secret code back.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum RoundTrip {
    /// Every code that carries the secret decodes to its payload (or none carries it).
    Ok,
    /// The payload does not fit any symbol at the requested level.
    TooLong,
    /// A code decoded to something else, or did not decode.
    Mismatch,
}

fn qr_elements<'a>(els: &'a [Element], out: &mut Vec<&'a reyin_model::label::QrElement>) {
    for e in els {
        match e {
            Element::Qr(q) => out.push(q),
            Element::Group(g) => qr_elements(&g.children, out),
            _ => {}
        }
    }
}

/// Render each QR code of the resolved label that carries a secret into memory, decode it
/// with the in-process decoder and compare the result with the payload in constant time
/// (LP-843). The raster lives in memory only and is dropped here; it is never written.
pub(crate) fn roundtrip(label: &LabelDocument, secrets: &[&str], fault: bool) -> RoundTrip {
    let mut qrs = Vec::new();
    qr_elements(&label.elements, &mut qrs);
    for q in qrs {
        let Ok(payload) = serde_json::from_value::<reyin_qr::Payload>(q.payload.clone()) else {
            return RoundTrip::Mismatch;
        };
        let data = payload.serialize_bytes();
        if !secrets.iter().any(|s| contains_bytes(&data, s.as_bytes())) {
            continue;
        }
        let encoded = reyin_qr::EncodedPayload {
            eci_utf8: !data.is_ascii(),
            data: data.clone(),
        };
        let mut req =
            reyin_qr::FitRequest::new(encoded, (Dots(4000), Dots(4000)), Dpi::square(203));
        req.ecc_min = match q.ecc {
            reyin_model::label::Ecc::L => reyin_qr::Ecc::L,
            reyin_model::label::Ecc::M => reyin_qr::Ecc::M,
            reyin_model::label::Ecc::Q => reyin_qr::Ecc::Q,
            reyin_model::label::Ecc::H => reyin_qr::Ecc::H,
        };
        req.version = q.version;
        let symbol = match reyin_qr::fit(&req) {
            reyin_qr::FitResult::Fits { symbol, .. } => symbol,
            _ => return RoundTrip::TooLong,
        };
        let (module, quiet) = (3u32, 4u32);
        let size = u32::from(symbol.size());
        let side = ((size + 2 * quiet) * module) as usize;
        let mut luma = vec![255u8; side * side];
        for my in 0..size {
            for mx in 0..size {
                if symbol.module(mx, my) {
                    for dy in 0..module {
                        for dx in 0..module {
                            let x = ((mx + quiet) * module + dx) as usize;
                            let y = ((my + quiet) * module + dy) as usize;
                            luma[y * side + x] = 0;
                        }
                    }
                }
            }
        }
        let mut decoder = quircs::Quirc::default();
        let mut codes = decoder.identify(side, side, &luma);
        let decoded = codes
            .next()
            .and_then(Result::ok)
            .and_then(|c| c.decode().ok())
            .map(|d| d.payload);
        let Some(mut decoded) = decoded else {
            return RoundTrip::Mismatch;
        };
        if fault && let Some(b) = decoded.first_mut() {
            *b ^= 1;
        }
        let ok = ct_eq_bytes(&decoded, &data);
        decoded.zeroize();
        luma.zeroize();
        if !ok {
            return RoundTrip::Mismatch;
        }
    }
    RoundTrip::Ok
}

/// Overwrite the strings of a resolved label that may hold a secret (best effort: text,
/// codes and tables; core's own copies are outside this crate).
pub(crate) fn wipe_label(label: &mut LabelDocument) {
    fn walk(els: &mut [Element]) {
        for e in els {
            match e {
                Element::Text(t) => t.text.zeroize(),
                Element::Qr(q) => crate::wipe::wipe_value(&mut q.payload),
                Element::Barcode(b) => b.data.zeroize(),
                Element::Matrix2d(m) => m.data.zeroize(),
                Element::Group(g) => walk(&mut g.children),
                _ => {}
            }
        }
    }
    walk(&mut label.elements);
}

/// Whether `secret` (ignoring its trailing white space, which a multi-line value always
/// has) occurs in `hay`, checked without stopping at the first difference (LP-846).
pub(crate) fn occurs_trimmed(secret: &SecretText, hay: &str) -> bool {
    let trimmed = SecretText::new(secret.expose().trim_end().to_owned());
    trimmed.occurs_in(hay)
}
