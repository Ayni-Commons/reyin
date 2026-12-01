//! Issue codes, issues and the crate error.
//!
//! Issue codes are part of the file format: their strings never change. A message
//! is a fixed sentence per code. It never repeats a value found in the file, so a
//! hostile or secret-looking value cannot reach a log through an issue.

use std::fmt;

use crate::pointer::Ptr;

/// A stable issue code (file format section "Issue codes").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum IssueCode {
    /// The file is empty or only whitespace.
    Empty,
    /// The file is larger than the limit.
    TooLarge,
    /// The bytes are not UTF-8.
    BadUtf8,
    /// The file starts with a byte order mark.
    BomNotAllowed,
    /// The text is not JSON.
    Syntax,
    /// An object repeats a key.
    DuplicateKey,
    /// A string has a lone or malformed surrogate escape.
    BadUnicode,
    /// The nesting is too deep.
    TooDeep,
    /// An integer is outside the safe range.
    NumberRange,
    /// A number has a fraction or an exponent.
    FloatNotAllowed,
    /// There is data after the document.
    TrailingData,
    /// A string holds a control or bidirectional control character.
    ControlCharacter,
    /// `format` is not `reyin-flow`.
    WrongFormat,
    /// `format_version` is newer than this reader.
    UnsupportedVersion,
    /// A field is not part of the format.
    UnknownField,
    /// A required field is missing.
    MissingField,
    /// A value has the wrong JSON type.
    WrongType,
    /// A value is outside its range.
    OutOfRange,
    /// A value does not follow its grammar.
    BadValue,
    /// An alias is used but not declared in `requires`.
    UndeclaredAlias,
    /// An alias is declared but never used (warning).
    UnusedAlias,
    /// An id, alias or variable name is repeated.
    DuplicateId,
    /// A path names a step that is not an earlier step.
    ForwardReference,
    /// `item` or `index` is used outside `run_batch.mapping`.
    ItemOutsideLoop,
    /// A path does not follow the path grammar.
    BadPath,
    /// A `{{` does not start a valid placeholder.
    BadPlaceholder,
    /// A secret form appears in the file.
    SecretInTemplate,
    /// A credential is written as a literal value.
    LiteralSecret,
    /// A header the file may not set.
    ForbiddenHeader,
    /// A header collides with the connection's own auth header (bind check).
    AuthHeaderConflict,
    /// A webhook or poll flow with a printing step has no `business_key`.
    MissingBusinessKey,
    /// A feature that is planned but not in version 1.
    DeferredFeature,
    /// A request path that is a URL, has userinfo or escapes the path.
    UrlNotAllowed,
    /// A reserved trigger kind.
    DeferredTrigger,
    /// A step kind that does not exist.
    UnknownAction,
    /// A condition key or operator that does not exist.
    UnknownConditionKey,
    /// A condition tree is nested too deep.
    ConditionTooDeep,
    /// A condition tree has too many nodes.
    ConditionTooLarge,
    /// An `all`, `any` or condition object with nothing in it.
    EmptyCondition,
    /// `idempotent: true` on a step that cannot be idempotent.
    IdempotentUnsupported,
    /// A printing step and no `max_prints_per_run` (warning).
    NoPrintCap,
    /// A connection alias that host configuration does not define.
    DestinationNotInHostConfig,
    /// A printer alias that host configuration does not define.
    PrinterNotInHostConfig,
    /// A template alias that host configuration does not define.
    TemplateNotInHostConfig,
    /// A step sends a field the host does not mark exportable.
    FieldNotExportable,
    /// A print step whose template holds a raw printer-command element.
    RawElementInAutomation,
    /// A value sent out cannot be traced back to a source.
    UntraceableField,
    /// A `print_label.data` or `run_batch.mapping` key the bound template does not declare
    /// (bind check).
    UnknownTemplateVariable,
    /// A literal value whose kind does not fit the declared variable (bind check).
    VariableKindMismatch,
    /// A print step feeds a template a variable with no usable value at run time: the
    /// step leaves out (or feeds empty) a variable that is required and has no default, or a
    /// choice with no default whose options lack the empty value (bind check).
    TemplateVariableNotFed,
    /// A print step whose printer cannot print the media of its template: the options or stock
    /// size the printer's driver does not offer, or stock wider than the print head (bind check).
    PrinterMediaMismatch,
}

impl IssueCode {
    /// The stable code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::TooLarge => "too_large",
            Self::BadUtf8 => "bad_utf8",
            Self::BomNotAllowed => "bom_not_allowed",
            Self::Syntax => "syntax",
            Self::DuplicateKey => "duplicate_key",
            Self::BadUnicode => "bad_unicode",
            Self::TooDeep => "too_deep",
            Self::NumberRange => "number_range",
            Self::FloatNotAllowed => "float_not_allowed",
            Self::TrailingData => "trailing_data",
            Self::ControlCharacter => "control_character",
            Self::WrongFormat => "wrong_format",
            Self::UnsupportedVersion => "unsupported_version",
            Self::UnknownField => "unknown_field",
            Self::MissingField => "missing_field",
            Self::WrongType => "wrong_type",
            Self::OutOfRange => "out_of_range",
            Self::BadValue => "bad_value",
            Self::UndeclaredAlias => "undeclared_alias",
            Self::UnusedAlias => "unused_alias",
            Self::DuplicateId => "duplicate_id",
            Self::ForwardReference => "forward_reference",
            Self::ItemOutsideLoop => "item_outside_loop",
            Self::BadPath => "bad_path",
            Self::BadPlaceholder => "bad_placeholder",
            Self::SecretInTemplate => "secret_in_template",
            Self::LiteralSecret => "literal_secret",
            Self::ForbiddenHeader => "forbidden_header",
            Self::AuthHeaderConflict => "auth_header_conflict",
            Self::MissingBusinessKey => "missing_business_key",
            Self::DeferredFeature => "deferred_feature",
            Self::UrlNotAllowed => "url_not_allowed",
            Self::DeferredTrigger => "deferred_trigger",
            Self::UnknownAction => "unknown_action",
            Self::UnknownConditionKey => "unknown_condition_key",
            Self::ConditionTooDeep => "condition_too_deep",
            Self::ConditionTooLarge => "condition_too_large",
            Self::EmptyCondition => "empty_condition",
            Self::IdempotentUnsupported => "idempotent_unsupported",
            Self::NoPrintCap => "no_print_cap",
            Self::DestinationNotInHostConfig => "destination_not_in_host_config",
            Self::PrinterNotInHostConfig => "printer_not_in_host_config",
            Self::TemplateNotInHostConfig => "template_not_in_host_config",
            Self::FieldNotExportable => "field_not_exportable",
            Self::RawElementInAutomation => "raw_element_in_automation",
            Self::UntraceableField => "untraceable_field",
            Self::UnknownTemplateVariable => "unknown_template_variable",
            Self::VariableKindMismatch => "variable_kind_mismatch",
            Self::TemplateVariableNotFed => "template_variable_not_fed",
            Self::PrinterMediaMismatch => "printer_media_mismatch",
        }
    }

    /// Whether the code is a warning by default.
    #[must_use]
    pub const fn severity(self) -> Severity {
        match self {
            Self::UnusedAlias | Self::NoPrintCap => Severity::Warning,
            _ => Severity::Error,
        }
    }

    /// The fixed sentence for the code. It never contains file content.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Empty => "the file is empty",
            Self::TooLarge => "the file is larger than the limit",
            Self::BadUtf8 => "the file is not valid UTF-8",
            Self::BomNotAllowed => "a byte order mark is not allowed",
            Self::Syntax => "the file is not valid JSON",
            Self::DuplicateKey => "an object repeats a key",
            Self::BadUnicode => "a string has a malformed surrogate escape",
            Self::TooDeep => "the nesting is deeper than the limit",
            Self::NumberRange => "an integer is outside the safe range",
            Self::FloatNotAllowed => "numbers with a fraction or exponent are not allowed",
            Self::TrailingData => "there is data after the document",
            Self::ControlCharacter => "a string holds a control or direction-control character",
            Self::WrongFormat => "the file is not a version 1 flow file",
            Self::UnsupportedVersion => "the format version is not supported by this reader",
            Self::UnknownField => "this field is not part of the format",
            Self::MissingField => "a required field is missing",
            Self::WrongType => "the value has the wrong type",
            Self::OutOfRange => "the value is outside its allowed range",
            Self::BadValue => "the value does not follow its grammar",
            Self::UndeclaredAlias => "the alias is not declared in requires",
            Self::UnusedAlias => "the alias is declared but never used",
            Self::DuplicateId => "the id or name is used twice",
            Self::ForwardReference => "the path names a step that does not run earlier",
            Self::ItemOutsideLoop => "item and index are valid only in run_batch mapping",
            Self::BadPath => "the path does not follow the path grammar",
            Self::BadPlaceholder => "the placeholder is not valid",
            Self::SecretInTemplate => "a secret form is not allowed in a flow file",
            Self::LiteralSecret => "a credential must not be written into a flow file",
            Self::ForbiddenHeader => "this header cannot be set by a flow file",
            Self::AuthHeaderConflict => "the header collides with the connection's auth header",
            Self::MissingBusinessKey => {
                "a printing webhook or poll flow needs trigger.business_key"
            }
            Self::DeferredFeature => "this feature is not part of version 1",
            Self::UrlNotAllowed => "the request path must be a plain path",
            Self::DeferredTrigger => "this trigger kind is not available in version 1",
            Self::UnknownAction => "the step kind does not exist",
            Self::UnknownConditionKey => "the condition key or operator does not exist",
            Self::ConditionTooDeep => "the condition is nested too deep",
            Self::ConditionTooLarge => "the condition has too many nodes",
            Self::EmptyCondition => "the condition has nothing in it",
            Self::IdempotentUnsupported => "this step cannot be marked idempotent",
            Self::NoPrintCap => "a printing flow should set max_prints_per_run",
            Self::DestinationNotInHostConfig => {
                "the connection alias is not defined in the host configuration"
            }
            Self::PrinterNotInHostConfig => {
                "the printer alias is not defined in the host configuration"
            }
            Self::TemplateNotInHostConfig => {
                "the template alias is not defined in the host configuration"
            }
            Self::FieldNotExportable => "the step sends a field that is not exportable",
            Self::RawElementInAutomation => {
                "the template has a raw printer-command element, which automation refuses"
            }
            Self::UntraceableField => "a value sent out cannot be traced to its source",
            Self::UnknownTemplateVariable => "the template does not declare this variable",
            Self::VariableKindMismatch => "the value does not fit the kind of the variable",
            Self::TemplateVariableNotFed => {
                "the step does not give a variable the template needs a value for"
            }
            Self::PrinterMediaMismatch => "the printer cannot print the media of this template",
        }
    }
}

impl fmt::Display for IssueCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How serious an issue is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Severity {
    /// The file cannot be used.
    Error,
    /// The file is usable; the author should look.
    Warning,
}

/// One finding about a flow file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FlowIssue {
    /// Stable code.
    pub code: IssueCode,
    /// JSON Pointer (RFC 6901) to the place in the document. Unusual or secret-looking
    /// key names are replaced by `(redacted)`; long ones are never copied.
    pub pointer: String,
    /// A fixed sentence for the code; never a value from the file.
    pub message: String,
    /// Error or warning.
    pub severity: Severity,
}

impl FlowIssue {
    pub(crate) fn new(code: IssueCode, ptr: &Ptr) -> Self {
        Self {
            code,
            pointer: ptr.as_str().to_owned(),
            message: code.message().to_owned(),
            severity: code.severity(),
        }
    }

    /// Whether this issue makes the file unusable.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// The error of this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FlowError {
    /// Parsing or validating a definition failed.
    #[error("flow definition rejected with {} issue(s)", .0.len())]
    Definition(Vec<FlowIssue>),
    /// A feature that this version does not have.
    #[error("unsupported: {what}")]
    Unsupported {
        /// What is unsupported.
        what: &'static str,
    },
    /// The queue is full or a rate applies. The host keeps the delivery `pending` and
    /// offers it again; this is never an HTTP reply.
    #[error("busy, try again later")]
    Busy {
        /// A wait the engine suggests.
        retry_after: Option<std::time::Duration>,
    },
    /// No such flow.
    #[error("unknown flow")]
    UnknownFlow,
    /// No such revision of the flow.
    #[error("unknown revision")]
    UnknownRevision,
    /// No such run.
    #[error("unknown run")]
    UnknownRun,
    /// A manual live run of a disabled flow.
    #[error("flow is disabled")]
    Disabled,
    /// A store failed. Transient when the inner error is (see
    /// [`StoreError::is_transient`](crate::StoreError::is_transient)).
    #[error("store failure: {0}")]
    Store(#[from] crate::ports::StoreError),
    /// Cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The engine is draining and takes no new work.
    #[error("draining")]
    Draining,
    /// Only a person at this machine (or the local control API) may do this, never the
    /// engine or a flow.
    #[error("only a local actor may do this")]
    Forbidden,
    /// The run is not waiting for a confirmation.
    #[error("the run is not waiting for confirmation")]
    NotAwaitingConfirmation,
    /// The global pause is on: confirming now would print through a switch a person
    /// closed.
    #[error("printing is paused")]
    Paused,
    /// The run's connection is quarantined: release the connection first (an audited,
    /// separate step), then confirm.
    #[error("the connection is quarantined")]
    Quarantined,
    /// The run is not `Interrupted`: a person's decision (retry or skip) has nothing to
    /// decide.
    #[error("the run is not waiting for a decision")]
    NotInterrupted,
    /// The run is `Interrupted` but cannot go on: its stored context is missing or damaged,
    /// its flow changed, or a stored output was scrubbed. It can only be abandoned.
    #[error("the run cannot be continued; abandon it")]
    NotResumable,
}

impl FlowError {
    /// Whether the caller should try again later. A transient error must never be
    /// turned into a final failure.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        match self {
            Self::Busy { .. } => true,
            Self::Store(e) => e.is_transient(),
            _ => false,
        }
    }
}

impl From<FlowError> for reyin_model::Error {
    fn from(e: FlowError) -> Self {
        let code = match &e {
            FlowError::Definition(_) => reyin_model::ErrorCode::EFlowInvalid,
            FlowError::Unsupported { .. } => reyin_model::ErrorCode::EUnsupportedOption,
            FlowError::Busy { .. } | FlowError::Draining => reyin_model::ErrorCode::EFlowLimit,
            FlowError::UnknownFlow | FlowError::UnknownRevision | FlowError::UnknownRun => {
                reyin_model::ErrorCode::EApiParams
            }
            FlowError::Disabled
            | FlowError::Forbidden
            | FlowError::NotAwaitingConfirmation
            | FlowError::Paused
            | FlowError::Quarantined
            | FlowError::NotInterrupted
            | FlowError::NotResumable => reyin_model::ErrorCode::EApiNotAllowed,
            FlowError::Store(_) => reyin_model::ErrorCode::EJournal,
            FlowError::Cancelled => reyin_model::ErrorCode::EInternal,
        };
        reyin_model::Error::new(code, e.to_string())
    }
}

/// Collects issues up to [`crate::limits::MAX_ISSUES`].
#[derive(Default)]
pub(crate) struct Sink {
    pub issues: Vec<FlowIssue>,
    errors: usize,
}

impl Sink {
    pub fn add(&mut self, code: IssueCode, ptr: &Ptr) {
        if code.severity() == Severity::Error {
            self.errors += 1;
        }
        if self.issues.len() < crate::limits::MAX_ISSUES {
            self.issues.push(FlowIssue::new(code, ptr));
        }
    }

    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }
}
