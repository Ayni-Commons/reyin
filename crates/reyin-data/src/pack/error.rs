//! Errors of the pack module: stable `E-PACK-*` codes (LP1 sections 11 and 12).

use crate::error::DataError;

/// The stable code strings of the pack module.
pub mod codes {
    /// Not valid UTF-8 or JSON, a non-object top level, trailing content, a duplicate key, nesting too deep.
    pub const SYNTAX: &str = "E-PACK-SYNTAX";
    /// The file is larger than 512 KiB, or holds more than 16,384 strings, or a count limit was exceeded.
    pub const TOO_LARGE: &str = "E-PACK-TOO-LARGE";
    /// `format` is missing or not `reyin-label-pack`.
    pub const FORMAT: &str = "E-PACK-FORMAT";
    /// `version` is missing, zero, negative or not an integer.
    pub const VERSION: &str = "E-PACK-VERSION";
    /// `version` is above the reader's.
    pub const VERSION_NEWER: &str = "E-PACK-VERSION-NEWER";
    /// A field the schema does not define.
    pub const FIELD_UNKNOWN: &str = "E-PACK-FIELD-UNKNOWN";
    /// A required field is missing.
    pub const FIELD_MISSING: &str = "E-PACK-FIELD-MISSING";
    /// A field has the wrong JSON type or an out-of-range value.
    pub const FIELD_TYPE: &str = "E-PACK-FIELD-TYPE";
    /// A pack or member id is invalid, reserved by the operating system or duplicated.
    pub const ID: &str = "E-PACK-ID";
    /// A timestamp is not RFC 3339 UTC, or `updated` is before `created`.
    pub const TIMESTAMP: &str = "E-PACK-TIMESTAMP";
    /// `members` is empty or has more than 16 entries.
    pub const MEMBERS: &str = "E-PACK-MEMBERS";
    /// `data.shape`, `groupBy`, `order` or `onInvalid` is wrong.
    pub const GROUP: &str = "E-PACK-GROUP";
    /// `repeat` is unknown or inconsistent with the shape.
    pub const REPEAT: &str = "E-PACK-REPEAT";
    /// A `scope` is unknown, wrong for the repeat rule or written where it is not allowed.
    pub const SCOPE: &str = "E-PACK-SCOPE";
    /// The member `template` object is wrong.
    pub const TEMPLATE: &str = "E-PACK-TEMPLATE";
    /// A `printerRole` is invalid or there are more than 8 roles.
    pub const ROLE: &str = "E-PACK-ROLE";
    /// A `copies` rule is wrong.
    pub const COPIES: &str = "E-PACK-COPIES";
    /// An `include` condition is wrong.
    pub const INCLUDE: &str = "E-PACK-INCLUDE";
    /// A column reference is wrong.
    pub const COLUMN: &str = "E-PACK-COLUMN";
    /// A binding key is invalid or duplicated.
    pub const KEY: &str = "E-PACK-KEY";
    /// A constant is wrong, or a key is both a binding and a constant.
    pub const CONST: &str = "E-PACK-CONST";
    /// An alias equals another binding's alias or header.
    pub const ALIAS_DUPLICATE: &str = "E-PACK-ALIAS-DUPLICATE";
    /// A locale tag outside the set.
    pub const LOCALE: &str = "E-PACK-LOCALE";
    /// The signature does not match.
    pub const SIGNATURE_MISMATCH: &str = "E-PACK-SIGNATURE-MISMATCH";
    /// A control, bidirectional or zero-width character in a string.
    pub const STRING: &str = "E-PACK-STRING";
    /// `source` options that make no sense for the format.
    pub const SOURCE: &str = "E-PACK-SOURCE";
    /// A store failure: I/O, a symbolic link, a non-regular file, a missing pack.
    pub const IO: &str = "E-PACK-IO";
    /// A binding kind, charset or similar enumerated value is wrong.
    pub const KIND: &str = "E-PACK-KIND";
    /// `prompts` is wrong (LP-810).
    pub const PROMPT: &str = "E-PACK-PROMPT";
    /// A prompt key does not name a Secret variable of the bound template (use time).
    pub const PROMPT_KIND: &str = "E-PACK-PROMPT-KIND";
    /// The id prefix `builtin-` is reserved (LP-801).
    pub const ID_RESERVED: &str = "E-PACK-ID-RESERVED";
    /// A built-in pack cannot be saved, deleted or replaced (LP-802).
    pub const BUILTIN_READONLY: &str = "E-PACK-BUILTIN-READONLY";
    /// A string of the file looks like key material (LP-828).
    pub const KEY_MATERIAL: &str = "E-PACK-KEY-MATERIAL";
    /// The copies rule or the group key reads a Secret column (use time).
    pub const SECRET_DERIVED: &str = "E-PACK-SECRET-DERIVED";
    /// An include condition reads a Secret variable or its column (use time).
    pub const INCLUDE_SECRET: &str = "E-PACK-INCLUDE-SECRET";
    /// A constant targets a Secret variable of the bound template (use time).
    pub const CONST_SECRET: &str = "E-PACK-CONST-SECRET";
    /// An import found the id already in use (LP-501).
    pub const ID_CLASH: &str = "E-PACK-ID-CLASH";
    /// A plan-time specification error or a limit, seen through [`DataError`](crate::DataError).
    pub const TOO_LARGE_OR_SPEC: &str = "E-PACK-LIMIT-OR-SPEC";
}

/// An error of the pack module. Messages never hold cell text, secrets or
/// paths; a pointer segment is clipped to 40 characters.
///
/// ```
/// use reyin_data::pack::LabelPack;
/// let e = LabelPack::parse(b"[]").unwrap_err();
/// assert_eq!(e.code(), "E-PACK-SYNTAX");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PackError {
    /// A rejected pack file, a use-time rule or a store failure.
    #[non_exhaustive]
    #[error("{code}{}: {detail}", pointer_suffix(pointer))]
    Rejected {
        /// The `E-PACK-*` code.
        code: &'static str,
        /// JSON pointer of the offending location (empty for the whole document).
        pointer: String,
        /// A fixed description; never file text.
        detail: String,
    },
    /// A limit of the pack limits table was exceeded (LP-105).
    #[non_exhaustive]
    #[error("{what} exceeds the limit of {limit}")]
    TooLarge {
        /// The name of the limit: `rows`, `groups`, `lines-per-group`, `entries`, `prints`, `plan-bytes`, ...
        what: &'static str,
        /// Its value.
        limit: u64,
    },
    /// A plan-time specification error, such as shape `record` with two rows (LP-101).
    #[non_exhaustive]
    #[error("invalid specification: {field}: {detail}")]
    InvalidSpec {
        /// The field.
        field: &'static str,
        /// A fixed description.
        detail: &'static str,
    },
    /// An error of the data layer (mapping, budget).
    #[non_exhaustive]
    #[error("{message}")]
    Data {
        /// The data error code.
        code: String,
        /// Its message.
        message: String,
    },
}

fn pointer_suffix(pointer: &str) -> String {
    if pointer.is_empty() {
        String::new()
    } else {
        format!(" at {pointer}")
    }
}

impl PackError {
    /// A rejection with a code from [`codes`], a pointer and a fixed description.
    pub fn new(code: &'static str, pointer: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Rejected {
            code,
            pointer: pointer.into(),
            detail: detail.into(),
        }
    }

    /// The stable code string.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::Rejected { code, .. } => code,
            Self::TooLarge { .. } => codes::TOO_LARGE,
            Self::InvalidSpec { .. } => "E-PACK-INVALID-SPEC",
            Self::Data { code, .. } => code,
        }
    }

    /// The JSON pointer of the offending location (empty when there is none).
    #[must_use]
    pub fn pointer(&self) -> &str {
        match self {
            Self::Rejected { pointer, .. } => pointer,
            _ => "",
        }
    }
}

impl From<DataError> for PackError {
    fn from(e: DataError) -> Self {
        Self::Data {
            code: e.code().to_owned(),
            message: e.to_string(),
        }
    }
}

impl From<PackError> for DataError {
    /// A pack error as a data error: the code and pointer are kept (the
    /// precise `ErrorCode` mapping is [`reyin_model::Error::from`]).
    fn from(e: PackError) -> Self {
        match e {
            PackError::Rejected {
                code,
                pointer,
                detail,
            } => DataError::Preset(crate::error::PresetError::new(code, pointer, detail)),
            other => DataError::Preset(crate::error::PresetError::new(
                codes::TOO_LARGE_OR_SPEC,
                "",
                other.to_string(),
            )),
        }
    }
}

impl From<PackError> for reyin_model::Error {
    /// `TooLarge` maps to `E_DOCUMENT_TOO_LARGE`, a plan-time `InvalidSpec` to
    /// `E_UNSUPPORTED_OPTION` (its C2 code), the rest to `E_INVALID_DOCUMENT`
    /// (LP1 section 11).
    fn from(e: PackError) -> Self {
        use reyin_model::ErrorCode;
        let code = match &e {
            PackError::TooLarge { .. } => ErrorCode::EDocumentTooLarge,
            PackError::InvalidSpec { .. } => ErrorCode::EUnsupportedOption,
            PackError::Rejected { code, .. }
                if matches!(
                    *code,
                    codes::CONST_SECRET
                        | codes::PROMPT_KIND
                        | codes::INCLUDE_SECRET
                        | codes::SECRET_DERIVED
                ) =>
            {
                ErrorCode::EUnsupportedOption
            }
            _ => ErrorCode::EInvalidDocument,
        };
        reyin_model::Error::new(code, e.to_string()).with_source(e)
    }
}
