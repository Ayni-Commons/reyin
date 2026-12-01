//! Text of cells: the `_xHHHH_` escape (F1-034).

use std::borrow::Cow;

fn hex4(b: &[u8]) -> Option<u32> {
    if b.len() != 4 {
        return None;
    }
    let mut v = 0u32;
    for &c in b {
        v = v * 16 + char::from(c).to_digit(16)?;
    }
    Some(v)
}

/// If `b` starts with an escape `_xHHHH_`, its code unit.
fn escape_at(b: &[u8]) -> Option<u32> {
    if b.len() >= 7 && b[0] == b'_' && b[1] == b'x' && b[6] == b'_' {
        hex4(&b[2..6])
    } else {
        None
    }
}

/// Decode the escapes of ST_Xstring in **one left-to-right pass** that never
/// re-scans its own output: `_x005F_x0041_` gives the literal text `_x0041_`.
/// Two escapes that form a surrogate pair give the one code point.
///
/// # Errors
/// `Err(())` for U+0000 or a lone surrogate (a per-row `E-XLSX-CELL-VALUE`).
#[allow(clippy::result_unit_err)]
pub(super) fn decode_xstring(raw: &str) -> Result<Cow<'_, str>, ()> {
    if !raw.contains("_x") {
        return Ok(Cow::Borrowed(raw));
    }
    let b = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut start = 0usize;
    while i < b.len() {
        if b[i] == b'_'
            && let Some(unit) = b.get(i..).and_then(escape_at)
        {
            out.push_str(&raw[start..i]);
            let mut used = 7usize;
            let ch = match unit {
                0 => return Err(()),
                0xD800..=0xDBFF => {
                    // A low surrogate escape must follow at once.
                    let low = b.get(i + 7..).and_then(escape_at);
                    match low {
                        Some(l @ 0xDC00..=0xDFFF) => {
                            used = 14;
                            char::from_u32(0x10000 + ((unit - 0xD800) << 10) + (l - 0xDC00))
                        }
                        _ => return Err(()),
                    }
                }
                0xDC00..=0xDFFF => return Err(()),
                u => char::from_u32(u),
            };
            out.push(ch.ok_or(())?);
            i += used;
            start = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&raw[start..]);
    Ok(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Result<String, ()> {
        decode_xstring(s).map(Cow::into_owned)
    }

    #[test]
    fn escapes_decode_in_one_pass() {
        assert_eq!(d("plain").unwrap(), "plain");
        assert_eq!(d("a_x0041_b").unwrap(), "aAb");
        assert_eq!(d("_x005F_").unwrap(), "_");
        assert_eq!(d("_x005F_x0041_").unwrap(), "_x0041_");
        assert_eq!(d("_x005f_x0041_").unwrap(), "_x0041_");
        assert_eq!(d("_x0001_").unwrap(), "\u{1}");
        assert_eq!(d("_x00e9_").unwrap(), "\u{e9}");
        assert_eq!(d("_x00E9_").unwrap(), "\u{e9}");
        // Not escapes: left as written.
        assert_eq!(d("_x00G9_").unwrap(), "_x00G9_");
        assert_eq!(d("_x004_").unwrap(), "_x004_");
        assert_eq!(d("_X0041_").unwrap(), "_X0041_");
        assert_eq!(d("__x0041_").unwrap(), "_A");
        assert_eq!(d("_x0041").unwrap(), "_x0041");
    }

    #[test]
    fn surrogate_pairs_join_and_lone_surrogates_fail() {
        assert_eq!(d("_xD83D__xDE00_").unwrap(), "\u{1F600}");
        assert!(d("_xD83D_").is_err());
        assert!(d("_xDE00_").is_err());
        assert!(d("_xD83D_a_xDE00_").is_err());
        assert!(d("_x0000_").is_err());
    }
}
