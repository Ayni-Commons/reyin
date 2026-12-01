//! The one table of key-material shapes (LP-828, LP-844).
//!
//! A pack file is shared, so no string of it may carry a key. This module
//! holds the shapes in one place; the pack parser applies the whole table to
//! every string of the file, and the planner applies the private subset to
//! every non-secret value ([`looks_like_private_key`]). The check is defence
//! in depth: it misses encodings below its thresholds (a 64-character
//! hexadecimal seed, a short JWK `d` value, a WIF key, word lists). The primary
//! control is structural: no pack field holds a secret value.

/// The shape of key material found in a string.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyShape {
    /// A PEM armour line (`-----BEGIN `).
    PemArmour,
    /// An `AGE-SECRET-KEY-1` identity.
    AgeSecretKey,
    /// A PuTTY key file header.
    PuttyKeyFile,
    /// The base64 prefix of an OpenSSH private key.
    OpenSshPrivateBase64,
    /// A public key line (`ssh-`, `ecdsa-` or `sk-`, a space and a long base64 body).
    PublicKeyLine,
    /// A run of 200 or more base64 or hexadecimal characters without a space.
    LongEncodedRun,
}

impl KeyShape {
    /// Whether this shape can only be a private key (a PEM armour counts when
    /// the text also names a private key).
    #[must_use]
    pub const fn is_private(self) -> bool {
        matches!(
            self,
            Self::AgeSecretKey | Self::PuttyKeyFile | Self::OpenSshPrivateBase64
        )
    }
}

/// Characters of a run that counts as encoded key data: the standard and the
/// URL-safe base64 alphabets, padding included (hexadecimal is a subset).
const fn is_run_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'-' | b'_')
}

const fn is_b64_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=')
}

/// Length at which an unbroken run is treated as key data.
pub const LONG_RUN: usize = 200;
/// Base64 characters that follow `ssh-...<space>` in a public key line.
pub const PUBLIC_KEY_BODY_MIN: usize = 40;

fn contains_ci(hay: &str, needle: &str) -> bool {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// The longest run of base64, URL-safe base64 or hexadecimal characters.
#[must_use]
pub fn longest_encoded_run(s: &str) -> usize {
    let (mut best, mut cur) = (0usize, 0usize);
    for &b in s.as_bytes() {
        if is_run_char(b) {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn has_public_key_line(s: &str) -> bool {
    let b = s.as_bytes();
    for prefix in ["ssh-", "ecdsa-", "sk-"] {
        let p = prefix.as_bytes();
        let mut from = 0;
        while let Some(off) = b[from..].windows(p.len()).position(|w| w == p) {
            let at = from + off;
            from = at + 1;
            // A word boundary before, so `task-` or `disk-` do not count.
            if at > 0 && (b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_') {
                continue;
            }
            // The rest of the algorithm name, then spaces, then the body.
            let mut i = at + p.len();
            while i < b.len()
                && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'@' | b'.' | b'_'))
            {
                i += 1;
            }
            let name_end = i;
            // Every other prefix inside this name run ends at the same place and
            // reads the same body: resume after it, so the scan stays linear.
            from = from.max(name_end);
            while i < b.len() && b[i] == b' ' {
                i += 1;
            }
            if i == name_end {
                continue;
            }
            let body = b[i..].iter().take_while(|c| is_b64_char(**c)).count();
            if body >= PUBLIC_KEY_BODY_MIN {
                return true;
            }
        }
    }
    false
}

/// The first key-material shape in `s`, in the order of the table.
///
/// ```
/// use reyin_data::pack::{KeyShape, key_material_shape};
/// assert_eq!(key_material_shape("-----BEGIN OPENSSH PRIVATE KEY-----"), Some(KeyShape::PemArmour));
/// assert_eq!(key_material_shape("Example Shop, 1 Sample Street"), None);
/// ```
#[must_use]
pub fn key_material_shape(s: &str) -> Option<KeyShape> {
    if contains_ci(s, "-----BEGIN ") {
        return Some(KeyShape::PemArmour);
    }
    if contains_ci(s, "AGE-SECRET-KEY-1") {
        return Some(KeyShape::AgeSecretKey);
    }
    if contains_ci(s, "PuTTY-User-Key-File") {
        return Some(KeyShape::PuttyKeyFile);
    }
    if s.contains("b3BlbnNzaC1rZXktdjE") {
        return Some(KeyShape::OpenSshPrivateBase64);
    }
    if has_public_key_line(s) {
        return Some(KeyShape::PublicKeyLine);
    }
    if longest_encoded_run(s) >= LONG_RUN {
        return Some(KeyShape::LongEncodedRun);
    }
    None
}

/// The private subset of the table (LP-844): a PEM `PRIVATE KEY` armour
/// (including `OPENSSH PRIVATE KEY`), `AGE-SECRET-KEY-1`, a PuTTY key file
/// header or the OpenSSH private base64 prefix. Public key lines and long runs
/// are not in it, because public keys are long.
///
/// ```
/// use reyin_data::pack::looks_like_private_key;
/// assert!(looks_like_private_key("-----BEGIN PRIVATE KEY-----"));
/// assert!(looks_like_private_key("AGE-SECRET-KEY-1QQQQ"));
/// assert!(!looks_like_private_key("-----BEGIN PUBLIC KEY-----"));
/// ```
#[must_use]
pub fn looks_like_private_key(s: &str) -> bool {
    // Case does not matter for an armour line; PRIVATE KEY also covers
    // the PGP PRIVATE KEY BLOCK armour.
    (contains_ci(s, "-----BEGIN ") && contains_ci(s, "PRIVATE KEY"))
        || contains_ci(s, "AGE-SECRET-KEY-1")
        || contains_ci(s, "PuTTY-User-Key-File")
        || s.contains("b3BlbnNzaC1rZXktdjE")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_is_found() {
        let run = "A".repeat(LONG_RUN);
        let body = "A".repeat(PUBLIC_KEY_BODY_MIN);
        let cases: [(String, KeyShape); 8] = [
            ("x -----BEGIN CERTIFICATE-----".into(), KeyShape::PemArmour),
            ("AGE-SECRET-KEY-1XYZ".into(), KeyShape::AgeSecretKey),
            ("age-secret-key-1xyz".into(), KeyShape::AgeSecretKey),
            (
                "PuTTY-User-Key-File-3: ssh-ed25519".into(),
                KeyShape::PuttyKeyFile,
            ),
            (
                "b3BlbnNzaC1rZXktdjEAAAAA".into(),
                KeyShape::OpenSshPrivateBase64,
            ),
            (format!("ssh-ed25519 {body}"), KeyShape::PublicKeyLine),
            (
                format!("ecdsa-sha2-nistp256 {body} me"),
                KeyShape::PublicKeyLine,
            ),
            (run, KeyShape::LongEncodedRun),
        ];
        for (text, shape) in cases {
            assert_eq!(key_material_shape(&text), Some(shape), "{text:.30}");
        }
    }

    #[test]
    fn near_misses_are_not_found() {
        let short = "A".repeat(LONG_RUN - 1);
        for text in [
            "Example Shop, 1 Sample Street",
            "task-force 123",
            "ssh-ed25519 short",
            "sk- AAAA",
            short.as_str(),
            "",
        ] {
            assert_eq!(key_material_shape(text), None, "{text:.30}");
        }
    }

    #[test]
    fn scan_is_linear_on_hostile_input() {
        // A pack file is at most 512 KiB; a string of repeated prefixes must not be quadratic.
        let t = std::time::Instant::now();
        for unit in ["ssh-", "ssh-ed25519 ", "sk-a ", "ecdsa-", "ssh- "] {
            let s = unit.repeat(512 * 1024 / unit.len());
            // Unbroken units are one long run (a shape); spaced units are not.
            assert_eq!(
                key_material_shape(&s).is_some(),
                !unit.ends_with(' '),
                "{unit}"
            );
        }
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn private_subset() {
        assert!(looks_like_private_key(
            "-----BEGIN OPENSSH PRIVATE KEY-----"
        ));
        assert!(looks_like_private_key("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(looks_like_private_key("PuTTY-User-Key-File-2: ssh-rsa"));
        assert!(looks_like_private_key(
            "-----BEGIN PGP PRIVATE KEY BLOCK-----"
        ));
        assert!(looks_like_private_key(
            "-----begin openssh private key-----"
        ));
        assert!(looks_like_private_key("putty-user-key-file-3: x"));
        assert!(!looks_like_private_key("-----BEGIN CERTIFICATE-----"));
        assert!(!looks_like_private_key(&"A".repeat(500)));
        let body = "A".repeat(PUBLIC_KEY_BODY_MIN);
        assert!(!looks_like_private_key(&format!("ssh-ed25519 {body}")));
    }
}
