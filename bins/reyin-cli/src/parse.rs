//! Argument parsers shared by the commands.
//!
//! Every parser returns a typed error whose code maps to the documented exit
//! class: bad input is a usage error (exit 1), never a panic.

use std::path::{Path, PathBuf};

use reyin::qr::Payload;
use reyin::templates::Record;
use reyin_data::{
    Format, ReadOptions, Severity, Source, SourceKind, TypeTarget, Typed, TypingOptions, parse_cell,
};
use reyin_model::label::{VariableDecl, VariableKind};
use reyin_model::options::{Dither, Scaling};
use serde_json::Value;

/// A usage error: a bad argument or an unsupported request (exit 1).
pub(crate) fn usage(message: impl Into<String>) -> reyin::Error {
    reyin::Error::new(reyin::ErrorCode::EUnsupportedOption, message)
}

/// An internal error: an operation that should have worked failed (exit 10).
pub(crate) fn internal(message: impl Into<String>) -> reyin::Error {
    reyin::Error::new(reyin::ErrorCode::EInternal, message)
}

/// A transport-level failure: link, bind or permission problems (exit 5).
pub(crate) fn transport(message: impl Into<String>) -> reyin::Error {
    reyin::Error::new(reyin::ErrorCode::ETransportPipe, message)
}

/// A failure to reason about a document the user supplied (exit 1).
pub(crate) fn invalid_document(message: impl Into<String>) -> reyin::Error {
    reyin::Error::new(reyin::ErrorCode::EInvalidDocument, message)
}

/// The largest document the CLI reads into memory (matches the core's label
/// input limit, so nothing is read that the engine would reject anyway).
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;

/// Read a file with an explicit size bound.
///
/// Parsers of user-supplied documents must not materialize unbounded input; the
/// core applies the same 8 MiB limit to label documents, so the CLI fails early
/// with a usage error instead of reading it first.
pub(crate) fn read_bounded(path: &Path, what: &str) -> Result<Vec<u8>, reyin::Error> {
    let metadata = std::fs::metadata(path)
        .map_err(|_| usage(format!("cannot read {what} {}", path.display())))?;
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Err(invalid_document(format!(
            "{what} {} is larger than {} MiB",
            path.display(),
            MAX_DOCUMENT_BYTES / (1024 * 1024)
        )));
    }
    std::fs::read(path).map_err(|_| usage(format!("cannot read {what} {}", path.display())))
}

/// Parse a physical length into micrometres.
///
/// A bare number is millimetres, `mm` and `in` suffixes select millimetres or
/// inches. The value must be positive and fit the micrometre type.
pub(crate) fn parse_length(text: &str) -> Result<reyin::Um, reyin::Error> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let (number, per_unit) = if let Some(value) = lower.strip_suffix("mm") {
        (value, 1_000.0)
    } else if let Some(value) = lower.strip_suffix("in") {
        (value, 25_400.0)
    } else {
        (lower.as_str(), 1_000.0)
    };
    let value: f64 = number
        .trim()
        .parse()
        .map_err(|_| usage(format!("invalid length {text:?}; use e.g. 25mm or 4in")))?;
    let um = value * per_unit;
    if !um.is_finite() || um <= 0.0 || um > f64::from(i32::MAX) {
        return Err(usage(format!("length {text:?} is out of range")));
    }
    Ok(reyin::Um(um.round() as i32))
}

/// A parsed `--media` value.
pub(crate) enum MediaChoice {
    /// Explicit `WIDTHxLENGTH` inches.
    Size(reyin::MediaSize),
    /// A media profile from the catalog.
    Profile(Box<reyin::MediaProfile>),
}

/// Parse `--media`: a catalog media-profile id, or `WIDTHxLENGTH` inches.
pub(crate) fn parse_media_choice(
    text: &str,
    catalog: &reyin_profiles::Catalog,
) -> Result<MediaChoice, reyin::Error> {
    if let Some(profile) = catalog.media().find(|media| media.id.0 == text) {
        return Ok(MediaChoice::Profile(Box::new(profile.clone())));
    }
    let (width, length) = text.split_once(['x', 'X']).ok_or_else(|| {
        usage("--media must be a media-profile id or WIDTHxLENGTH inches, e.g. 4x6")
    })?;
    let width: f64 = width
        .trim()
        .parse()
        .map_err(|_| usage("invalid media width"))?;
    let length: f64 = length
        .trim()
        .parse()
        .map_err(|_| usage("invalid media length"))?;
    if !(0.1..=100.0).contains(&width) || !(0.1..=100.0).contains(&length) {
        return Err(usage("media dimensions must be between 0.1 and 100 inches"));
    }
    Ok(MediaChoice::Size(reyin::MediaSize {
        width: reyin::Um::from_inches_f(width),
        length: Some(reyin::Um::from_inches_f(length)),
    }))
}

/// Parse a kebab-case option value with serde's own error message.
fn serde_value<T: serde::de::DeserializeOwned>(
    text: &str,
    what: &str,
    allowed: &str,
) -> Result<T, reyin::Error> {
    serde_json::from_value(Value::String(text.to_string()))
        .map_err(|_| usage(format!("invalid {what} {text:?}; allowed: {allowed}")))
}

/// Parse `--label-mode`.
pub(crate) fn parse_label_mode(text: &str) -> Result<reyin::LabelMode, reyin::Error> {
    serde_value(
        text,
        "--label-mode",
        "tear-off, peel-off, cutter, cutter-delayed, rewind, applicator, kiosk",
    )
}

/// Parse `--scaling`.
pub(crate) fn parse_scaling(text: &str) -> Result<Scaling, reyin::Error> {
    serde_value(text, "--scaling", "none, fit, fill, auto")
}

/// Parse `--tracking`.
pub(crate) fn parse_tracking(text: &str) -> Result<reyin::MediaTracking, reyin::Error> {
    serde_value(text, "--tracking", "gap, mark, continuous")
}

/// Parse `--dither`: `ordered`, `floyd-steinberg`, `atkinson` or
/// `threshold:LEVEL`/`threshold=LEVEL` with LEVEL 0..=255.
pub(crate) fn parse_dither(text: &str) -> Result<Dither, reyin::Error> {
    let lower = text.to_ascii_lowercase();
    if let Some(level) = lower
        .strip_prefix("threshold:")
        .or_else(|| lower.strip_prefix("threshold="))
    {
        let level: u8 = level
            .trim()
            .parse()
            .map_err(|_| usage("--dither threshold level must be 0..=255"))?;
        return Ok(Dither::Threshold { level });
    }
    match lower.as_str() {
        "ordered" => Ok(Dither::Ordered),
        "floyd-steinberg" => Ok(Dither::FloydSteinberg),
        "atkinson" => Ok(Dither::Atkinson),
        _ => Err(usage(format!(
            "invalid --dither {text:?}; allowed: ordered, floyd-steinberg, atkinson, threshold:LEVEL"
        ))),
    }
}

/// Parse `--ecc`.
pub(crate) fn parse_ecc(text: &str) -> Result<reyin::qr::Ecc, reyin::Error> {
    match text.to_ascii_uppercase().as_str() {
        "L" => Ok(reyin::qr::Ecc::L),
        "M" => Ok(reyin::qr::Ecc::M),
        "Q" => Ok(reyin::qr::Ecc::Q),
        "H" => Ok(reyin::qr::Ecc::H),
        _ => Err(usage(format!(
            "invalid --ecc {text:?}; allowed: L, M, Q, H (L gives the smallest symbol but may not scan reliably)"
        ))),
    }
}

/// Parse `--emulator`.
pub(crate) fn parse_emulator(text: &str) -> Result<reyin::sim::Emulator, reyin::Error> {
    use std::str::FromStr as _;
    reyin::sim::Emulator::from_str(text).map_err(|_| {
        usage(format!(
            "invalid --emulator {text:?}; allowed: {}",
            reyin::sim::Emulator::ALL
                .iter()
                .map(|emulator| emulator.id())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })
}

/// Parse `--transport` into the link kinds to register, or `None` for all.
pub(crate) fn parse_transport(
    text: &str,
) -> Result<Option<Vec<reyin::TransportKind>>, reyin::Error> {
    use reyin::TransportKind::*;
    match text.to_ascii_lowercase().as_str() {
        "all" => Ok(None),
        "usb" => Ok(Some(vec![Usb])),
        "bt" | "bt-classic" => Ok(Some(vec![BtClassic])),
        "ble" => Ok(Some(vec![Ble])),
        "tcp" => Ok(Some(vec![Tcp])),
        "sim" => Ok(Some(vec![Sim])),
        _ => Err(usage(format!(
            "invalid --transport {text:?}; allowed: usb, bt, ble, tcp, sim, all"
        ))),
    }
}

/// Field names whose value is a string even when it looks numeric (phone
/// numbers, SSIDs and passwords keep leading zeros).
const STRING_FIELDS: &[&str] = &[
    "url",
    "text",
    "ssid",
    "security",
    "password",
    "to",
    "subject",
    "body",
    "number",
    "message",
    "key",
    "name",
    "city",
    "txid",
    "description",
    "bic",
    "iban",
    "purpose",
    "reference",
    "scheme",
    "address",
    "label",
    "ios",
    "android",
    "fallback",
    "gtin",
    "lot",
    "serial",
    "domain",
    "version",
    "first_name",
    "last_name",
    "organization",
    "title",
    "note",
    "summary",
    "location",
    "start",
    "end",
];

/// Coerce one `KEY=VALUE` field into JSON for the payload deserializer.
fn coerce_field(key: &str, raw: &str) -> Value {
    let raw = raw.trim();
    if (raw.starts_with('{') || raw.starts_with('['))
        && let Ok(value) = serde_json::from_str::<Value>(raw)
    {
        return value;
    }
    if STRING_FIELDS.contains(&key) {
        return Value::String(raw.to_string());
    }
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

/// Build a QR payload from `FORMAT` and `KEY=VALUE` fields.
///
/// Repeated keys become arrays (e.g. `phones=+5511` twice); object/array values
/// are JSON (e.g. `contact='{"first_name":"Ada",...}'`).
pub(crate) fn parse_qr_payload(format: &str, fields: &[String]) -> Result<Payload, reyin::Error> {
    let mut object = serde_json::Map::new();
    object.insert(
        "format".to_string(),
        Value::String(format.to_ascii_lowercase()),
    );
    for field in fields {
        let Some((key, raw)) = field.split_once('=') else {
            return Err(usage(format!(
                "qr field {field:?} must be KEY=VALUE (e.g. url=https://example.com)"
            )));
        };
        if key.is_empty() {
            return Err(usage("qr field key must not be empty"));
        }
        let value = coerce_field(key, raw);
        match object.get_mut(key) {
            Some(Value::Array(values)) => values.push(value),
            Some(existing) => {
                let first = std::mem::replace(existing, Value::Null);
                *existing = Value::Array(vec![first, value]);
            }
            None => {
                object.insert(key.to_string(), value);
            }
        }
    }
    serde_json::from_value(Value::Object(object)).map_err(|error| {
        usage(format!(
            "invalid qr {format} payload: {error}; fields are the payload's JSON keys"
        ))
    })
}

/// Read a CSV file into merge records, one record per data row.
///
/// The header row supplies the variable keys and every cell is text; an empty
/// cell is JSON `null` so the template's declaration default applies.
pub(crate) fn records_from_csv(path: &Path) -> Result<Vec<Record>, reyin::Error> {
    let file = std::fs::File::open(path)
        .map_err(|_| usage(format!("cannot open data file {}", path.display())))?;
    let table = reyin_data::read(Source::reader(file), &ReadOptions::for_format(Format::Csv))
        .map_err(|error| {
            invalid_document(format!(
                "cannot parse data file {}: {error}",
                path.display()
            ))
        })?;
    if table.headers.is_empty() {
        return Err(invalid_document(
            "the data file needs a header row naming the variables",
        ));
    }
    let mut records = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        if let Some(issue) = row.issues.iter().find(|i| i.severity == Severity::Error) {
            return Err(invalid_document(format!(
                "cannot parse data file {}: row {}: {}",
                path.display(),
                row.origin.row_no(),
                issue.code
            )));
        }
        let mut record = Record::new();
        for (header, cell) in table.headers.iter().zip(&row.cells) {
            let value = if cell.text.is_empty() {
                Value::Null
            } else {
                Value::String(cell.text.clone())
            };
            record.insert(header.clone(), value);
        }
        records.push(record);
    }
    Ok(records)
}

/// Turn the text of every `number` variable's cell into a JSON number.
///
/// A CSV cell is text, but a number variable wants a number. The cell is read with the
/// plain rule JSON uses: an optional sign, digits, an optional `.` decimal part and an
/// optional exponent (`1.50`, `-2`, `1e3`), with no thousands separators and no leading
/// zeros (`007` is refused), and a whole number must fit 64 bits. A comma decimal
/// such as `1,50` is refused, because only a locale can say whether it is a decimal or a
/// thousands mark, and `--data` has none. An empty cell is null, so the default applies;
/// spaces around a value are ignored, and a cell of only spaces is refused.
pub(crate) fn type_number_cells(
    records: &[Record],
    variables: &[VariableDecl],
) -> Result<Vec<Record>, reyin::Error> {
    let mut typed = records.to_vec();
    let options = TypingOptions::default();
    for decl in variables
        .iter()
        .filter(|decl| matches!(decl.kind, VariableKind::Number { .. }))
    {
        for (index, record) in typed.iter_mut().enumerate() {
            let Some(Value::String(text)) = record.get(&decl.key) else {
                continue;
            };
            let refuse = |why: &str| {
                usage(format!(
                    "--data row {}: {:?} is not a number for the variable {}; {why}. Write a dot decimal such as 1.50, with no thousands separators and no leading zeros; whole numbers stop at 9223372036854775807",
                    index + 1,
                    text,
                    decl.key
                ))
            };
            let value = match parse_cell(
                text.trim(),
                SourceKind::Number,
                TypeTarget::Number,
                &options,
            ) {
                Ok(parsed) => parsed.value,
                Err(_) if text.contains(',') => {
                    return Err(refuse(
                        "a comma could be a decimal or a thousands mark and --data has no locale to say which",
                    ));
                }
                Err(_) => {
                    return Err(refuse(
                        "it must be digits with an optional sign, decimal part or exponent",
                    ));
                }
            };
            let number = match value {
                Typed::Integer(n) => Value::from(n),
                Typed::Decimal { canonical, .. } => serde_json::from_str(&canonical)
                    .map_err(|_| refuse("it does not fit a number"))?,
                _ => continue,
            };
            record.insert(decl.key.clone(), number);
        }
    }
    Ok(typed)
}

/// The longest timeout the CLI accepts, in seconds (7 days).
///
/// `tokio::time::Instant + Duration` panics on overflow, so the value is bounded
/// at the argument boundary instead of relying on the deadline arithmetic.
pub(crate) const MAX_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;

/// Parse a timeout in seconds, accepting the spec's `5s` form and a bare number.
pub(crate) fn parse_seconds(text: &str, what: &str) -> Result<u64, reyin::Error> {
    let text = text.trim();
    let number = text.strip_suffix('s').unwrap_or(text).trim();
    let seconds: u64 = number
        .parse()
        .map_err(|_| usage(format!("invalid {what} {text:?}; use seconds, e.g. 5s")))?;
    if seconds > MAX_TIMEOUT_SECS {
        return Err(usage(format!(
            "{what} {text:?} is too large; the maximum is {}s",
            MAX_TIMEOUT_SECS
        )));
    }
    Ok(seconds)
}

/// Parse 64 hexadecimal characters into a 32-byte key.
pub(crate) fn parse_hex_key(text: &str, what: &str) -> Result<[u8; 32], reyin::Error> {
    let text = text.trim();
    if text.len() != 64 {
        return Err(usage(format!("{what} must be 64 hex characters")));
    }
    let mut key = [0u8; 32];
    for (index, chunk) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let part =
            std::str::from_utf8(chunk).map_err(|_| usage(format!("{what} is not hexadecimal")))?;
        key[index] = u8::from_str_radix(part, 16)
            .map_err(|_| usage(format!("{what} is not hexadecimal")))?;
    }
    Ok(key)
}

/// The output path for page `index` of a multi-page render.
///
/// Page 0 uses `base` as given; later pages insert `-0002`, `-0003`, … before
/// the extension so a single-page render always writes exactly the requested
/// file.
pub(crate) fn page_path(base: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return base.to_path_buf();
    }
    let stem = base
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("page");
    let extension = base
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("png");
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{stem}-{:04}.{extension}", index + 1))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn parse_length_units_and_bounds() {
        assert_eq!(parse_length("4in").unwrap().0, 101_600);
        assert_eq!(parse_length("100mm").unwrap().0, 100_000);
        assert_eq!(parse_length("25").unwrap().0, 25_000);
        assert_eq!(parse_length(" 2.5IN ").unwrap().0, 63_500);
        assert!(parse_length("0").is_err());
        assert!(parse_length("-1in").is_err());
        assert!(parse_length("abc").is_err());
        assert!(parse_length("1e30in").is_err());
    }

    #[test]
    fn parse_ecc_accepts_lmqh_only() {
        assert!(parse_ecc("M").is_ok());
        assert!(parse_ecc("q").is_ok());
        assert!(parse_ecc("H").is_ok());
        assert!(parse_ecc("l").is_ok());
        assert!(parse_ecc("x").is_err());
    }

    #[test]
    fn parse_emulator_accepts_every_id_and_rejects_unknown() {
        for emulator in reyin::sim::Emulator::ALL {
            assert!(parse_emulator(emulator.id()).is_ok());
        }
        assert!(parse_emulator("not-an-emulator").is_err());
    }

    #[test]
    fn parse_hex_key_validates_length_and_digits() {
        let key = parse_hex_key(&"ab".repeat(32), "--root-key").unwrap();
        assert_eq!(key, [0xab; 32]);
        assert!(parse_hex_key("abcd", "--root-key").is_err());
        assert!(parse_hex_key(&"zz".repeat(32), "--root-key").is_err());
    }

    #[test]
    fn parse_seconds_accepts_suffix_and_bounds() {
        assert_eq!(parse_seconds("30s", "--timeout").unwrap(), 30);
        assert_eq!(parse_seconds("30", "--timeout").unwrap(), 30);
        assert!(parse_seconds("abc", "--timeout").is_err());
        assert!(parse_seconds("999999999", "--timeout").is_err());
    }

    #[test]
    fn coerce_field_keeps_strings_json_and_arrays() {
        assert!(matches!(coerce_field("count", "5"), Value::Number(_)));
        assert!(matches!(coerce_field("name", "5"), Value::String(_)));
        assert!(matches!(
            coerce_field("contact", "{\"a\":1}"),
            Value::Object(_)
        ));
    }

    #[test]
    fn parse_qr_payload_builds_and_rejects_malformed_fields() {
        let payload = parse_qr_payload("url", &["url=https://example.com".to_string()]).unwrap();
        assert!(payload.serialize().contains("example.com"));
        assert!(parse_qr_payload("url", &["not-a-field".to_string()]).is_err());
        assert!(parse_qr_payload("url", &["=value".to_string()]).is_err());
    }

    #[test]
    fn page_path_numbers_later_pages() {
        assert_eq!(page_path(Path::new("out.png"), 0), PathBuf::from("out.png"));
        assert_eq!(
            page_path(Path::new("out.png"), 1),
            PathBuf::from("out-0002.png")
        );
        assert_eq!(
            page_path(Path::new("out.png"), 2),
            PathBuf::from("out-0003.png")
        );
    }

    #[test]
    fn records_from_csv_reads_rows_and_rejects_a_missing_header() {
        let dir = tempfile::tempdir().unwrap();
        let csv = dir.path().join("data.csv");
        std::fs::write(&csv, "a,b\n1,2\n3,4\n").unwrap();
        assert_eq!(records_from_csv(&csv).unwrap().len(), 2);
        let header_only = dir.path().join("header.csv");
        std::fs::write(&header_only, "a,b\n").unwrap();
        assert!(records_from_csv(&header_only).unwrap().is_empty());
        let empty = dir.path().join("empty.csv");
        std::fs::write(&empty, "").unwrap();
        assert!(records_from_csv(&empty).is_err());
    }

    #[test]
    fn number_cells_accept_dot_decimals_and_refuse_comma_decimals() {
        let decl = |key: &str, kind| VariableDecl {
            key: key.to_string(),
            kind,
            label: key.to_string(),
            required: false,
            default: None,
        };
        let variables = vec![
            decl("price", VariableKind::Number { pattern: None }),
            decl("name", VariableKind::Text { max_len: None }),
        ];
        let record = |price: &str| -> Record {
            serde_json::from_value(serde_json::json!({"price": price, "name": "1,50"})).unwrap()
        };
        for (cell, expected) in [
            ("1.50", serde_json::json!(1.5)),
            ("-2", serde_json::json!(-2)),
            ("1e3", serde_json::json!(1000.0)),
            (" 7.25 ", serde_json::json!(7.25)),
        ] {
            let typed = type_number_cells(&[record(cell)], &variables).unwrap();
            assert_eq!(typed[0]["price"], expected, "{cell}");
            assert_eq!(typed[0]["name"], "1,50", "text variables are untouched");
        }
        for cell in ["1,50", "1.234,5", "1,234", "1 234", "abc", "1.", " ", "007"] {
            let message = type_number_cells(&[record(cell)], &variables)
                .unwrap_err()
                .to_string();
            assert!(
                message.contains("price") && message.contains(cell),
                "{message}"
            );
            assert!(message.contains("1.50"), "{message}");
        }
        let comma = type_number_cells(&[record("1,50")], &variables)
            .unwrap_err()
            .to_string();
        assert!(comma.contains("locale"), "{comma}");
        let blank: Record = serde_json::from_value(serde_json::json!({"price": null})).unwrap();
        assert!(type_number_cells(&[blank], &variables).is_ok());
    }

    #[test]
    fn read_bounded_rejects_a_missing_file() {
        assert!(read_bounded(Path::new("/definitely/not/here.pdf"), "label").is_err());
    }

    #[test]
    fn internal_errors_map_to_the_internal_code() {
        assert_eq!(internal("boom").code, reyin::ErrorCode::EInternal);
    }
}
