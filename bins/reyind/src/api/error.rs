//! The error model of the control API (spec section 5).
//!
//! Every error is built from constants: the message, the problem `detail` and the
//! issues carry no path, secret, row value or request text, so nothing a caller (or a
//! hostile file) put into a request can come back in an error. Codes outside the
//! assigned set of the reserved JSON-RPC range are never emitted: [`ApiError::assigned`]
//! turns them into the standard internal error.

use serde_json::{Value, json};

/// Most `issues` in one error (CA-04).
pub const MAX_ISSUES: usize = 20;

/// Standard JSON-RPC codes this API reuses.
pub mod code {
    /// Authentication required or failed (constant shape).
    pub const UNAUTHORIZED: i32 = -32001;
    /// Not a valid request object.
    pub const INVALID_REQUEST: i32 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// Invalid params.
    pub const INVALID_PARAMS: i32 = -32602;
    /// Internal error.
    pub const INTERNAL: i32 = -32603;
    /// Unparseable JSON.
    pub const PARSE: i32 = -32700;
    /// Unknown id, expired cursor.
    pub const NOT_FOUND: i32 = -32010;
    /// State conflict or idempotency mismatch.
    pub const CONFLICT: i32 = -32011;
    /// Size, count or quota exceeded.
    pub const LIMIT_EXCEEDED: i32 = -32012;
    /// Automation not enabled.
    pub const AUTOMATION_DISABLED: i32 = -32013;
    /// Path or input not allowed.
    pub const INPUT_REJECTED: i32 = -32014;
    /// Handler deadline passed.
    pub const TIMEOUT: i32 = -32015;
    /// The same idempotency key is still being processed.
    pub const IN_PROGRESS: i32 = -32016;
    /// Store busy or unavailable.
    pub const UNAVAILABLE: i32 = -32017;
}

/// One row of the assigned-code table.
struct Assigned {
    code: i32,
    slug: &'static str,
    title: &'static str,
    status: u16,
    retryable: bool,
    reyin_code: Option<&'static str>,
}

const fn row(
    code: i32,
    slug: &'static str,
    title: &'static str,
    status: u16,
    retryable: bool,
    reyin_code: Option<&'static str>,
) -> Assigned {
    Assigned {
        code,
        slug,
        title,
        status,
        retryable,
        reyin_code,
    }
}

/// The codes the specification assigns inside the reserved range, plus the standard
/// JSON-RPC ones. Everything else in `-32099..=-32000` is reserved and never emitted.
const ASSIGNED: &[Assigned] = &[
    row(
        code::UNAUTHORIZED,
        "unauthorized",
        "Unauthorized",
        401,
        false,
        None,
    ),
    row(
        code::INVALID_REQUEST,
        "invalid-request",
        "Invalid request",
        400,
        false,
        None,
    ),
    row(
        code::METHOD_NOT_FOUND,
        "method-not-found",
        "Method not found",
        404,
        false,
        None,
    ),
    row(
        code::INVALID_PARAMS,
        "invalid-params",
        "Invalid params",
        400,
        false,
        Some("E_API_PARAMS"),
    ),
    row(
        code::INTERNAL,
        "internal",
        "Internal error",
        500,
        false,
        None,
    ),
    row(code::PARSE, "parse-error", "Parse error", 400, false, None),
    row(code::NOT_FOUND, "not-found", "Not found", 404, false, None),
    row(
        code::CONFLICT,
        "conflict",
        "Conflict",
        409,
        false,
        Some("E_BATCH_STATE"),
    ),
    row(
        code::LIMIT_EXCEEDED,
        "limit-exceeded",
        "Limit exceeded",
        429,
        true,
        None,
    ),
    row(
        code::AUTOMATION_DISABLED,
        "automation-disabled",
        "Automation disabled",
        503,
        false,
        None,
    ),
    row(
        code::INPUT_REJECTED,
        "input-rejected",
        "Input rejected",
        400,
        false,
        Some("E_API_NOT_ALLOWED"),
    ),
    row(code::TIMEOUT, "timeout", "Timeout", 504, true, None),
    row(
        code::IN_PROGRESS,
        "in-progress",
        "In progress",
        409,
        true,
        None,
    ),
    row(
        code::UNAVAILABLE,
        "unavailable",
        "Unavailable",
        503,
        true,
        None,
    ),
    row(
        -32030,
        "batch-data-error",
        "Batch data error",
        422,
        false,
        None,
    ),
    row(
        -32031,
        "batch-template-error",
        "Batch template error",
        422,
        false,
        None,
    ),
    row(
        -32032,
        "batch-not-resumable",
        "Batch not resumable",
        409,
        false,
        None,
    ),
    row(
        -32033,
        "plan-expired",
        "Plan expired",
        410,
        false,
        Some("E_BATCH_PLAN_EXPIRED"),
    ),
    row(
        -32034,
        "batch-core-error",
        "Batch core error",
        502,
        false,
        None,
    ),
    row(
        -32050,
        "flow-invalid",
        "Flow invalid",
        422,
        false,
        Some("E_FLOW_INVALID"),
    ),
    row(
        -32051,
        "flow-run-rejected",
        "Flow run rejected",
        429,
        true,
        None,
    ),
    row(-32052, "flow-disabled", "Flow disabled", 409, false, None),
    row(
        -32053,
        "run-not-awaiting-confirmation",
        "Run not awaiting confirmation",
        409,
        false,
        None,
    ),
    row(
        -32054,
        "flow-binding-missing",
        "Flow binding missing",
        422,
        false,
        None,
    ),
    row(
        -32070,
        "hooks-unavailable",
        "Hooks unavailable",
        503,
        true,
        None,
    ),
    row(-32071, "secret-missing", "Secret missing", 424, false, None),
];

/// True for a code the dispatcher may put on the wire.
#[must_use]
pub fn is_assigned(code: i32) -> bool {
    ASSIGNED.iter().any(|a| a.code == code)
}

/// One problem found in the params (CA-04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Parameter name, sanitised (never raw caller text).
    pub path: String,
    /// Stable machine code, for example `unknown_member`.
    pub code: &'static str,
    /// Constant human text.
    pub message: &'static str,
}

/// The state conflicts that carry a problem `type` slug of their own (kept small so
/// [`ApiError`] stays small).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// A run that is not `interrupted`.
    RunNotInterrupted,
    /// An interrupted run that cannot be continued.
    RunNotResumable,
    /// Printing is paused.
    Paused,
    /// The run's connection is quarantined.
    Quarantined,
}

impl ConflictKind {
    const fn slug(self) -> &'static str {
        match self {
            Self::RunNotInterrupted => "run-not-interrupted",
            Self::RunNotResumable => "run-not-resumable",
            Self::Paused => "paused",
            Self::Quarantined => "quarantined",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variant {
    Plain,
    Mismatch,
    OutcomeUnknown,
    /// A `-32011` state conflict with its own `type` slug.
    Conflict(ConflictKind),
}

/// A failed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    code: i32,
    detail: &'static str,
    retry_after_ms: Option<u64>,
    issues: Vec<Issue>,
    variant: Variant,
    retryable: Option<bool>,
    reyin_code: Option<&'static str>,
    /// Identifier for the audit row (never free text).
    pub target: Option<String>,
}

impl ApiError {
    /// An error with an assigned code and a constant detail. A code that is not
    /// assigned (reserved range, unknown) becomes the standard internal error.
    #[must_use]
    pub fn assigned(code: i32, detail: &'static str) -> Self {
        let code = if is_assigned(code) {
            code
        } else {
            code::INTERNAL
        };
        Self {
            code,
            detail,
            retry_after_ms: None,
            issues: Vec::new(),
            variant: Variant::Plain,
            retryable: None,
            reyin_code: None,
            target: None,
        }
    }

    /// Name the registry code (`E_...`) of the error, for example the wrapped core code of
    /// `-32034`. Only constant strings from the registry are accepted.
    #[must_use]
    pub fn with_reyin_code(mut self, code: &'static str) -> Self {
        self.reyin_code = Some(code);
        self
    }

    /// The batch layer's idempotency key names a batch with a different plan (`-32011`,
    /// `E_BATCH_IDEMPOTENCY_CONFLICT`). Nothing was started.
    #[must_use]
    pub fn batch_idempotency_conflict() -> Self {
        let mut e = Self::assigned(
            code::CONFLICT,
            "the idempotency key names a batch made from a different plan",
        );
        e.variant = Variant::Mismatch;
        e
    }

    /// Attach the target identifier recorded in the audit row.
    #[must_use]
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    /// Attach findings (at most [`MAX_ISSUES`] are kept), for an error that carries a
    /// list such as `-32050` or `-32054`. Every member is a constant or a sanitised name.
    #[must_use]
    pub fn with_issues(mut self, mut issues: Vec<Issue>) -> Self {
        issues.truncate(MAX_ISSUES);
        self.issues = issues;
        self
    }

    /// Attach a retry hint.
    #[must_use]
    pub fn with_retry_after_ms(mut self, ms: u64) -> Self {
        self.retry_after_ms = Some(ms);
        self
    }

    /// Params failed validation (`-32602`), at most [`MAX_ISSUES`] issues kept.
    #[must_use]
    pub fn params(mut issues: Vec<Issue>) -> Self {
        issues.truncate(MAX_ISSUES);
        let mut e = Self::assigned(code::INVALID_PARAMS, "the parameters are not valid");
        e.issues = issues;
        e
    }

    /// One params issue.
    #[must_use]
    pub fn param(path: &str, code: &'static str, message: &'static str) -> Self {
        Self::params(vec![Issue {
            path: sanitize_name(path),
            code,
            message,
        }])
    }

    /// Unknown method.
    #[must_use]
    pub fn method_not_found() -> Self {
        Self::assigned(code::METHOD_NOT_FOUND, "no such method")
    }

    /// Automation is switched off.
    #[must_use]
    pub fn automation_disabled() -> Self {
        Self::assigned(code::AUTOMATION_DISABLED, "automation is not enabled")
    }

    /// The input is not allowed. One shape for every cause (outside the allowed
    /// directories, symlink, not a regular file, unreadable, no directory configured),
    /// so the answer is not an oracle for what exists on disk.
    #[must_use]
    pub fn input_rejected() -> Self {
        Self::assigned(
            code::INPUT_REJECTED,
            "path inputs are not allowed (no input directory configured or path outside it)",
        )
    }

    /// A size or count limit was exceeded.
    #[must_use]
    pub fn limit(detail: &'static str) -> Self {
        Self::assigned(code::LIMIT_EXCEEDED, detail)
    }

    /// The handler deadline passed.
    #[must_use]
    pub fn timeout() -> Self {
        Self::assigned(code::TIMEOUT, "the handler deadline passed")
    }

    /// The store is busy or failed.
    #[must_use]
    pub fn unavailable() -> Self {
        Self::assigned(code::UNAVAILABLE, "the automation store is unavailable")
    }

    /// Unknown id.
    #[must_use]
    pub fn not_found() -> Self {
        Self::assigned(code::NOT_FOUND, "no such object")
    }

    /// Internal failure (a panicking handler, an unassigned code).
    #[must_use]
    pub fn internal() -> Self {
        Self::assigned(code::INTERNAL, "internal error")
    }

    fn mismatch() -> Self {
        let mut e = Self::assigned(
            code::CONFLICT,
            "the idempotency key was used with other parameters",
        );
        e.variant = Variant::Mismatch;
        e
    }

    /// Never retry this error, whatever the code's default says.
    #[must_use]
    pub fn not_retryable(mut self) -> Self {
        self.retryable = Some(false);
        self
    }

    /// The audit log could not be written, so the mutation was not run. Not retryable:
    /// a store that cannot audit is refused, not hammered (fail closed).
    #[must_use]
    pub fn audit_failed() -> Self {
        Self::assigned(
            code::UNAVAILABLE,
            "the audit log could not be written; the call was not run",
        )
        .not_retryable()
    }

    /// The effect of a mutation may have happened but its outcome could not be
    /// recorded, or its handler panicked. Never retryable.
    #[must_use]
    pub fn ambiguous() -> Self {
        Self::assigned(
            code::INTERNAL,
            "the outcome of the call is unknown; check before repeating it",
        )
        .not_retryable()
    }

    /// A state conflict (`-32011`) with its own problem `type` slug, so a client can tell
    /// "decide later" from "abandon it" without reading the message.
    #[must_use]
    pub fn conflict_with(kind: ConflictKind, detail: &'static str) -> Self {
        let mut e = Self::assigned(code::CONFLICT, detail);
        e.variant = Variant::Conflict(kind);
        e
    }

    /// A replay of a key whose outcome is unknown (`-32011`, slug `outcome-unknown`).
    pub(crate) fn outcome_unknown() -> Self {
        let mut e = Self::assigned(
            code::CONFLICT,
            "an earlier call with this key has an unknown outcome; use a new key after checking",
        );
        e.variant = Variant::OutcomeUnknown;
        e.not_retryable()
    }

    pub(crate) fn idempotency_mismatch() -> Self {
        Self::mismatch()
    }

    pub(crate) fn idempotency_in_progress() -> Self {
        Self::assigned(
            code::IN_PROGRESS,
            "the same idempotency key is still being processed",
        )
        .with_retry_after_ms(500)
    }

    /// The JSON-RPC error code.
    #[must_use]
    pub fn code(&self) -> i32 {
        self.code
    }

    /// The issues.
    #[must_use]
    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// The full JSON-RPC response for this error (the `error.data` shape of CA-03).
    #[must_use]
    pub fn response(&self, id: &Value) -> Value {
        let Some(a) = ASSIGNED.iter().find(|a| a.code == self.code) else {
            // Unreachable by construction (`assigned` only stores assigned codes).
            return Self::internal().response(id);
        };
        let (slug, title, status, reyin_code) = match self.variant {
            Variant::Mismatch => (
                "idempotency-mismatch",
                "Idempotency mismatch",
                422,
                Some("E_BATCH_IDEMPOTENCY_CONFLICT"),
            ),
            Variant::OutcomeUnknown => (
                "outcome-unknown",
                "Outcome unknown",
                409,
                Some("E_BATCH_STATE"),
            ),
            Variant::Conflict(kind) => (
                kind.slug(),
                a.title,
                a.status,
                self.reyin_code.or(a.reyin_code),
            ),
            Variant::Plain => (a.slug, a.title, a.status, self.reyin_code.or(a.reyin_code)),
        };
        let issues: Vec<Value> = self
            .issues
            .iter()
            .map(|i| json!({"path": i.path, "code": i.code, "message": i.message}))
            .collect();
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": self.code,
                "message": title.to_ascii_lowercase(),
                "data": {
                    "type": format!("urn:reyin:problem:{slug}"),
                    "title": title,
                    "status": status,
                    "detail": self.detail,
                    "retryable": self.retryable.unwrap_or(a.retryable),
                    "reyin_code": reyin_code,
                    "retry_after_ms": self.retry_after_ms,
                    "issues": issues,
                }
            }
        })
    }

    /// The short result tag recorded in the audit row.
    #[must_use]
    pub fn audit_result(&self) -> String {
        format!("error:{}", self.code)
    }
}

/// Reduce caller-supplied text to a short safe name for an issue path: the text itself
/// when it is 1 to 32 characters of `[A-Za-z0-9_.-]`, otherwise a placeholder.
#[must_use]
pub fn sanitize_name(raw: &str) -> String {
    let safe = !raw.is_empty()
        && raw.len() <= 32
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if safe { raw.to_owned() } else { "?".to_owned() }
}
