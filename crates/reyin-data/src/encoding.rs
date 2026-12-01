//! Text decoding for CSV and TSV (F1 section 3.1 and 3.3), done by `encoding_rs`.
//!
//! Order of decision (first match wins): explicit override, BOM, valid UTF-8,
//! UTF-16 NUL pattern (guessed), windows-1252 fallback. UTF-16 text is full of
//! NUL bytes that are also valid UTF-8, so the NUL pattern is tried before
//! UTF-8 whenever the first KiB holds a NUL byte.

#[cfg(feature = "csv")]
use std::borrow::Cow;

use encoding_rs::{
    BIG5, EUC_KR, Encoding, GBK, ISO_8859_2, ISO_8859_15, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE,
    WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1254,
};

use crate::error::{DataError, codes};
use crate::table::EncodingLabel;
#[cfg(feature = "csv")]
use crate::table::{Diagnostic, Severity, clip_text};

/// Labels accepted as an override, as resolved encodings (F1 section 3.3).
const ALLOWED: [&Encoding; 13] = [
    UTF_8,
    UTF_16LE,
    UTF_16BE,
    WINDOWS_1252,
    ISO_8859_2,
    ISO_8859_15,
    WINDOWS_1250,
    WINDOWS_1251,
    WINDOWS_1254,
    SHIFT_JIS,
    GBK,
    BIG5,
    EUC_KR,
];

/// Bytes inspected by the UTF-16 NUL-pattern guess.
const GUESS_WINDOW: usize = 1024;

#[cfg(feature = "csv")]
/// The decoded text, the encoding used and the warnings of the decision.
pub(crate) struct Decoded<'a> {
    pub text: Cow<'a, str>,
    pub label: EncodingLabel,
    pub warnings: Vec<Diagnostic>,
}

#[cfg(feature = "csv")]
fn label_of(e: &'static Encoding) -> EncodingLabel {
    EncodingLabel(e.name().to_ascii_lowercase())
}

fn enc_err(code: &'static str, message: String) -> DataError {
    DataError::Encoding { code, message }
}

/// Resolve an override label; only the allow list of F1 section 3.3 is accepted.
pub(crate) fn resolve_override(label: &EncodingLabel) -> Result<&'static Encoding, DataError> {
    let unsupported = || {
        DataError::encoding(
            codes::ENC_UNSUPPORTED,
            "unsupported encoding label",
            Some(&label.0),
        )
    };
    let e = Encoding::for_label(label.0.trim().as_bytes()).ok_or_else(unsupported)?;
    if ALLOWED.contains(&e) {
        Ok(e)
    } else {
        Err(unsupported())
    }
}

#[cfg(feature = "csv")]
fn is_utf16(e: &'static Encoding) -> bool {
    e == UTF_16LE || e == UTF_16BE
}

/// Position of the first NUL byte.
fn find_nul(bytes: &[u8]) -> Option<usize> {
    bytes.iter().position(|&b| b == 0)
}

#[cfg(feature = "csv")]
/// Strictly decode `bytes` (already without BOM) as `enc`; `base` is the number
/// of bytes stripped before them, so offsets refer to the input.
fn decode_strict<'a>(
    enc: &'static Encoding,
    bytes: &'a [u8],
    base: usize,
) -> Result<Cow<'a, str>, DataError> {
    if is_utf16(enc) {
        if !bytes.len().is_multiple_of(2) {
            return Err(enc_err(
                codes::ENC_INVALID,
                "UTF-16 input has an odd number of bytes".into(),
            ));
        }
        let text = enc
            .decode_without_bom_handling_and_without_replacement(bytes)
            .ok_or_else(|| {
                enc_err(
                    codes::ENC_INVALID,
                    "invalid UTF-16 (unpaired surrogate)".into(),
                )
            })?;
        if let Some(at) = text.find('\0') {
            return Err(enc_err(
                codes::NUL,
                format!("NUL character at decoded offset {at}"),
            ));
        }
        return Ok(text);
    }
    if let Some(at) = find_nul(bytes) {
        return Err(enc_err(
            codes::NUL,
            format!("NUL byte at offset {}", base + at),
        ));
    }
    if enc == UTF_8 {
        return match std::str::from_utf8(bytes) {
            Ok(s) => Ok(Cow::Borrowed(s)),
            Err(e) => Err(enc_err(
                codes::ENC_INVALID,
                format!("invalid UTF-8 at offset {}", base + e.valid_up_to()),
            )),
        };
    }
    enc.decode_without_bom_handling_and_without_replacement(bytes)
        .ok_or_else(|| {
            enc_err(
                codes::ENC_INVALID,
                format!("bytes are not valid {}", clip_text(enc.name())),
            )
        })
}

/// Guess UTF-16 without a BOM from the NUL pattern of the first KiB: nearly
/// every second byte is NUL and the other bytes are not (ASCII-heavy text).
pub(crate) fn guess_utf16(bytes: &[u8]) -> Option<&'static Encoding> {
    let window = &bytes[..bytes.len().min(GUESS_WINDOW) & !1];
    let pairs = window.len() / 2;
    if pairs == 0 {
        return None;
    }
    let (mut lo_nul, mut hi_nul) = (0usize, 0usize);
    for p in window.as_chunks::<2>().0 {
        lo_nul += usize::from(p[0] == 0);
        hi_nul += usize::from(p[1] == 0);
    }
    // At least 80 percent of the pairs have a NUL on one side and at most 5
    // percent on the other (a character such as U+0100 has a zero low byte).
    if hi_nul * 5 >= pairs * 4 && lo_nul * 20 <= pairs {
        Some(UTF_16LE)
    } else if lo_nul * 5 >= pairs * 4 && hi_nul * 20 <= pairs {
        Some(UTF_16BE)
    } else {
        None
    }
}

#[cfg(feature = "csv")]
/// Decode `bytes` for CSV or TSV.
pub(crate) fn decode_text<'a>(
    bytes: &'a [u8],
    over: Option<&EncodingLabel>,
) -> Result<Decoded<'a>, DataError> {
    let over = over.map(resolve_override).transpose()?;
    let bom = Encoding::for_bom(bytes);
    let mut warnings = Vec::new();
    let (enc, body, base) = match (over, bom) {
        (Some(o), Some((b, n))) => {
            if o != b {
                return Err(enc_err(
                    codes::ENC_BOM_MISMATCH,
                    format!("BOM says {} but the override says {}", b.name(), o.name()),
                ));
            }
            (o, &bytes[n..], n)
        }
        (Some(o), None) => (o, bytes, 0),
        (None, Some((b, n))) => (b, &bytes[n..], n),
        (None, None) => {
            if find_nul(&bytes[..bytes.len().min(GUESS_WINDOW)]).is_some()
                && let Some(g) = guess_utf16(bytes)
            {
                warnings.push(Diagnostic::new("W-ENC-GUESSED", Severity::Warning, None));
                (g, bytes, 0)
            } else if std::str::from_utf8(bytes).is_ok() {
                (UTF_8, bytes, 0)
            } else {
                // Windows-1252 never fails; a NUL byte is still an error (F1-083).
                if let Some(at) = find_nul(bytes) {
                    return Err(enc_err(codes::NUL, format!("NUL byte at offset {at}")));
                }
                warnings.push(Diagnostic::new("W-ENC-FALLBACK", Severity::Warning, None));
                (WINDOWS_1252, bytes, 0)
            }
        }
    };
    let text = decode_strict(enc, body, base)?;
    Ok(Decoded {
        text,
        label: label_of(enc),
        warnings,
    })
}

#[cfg(feature = "json")]
/// Decode `bytes` for JSON and NDJSON: UTF-8 only, with an optional BOM
/// (F1-084, F1-095). UTF-16 and any other encoding are rejected.
pub(crate) fn decode_utf8_only<'a>(
    bytes: &'a [u8],
    over: Option<&EncodingLabel>,
) -> Result<&'a str, DataError> {
    let unsupported = |what: &'static str| DataError::encoding(codes::ENC_UNSUPPORTED, what, None);
    if let Some(o) = over
        && resolve_override(o)? != UTF_8
    {
        return Err(unsupported("JSON is UTF-8 only"));
    }
    let (body, base) = match Encoding::for_bom(bytes) {
        Some((e, n)) if e == UTF_8 => (&bytes[n..], n),
        Some(_) => return Err(unsupported("UTF-16 JSON is not supported")),
        None => (bytes, 0),
    };
    if find_nul(&body[..body.len().min(GUESS_WINDOW)]).is_some() && guess_utf16(body).is_some() {
        return Err(unsupported("UTF-16 JSON is not supported"));
    }
    if let Some(at) = find_nul(body) {
        return Err(enc_err(
            codes::NUL,
            format!("NUL byte at offset {}", base + at),
        ));
    }
    std::str::from_utf8(body).map_err(|e| {
        enc_err(
            codes::ENC_INVALID,
            format!("invalid UTF-8 at offset {}", base + e.valid_up_to()),
        )
    })
}

#[cfg(all(test, feature = "csv", feature = "json"))]
mod tests {
    use super::*;

    fn dec(bytes: &[u8]) -> Result<Decoded<'_>, DataError> {
        decode_text(bytes, None)
    }

    fn label(s: &str) -> EncodingLabel {
        EncodingLabel(s.to_owned())
    }

    #[test]
    fn utf8_bom_is_stripped_once() {
        let d = dec(b"\xEF\xBB\xBFa,b\n").unwrap();
        assert_eq!(d.text, "a,b\n");
        assert_eq!(d.label.0, "utf-8");
        // A second BOM stays as data (F1-012).
        let d = dec(b"\xEF\xBB\xBF\xEF\xBB\xBFa").unwrap();
        assert_eq!(d.text, "\u{FEFF}a");
    }

    #[test]
    fn invalid_utf8_after_bom_is_an_error_with_offset() {
        let e = dec(b"\xEF\xBB\xBFab\xFF").err().unwrap();
        assert_eq!(e.code(), "E-ENC-INVALID");
        assert!(e.to_string().contains("offset 5"), "{e}");
    }

    #[test]
    fn utf16_with_bom_both_orders() {
        let d = dec(b"\xFF\xFEa\0,\0b\0").unwrap();
        assert_eq!(d.text, "a,b");
        assert_eq!(d.label.0, "utf-16le");
        let d = dec(b"\xFE\xFF\0a\0,\0b").unwrap();
        assert_eq!(d.text, "a,b");
        assert_eq!(d.label.0, "utf-16be");
    }

    #[test]
    fn utf16_odd_length_and_lone_surrogate_are_errors() {
        assert_eq!(
            dec(b"\xFF\xFEa\0b").err().unwrap().code(),
            codes::ENC_INVALID
        );
        assert_eq!(
            dec(b"\xFF\xFE\x00\xD8a\0").err().unwrap().code(),
            codes::ENC_INVALID
        );
    }

    #[test]
    fn utf16_without_bom_is_guessed() {
        let d = dec(b"a\0,\0b\0\n\x001\0,\x002\0").unwrap();
        assert_eq!(d.text, "a,b\n1,2");
        assert_eq!(d.warnings[0].code, "W-ENC-GUESSED");
        let d = dec(b"\0a\0,\0b\0\n").unwrap();
        assert_eq!(d.label.0, "utf-16be");
    }

    #[test]
    fn nul_in_utf8_is_an_error_with_offset() {
        let e = dec(b"abc\0def").err().unwrap();
        assert_eq!(e.code(), "E-NUL");
        assert!(e.to_string().contains("offset 3"), "{e}");
        // Also when the rest is invalid UTF-8 (fallback path).
        let e = dec(b"ab\xE9\0").err().unwrap();
        assert_eq!(e.code(), "E-NUL");
    }

    #[test]
    fn nul_in_decoded_utf16_is_an_error() {
        let e = dec(b"\xFF\xFEa\0\0\0b\0").err().unwrap();
        assert_eq!(e.code(), "E-NUL");
    }

    #[test]
    fn invalid_utf8_falls_back_to_windows_1252() {
        let d = dec(b"name,note\nCaf\xE9,\x80 5 \x93ok\x94\n").unwrap();
        assert_eq!(
            d.text,
            "name,note\nCaf\u{e9},\u{20AC} 5 \u{201C}ok\u{201D}\n"
        );
        assert_eq!(d.label.0, "windows-1252");
        assert_eq!(d.warnings[0].code, "W-ENC-FALLBACK");
    }

    #[test]
    fn windows_1252_maps_the_whole_c1_range_as_whatwg() {
        // Undefined bytes map to the C1 code points, as in the WHATWG table.
        let bytes: Vec<u8> = (0x80u8..=0x9F).collect();
        let d = decode_text(&bytes, Some(&label("windows-1252"))).unwrap();
        assert_eq!(d.text.chars().count(), 32);
        assert_eq!(d.text.chars().next(), Some('\u{20AC}'));
        assert!(d.text.contains('\u{0081}'));
    }

    #[test]
    fn explicit_latin1_follows_whatwg() {
        // Deliberate change (F1 section 3.3): 0x80 is the euro sign under iso-8859-1.
        let d = decode_text(b"a\n\x80\xFC\n", Some(&label("iso-8859-1"))).unwrap();
        assert_eq!(d.text, "a\n\u{20AC}\u{fc}\n");
        assert_eq!(d.label.0, "windows-1252");
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn override_wins_and_utf8_override_is_strict() {
        let e = decode_text(b"a\xE9", Some(&label("utf-8"))).err().unwrap();
        assert_eq!(e.code(), "E-ENC-INVALID");
        assert!(e.to_string().contains("offset 1"), "{e}");
        let d = decode_text(b"\xE9", Some(&label("ISO-8859-2"))).unwrap();
        assert_eq!(d.text, "\u{e9}");
        let d = decode_text(b"\x93\xfa", Some(&label("shift_jis"))).unwrap();
        assert_eq!(d.text, "\u{65e5}");
    }

    #[test]
    fn bom_versus_override() {
        let e = decode_text(b"\xFF\xFEa\0", Some(&label("utf-8")))
            .err()
            .unwrap();
        assert_eq!(e.code(), "E-ENC-BOM-MISMATCH");
        let e = decode_text(b"\xEF\xBB\xBFa", Some(&label("windows-1252")))
            .err()
            .unwrap();
        assert_eq!(e.code(), "E-ENC-BOM-MISMATCH");
        // Same family: the BOM is stripped.
        let d = decode_text(b"\xEF\xBB\xBFa", Some(&label("utf-8"))).unwrap();
        assert_eq!(d.text, "a");
        let d = decode_text(b"\xFF\xFEa\0", Some(&label("utf-16le"))).unwrap();
        assert_eq!(d.text, "a");
    }

    #[test]
    fn unknown_and_disallowed_labels_are_unsupported() {
        for l in ["klingon", "gb18030", "utf-7", "iso-2022-jp", "replacement"] {
            let e = decode_text(b"a", Some(&label(l))).err().unwrap();
            assert_eq!(e.code(), "E-ENC-UNSUPPORTED", "{l}");
        }
        let e = decode_text(b"a", Some(&label(&"x".repeat(500))))
            .err()
            .unwrap();
        assert!(e.to_string().len() < 120);
    }

    #[test]
    fn json_decoding_is_utf8_only() {
        assert_eq!(decode_utf8_only(b"\xEF\xBB\xBF[]", None).unwrap(), "[]");
        for bad in [&b"\xFF\xFE[\0]\0"[..], b"[\0]\0", b"\0[\0]"] {
            let e = decode_utf8_only(bad, None).err().unwrap();
            assert_eq!(e.code(), "E-ENC-UNSUPPORTED");
        }
        let e = decode_utf8_only(b"[\"\xE9\"]", None).err().unwrap();
        assert_eq!(e.code(), "E-ENC-INVALID");
        let e = decode_utf8_only(b"[\"a\0b\"]", None).err().unwrap();
        assert_eq!(e.code(), "E-NUL");
        let e = decode_utf8_only(b"[]", Some(&label("windows-1252")))
            .err()
            .unwrap();
        assert_eq!(e.code(), "E-ENC-UNSUPPORTED");
    }
}
