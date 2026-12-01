//! The escape-only profile for values of a user-started local-file batch (spec DRV-11).
//!
//! **No current code path calls this.** The driver is raster-only (a value reaches the
//! printer as pixels, never as a native CPCL field), so there is nothing to escape today
//! and the driver reports `automation_safe`. The profile is the defined, tested encoding
//! for any future native text path of a driver whose `automation_safe` is false, and it
//! never sets `automation_safe` and never applies to an unattended job. A native text path
//! for automation needs a new decision.
//!
//! CPCL: CR, LF and NUL reject the row; `"` becomes the closing double quotation mark of the code page (the caller passes its bytes, for example 0x94 in Windows-1252); a value that starts with `!` gets one space prefixed. The input is the final bytes after code-page conversion. Rejection never includes the value in its message.

use reyin_model::{Error, ErrorCode};

fn rejected(what: &str) -> Error {
    Error::new(
        ErrorCode::EUnsupportedOption,
        format!("a value contains {what}, which the escape-only profile rejects"),
    )
}

/// Encode `value` (final bytes after code-page conversion) in the escape-only profile;
/// `closing_quote` is the code page's encoding of U+201D.
///
/// # Errors
/// `E_UNSUPPORTED_OPTION` when the value contains CR, LF or NUL, or when `closing_quote`
/// itself contains `"`, CR, LF or NUL.
pub fn escape_only_profile(value: &[u8], closing_quote: &[u8]) -> Result<Vec<u8>, Error> {
    if closing_quote
        .iter()
        .any(|b| matches!(b, b'"' | b'\r' | b'\n' | 0))
    {
        return Err(rejected("an unusable replacement quote"));
    }
    let mut out = Vec::with_capacity(value.len() + 1);
    if value.first() == Some(&b'!') {
        out.push(b' ');
    }
    for &b in value {
        match b {
            b'\r' | b'\n' | 0 => return Err(rejected("CR, LF or NUL")),
            b'"' => out.extend_from_slice(closing_quote),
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
        let q = [0x94u8];
        let ok: [(&[u8], &[u8]); 5] = [
            (b"", b""),
            (b"plain 123", b"plain 123"),
            (b"say \"hi\"", b"say \x94hi\x94"),
            (b"! UTILITIES", b" ! UTILITIES"),
            (b"a!b", b"a!b"),
        ];
        for (input, want) in ok {
            assert_eq!(escape_only_profile(input, &q).unwrap(), want, "{input:?}");
        }
        for bad in [&b"a\rb"[..], b"a\nb", b"a\0b"] {
            assert!(escape_only_profile(bad, &q).is_err(), "{bad:?}");
        }
        assert!(escape_only_profile(b"x", b"\"").is_err());
    }
}
