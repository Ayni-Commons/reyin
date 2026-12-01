//! Error types for [`crate`].

use reyin_model::ErrorCode;

/// Errors produced while checking or resolving a template.
///
/// Messages name variable keys, element ids, limits and positions, but never variable
/// values — a value can be a secret.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    /// The document failed structural validation (`reyin_model` rules).
    #[error("invalid template: {0}")]
    InvalidDocument(String),
    /// A template field contains a syntax or evaluation error.
    #[error("{element}: {message}")]
    Eval {
        /// Element id (or variable key) the failing expression belongs to.
        element: String,
        /// What went wrong, with the 1-based line/column when it is a syntax error.
        message: String,
    },
    /// A required variable has no value in a record.
    #[error("record {record}: variable `{key}` is required but has no value")]
    MissingRequired {
        /// 1-based record index.
        record: usize,
        /// Variable key.
        key: String,
    },
    /// A record value failed validation (wrong type, unknown choice, bad date, …).
    #[error("record {record}: variable `{key}`: {reason}")]
    InvalidValue {
        /// 1-based record index.
        record: usize,
        /// Variable key.
        key: String,
        /// Why the value was rejected (lengths and shapes only, never the value).
        reason: String,
    },
    /// A field or document exceeded an output limit.
    #[error("{element}: output exceeds the {limit} byte limit")]
    OutputLimit {
        /// Element id or field description.
        element: String,
        /// The limit in bytes.
        limit: usize,
    },
    /// A raw printer-command element contains template syntax (`{{`).
    ///
    /// Raw data is sent to the printer as bytes and is never template-expanded:
    /// substituting a value into it would let the value inject printer commands.
    #[error(
        "{element}: raw printer-command elements cannot contain template variables or `{{{{` placeholders"
    )]
    RawElementVariables {
        /// Element id of the raw element.
        element: String,
    },
    /// A raw printer-command element in a resolve whose values are untrusted
    /// ([`crate::RenderContext::untrusted_values`]).
    #[error(
        "{element}: raw printer-command elements are refused when values come from an untrusted source"
    )]
    RawElementUntrusted {
        /// Element id of the raw element.
        element: String,
    },
    /// A counter allocated by the sync hub ran out of values.
    #[error("counter `{name}` exhausted its allocated block after {used} values")]
    CounterExhausted {
        /// Counter name.
        name: String,
        /// Values consumed so far.
        used: u64,
    },
}

/// Errors produced while importing tabular data (CSV or XLSX).
#[cfg(feature = "import-compat")]
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// The input could not be read.
    #[error("could not read input: {0}")]
    Io(String),
    /// The bytes are not valid in any supported encoding, or the CSV is malformed.
    #[error("row {row}: {message}")]
    Csv {
        /// 1-based row number.
        row: u64,
        /// What went wrong.
        message: String,
    },
    /// The workbook could not be opened or read.
    #[error("could not read workbook: {0}")]
    Workbook(String),
    /// The requested input format is not available in this build.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    /// The named worksheet does not exist.
    #[error("no sheet named `{0}`")]
    SheetNotFound(String),
    /// A limit was exceeded; the message says which one and the limit.
    #[error("{what} exceeds the limit of {limit}")]
    TooLarge {
        /// Which limit (rows, columns, cell size, input size).
        what: &'static str,
        /// The limit value.
        limit: usize,
    },
    /// The reader failed in a way that is not tied to one row (encoding, format, budget).
    /// The message starts with the stable `reyin-data` code.
    #[error("{0}")]
    Data(String),
    /// The column mapping is inconsistent with the table.
    #[error("column mapping: {0}")]
    Mapping(String),
}

#[cfg(feature = "import-compat")]
impl From<std::io::Error> for ImportError {
    fn from(e: std::io::Error) -> Self {
        ImportError::Io(e.to_string())
    }
}

impl From<TemplateError> for reyin_model::Error {
    fn from(e: TemplateError) -> Self {
        let code = match &e {
            TemplateError::OutputLimit { .. } => ErrorCode::EDocumentTooLarge,
            TemplateError::RawElementUntrusted { .. } => ErrorCode::EUnsupportedOption,
            TemplateError::RawElementVariables { .. }
            | TemplateError::InvalidDocument(_)
            | TemplateError::Eval { .. }
            | TemplateError::MissingRequired { .. }
            | TemplateError::InvalidValue { .. }
            | TemplateError::CounterExhausted { .. } => ErrorCode::EInvalidDocument,
        };
        reyin_model::Error::new(code, e.to_string()).with_source(e)
    }
}

#[cfg(feature = "import-compat")]
impl From<ImportError> for reyin_model::Error {
    fn from(e: ImportError) -> Self {
        let code = match &e {
            ImportError::TooLarge { .. } => ErrorCode::EDocumentTooLarge,
            ImportError::UnsupportedFormat(_) => ErrorCode::EUnsupportedFormat,
            ImportError::Io(_)
            | ImportError::Csv { .. }
            | ImportError::Data(_)
            | ImportError::Mapping(_) => ErrorCode::EInvalidDocument,
            ImportError::Workbook(_) | ImportError::SheetNotFound(_) => ErrorCode::EInvalidDocument,
        };
        reyin_model::Error::new(code, e.to_string()).with_source(e)
    }
}
