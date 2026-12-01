//! Errors and the stable code registry (spec C1 sections 2.7 and 10).

use reyin_model::ErrorCode;

use crate::table::{Format, LimitKind, clip_text};

/// Stable code strings of the reader and C1 registry (F1 section 10, C1 section 10).
/// A code is never renamed or reused.
pub mod codes {
    /// `read` called without a format.
    pub const FORMAT_REQUIRED: &str = "E-FORMAT-REQUIRED";
    /// Bytes disagree with the declared format.
    pub const FORMAT_MISMATCH: &str = "E-FORMAT-MISMATCH";
    /// Invalid bytes for the encoding.
    pub const ENC_INVALID: &str = "E-ENC-INVALID";
    /// Encoding not supported.
    pub const ENC_UNSUPPORTED: &str = "E-ENC-UNSUPPORTED";
    /// BOM disagrees with an explicit encoding.
    pub const ENC_BOM_MISMATCH: &str = "E-ENC-BOM-MISMATCH";
    /// NUL byte in text input.
    pub const NUL: &str = "E-NUL";
    /// Wall time exceeded.
    pub const TIMEOUT: &str = "E-TIMEOUT";
    /// Cancelled by the caller.
    pub const CANCELLED: &str = "E-CANCELLED";
    /// No reader compiled in for the format.
    pub const UNSUPPORTED: &str = "E-UNSUPPORTED";
    /// I/O failure.
    pub const IO: &str = "E-IO";
    /// Unknown variable key in a mapping.
    pub const MAP_UNKNOWN_KEY: &str = "E-MAP-UNKNOWN-KEY";
    /// Mapping names a column that does not exist.
    pub const MAP_COLUMN: &str = "E-MAP-COLUMN";
    /// A variable key is mapped twice.
    pub const MAP_DUPLICATE_KEY: &str = "E-MAP-DUPLICATE-KEY";
    /// Mapping disagrees with the variable kind.
    pub const MAP_KIND_CONFLICT: &str = "E-MAP-KIND-CONFLICT";
    /// Variable cannot be filled from text.
    pub const MAP_UNMAPPABLE: &str = "E-MAP-UNMAPPABLE";
    /// Column type is incompatible with the variable.
    pub const MAP_INCOMPATIBLE: &str = "E-MAP-INCOMPATIBLE";
    /// A quote inside an unquoted CSV field, or text after a closing quote.
    pub const CSV_STRAY_QUOTE: &str = "E-CSV-STRAY-QUOTE";
    /// A quoted CSV field that is never closed.
    pub const CSV_UNTERMINATED: &str = "E-CSV-UNTERMINATED";
    /// A row whose field count differs from the header.
    pub const ROW_RAGGED: &str = "E-ROW-RAGGED";
    /// An explicit delimiter that cannot be used.
    pub const OPT_DELIMITER: &str = "E-OPT-DELIMITER";
    /// A locale tag outside the supported set (F2-014).
    pub const OPT_LOCALE: &str = "E-OPT-LOCALE";
    /// A cell that is not a number in the column's locale (F1-070).
    pub const NUM_FORMAT: &str = "E-NUM-FORMAT";
    /// A cell that is not a date, datetime or time (F1-072).
    pub const DATE_FORMAT: &str = "E-DATE-FORMAT";
    /// A two-digit year without a caller pivot (F1-072).
    pub const DATE_YEAR2: &str = "E-DATE-YEAR2";
    /// A cell that is not a boolean word (F1-075).
    pub const BOOL_FORMAT: &str = "E-BOOL-FORMAT";
    /// A column that needs a locale and has none declared (RR-08).
    pub const LOCALE_REQUIRED: &str = "E-LOCALE-REQUIRED";
    /// An ambiguous number read under the explicit `auto` locale (F1 section 7).
    pub const W_NUM_AMBIGUOUS: &str = "W-NUM-AMBIGUOUS";
    /// JSON is not an array of objects or a `records` wrapper.
    pub const JSON_SHAPE: &str = "E-JSON-SHAPE";
    /// A nested value, or a record that is not an object.
    pub const JSON_NESTED: &str = "E-JSON-NESTED";
    /// A key that appears twice in one object.
    pub const JSON_DUPLICATE_KEY: &str = "E-JSON-DUPLICATE-KEY";
    /// Malformed JSON.
    pub const JSON_SYNTAX: &str = "E-JSON-SYNTAX";
    /// The delimiter was sniffed away from the format's own (TSV).
    pub const W_DELIM_OVERRIDE: &str = "W-DELIM-OVERRIDE";
    /// A `sep=` line was read and dropped.
    pub const W_SEP_LINE: &str = "W-SEP-LINE";
    /// Short rows were padded.
    pub const W_ROW_PADDED: &str = "W-ROW-PADDED";
    /// Blank rows were dropped.
    pub const W_ROW_EMPTY_DROPPED: &str = "W-ROW-EMPTY-DROPPED";
    /// A required variable has an empty cell and no default (C1-072).
    pub const REC_REQUIRED_EMPTY: &str = "E-REC-REQUIRED-EMPTY";
    /// A value outside a `Choice` variable's options (C1-072).
    pub const REC_CHOICE: &str = "E-REC-CHOICE";
    /// An image cell that is not a known `sha256:` asset reference (C1-072, C1-122).
    pub const REC_IMAGE: &str = "E-REC-IMAGE";
    /// A text value longer than its effective `max_len` (C1-072, C1-123).
    pub const REC_MAXLEN: &str = "E-REC-MAXLEN";
    /// A text value that fails the character policy of an untrusted source (C1-124).
    pub const REC_CHARSET: &str = "E-REC-CHARSET";
    /// A text value above 80 percent of its `max_len` (C1-074).
    pub const W_REC_NEAR_LIMIT: &str = "W-REC-NEAR-LIMIT";
    /// A value far longer than its column's median (C1-074).
    pub const W_REC_OUTLIER_LENGTH: &str = "W-REC-OUTLIER-LENGTH";
    /// A value longer than the caller's layout hint (C1-074).
    pub const W_REC_FIT_RISK: &str = "W-REC-FIT-RISK";
    /// A line break in a single-line text value of a trusted source (C1-074).
    pub const W_REC_NEWLINE: &str = "W-REC-NEWLINE";
    /// Leading or trailing whitespace in a text value (C1-075).
    pub const W_REC_WHITESPACE: &str = "W-REC-WHITESPACE";
    /// A value already seen in a unique key (C1-076).
    pub const W_REC_DUPLICATE: &str = "W-REC-DUPLICATE";
    /// The duplicate check was skipped: too many rows (C1-076).
    pub const W_REC_DUPLICATE_SKIPPED: &str = "W-REC-DUPLICATE-SKIPPED";
    /// A choice matched an option only ignoring case and spaces (section 5.1).
    pub const W_REC_CHOICE_CASE: &str = "W-REC-CHOICE-CASE";
    /// A control character in a mapped value (F1-085, C1-073).
    pub const W_CHAR_CONTROL: &str = "W-CHAR-CONTROL";
    /// A bidirectional control or line separator in a mapped value (F1-085, C1-073).
    pub const W_CHAR_BIDI: &str = "W-CHAR-BIDI";
    /// A zero-width character in a mapped value (F1-085, C1-073).
    pub const W_CHAR_ZWNBSP: &str = "W-CHAR-ZWNBSP";
    /// A character that matters to printer languages in a mapped value (F1-086, C1-073).
    pub const W_CHAR_PRINTER: &str = "W-CHAR-PRINTER";
    /// An encrypted, legacy, binary or macro-enabled workbook (F1-039).
    pub const FORMAT_UNSUPPORTED: &str = "E-FORMAT-UNSUPPORTED";
    /// The workbook structure is invalid (a missing part, a bad value, a repeated element).
    pub const WORKBOOK_INVALID: &str = "E-WORKBOOK-INVALID";
    /// The named sheet does not exist, or no visible worksheet exists (F1-030).
    pub const SHEET_NOT_FOUND: &str = "E-SHEET-NOT-FOUND";
    /// A zip entry name is unsafe or duplicated (F1-115).
    pub const ZIP_NAME: &str = "E-ZIP-NAME";
    /// A zip entry is encrypted (F1-064).
    pub const ZIP_ENCRYPTED: &str = "E-ZIP-ENCRYPTED";
    /// Bytes outside the zip archive (F1-065).
    pub const ZIP_POLYGLOT: &str = "E-ZIP-POLYGLOT";
    /// Zip entries overlap (F1-063).
    pub const ZIP_OVERLAP: &str = "E-ZIP-OVERLAP";
    /// A compression method other than stored or deflate (F1-064).
    pub const ZIP_METHOD: &str = "E-ZIP-METHOD";
    /// A zip entry fails its CRC-32 check (F1-165).
    pub const ZIP_CRC: &str = "E-ZIP-CRC";
    /// The zip structure is damaged or not accepted: zip64, comment, gap, local header mismatch, Unicode path field (F1-165).
    pub const ZIP_STRUCTURE: &str = "E-ZIP-STRUCTURE";
    /// An XML part is not well formed (F1-121, F1-166).
    pub const XML_MALFORMED: &str = "E-XML-MALFORMED";
    /// An XML part declares a DOCTYPE (F1-080, F1-121).
    pub const XML_DTD: &str = "E-XML-DTD";
    /// An XML part is not UTF-8 or declares another encoding (F1-122).
    pub const XML_ENCODING: &str = "E-XML-ENCODING";
    /// A character outside the XML 1.0 Char production, or invalid UTF-8 (F1-122).
    pub const XML_CHAR: &str = "E-XML-CHAR";
    /// An entity reference other than the five predefined ones or a character reference (F1-123).
    pub const XML_ENTITY: &str = "E-XML-ENTITY";
    /// A repeated attribute after namespace resolution (F1-124).
    pub const XML_ATTR_DUP: &str = "E-XML-ATTR-DUP";
    /// A namespace error: unbound prefix, undeclaration, rebinding of `xml` or `xmlns` (F1-125).
    pub const XML_NS: &str = "E-XML-NS";
    /// A package part outside the allowlist (F1-111).
    pub const XLSX_UNSUPPORTED_PART: &str = "E-XLSX-UNSUPPORTED-PART";
    /// An element outside the allowlist (F1-112, F1-113, F1-160).
    pub const XLSX_UNSUPPORTED_ELEMENT: &str = "E-XLSX-UNSUPPORTED-ELEMENT";
    /// An attribute outside the allowlist (F1-114, F1-160).
    pub const XLSX_UNSUPPORTED_ATTRIBUTE: &str = "E-XLSX-UNSUPPORTED-ATTRIBUTE";
    /// Text where the allowlist allows none (F1-163).
    pub const XLSX_TEXT: &str = "E-XLSX-TEXT";
    /// A relationship target that is unsafe, missing, repeated or shared (F1-116, F1-117).
    pub const XLSX_TARGET: &str = "E-XLSX-TARGET";
    /// An external relationship the reader would have to follow (F1-116).
    pub const XLSX_EXTERNAL_TARGET: &str = "E-XLSX-EXTERNAL-TARGET";
    /// A content type that does not match its part (F1-117, F1-173).
    pub const XLSX_CONTENT_TYPE: &str = "E-XLSX-CONTENT-TYPE";
    /// A cell type or type and child combination that is not accepted (F1-130, F1-170).
    pub const XLSX_CELL_TYPE: &str = "E-XLSX-CELL-TYPE";
    /// A shared-string index outside the table (F1-130).
    pub const XLSX_SST_INDEX: &str = "E-XLSX-SST-INDEX";
    /// A cell style index outside the `cellXfs` table (F1-134).
    pub const XLSX_STYLE_INDEX: &str = "E-XLSX-STYLE-INDEX";
    /// An undefined or redefined number format id (F1-135).
    pub const XLSX_NUMFMT: &str = "E-XLSX-NUMFMT";
    /// A cell or range reference that is invalid, reversed or out of bounds (F1-131).
    pub const XLSX_REF: &str = "E-XLSX-REF";
    /// Rows or cells out of order (F1-131).
    pub const XLSX_ORDER: &str = "E-XLSX-ORDER";
    /// A cell value that is not valid for its type (F1-034, F1-036); per row.
    pub const XLSX_CELL_VALUE: &str = "E-XLSX-CELL-VALUE";
    /// A merged range overlaps the data region (F1-037).
    pub const MERGED_IN_DATA: &str = "E-MERGED-IN-DATA";
    /// A cell holds an error value (F1-033); per row.
    pub const CELL_ERROR: &str = "E-CELL-ERROR";
    /// A formula cell has no cached value (F1-032); per row.
    pub const CELL_FORMULA_NOVALUE: &str = "E-CELL-FORMULA-NOVALUE";
    /// A date serial that names no real date (F1-035); per row.
    pub const DATE_SERIAL: &str = "E-DATE-SERIAL";
    /// Hidden or very hidden sheets exist (F1-030).
    pub const W_SHEET_HIDDEN: &str = "W-SHEET-HIDDEN";
    /// Formula cells were read as their cached values (F1-032).
    pub const W_CELL_FORMULA: &str = "W-CELL-FORMULA";
    /// Numeric cells kept with their zeros by a text or all-zeros format (F1-036).
    pub const W_CELL_ZERO_FORMAT: &str = "W-CELL-ZERO-FORMAT";
    /// An all-zeros format that could not pad the value (F1-036).
    pub const W_CELL_ZERO_FORMAT_SKIPPED: &str = "W-CELL-ZERO-FORMAT-SKIPPED";
    /// The time or day part of a serial was dropped by the cell's format (F1-035).
    pub const W_CELL_TIME_DROPPED: &str = "W-CELL-TIME-DROPPED";
    /// A merged range above the header row was ignored (F1-037).
    pub const W_MERGED_ABOVE: &str = "W-MERGED-ABOVE";
    /// Parts or relationships that point outside the workbook were ignored (F1-111, F1-173).
    pub const W_EXTERNAL_LINK: &str = "W-EXTERNAL-LINK";
    /// Hidden rows in the data region (F1-038).
    pub const W_ROW_HIDDEN: &str = "W-ROW-HIDDEN";
    /// Hidden columns in the data region (F1-038).
    pub const W_COLUMN_HIDDEN: &str = "W-COLUMN-HIDDEN";
    /// Prefix shared by all preset codes (`E-PRESET-*`, F2 section 9).
    pub const PRESET_PREFIX: &str = "E-PRESET-";
    /// Not valid UTF-8 or JSON, a non-object top level, trailing content, a duplicate key, nesting over 8.
    pub const PRESET_SYNTAX: &str = "E-PRESET-SYNTAX";
    /// The file is larger than 256 KiB.
    pub const PRESET_TOO_LARGE: &str = "E-PRESET-TOO-LARGE";
    /// `format` is missing or not `reyin-mapping`.
    pub const PRESET_FORMAT: &str = "E-PRESET-FORMAT";
    /// `version` is missing or not a positive integer.
    pub const PRESET_VERSION_MISSING: &str = "E-PRESET-VERSION-MISSING";
    /// `version` is above the reader's.
    pub const PRESET_VERSION_NEWER: &str = "E-PRESET-VERSION-NEWER";
    /// A field the schema does not define.
    pub const PRESET_FIELD_UNKNOWN: &str = "E-PRESET-FIELD-UNKNOWN";
    /// A required field is missing.
    pub const PRESET_FIELD_MISSING: &str = "E-PRESET-FIELD-MISSING";
    /// A field has the wrong JSON type or an out-of-range value.
    pub const PRESET_FIELD_TYPE: &str = "E-PRESET-FIELD-TYPE";
    /// `id` is outside `[a-z0-9][a-z0-9-]{0,62}`.
    pub const PRESET_ID: &str = "E-PRESET-ID";
    /// A timestamp is not RFC 3339 UTC, or `updated` is before `created`.
    pub const PRESET_TIME: &str = "E-PRESET-TIME";
    /// A binding key is invalid or duplicated.
    pub const PRESET_KEY: &str = "E-PRESET-KEY";
    /// A column reference is invalid.
    pub const PRESET_COLUMN: &str = "E-PRESET-COLUMN";
    /// A binding `kind` is not `text`, `number`, `boolean` or `date`.
    pub const PRESET_KIND: &str = "E-PRESET-KIND";
    /// A locale outside the set, or in the wrong case.
    pub const PRESET_LOCALE: &str = "E-PRESET-LOCALE";
    /// A `source` option is unknown, out of range or conflicts with the format.
    pub const PRESET_SOURCE: &str = "E-PRESET-SOURCE";
    /// A count or length limit was exceeded.
    pub const PRESET_LIMIT: &str = "E-PRESET-LIMIT";
    /// A control, bidirectional or zero-width character in a string.
    pub const PRESET_TEXT: &str = "E-PRESET-TEXT";
    /// An alias equals another binding's alias or header.
    pub const PRESET_ALIAS_DUPLICATE: &str = "E-PRESET-ALIAS-DUPLICATE";
    /// The signature's header count or fingerprint does not match.
    pub const PRESET_SIGNATURE_MISMATCH: &str = "E-PRESET-SIGNATURE-MISMATCH";
    /// A binding `charset` outside the four classes (F2-017).
    pub const PRESET_CHARSET: &str = "E-PRESET-CHARSET";
    /// A create-only import found the id already in use.
    pub const PRESET_EXISTS: &str = "E-PRESET-EXISTS";
    /// A store failure: I/O, a symbolic link, a non-regular file, a missing preset.
    pub const PRESET_IO: &str = "E-PRESET-IO";
}

/// Mapping errors (spec C1 section 5).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MappingError {
    /// `E-MAP-UNKNOWN-KEY`.
    #[error("mapping names an unknown variable key")]
    UnknownKey,
    /// `E-MAP-COLUMN`.
    #[error("mapping names a column that does not exist")]
    Column,
    /// `E-MAP-DUPLICATE-KEY`.
    #[error("a variable key is mapped more than once")]
    DuplicateKey,
    /// `E-MAP-KIND-CONFLICT`.
    #[error("mapping conflicts with the variable kind")]
    KindConflict,
    /// `E-MAP-UNMAPPABLE`.
    #[error("variable cannot be filled from text")]
    Unmappable,
    /// `E-MAP-INCOMPATIBLE`.
    #[error("column type is incompatible with the variable")]
    Incompatible,
}

impl MappingError {
    /// The stable code.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownKey => codes::MAP_UNKNOWN_KEY,
            Self::Column => codes::MAP_COLUMN,
            Self::DuplicateKey => codes::MAP_DUPLICATE_KEY,
            Self::KindConflict => codes::MAP_KIND_CONFLICT,
            Self::Unmappable => codes::MAP_UNMAPPABLE,
            Self::Incompatible => codes::MAP_INCOMPATIBLE,
        }
    }
}

/// Preset errors (F2 section 9): a stable `E-PRESET-*` code, the JSON pointer
/// of the offending location and a fixed description. The error never echoes
/// more than 40 characters of file text (each pointer segment is clipped).
///
/// ```
/// use reyin_data::MappingPreset;
/// let e = MappingPreset::parse(b"[]").unwrap_err();
/// assert_eq!(e.code(), "E-PRESET-FORMAT");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PresetError {
    /// A rejected preset or a store failure.
    #[non_exhaustive]
    #[error("{code}{}: {detail}", pointer_suffix(pointer))]
    Rejected {
        /// The `E-PRESET-*` code.
        code: &'static str,
        /// JSON pointer of the offending location (empty for the whole document).
        pointer: String,
        /// A fixed description; never file text.
        detail: String,
    },
}

fn pointer_suffix(pointer: &str) -> String {
    if pointer.is_empty() {
        String::new()
    } else {
        format!(" at {pointer}")
    }
}

impl PresetError {
    /// A rejection with a code from [`codes`], a pointer and a fixed description.
    pub fn new(code: &'static str, pointer: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Rejected {
            code,
            pointer: pointer.into(),
            detail: detail.into(),
        }
    }

    /// The stable code.
    pub fn code(&self) -> &str {
        match self {
            Self::Rejected { code, .. } => code,
        }
    }

    /// The JSON pointer of the offending location (empty: the whole document).
    pub fn pointer(&self) -> &str {
        match self {
            Self::Rejected { pointer, .. } => pointer,
        }
    }
}

/// The error of `reyin-data`. Messages never hold more than 40 characters of
/// cell text, never a secret and never a path (F1-088).
///
/// ```
/// use reyin_data::{DataError, Format, LimitKind};
/// let e = DataError::TooLarge { what: LimitKind::Rows, limit: 100_000, format: Some(Format::Csv), row_no: None };
/// assert_eq!(e.code(), "E-LIMIT-ROWS");
/// let m: reyin_model::Error = e.into();
/// assert_eq!(m.code.as_str(), "E_DOCUMENT_TOO_LARGE");
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DataError {
    /// Reading the source failed.
    #[error("I/O error: {0}")]
    Io(String),
    /// A text encoding problem; `code` is an `E-ENC-*` or `E-NUL` code.
    #[error("{code}: {message}")]
    Encoding {
        /// Stable code.
        code: &'static str,
        /// Short message without cell text beyond 40 characters.
        message: String,
    },
    /// The content is not valid for the format; `code` is the F1 code.
    #[error("{code}: {message}{}", row_suffix(*row_no))]
    Format {
        /// Stable code.
        code: &'static str,
        /// Short message without cell text beyond 40 characters.
        message: String,
        /// 1-based `row_no` where known.
        row_no: Option<u64>,
    },
    /// A limit was exceeded; no partial table is returned.
    #[error("{} exceeds the limit of {limit}{}{}", .what.code(), format_suffix(*format), row_suffix(*row_no))]
    TooLarge {
        /// The limit.
        what: LimitKind,
        /// Its value.
        limit: u64,
        /// The format being read, when known.
        format: Option<Format>,
        /// 1-based `row_no` where known.
        row_no: Option<u64>,
    },
    /// No reader is compiled in for the format, or the feature is unavailable.
    #[error("E-UNSUPPORTED: {what} is not supported")]
    Unsupported {
        /// What is unsupported (for example a format name).
        what: String,
    },
    /// A mapping error.
    #[error(transparent)]
    Mapping(#[from] MappingError),
    /// A preset error.
    #[error(transparent)]
    Preset(#[from] PresetError),
    /// The caller cancelled the operation.
    #[error("E-CANCELLED: operation cancelled")]
    Cancelled,
    /// The wall-time budget ran out.
    #[error("E-TIMEOUT: wall-time budget exceeded")]
    Timeout,
}

fn with_excerpt(message: &'static str, text: Option<&str>) -> String {
    match text {
        Some(t) => format!("{message}: {}", clip_text(t)),
        None => message.to_owned(),
    }
}

fn row_suffix(row_no: Option<u64>) -> String {
    row_no.map(|n| format!(" (row {n})")).unwrap_or_default()
}

fn format_suffix(format: Option<Format>) -> String {
    format
        .map(|f| format!(" for {}", f.as_str()))
        .unwrap_or_default()
}

impl DataError {
    /// A format error. `message` is a fixed description; `text` is an optional
    /// excerpt of the offending cell, clipped to 40 characters (F1-088).
    pub fn format(
        code: &'static str,
        message: &'static str,
        text: Option<&str>,
        row_no: Option<u64>,
    ) -> Self {
        Self::Format {
            code,
            message: with_excerpt(message, text),
            row_no,
        }
    }

    /// An encoding error (`E-ENC-*`, `E-NUL`); `text` is clipped like in [`DataError::format`].
    pub fn encoding(code: &'static str, message: &'static str, text: Option<&str>) -> Self {
        Self::Encoding {
            code,
            message: with_excerpt(message, text),
        }
    }

    /// The stable code string of this error.
    pub fn code(&self) -> &str {
        match self {
            Self::Io(_) => codes::IO,
            Self::Encoding { code, .. } | Self::Format { code, .. } => code,
            Self::TooLarge { what, .. } => what.code(),
            Self::Unsupported { .. } => codes::UNSUPPORTED,
            Self::Mapping(e) => e.code(),
            Self::Preset(e) => e.code(),
            Self::Cancelled => codes::CANCELLED,
            Self::Timeout => codes::TIMEOUT,
        }
    }
}

impl From<std::io::Error> for DataError {
    fn from(e: std::io::Error) -> Self {
        // Only the kind: the OS message can carry a path.
        Self::Io(e.kind().to_string())
    }
}

impl From<DataError> for reyin_model::Error {
    /// `TooLarge` maps to `E_DOCUMENT_TOO_LARGE`, the rest to `E_INVALID_DOCUMENT`
    /// (C1 section 2.7; new codes belong to C5).
    fn from(e: DataError) -> Self {
        let code = match &e {
            DataError::TooLarge { .. } => ErrorCode::EDocumentTooLarge,
            _ => ErrorCode::EInvalidDocument,
        };
        reyin_model::Error::new(code, e.to_string()).with_source(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_large_maps_to_document_too_large() {
        let e = DataError::TooLarge {
            what: LimitKind::Cell,
            limit: 65_536,
            format: None,
            row_no: Some(7),
        };
        assert_eq!(e.code(), "E-LIMIT-CELL");
        assert!(e.to_string().contains("(row 7)"));
        let m: reyin_model::Error = e.into();
        assert_eq!(m.code, ErrorCode::EDocumentTooLarge);
        assert!(!m.retryable);
    }

    #[test]
    fn others_map_to_invalid_document() {
        for e in [
            DataError::Io("x".into()),
            DataError::format(codes::NUL, "NUL byte", None, None),
            DataError::Unsupported {
                what: "xlsx".into(),
            },
            DataError::Mapping(MappingError::Column),
            DataError::Preset(PresetError::new("E-PRESET-VERSION-NEWER", "", "x")),
            DataError::Cancelled,
            DataError::Timeout,
        ] {
            let m: reyin_model::Error = e.into();
            assert_eq!(m.code, ErrorCode::EInvalidDocument);
        }
    }

    #[test]
    fn codes_are_stable() {
        assert_eq!(DataError::Timeout.code(), "E-TIMEOUT");
        assert_eq!(DataError::Cancelled.code(), "E-CANCELLED");
        assert_eq!(
            DataError::Mapping(MappingError::Unmappable).code(),
            "E-MAP-UNMAPPABLE"
        );
        assert_eq!(
            DataError::Unsupported { what: "ods".into() }.code(),
            "E-UNSUPPORTED"
        );
        assert_eq!(
            DataError::Preset(PresetError::new("E-PRESET-ID", "/id", "x")).code(),
            "E-PRESET-ID"
        );
    }

    #[test]
    fn messages_clip_cell_text() {
        let e = DataError::format(
            codes::ENC_INVALID,
            "invalid bytes",
            Some(&"y".repeat(500)),
            None,
        );
        assert!(e.to_string().len() < 80);
        let e = DataError::encoding(codes::NUL, "NUL byte", Some(&"z".repeat(500)));
        assert!(e.to_string().len() < 80);
    }

    #[test]
    fn io_error_drops_the_os_message() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "/secret/path/file.csv");
        let e: DataError = io.into();
        assert!(!e.to_string().contains("secret"));
    }
}
