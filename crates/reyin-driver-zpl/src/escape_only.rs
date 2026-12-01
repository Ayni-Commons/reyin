//! The escape-only profile for values of a user-started local-file batch (spec DRV-11).
//!
//! **No current code path calls this.** The driver is raster-only (a value reaches the
//! printer as pixels, never as a native ZPL field), so there is nothing to escape today
//! and the driver reports `automation_safe`. The profile is the defined, tested encoding
//! for any future native text path of a driver whose `automation_safe` is false, and it
//! never sets `automation_safe` and never applies to an unattended job. A native text path
//! for automation needs a new decision.
//!
//! ZPL: `^`, `~` and `_` become the field-hex forms `_5E`, `_7E` and `_5F` (the field that carries the value must be opened with the hex indicator, `^FH_`, or the text prints literally); CR, LF and NUL reject the row. The input is the final bytes after code-page conversion. Rejection never includes the value in its message.

use reyin_model::{Error, ErrorCode};

fn rejected(what: &str) -> Error {
    Error::new(
        ErrorCode::EUnsupportedOption,
        format!("a value contains {what}, which the escape-only profile rejects"),
    )
}

/// Encode `value` (final bytes after code-page conversion) in the escape-only profile.
///
/// # Errors
/// `E_UNSUPPORTED_OPTION` when the value contains CR, LF or NUL.
pub fn escape_only_profile(value: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(value.len());
    for &b in value {
        match b {
            b'\r' | b'\n' | 0 => return Err(rejected("CR, LF or NUL")),
            b'^' => out.extend_from_slice(b"_5E"),
            b'~' => out.extend_from_slice(b"_7E"),
            b'_' => out.extend_from_slice(b"_5F"),
            other => out.push(other),
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn escape_only_profile_table() {
        let ok: [(&[u8], &[u8]); 6] = [
            (b"", b""),
            (b"plain 123", b"plain 123"),
            (b"^XA", b"_5EXA"),
            (b"~JA", b"_7EJA"),
            (b"a_b", b"a_5Fb"),
            (b"_5E", b"_5F5E"),
        ];
        for (input, want) in ok {
            assert_eq!(escape_only_profile(input).unwrap(), want, "{input:?}");
        }
        for bad in [&b"a\rb"[..], b"a\nb", b"a\0b", b"\r\n"] {
            assert!(escape_only_profile(bad).is_err(), "{bad:?}");
        }
        let msg = escape_only_profile(b"secret\n").unwrap_err().message;
        assert!(!msg.contains("secret"));
    }
}
