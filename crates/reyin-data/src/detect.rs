//! Format and encoding suggestions (C1-003, C1-004, F1-005). `detect` never
//! decides for the caller: [`read`](crate::read) uses the format it is given.

use crate::table::{EncodingLabel, Format};

/// Bytes `detect` inspects.
pub const DETECT_BYTES: usize = 4096;

const ZIP_MAGIC: [&[u8]; 3] = [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"];
const CFB_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const ODS_MIME: &[u8] = b"application/vnd.oasis.opendocument.spreadsheet";

/// What `detect` found.
///
/// ```
/// use reyin_data::{Format, detect};
/// let d = detect(b"a;b\n1;2\n", Some("orders.csv"));
/// assert_eq!(d.format, Some(Format::Csv));
/// assert!(d.confidence > 0);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Detection {
    /// The suggested format, if any.
    pub format: Option<Format>,
    /// The suggested text encoding of a text format (F1-010 order).
    pub encoding: Option<EncodingLabel>,
    /// Confidence in milli (0 to 1000).
    pub confidence: u16,
    /// Stable reason strings, for example `zip-magic`, `extension-mismatch`.
    pub reasons: Vec<String>,
}

/// Whether the bytes start like an archive or a legacy container, which a text
/// reader must refuse (F1-005, `E-FORMAT-MISMATCH`).
pub(crate) fn is_binary_container(bytes: &[u8]) -> bool {
    ZIP_MAGIC.iter().any(|m| bytes.starts_with(m)) || bytes.starts_with(CFB_MAGIC)
}

fn from_extension(name: &str) -> Option<Format> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "csv" => Some(Format::Csv),
        "tsv" | "tab" => Some(Format::Tsv),
        "json" => Some(Format::Json),
        "ndjson" | "jsonl" => Some(Format::Ndjson),
        "xlsx" => Some(Format::Xlsx),
        "ods" => Some(Format::Ods),
        _ => None,
    }
}

fn zip_format(head: &[u8]) -> Format {
    // First local header: name length at 26, extra length at 28, name at 30.
    let name_len = head
        .get(26..28)
        .map_or(0, |b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let extra_len = head
        .get(28..30)
        .map_or(0, |b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let name = head.get(30..30 + name_len);
    let data = head.get(30 + name_len + extra_len..);
    if name == Some(b"mimetype") && data.is_some_and(|d| d.starts_with(ODS_MIME)) {
        Format::Ods
    } else {
        Format::Xlsx
    }
}

fn first_non_space(head: &[u8]) -> Option<u8> {
    head.iter().copied().find(|b| !b.is_ascii_whitespace())
}

/// `{` followed on a later line by another `{`: one object per line.
fn looks_like_ndjson(head: &[u8]) -> bool {
    let mut lines = head
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace));
    let first = lines.next();
    let second = lines.next();
    matches!((first, second), (Some(a), Some(b))
        if a.trim_ascii().starts_with(b"{") && a.trim_ascii().ends_with(b"}") && b.trim_ascii().starts_with(b"{"))
}

fn encoding_of(head: &[u8], reasons: &mut Vec<String>) -> Option<EncodingLabel> {
    #[cfg(any(feature = "csv", feature = "json"))]
    {
        if let Some((e, _)) = encoding_rs::Encoding::for_bom(head) {
            reasons.push("bom".into());
            return Some(EncodingLabel(e.name().to_ascii_lowercase()));
        }
        if head.contains(&0)
            && let Some(e) = crate::encoding::guess_utf16(head)
        {
            reasons.push("utf16-nul-pattern".into());
            return Some(EncodingLabel(e.name().to_ascii_lowercase()));
        }
        // A multi-byte character cut by the end of the head is not invalid.
        let valid = match std::str::from_utf8(head) {
            Ok(_) => true,
            Err(e) => e.error_len().is_none(),
        };
        if valid {
            reasons.push("utf8-valid".into());
            Some(EncodingLabel("utf-8".into()))
        } else {
            reasons.push("windows-1252-fallback".into());
            Some(EncodingLabel("windows-1252".into()))
        }
    }
    #[cfg(not(any(feature = "csv", feature = "json")))]
    {
        let _ = (head, reasons);
        None
    }
}

/// Suggest a format and an encoding from the first 4 KiB and an optional file
/// name (C1-003). Never decides for the caller, never decompresses, reads at
/// most [`DETECT_BYTES`] bytes and allocates only the result.
pub fn detect(head: &[u8], name_hint: Option<&str>) -> Detection {
    let head = &head[..head.len().min(DETECT_BYTES)];
    let by_name = name_hint.and_then(from_extension);
    let mut reasons = Vec::new();
    let mut by_bytes: Option<Format> = None;
    let mut confidence: u16 = 0;
    let mut encoding = None;

    if ZIP_MAGIC.iter().any(|m| head.starts_with(m)) {
        by_bytes = Some(zip_format(head));
        confidence = 900;
        reasons.push("zip-magic".into());
    } else if head.starts_with(CFB_MAGIC) {
        reasons.push("cfb-magic".into());
        reasons.push("legacy-or-encrypted".into());
    } else {
        let body = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
        match first_non_space(body) {
            Some(b'[') => {
                by_bytes = Some(Format::Json);
                confidence = 800;
                reasons.push("json-array".into());
            }
            Some(b'{') => {
                by_bytes = Some(
                    if looks_like_ndjson(body) || by_name == Some(Format::Ndjson) {
                        Format::Ndjson
                    } else {
                        Format::Json
                    },
                );
                confidence = 700;
                reasons.push("json-object".into());
            }
            Some(_) if !head.is_empty() => {
                encoding = encoding_of(head, &mut reasons);
                by_bytes = Some(if by_name == Some(Format::Tsv) {
                    Format::Tsv
                } else {
                    Format::Csv
                });
                confidence = 500;
                reasons.push("text".into());
            }
            _ => {}
        }
    }

    if let (Some(b), Some(n)) = (by_bytes, by_name) {
        let compatible = b == n
            || matches!(
                (b, n),
                (Format::Csv, Format::Tsv)
                    | (Format::Json, Format::Ndjson)
                    | (Format::Ndjson, Format::Json)
            );
        if compatible {
            confidence = confidence.saturating_add(100).min(1000);
            reasons.push("extension-agrees".into());
        } else {
            confidence = 0;
            reasons.push("extension-mismatch".into());
        }
    } else if by_bytes.is_none() && by_name.is_some() {
        confidence = 300;
        reasons.push("extension-only".into());
    }
    Detection {
        format: by_bytes.or(by_name),
        encoding,
        confidence,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_given_a_csv_name_has_zero_confidence() {
        let d = detect(b"PK\x03\x04rest", Some("data.csv"));
        assert_eq!(d.format, Some(Format::Xlsx));
        assert_eq!(d.confidence, 0);
        assert!(d.reasons.contains(&"extension-mismatch".to_owned()));
        assert!(is_binary_container(b"PK\x03\x04"));
        assert!(is_binary_container(CFB_MAGIC));
        assert!(!is_binary_container(b"a,b"));
    }

    #[test]
    fn json_and_ndjson_shapes() {
        assert_eq!(detect(b" [{\"a\":1}]", None).format, Some(Format::Json));
        assert_eq!(
            detect(b"{\"a\":1}\n{\"a\":2}\n", None).format,
            Some(Format::Ndjson)
        );
        assert_eq!(
            detect(b"{\"records\":[]}", Some("x.json")).format,
            Some(Format::Json)
        );
    }

    #[test]
    fn text_gets_an_encoding() {
        let d = detect(b"\xEF\xBB\xBFa,b\n", Some("x.csv"));
        assert_eq!(d.format, Some(Format::Csv));
        // Encodings are suggested only when a text reader is compiled in.
        if cfg!(any(feature = "csv", feature = "json")) {
            assert_eq!(d.encoding.unwrap().0, "utf-8");
            let d = detect(b"a\0,\0b\0\n\0", None);
            assert_eq!(d.encoding.unwrap().0, "utf-16le");
            let d = detect(b"Caf\xE9;1\n", None);
            assert_eq!(d.encoding.unwrap().0, "windows-1252");
        } else {
            assert!(d.encoding.is_none());
        }
    }

    #[test]
    fn empty_input_and_oversized_head_are_safe() {
        assert_eq!(detect(b"", None).format, None);
        let big = vec![b'a'; 100_000];
        assert!(detect(&big, None).confidence > 0);
    }

    #[test]
    fn ods_is_told_from_xlsx_by_the_first_entry() {
        let mut h = b"PK\x03\x04".to_vec();
        h.extend_from_slice(&[0; 22]); // up to offset 26
        h.extend_from_slice(&8u16.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(b"mimetype");
        h.extend_from_slice(ODS_MIME);
        assert_eq!(detect(&h, None).format, Some(Format::Ods));
    }
}
