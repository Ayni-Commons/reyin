//! The mapping preset file: strict parse, canonical bytes and migration
//! (spec F2 sections 2, 7 and 9, requirements F2-001 to F2-017 and F2-060 to
//! F2-065, C1 section 2.6).
//!
//! A preset is **semi-trusted input** (it can be shared or imported). It is
//! therefore parsed by a dedicated strict reader ([`crate::preset_json`]) and
//! validated field by field; it holds no code, expressions, regular
//! expressions, paths or URLs and nothing in it is ever executed or fetched. A
//! header that looks like `a/b`, `{{x}}` or `https://x` is data: it is only
//! compared (F2 section 9, row 29).
//!
//! * [`MappingPreset::parse`] accepts version 1 only. A bare array (version 0)
//!   is rejected as `E-PRESET-FORMAT`; [`MappingPreset::migrate`] accepts it.
//! * [`MappingPreset::to_bytes`] writes the canonical form (F2-006), and
//!   `parse` then `to_bytes` of a canonical file is byte-identical. `x-` fields
//!   are dropped on rewrite.
//! * Bounds: 256 KiB, nesting 8, 512 bindings, 64 aliases per binding, 512
//!   ignore entries, 4,096 strings in total, every string length limited.
//! * Errors carry a stable code and a JSON pointer, never more than 40
//!   characters of file text.

use std::collections::{HashMap, HashSet};

use crate::error::{PresetError, codes};
use crate::locale::LocaleTag;
use crate::mapping::{
    CellKind, Charset, ColumnBinding, ColumnMapping, ColumnRef, MappingPreset, Signature,
    TemplateRef,
};
use crate::normalize::{fingerprint, spaced_form};
use crate::options::RaggedMode;
use crate::preset_json::{self as json, Json};
use crate::table::{EncodingLabel, Format, HeaderMode};

/// Largest preset file read or written (F2-001, F2-043).
pub const MAX_PRESET_BYTES: usize = 256 * 1024;
/// The schema version this reader writes and the newest it reads (F2-060).
pub const CURRENT_VERSION: u32 = 1;
/// Most bindings in one preset (F2-011).
pub const MAX_BINDINGS: usize = 512;
/// Most aliases on one binding (F2 section 2.2).
pub const MAX_ALIASES: usize = 64;
/// Most `ignore` entries (F2-012).
pub const MAX_IGNORE: usize = 512;
/// Most strings in bindings, aliases and ignore entries together (F2-016).
pub const MAX_STRINGS: usize = 4096;
/// Highest column index of a binding or signature (F2-013).
pub const MAX_COLUMN_INDEX: usize = 1023;
/// The only format name of a preset file (F2-002).
pub const FORMAT_NAME: &str = "reyin-mapping";
/// File name suffix of a preset in a store (F2-040).
pub const FILE_SUFFIX: &str = ".reyin-mapping.json";

pub(crate) const MAX_NAME: usize = 120;
pub(crate) const MAX_DESCRIPTION: usize = 500;
pub(crate) const MAX_TEMPLATE_ID: usize = 128;
pub(crate) const MAX_HEADER: usize = 256;
pub(crate) const MAX_ALIAS: usize = 256;
pub(crate) const MAX_IGNORE_TEXT: usize = 256;
pub(crate) const MAX_SIG_HEADER: usize = 128;
pub(crate) const MAX_SIG_COLUMNS: usize = 1024;
pub(crate) const MAX_SHEET: usize = 255;
const MAX_SKIP_ROWS: i64 = 1000;
pub(crate) const MAX_KEY: usize = 64;

/// The delimiters a preset may name (F2-008).
///
/// ```
/// use reyin_data::Delimiter;
/// assert_eq!(Delimiter::parse("\t"), Some(Delimiter::Tab));
/// assert_eq!(Delimiter::Pipe.as_byte(), b'|');
/// assert_eq!(Delimiter::parse(":"), None);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Delimiter {
    /// `,`
    Comma,
    /// `;`
    Semicolon,
    /// TAB (written `"\t"` in JSON).
    Tab,
    /// `|`
    Pipe,
}

impl Delimiter {
    /// The delimiter named by `s`, if it is exactly one of the four.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "," => Some(Self::Comma),
            ";" => Some(Self::Semicolon),
            "\t" => Some(Self::Tab),
            "|" => Some(Self::Pipe),
            _ => None,
        }
    }

    /// The delimiter byte, for `ReadOptions::delimiter`.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Comma => b',',
            Self::Semicolon => b';',
            Self::Tab => b'\t',
            Self::Pipe => b'|',
        }
    }

    const fn text(self) -> &'static str {
        match self {
            Self::Comma => ",",
            Self::Semicolon => ";",
            Self::Tab => "\t",
            Self::Pipe => "|",
        }
    }
}

/// What to do with hidden rows of a workbook (F2-008).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum HiddenRows {
    /// Read them (default).
    #[default]
    Keep,
    /// Skip them (workbooks only).
    Skip,
}

/// How to read this kind of file (F2-008). Mirrors the reader's options;
/// absent values are "not declared" (an absent locale is never guessed, RR-08).
///
/// ```
/// use reyin_data::{HeaderMode, SourceOptions};
/// let s = SourceOptions::default();
/// assert_eq!(s.header, HeaderMode::Present); // RR-08
/// assert!(s.locale.is_none() && s.format.is_none());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceOptions {
    /// The format read; `None` is `any`.
    pub format: Option<Format>,
    /// Encoding override, a label of the F1 section 3.3 list.
    pub encoding: Option<EncodingLabel>,
    /// Delimiter override.
    pub delimiter: Option<Delimiter>,
    /// Sheet name for workbooks (1 to 255 characters).
    pub sheet: Option<String>,
    /// Header handling; default `present`.
    pub header: HeaderMode,
    /// Physical rows to skip before the header (0 to 1000).
    pub skip_rows: u32,
    /// File default locale; `None` means none declared.
    pub locale: Option<LocaleTag>,
    /// Ragged row handling; default `error`.
    pub ragged: RaggedMode,
    /// Hidden rows; default `keep`.
    pub hidden_rows: HiddenRows,
}

/// Inputs a version 0 file cannot supply (F2-064).
///
/// ```
/// use reyin_data::{MappingPreset, MigrateCtx};
/// let ctx = MigrateCtx::new("legacy-1", "Imported mapping", "2026-11-16T10:00:00Z");
/// let p = MappingPreset::migrate(br#"[{"key":"sku","column":{"by-header":"SKU"}}]"#, &ctx)?;
/// assert_eq!(p.id, "legacy-1");
/// assert_eq!(p.mapping.bindings.len(), 1);
/// # Ok::<(), reyin_data::PresetError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MigrateCtx {
    /// The new preset id.
    pub id: String,
    /// The new preset name.
    pub name: String,
    /// `created` and `updated`, RFC 3339 UTC with `Z` and whole seconds.
    pub now: String,
}

impl MigrateCtx {
    /// A context.
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>, now: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            now: now.into(),
        }
    }
}

// ---- errors ---------------------------------------------------------------

/// One pointer segment: escaped per RFC 6901, clipped to 40 characters, with
/// control characters replaced, so a hostile key cannot flood a message.
pub(crate) fn segment(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().take(40) {
        match c {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            c if is_forbidden(c) => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn child(ptr: &str, name: &str) -> String {
    format!("{ptr}/{}", segment(name))
}

pub(crate) fn at(ptr: &str, i: usize) -> String {
    format!("{ptr}/{i}")
}

pub(crate) fn err(code: &'static str, ptr: &str, detail: &'static str) -> PresetError {
    PresetError::new(code, ptr, detail)
}

/// F2-015: controls, bidirectional controls, U+2028, U+2029 and U+FEFF.
pub(crate) const fn is_forbidden(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}' | '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}')
}

pub(crate) fn check_text(s: &str, ptr: &str) -> Result<(), PresetError> {
    if s.chars().any(is_forbidden) {
        Err(err(
            codes::PRESET_TEXT,
            ptr,
            "control, bidirectional or zero-width character in a string",
        ))
    } else {
        Ok(())
    }
}

// ---- typed access ---------------------------------------------------------

pub(crate) type Members = [(String, Json)];

pub(crate) fn members<'a>(
    v: &'a Json,
    ptr: &str,
    allowed: &[&str],
    x_fields: bool,
) -> Result<&'a Members, PresetError> {
    let Json::Obj(m) = v else {
        return Err(err(codes::PRESET_FIELD_TYPE, ptr, "expected an object"));
    };
    for (k, _) in m {
        if allowed.contains(&k.as_str()) || (x_fields && k.starts_with("x-")) {
            continue;
        }
        return Err(err(
            codes::PRESET_FIELD_UNKNOWN,
            &child(ptr, k),
            "unknown field",
        ));
    }
    Ok(m)
}

pub(crate) fn get<'a>(m: &'a Members, name: &str) -> Option<&'a Json> {
    m.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

pub(crate) fn required<'a>(m: &'a Members, name: &str, ptr: &str) -> Result<&'a Json, PresetError> {
    get(m, name).ok_or_else(|| {
        err(
            codes::PRESET_FIELD_MISSING,
            &child(ptr, name),
            "required field is missing",
        )
    })
}

pub(crate) fn str_of<'a>(v: &'a Json, ptr: &str) -> Result<&'a str, PresetError> {
    match v {
        Json::Str(s) => Ok(s),
        _ => Err(err(codes::PRESET_FIELD_TYPE, ptr, "expected a string")),
    }
}

pub(crate) fn int_of(v: &Json, ptr: &str) -> Result<i64, PresetError> {
    match v {
        Json::Int(n) => Ok(*n),
        _ => Err(err(codes::PRESET_FIELD_TYPE, ptr, "expected an integer")),
    }
}

pub(crate) fn arr_of<'a>(v: &'a Json, ptr: &str) -> Result<&'a [Json], PresetError> {
    match v {
        Json::Arr(a) => Ok(a),
        _ => Err(err(codes::PRESET_FIELD_TYPE, ptr, "expected an array")),
    }
}

/// A string with a length range in characters; type, then length, then F2-015.
pub(crate) struct Bounds {
    pub(crate) min: usize,
    pub(crate) max: usize,
    pub(crate) min_code: &'static str,
    pub(crate) max_code: &'static str,
}

pub(crate) fn bounded<'a>(v: &'a Json, ptr: &str, b: &Bounds) -> Result<&'a str, PresetError> {
    let s = str_of(v, ptr)?;
    // Every limit is far below the file size; counting is linear.
    let n = s.chars().take(b.max + 1).count();
    if n < b.min {
        return Err(err(b.min_code, ptr, "string is too short"));
    }
    if n > b.max {
        return Err(err(b.max_code, ptr, "string is too long"));
    }
    check_text(s, ptr)?;
    Ok(s)
}

/// Windows device names, refused as ids on every platform so a preset file is
/// portable (`nul.reyin-mapping.json` can resolve to the device on Windows).
fn is_reserved_device_name(s: &str) -> bool {
    matches!(s, "con" | "prn" | "aux" | "nul")
        || ((s.starts_with("com") || s.starts_with("lpt"))
            && s.len() == 4
            && matches!(s.as_bytes()[3], b'1'..=b'9'))
}

/// `[a-z0-9][a-z0-9-]{0,62}`, and not a Windows device name (F2-004).
pub(crate) fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !is_reserved_device_name(s)
        && !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub(crate) fn valid_key(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_KEY
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

pub(crate) fn valid_sha256(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// RFC 3339 UTC with `Z` and whole seconds: `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn valid_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 20 {
        return false;
    }
    let pattern = b"dddd-dd-ddTdd:dd:ddZ";
    for (c, p) in b.iter().zip(pattern) {
        let ok = match p {
            b'd' => c.is_ascii_digit(),
            other => c == other,
        };
        if !ok {
            return false;
        }
    }
    let num = |from: usize, to: usize| -> u32 {
        s[from..to]
            .bytes()
            .fold(0, |a, c| a * 10 + u32::from(c - b'0'))
    };
    let (year, month, day) = (num(0, 4), num(5, 7), num(8, 10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && num(11, 13) < 24 && num(14, 16) < 60 && num(17, 19) < 60
}

pub(crate) fn timestamp(v: &Json, ptr: &str) -> Result<String, PresetError> {
    let s = str_of(v, ptr)?;
    if valid_timestamp(s) {
        Ok(s.to_owned())
    } else {
        Err(err(
            codes::PRESET_TIME,
            ptr,
            "not an RFC 3339 UTC timestamp with Z and whole seconds",
        ))
    }
}

// ---- reading --------------------------------------------------------------

const SOURCE_FIELDS: [&str; 9] = [
    "format",
    "encoding",
    "delimiter",
    "sheet",
    "header",
    "skipRows",
    "locale",
    "ragged",
    "hiddenRows",
];

/// Encoding labels of the F1 section 3.3 override list, in canonical
/// (lower-case) spelling. Matching is exact: the label is stored as written.
const ENCODING_LABELS: [&str; 14] = [
    "utf-8",
    "utf-16le",
    "utf-16be",
    "windows-1252",
    "iso-8859-1",
    "iso-8859-2",
    "iso-8859-15",
    "windows-1250",
    "windows-1251",
    "windows-1254",
    "shift_jis",
    "gbk",
    "big5",
    "euc-kr",
];

const SOURCE_LIMIT_NAME: Bounds = Bounds {
    min: 1,
    max: MAX_SHEET,
    min_code: codes::PRESET_SOURCE,
    max_code: codes::PRESET_SOURCE,
};

pub(crate) fn read_locale(v: &Json, ptr: &str) -> Result<LocaleTag, PresetError> {
    let s = str_of(v, ptr)?;
    LocaleTag::parse(s).map_err(|_| {
        err(
            codes::PRESET_LOCALE,
            ptr,
            "locale is not en, pt-BR, de, fr, es or auto",
        )
    })
}

fn source_err(ptr: &str, name: &str, detail: &'static str) -> PresetError {
    err(codes::PRESET_SOURCE, &child(ptr, name), detail)
}

pub(crate) fn read_source(v: &Json, ptr: &str) -> Result<SourceOptions, PresetError> {
    let m = members(v, ptr, &SOURCE_FIELDS, false)?;
    let mut s = SourceOptions::default();
    if let Some(f) = get(m, "format") {
        let p = child(ptr, "format");
        s.format = match str_of(f, &p)? {
            "any" => None,
            "csv" => Some(Format::Csv),
            "tsv" => Some(Format::Tsv),
            "xlsx" => Some(Format::Xlsx),
            "ods" => Some(Format::Ods),
            "json" => Some(Format::Json),
            "ndjson" => Some(Format::Ndjson),
            _ => return Err(err(codes::PRESET_SOURCE, &p, "unknown source format")),
        };
    }
    if let Some(e) = get(m, "encoding") {
        let p = child(ptr, "encoding");
        let label = str_of(e, &p)?;
        if !ENCODING_LABELS.contains(&label) {
            return Err(err(
                codes::PRESET_SOURCE,
                &p,
                "encoding is not on the override list",
            ));
        }
        s.encoding = Some(EncodingLabel(label.to_owned()));
    }
    if let Some(d) = get(m, "delimiter") {
        let p = child(ptr, "delimiter");
        s.delimiter = Some(Delimiter::parse(str_of(d, &p)?).ok_or_else(|| {
            err(
                codes::PRESET_SOURCE,
                &p,
                "delimiter is not one of , ; TAB |",
            )
        })?);
    }
    if let Some(sh) = get(m, "sheet") {
        s.sheet = Some(bounded(sh, &child(ptr, "sheet"), &SOURCE_LIMIT_NAME)?.to_owned());
    }
    if let Some(h) = get(m, "header") {
        let p = child(ptr, "header");
        s.header = match str_of(h, &p)? {
            "present" => HeaderMode::Present,
            "absent" => HeaderMode::Absent,
            "auto" => HeaderMode::Auto,
            _ => {
                return Err(err(
                    codes::PRESET_SOURCE,
                    &p,
                    "header is not present, absent or auto",
                ));
            }
        };
    }
    if let Some(n) = get(m, "skipRows") {
        let p = child(ptr, "skipRows");
        let n = int_of(n, &p)?;
        if !(0..=MAX_SKIP_ROWS).contains(&n) {
            return Err(err(
                codes::PRESET_SOURCE,
                &p,
                "skipRows is outside 0 to 1000",
            ));
        }
        s.skip_rows = u32::try_from(n).unwrap_or(0);
    }
    if let Some(l) = get(m, "locale") {
        s.locale = Some(read_locale(l, &child(ptr, "locale"))?);
    }
    if let Some(r) = get(m, "ragged") {
        let p = child(ptr, "ragged");
        s.ragged = match str_of(r, &p)? {
            "error" => RaggedMode::Error,
            "pad" => RaggedMode::Pad,
            _ => return Err(err(codes::PRESET_SOURCE, &p, "ragged is not error or pad")),
        };
    }
    if let Some(h) = get(m, "hiddenRows") {
        let p = child(ptr, "hiddenRows");
        s.hidden_rows = match str_of(h, &p)? {
            "keep" => HiddenRows::Keep,
            "skip" => HiddenRows::Skip,
            _ => {
                return Err(err(
                    codes::PRESET_SOURCE,
                    &p,
                    "hiddenRows is not keep or skip",
                ));
            }
        };
    }
    // Options that make no sense for the format are rejected, not ignored (F2-008).
    let delimited = matches!(s.format, None | Some(Format::Csv | Format::Tsv));
    let workbook = matches!(s.format, None | Some(Format::Xlsx | Format::Ods));
    if s.encoding.is_some() && !delimited {
        return Err(source_err(
            ptr,
            "encoding",
            "encoding conflicts with the format",
        ));
    }
    if s.delimiter.is_some() && !delimited {
        return Err(source_err(
            ptr,
            "delimiter",
            "delimiter conflicts with the format",
        ));
    }
    if s.sheet.is_some() && !workbook {
        return Err(source_err(ptr, "sheet", "sheet conflicts with the format"));
    }
    if s.ragged == RaggedMode::Pad && !delimited {
        return Err(source_err(
            ptr,
            "ragged",
            "ragged conflicts with the format",
        ));
    }
    if s.hidden_rows == HiddenRows::Skip && !workbook {
        return Err(source_err(
            ptr,
            "hiddenRows",
            "hiddenRows conflicts with the format",
        ));
    }
    Ok(s)
}

fn read_template(v: &Json, ptr: &str) -> Result<TemplateRef, PresetError> {
    let m = members(v, ptr, &["id", "variablesDigest"], false)?;
    let id = bounded(
        required(m, "id", ptr)?,
        &child(ptr, "id"),
        &Bounds {
            min: 1,
            max: MAX_TEMPLATE_ID,
            min_code: codes::PRESET_FIELD_TYPE,
            max_code: codes::PRESET_FIELD_TYPE,
        },
    )?;
    let digest = match get(m, "variablesDigest") {
        None => None,
        Some(d) => {
            let p = child(ptr, "variablesDigest");
            let s = str_of(d, &p)?;
            if !valid_sha256(s) {
                return Err(err(
                    codes::PRESET_FIELD_TYPE,
                    &p,
                    "not sha256: plus 64 lower hex digits",
                ));
            }
            Some(s.to_owned())
        }
    };
    Ok(TemplateRef::new(id, digest))
}

pub(crate) fn read_signature(v: &Json, ptr: &str) -> Result<Signature, PresetError> {
    let m = members(v, ptr, &["columns", "headers", "fingerprint"], false)?;
    let pc = child(ptr, "columns");
    let columns = int_of(required(m, "columns", ptr)?, &pc)?;
    if !(0..=MAX_SIG_COLUMNS as i64).contains(&columns) {
        return Err(err(
            codes::PRESET_FIELD_TYPE,
            &pc,
            "columns is outside 0 to 1024",
        ));
    }
    let ph = child(ptr, "headers");
    let list = arr_of(required(m, "headers", ptr)?, &ph)?;
    if list.len() > MAX_SIG_COLUMNS {
        return Err(err(codes::PRESET_LIMIT, &ph, "too many headers"));
    }
    let mut headers = Vec::with_capacity(list.len());
    for (i, h) in list.iter().enumerate() {
        headers.push(
            bounded(
                h,
                &at(&ph, i),
                &Bounds {
                    min: 0,
                    max: MAX_SIG_HEADER,
                    min_code: codes::PRESET_FIELD_TYPE,
                    max_code: codes::PRESET_LIMIT,
                },
            )?
            .to_owned(),
        );
    }
    let pf = child(ptr, "fingerprint");
    let fp = str_of(required(m, "fingerprint", ptr)?, &pf)?;
    if !valid_sha256(fp) {
        return Err(err(
            codes::PRESET_FIELD_TYPE,
            &pf,
            "not sha256: plus 64 lower hex digits",
        ));
    }
    if headers.len() as i64 != columns {
        return Err(err(
            codes::PRESET_SIGNATURE_MISMATCH,
            &ph,
            "headers.length differs from columns",
        ));
    }
    if fingerprint(&headers) != fp {
        return Err(err(
            codes::PRESET_SIGNATURE_MISMATCH,
            &pf,
            "fingerprint does not match the headers",
        ));
    }
    // The headers stay as written; they hash to the fingerprint just checked.
    Ok(Signature {
        columns: headers.len(),
        headers,
        fingerprint: fp.to_owned(),
    })
}

const BINDING_FIELDS: [&str; 7] = [
    "key", "column", "kind", "locale", "trim", "charset", "aliases",
];
const LEGACY_FIELDS: [&str; 3] = ["key", "column", "kind"];

pub(crate) fn read_column(v: &Json, ptr: &str) -> Result<ColumnRef, PresetError> {
    let m = members(v, ptr, &["by-header", "index"], false)?;
    match (get(m, "by-header"), get(m, "index")) {
        (Some(h), None) => {
            let p = child(ptr, "by-header");
            let s = str_of(h, &p)?;
            if s.chars().take(MAX_HEADER + 1).count() > MAX_HEADER || s.trim().is_empty() {
                return Err(err(
                    codes::PRESET_COLUMN,
                    &p,
                    "header is blank or longer than 256 characters",
                ));
            }
            check_text(s, &p)?;
            Ok(ColumnRef::ByHeader(s.to_owned()))
        }
        (None, Some(i)) => {
            let p = child(ptr, "index");
            let n = int_of(i, &p)?;
            usize::try_from(n)
                .ok()
                .filter(|n| *n <= MAX_COLUMN_INDEX)
                .map(ColumnRef::Index)
                .ok_or_else(|| err(codes::PRESET_COLUMN, &p, "index is outside 0 to 1023"))
        }
        _ => Err(err(
            codes::PRESET_COLUMN,
            ptr,
            "a column names exactly one of by-header and index",
        )),
    }
}

pub(crate) fn read_binding(
    v: &Json,
    ptr: &str,
    legacy: bool,
    strings: &mut usize,
) -> Result<ColumnBinding, PresetError> {
    let allowed: &[&str] = if legacy {
        &LEGACY_FIELDS
    } else {
        &BINDING_FIELDS
    };
    let m = members(v, ptr, allowed, false)?;
    let pk = child(ptr, "key");
    let key = str_of(required(m, "key", ptr)?, &pk)?;
    if !valid_key(key) {
        return Err(err(
            codes::PRESET_KEY,
            &pk,
            "key is not [a-z][a-z0-9_]* of at most 64 characters",
        ));
    }
    let column = read_column(required(m, "column", ptr)?, &child(ptr, "column"))?;
    let mut b = ColumnBinding::new(key, column);
    if let Some(k) = get(m, "kind") {
        let p = child(ptr, "kind");
        let ok = |s: &str| match s {
            "text" => Some(CellKind::Text),
            "number" => Some(CellKind::Number),
            "boolean" => Some(CellKind::Boolean),
            "date" if !legacy => Some(CellKind::Date),
            _ => None,
        };
        b.kind = Some(ok(str_of(k, &p)?).ok_or_else(|| {
            err(
                codes::PRESET_KIND,
                &p,
                "kind is not text, number, boolean or date",
            )
        })?);
    }
    if let Some(l) = get(m, "locale") {
        b.locale = Some(read_locale(l, &child(ptr, "locale"))?);
    }
    if let Some(t) = get(m, "trim") {
        b.trim = match t {
            Json::Bool(t) => *t,
            _ => {
                return Err(err(
                    codes::PRESET_FIELD_TYPE,
                    &child(ptr, "trim"),
                    "expected a boolean",
                ));
            }
        };
    }
    if let Some(c) = get(m, "charset") {
        let p = child(ptr, "charset");
        b.charset = Some(
            Charset::parse(str_of(c, &p)?)
                .ok_or_else(|| err(codes::PRESET_CHARSET, &p, "unknown charset class"))?,
        );
    }
    if let Some(a) = get(m, "aliases") {
        let p = child(ptr, "aliases");
        let list = arr_of(a, &p)?;
        if list.len() > MAX_ALIASES {
            return Err(err(codes::PRESET_LIMIT, &p, "more than 64 aliases"));
        }
        *strings = strings.saturating_add(list.len());
        for (i, item) in list.iter().enumerate() {
            let pi = at(&p, i);
            let s = bounded(
                item,
                &pi,
                &Bounds {
                    min: 1,
                    max: MAX_ALIAS,
                    min_code: codes::PRESET_FIELD_TYPE,
                    max_code: codes::PRESET_LIMIT,
                },
            )?;
            if spaced_form(s).is_empty() {
                return Err(err(codes::PRESET_FIELD_TYPE, &pi, "alias is blank"));
            }
            b.aliases.push(s.to_owned());
        }
    }
    Ok(b)
}

/// Cross-binding rules: unique keys (F2 section 2.2), no alias shared with
/// another binding's alias or header (F2 section 9, row 25), at most 4,096
/// strings in total (F2-016).
pub(crate) fn check_bindings(
    bindings: &[ColumnBinding],
    strings: usize,
    base: &str,
) -> Result<(), PresetError> {
    if strings > MAX_STRINGS {
        return Err(err(
            codes::PRESET_LIMIT,
            base,
            "more than 4096 strings in bindings, aliases and ignore entries",
        ));
    }
    let mut keys = HashSet::new();
    for (i, b) in bindings.iter().enumerate() {
        if !keys.insert(b.key.as_str()) {
            return Err(err(
                codes::PRESET_KEY,
                &child(&at(base, i), "key"),
                "duplicate binding key",
            ));
        }
    }
    // Normalised name -> bindings that hold it as a header or an alias.
    let mut owners: HashMap<String, Vec<usize>> = HashMap::new();
    let mut forms: Vec<Vec<String>> = Vec::with_capacity(bindings.len());
    for (i, b) in bindings.iter().enumerate() {
        let mut names = Vec::new();
        if let ColumnRef::ByHeader(h) = &b.column {
            let f = spaced_form(h);
            if !f.is_empty() {
                owners.entry(f).or_default().push(i);
            }
        }
        for a in &b.aliases {
            let f = spaced_form(a);
            owners.entry(f.clone()).or_default().push(i);
            names.push(f);
        }
        forms.push(names);
    }
    for (i, names) in forms.iter().enumerate() {
        for (j, f) in names.iter().enumerate() {
            if owners.get(f).is_some_and(|o| o.iter().any(|k| *k != i)) {
                let p = format!("{base}/{i}/aliases/{j}");
                return Err(err(
                    codes::PRESET_ALIAS_DUPLICATE,
                    &p,
                    "alias equals another binding's alias or header",
                ));
            }
        }
    }
    Ok(())
}

const TOP_FIELDS: [&str; 12] = [
    "format",
    "version",
    "id",
    "name",
    "description",
    "created",
    "updated",
    "template",
    "source",
    "signature",
    "columns",
    "ignore",
];

fn read_preset(root: &Json) -> Result<MappingPreset, PresetError> {
    // Format and version come first, and a newer file is never read further
    // (F2-062).
    match root.get("format") {
        Some(Json::Str(f)) if f == FORMAT_NAME => {}
        _ => {
            return Err(err(
                codes::PRESET_FORMAT,
                "/format",
                "format is missing or not reyin-mapping",
            ));
        }
    }
    match root.get("version") {
        Some(Json::Int(n)) if *n >= 1 => {
            if *n > i64::from(CURRENT_VERSION) {
                // Both numbers are integers, never file text (F2-062).
                return Err(PresetError::new(
                    codes::PRESET_VERSION_NEWER,
                    "/version",
                    format!("file version {n}, this reader supports up to {CURRENT_VERSION}"),
                ));
            }
        }
        Some(Json::Big { negative: false }) => {
            return Err(PresetError::new(
                codes::PRESET_VERSION_NEWER,
                "/version",
                format!(
                    "file version above {}, this reader supports up to {CURRENT_VERSION}",
                    i64::MAX
                ),
            ));
        }
        _ => {
            return Err(err(
                codes::PRESET_VERSION_MISSING,
                "/version",
                "version is missing or not a positive integer",
            ));
        }
    }
    let m = members(root, "", &TOP_FIELDS, true)?;
    for name in ["id", "name", "created", "updated", "source", "columns"] {
        required(m, name, "")?;
    }
    let id = str_of(required(m, "id", "")?, "/id")?;
    if !valid_id(id) {
        return Err(err(
            codes::PRESET_ID,
            "/id",
            "id is not [a-z0-9][a-z0-9-]{0,62}",
        ));
    }
    let name = bounded(
        required(m, "name", "")?,
        "/name",
        &Bounds {
            min: 1,
            max: MAX_NAME,
            min_code: codes::PRESET_FIELD_TYPE,
            max_code: codes::PRESET_FIELD_TYPE,
        },
    )?;
    let description = get(m, "description")
        .map(|d| {
            bounded(
                d,
                "/description",
                &Bounds {
                    min: 0,
                    max: MAX_DESCRIPTION,
                    min_code: codes::PRESET_FIELD_TYPE,
                    max_code: codes::PRESET_FIELD_TYPE,
                },
            )
            .map(str::to_owned)
        })
        .transpose()?;
    let created = timestamp(required(m, "created", "")?, "/created")?;
    let updated = timestamp(required(m, "updated", "")?, "/updated")?;
    if updated < created {
        return Err(err(
            codes::PRESET_TIME,
            "/updated",
            "updated is before created",
        ));
    }
    let template = get(m, "template")
        .map(|t| read_template(t, "/template"))
        .transpose()?;
    let source = read_source(required(m, "source", "")?, "/source")?;
    let signature = get(m, "signature")
        .map(|s| read_signature(s, "/signature"))
        .transpose()?;
    let list = arr_of(required(m, "columns", "")?, "/columns")?;
    if list.len() > MAX_BINDINGS {
        return Err(err(
            codes::PRESET_LIMIT,
            "/columns",
            "more than 512 bindings",
        ));
    }
    let mut strings = list.len();
    let mut bindings = Vec::with_capacity(list.len());
    for (i, b) in list.iter().enumerate() {
        bindings.push(read_binding(b, &at("/columns", i), false, &mut strings)?);
    }
    let mut ignore = Vec::new();
    if let Some(ig) = get(m, "ignore") {
        let items = arr_of(ig, "/ignore")?;
        if items.len() > MAX_IGNORE {
            return Err(err(
                codes::PRESET_LIMIT,
                "/ignore",
                "more than 512 ignore entries",
            ));
        }
        strings = strings.saturating_add(items.len());
        for (i, item) in items.iter().enumerate() {
            ignore.push(
                bounded(
                    item,
                    &at("/ignore", i),
                    &Bounds {
                        min: 0,
                        max: MAX_IGNORE_TEXT,
                        min_code: codes::PRESET_FIELD_TYPE,
                        max_code: codes::PRESET_LIMIT,
                    },
                )?
                .to_owned(),
            );
        }
    }
    check_bindings(&bindings, strings, "/columns")?;
    let mut p = MappingPreset::new(id, name);
    p.description = description;
    p.created = created;
    p.updated = updated;
    p.template = template;
    p.source = source;
    p.signature = signature;
    p.mapping = ColumnMapping::new(bindings);
    p.ignore = ignore;
    Ok(p)
}

/// Version 0: a bare array of `{key, column, kind?}` (F2-064, F2-065).
fn migrate_v0(items: &[Json], ctx: &MigrateCtx) -> Result<MappingPreset, PresetError> {
    if !valid_id(&ctx.id) {
        return Err(err(
            codes::PRESET_ID,
            "",
            "the id for the migrated preset is invalid",
        ));
    }
    let name_len = ctx.name.chars().take(MAX_NAME + 1).count();
    if name_len == 0 || name_len > MAX_NAME {
        return Err(err(
            codes::PRESET_FIELD_TYPE,
            "",
            "the name for the migrated preset is empty or too long",
        ));
    }
    check_text(&ctx.name, "")?;
    if !valid_timestamp(&ctx.now) {
        return Err(err(
            codes::PRESET_TIME,
            "",
            "the migration time is not RFC 3339 UTC",
        ));
    }
    if items.len() > MAX_BINDINGS {
        return Err(err(codes::PRESET_LIMIT, "", "more than 512 bindings"));
    }
    let mut strings = items.len();
    let mut bindings = Vec::with_capacity(items.len());
    for (i, b) in items.iter().enumerate() {
        bindings.push(read_binding(b, &format!("/{i}"), true, &mut strings)?);
    }
    check_bindings(&bindings, strings, "/columns")?;
    // Never invent data: a file mapped only by position is headerless; nothing
    // else is guessed (no template, locale or signature).
    let all_index = !bindings.is_empty()
        && bindings
            .iter()
            .all(|b| matches!(b.column, ColumnRef::Index(_)));
    let mut p = MappingPreset::new(&ctx.id, &ctx.name);
    p.created.clone_from(&ctx.now);
    p.updated.clone_from(&ctx.now);
    p.source.header = if all_index {
        HeaderMode::Absent
    } else {
        HeaderMode::Present
    };
    p.mapping = ColumnMapping::new(bindings);
    Ok(p)
}

fn load(bytes: &[u8], ctx: Option<&MigrateCtx>) -> Result<MappingPreset, PresetError> {
    if bytes.len() > MAX_PRESET_BYTES {
        return Err(err(
            codes::PRESET_TOO_LARGE,
            "",
            "the file is larger than 256 KiB",
        ));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|_| err(codes::PRESET_SYNTAX, "", "the file is not valid UTF-8"))?;
    let root = json::parse(text).map_err(|e| {
        PresetError::new(
            codes::PRESET_SYNTAX,
            "",
            format!("{} at byte {}", e.detail, e.offset),
        )
    })?;
    match &root {
        Json::Obj(_) => {
            let p = read_preset(&root)?;
            // One size rule for parse and save: canonical form adds spaces and
            // explicit defaults, so a compact file near the limit would parse
            // but could never be written back (S-5).
            if p.to_bytes().len() > MAX_PRESET_BYTES {
                return Err(err(
                    codes::PRESET_TOO_LARGE,
                    "",
                    "the canonical form is larger than 256 KiB",
                ));
            }
            Ok(p)
        }
        Json::Arr(items) => match ctx {
            Some(ctx) => migrate_v0(items, ctx),
            None => Err(err(
                codes::PRESET_FORMAT,
                "",
                "a bare array is version 0; migrate it first",
            )),
        },
        _ => Err(err(
            codes::PRESET_SYNTAX,
            "",
            "the top level is not an object",
        )),
    }
}

// ---- writing --------------------------------------------------------------

pub(crate) fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub(crate) fn inline_list<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    let v: Vec<String> = items.into_iter().map(|s| quote(s)).collect();
    format!("[{}]", v.join(", "))
}

pub(crate) fn write_column(c: &ColumnRef) -> String {
    match c {
        ColumnRef::ByHeader(h) => format!("{{ \"by-header\": {} }}", quote(h)),
        ColumnRef::Index(i) => format!("{{ \"index\": {i} }}"),
    }
}

pub(crate) fn write_binding(b: &ColumnBinding) -> String {
    let mut f = vec![
        format!("\"key\": {}", quote(&b.key)),
        format!("\"column\": {}", write_column(&b.column)),
    ];
    if let Some(k) = b.kind {
        let t = match k {
            CellKind::Text => "text",
            CellKind::Number => "number",
            CellKind::Boolean => "boolean",
            CellKind::Date => "date",
        };
        f.push(format!("\"kind\": \"{t}\""));
    }
    if let Some(l) = b.locale {
        f.push(format!("\"locale\": \"{}\"", l.as_str()));
    }
    f.push(format!("\"trim\": {}", b.trim));
    if let Some(c) = b.charset {
        f.push(format!("\"charset\": \"{}\"", c.as_str()));
    }
    if !b.aliases.is_empty() {
        f.push(format!("\"aliases\": {}", inline_list(&b.aliases)));
    }
    format!("{{ {} }}", f.join(", "))
}

/// The canonical JSON bytes of a mapping (the F2 `columns` array, compact, the
/// bindings in ascending key byte order so that the order of declaration does
/// not change it). `MappedRecords::mapping_sha256` hashes these.
pub(crate) fn mapping_canonical_bytes(mapping: &ColumnMapping) -> Vec<u8> {
    let mut bindings: Vec<&ColumnBinding> = mapping.bindings.iter().collect();
    bindings.sort_by(|a, b| a.key.as_bytes().cmp(b.key.as_bytes()));
    let items: Vec<String> = bindings.into_iter().map(write_binding).collect();
    format!("[{}]", items.join(",")).into_bytes()
}

pub(crate) fn object(indent: &str, fields: &[String]) -> String {
    let inner: Vec<String> = fields.iter().map(|f| format!("{indent}  {f}")).collect();
    format!("{{\n{}\n{indent}}}", inner.join(",\n"))
}

/// The fields of the `source` object in canonical order (shared with the pack writer).
pub(crate) fn write_source_fields(s: &SourceOptions) -> Vec<String> {
    let mut f = vec![format!(
        "\"format\": \"{}\"",
        s.format.map_or("any", Format::as_str)
    )];
    if let Some(e) = &s.encoding {
        f.push(format!("\"encoding\": {}", quote(&e.0)));
    }
    if let Some(d) = s.delimiter {
        f.push(format!("\"delimiter\": {}", quote(d.text())));
    }
    if let Some(sh) = &s.sheet {
        f.push(format!("\"sheet\": {}", quote(sh)));
    }
    f.push(format!(
        "\"header\": \"{}\"",
        match s.header {
            HeaderMode::Auto => "auto",
            HeaderMode::Absent => "absent",
            _ => "present",
        }
    ));
    f.push(format!("\"skipRows\": {}", s.skip_rows));
    if let Some(l) = s.locale {
        f.push(format!("\"locale\": \"{}\"", l.as_str()));
    }
    f.push(format!(
        "\"ragged\": \"{}\"",
        if s.ragged == RaggedMode::Pad {
            "pad"
        } else {
            "error"
        }
    ));
    f.push(format!(
        "\"hiddenRows\": \"{}\"",
        if s.hidden_rows == HiddenRows::Skip {
            "skip"
        } else {
            "keep"
        }
    ));
    f
}

impl MappingPreset {
    /// Parse a preset file (version 1) strictly: bounded, no duplicate keys,
    /// unknown fields rejected, every field validated (F2 sections 2 and 9).
    /// A UTF-8 BOM at offset 0 is accepted. Reading never rewrites a file.
    ///
    /// A bare JSON array is version 0 and is rejected as `E-PRESET-FORMAT`;
    /// use [`migrate`](Self::migrate).
    ///
    /// ```
    /// use reyin_data::MappingPreset;
    /// let bytes = br#"{
    ///   "format": "reyin-mapping",
    ///   "version": 1,
    ///   "id": "order-export",
    ///   "name": "Order export",
    ///   "created": "2026-11-16T10:00:00Z",
    ///   "updated": "2026-11-16T10:00:00Z",
    ///   "source": {
    ///     "format": "csv",
    ///     "header": "present",
    ///     "skipRows": 0,
    ///     "ragged": "error",
    ///     "hiddenRows": "keep"
    ///   },
    ///   "columns": [
    ///     { "key": "sku", "column": { "by-header": "SKU" }, "trim": false }
    ///   ]
    /// }
    /// "#;
    /// let p = MappingPreset::parse(bytes)?;
    /// assert_eq!(p.id, "order-export");
    /// assert_eq!(p.to_bytes(), bytes); // canonical form (F2-006)
    /// assert_eq!(MappingPreset::parse(b"{}").unwrap_err().code(), "E-PRESET-FORMAT");
    /// # Ok::<(), reyin_data::PresetError>(())
    /// ```
    ///
    /// # Errors
    /// An `E-PRESET-*` code with the JSON pointer of the offending location.
    pub fn parse(bytes: &[u8]) -> Result<Self, PresetError> {
        load(bytes, None)
    }

    /// Read a preset of any released version, migrating it in memory
    /// (F2-061): a version 1 file is parsed as by [`parse`](Self::parse); a
    /// version 0 bare array becomes a version 1 preset with the id, name and
    /// time of `ctx` (F2-064). Nothing is invented (F2-065): no template,
    /// locale or signature. Reading never rewrites the file.
    ///
    /// ```
    /// use reyin_data::{HeaderMode, MappingPreset, MigrateCtx};
    /// let ctx = MigrateCtx::new("legacy-1", "Imported mapping", "2026-11-16T10:00:00Z");
    /// let p = MappingPreset::migrate(b"[{\"key\":\"n\",\"column\":{\"index\":0}}]", &ctx)?;
    /// assert_eq!(p.source.header, HeaderMode::Absent); // mapped only by position
    /// # Ok::<(), reyin_data::PresetError>(())
    /// ```
    ///
    /// # Errors
    /// As [`parse`](Self::parse), plus the codes for an invalid `ctx`.
    pub fn migrate(bytes: &[u8], ctx: &MigrateCtx) -> Result<Self, PresetError> {
        load(bytes, Some(ctx))
    }

    /// The canonical file bytes (F2-006): UTF-8 without BOM, 2-space
    /// indentation, LF, one trailing LF, keys in schema order, defaults of
    /// `source` written explicitly, absent optional fields omitted, no `x-`
    /// fields. The text is only escaped, never interpreted.
    ///
    /// The output of an invalid in-memory preset is not guaranteed to parse;
    /// stores call [`validate`](Self::validate) first.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut top = vec![
            format!("\"format\": {}", quote(FORMAT_NAME)),
            format!("\"version\": {CURRENT_VERSION}"),
            format!("\"id\": {}", quote(&self.id)),
            format!("\"name\": {}", quote(&self.name)),
        ];
        if let Some(d) = &self.description {
            top.push(format!("\"description\": {}", quote(d)));
        }
        top.push(format!("\"created\": {}", quote(&self.created)));
        top.push(format!("\"updated\": {}", quote(&self.updated)));
        if let Some(t) = &self.template {
            let mut f = vec![format!("\"id\": {}", quote(&t.id))];
            if let Some(d) = &t.variables_digest {
                f.push(format!("\"variablesDigest\": {}", quote(d)));
            }
            top.push(format!("\"template\": {}", object("  ", &f)));
        }
        top.push(format!(
            "\"source\": {}",
            object("  ", &self.write_source())
        ));
        if let Some(s) = &self.signature {
            let f = [
                format!("\"columns\": {}", s.columns),
                format!("\"headers\": {}", inline_list(&s.headers)),
                format!("\"fingerprint\": {}", quote(&s.fingerprint)),
            ];
            top.push(format!("\"signature\": {}", object("  ", &f)));
        }
        if self.mapping.bindings.is_empty() {
            top.push("\"columns\": []".to_owned());
        } else {
            let rows: Vec<String> = self
                .mapping
                .bindings
                .iter()
                .map(|b| format!("    {}", write_binding(b)))
                .collect();
            top.push(format!("\"columns\": [\n{}\n  ]", rows.join(",\n")));
        }
        if !self.ignore.is_empty() {
            top.push(format!("\"ignore\": {}", inline_list(&self.ignore)));
        }
        let mut out = object("", &top);
        out.push('\n');
        out.into_bytes()
    }

    fn write_source(&self) -> Vec<String> {
        write_source_fields(&self.source)
    }

    /// Check that this preset would be written as a valid file: it is
    /// serialised canonically and parsed back. Stores run this before every
    /// save, so a file they write always parses.
    ///
    /// ```
    /// use reyin_data::MappingPreset;
    /// assert!(MappingPreset::new("ok", "Fine").validate().is_ok());
    /// assert_eq!(MappingPreset::new("Bad Id", "x").validate().unwrap_err().code(), "E-PRESET-ID");
    /// ```
    ///
    /// # Errors
    /// The `E-PRESET-*` code of the first rule it breaks.
    pub fn validate(&self) -> Result<(), PresetError> {
        Self::parse(&self.to_bytes()).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert!(valid_timestamp("2026-11-16T10:00:00Z"));
        assert!(valid_timestamp("2024-02-29T23:59:59Z"));
        for bad in [
            "2026-02-29T10:00:00Z",
            "2026-13-01T10:00:00Z",
            "2026-11-16T24:00:00Z",
            "2026-11-16T10:00:60Z",
            "2026-11-16T10:00:00+00:00",
            "2026-11-16T10:00:00.5Z",
            "2026-11-16t10:00:00z",
            "2026-11-16 10:00:00Z",
            "2026-11-00T10:00:00Z",
            "２０２６-11-16T10:00:00Z",
            "",
        ] {
            assert!(!valid_timestamp(bad), "{bad}");
        }
    }

    #[test]
    fn ids_and_keys() {
        assert!(valid_id("a") && valid_id("0-a") && valid_id(&"a".repeat(63)));
        for bad in [
            "",
            "-a",
            "A",
            "a_b",
            "a.b",
            "../x",
            "a/b",
            "é",
            &"a".repeat(64),
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_key("sku_2") && !valid_key("1x") && !valid_key("Price") && !valid_key(""));
        assert!(!valid_key(&"a".repeat(65)));
    }

    #[test]
    fn pointer_segments_are_clipped_and_escaped() {
        let s = segment(&format!("a/b~{}\u{1B}", "x".repeat(100)));
        assert!(s.chars().count() <= 44);
        assert!(s.starts_with("a~1b~0"));
        assert!(!s.contains('\u{1B}'));
    }

    #[test]
    fn quote_escapes() {
        assert_eq!(quote("a\"b\\c\t\u{1}"), "\"a\\\"b\\\\c\\t\\u0001\"");
    }
}
