//! The escape-only profile for values of a user-started local-file batch (spec DRV-11).
//!
//! **No current code path calls this.** The driver is raster-only (a value reaches the
//! printer as pixels, never as a native ESC/POS field), so there is nothing to escape today
//! and the driver reports `automation_safe`. The profile is the defined, tested encoding
//! for any future native text path of a driver whose `automation_safe` is false, and it
//! never sets `automation_safe` and never applies to an unattended job. A native text path
//! for automation needs a new decision.
//!
//! ESC/POS: every C0 control (U+0000 to U+001F), U+007F and every C1 control (U+0080 to U+009F) rejects the row, ESC, GS, FS, DLE and CAN included, and nothing is replaced. The check runs on the **final bytes after code-page conversion**, so a character that the code page maps to a control byte (for example `←` to ESC in code page 437) is rejected too. A character the code page cannot map rejects the row. Rejection never includes the value in its message.

use reyin_model::{Error, ErrorCode};

fn rejected(what: &str) -> Error {
    Error::new(
        ErrorCode::EUnsupportedOption,
        format!("a value contains {what}, which the escape-only profile rejects"),
    )
}

/// Encode `value` in the escape-only profile: `encode` is the code page conversion of the
/// printer (one byte per character, `None` when the page has no such character). The
/// result is the converted bytes, none of which is a control byte.
///
/// # Errors
/// `E_UNSUPPORTED_OPTION` when a character is a C1 control, has no mapping, or converts to a
/// C0 control byte (0x00 to 0x1F) or DEL (0x7F).
pub fn escape_only_profile(
    value: &str,
    encode: impl Fn(char) -> Option<u8>,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(value.len());
    for c in value.chars() {
        if ('\u{80}'..='\u{9f}').contains(&c) {
            return Err(rejected("a C1 control character"));
        }
        let b = encode(c).ok_or_else(|| rejected("a character the code page cannot encode"))?;
        if b < 0x20 || b == 0x7f {
            return Err(rejected("a character that becomes a control byte"));
        }
        out.push(b);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A small slice of code page 437 in its graphic mapping, where several symbols sit at
    /// control positions.
    fn cp437(c: char) -> Option<u8> {
        match c {
            '\u{20}'..='\u{7e}' => Some(c as u8),
            '\u{263a}' => Some(0x01),
            '\u{2190}' => Some(0x1b),
            '\u{2194}' => Some(0x1d),
            '\u{e9}' => Some(0x82),
            _ => None,
        }
    }

    #[test]
    fn escape_only_profile_table() {
        assert_eq!(escape_only_profile("", cp437).unwrap(), b"");
        assert_eq!(
            escape_only_profile("plain 123", cp437).unwrap(),
            b"plain 123"
        );
        assert_eq!(escape_only_profile("caf\u{e9}", cp437).unwrap(), b"caf\x82");
        // Controls before conversion: every C0, DEL and every C1 (ESC, GS, FS, DLE, CAN included).
        let mut bad: Vec<char> = (0u32..=0x1f).filter_map(char::from_u32).collect();
        bad.push('\u{7f}');
        bad.extend((0x80u32..=0x9f).filter_map(char::from_u32));
        for c in bad {
            let identity = |c: char| u8::try_from(u32::from(c)).ok();
            assert!(
                escape_only_profile(&format!("a{c}b"), identity).is_err(),
                "U+{:04X}",
                c as u32
            );
        }
        // Controls made by the code page: `\u{2190}@` would be ESC @ (initialise) on the wire.
        for bad in ["\u{2190}@", "\u{2194}", "\u{263a}", "a\u{2190}"] {
            assert!(escape_only_profile(bad, cp437).is_err(), "{bad:?}");
        }
        // No mapping: rejected, never replaced.
        assert!(escape_only_profile("\u{1f4a5}", cp437).is_err());
        let msg = escape_only_profile("secret\u{2190}", cp437)
            .unwrap_err()
            .message;
        assert!(!msg.contains("secret"));
    }
}
