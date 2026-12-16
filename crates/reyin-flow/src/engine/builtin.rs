//! The built-in executors: `set_variable` and the two print kinds over [`PrintPort`].
//!
//! Every print goes through the port the host supplies. The executors set the request
//! flags explicitly: values are untrusted (so a driver that is not safe for unattended
//! data is refused by core) and the batch starts pending. This slice never starts a batch
//! by itself; releasing a pending batch is the host's decision (see the crate docs).

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::ids::Alias;
use crate::limits;
use crate::ports::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, BatchKey, BatchRef,
    BatchState, BoxFuture, ParamIssue, PrintError, PrintPort, PrintReceipt, PrintRequest,
    StepContext,
};

/// The fixed message of the refusal of an unsafe driver; the engine maps exactly this
/// error to `FailureCode::UnsafeDriver`.
pub const UNSAFE_DRIVER_MESSAGE: &str = "the printer driver is not safe for unattended data";

/// The fixed message of the refusal of a raw printer-command element; the engine maps
/// exactly this error to `FailureCode::RawElementRefused`.
pub const RAW_ELEMENT_MESSAGE: &str = "a raw printer-command element is not allowed in automation";

/// The fixed message of a print step on a host without a batch service; the engine maps
/// exactly this error to `FailureCode::PrintDisabled`.
pub const PRINT_DISABLED_MESSAGE: &str =
    "batch printing is off: set [batch] enabled = true in the daemon configuration";

fn permanent(code: ActionErrorCode, m: &'static str) -> ActionError {
    ActionError::permanent(code, m)
}

/// Maps a print port error. A transient one is retryable; every print step carries a
/// batch key, so a retry cannot print twice.
fn print_error(e: PrintError) -> ActionError {
    match e {
        PrintError::Invalid => permanent(ActionErrorCode::Invalid, "the print request is invalid"),
        PrintError::TooLarge => {
            permanent(ActionErrorCode::Invalid, "the print request is too large")
        }
        PrintError::NotFound => {
            permanent(ActionErrorCode::NotFound, "the print target was not found")
        }
        PrintError::UnsafeDriver => permanent(ActionErrorCode::Policy, UNSAFE_DRIVER_MESSAGE),
        PrintError::KeyConflict => permanent(
            ActionErrorCode::Internal,
            "the batch key was used for a different request",
        ),
        PrintError::Unsupported => permanent(
            ActionErrorCode::Policy,
            "the print port does not support this",
        ),
        PrintError::RawElement => permanent(ActionErrorCode::Policy, RAW_ELEMENT_MESSAGE),
        PrintError::UnknownVariable => permanent(
            ActionErrorCode::Invalid,
            "a key of the print request is not a variable this template takes",
        ),
        PrintError::Disabled => permanent(ActionErrorCode::Printer, PRINT_DISABLED_MESSAGE),
        PrintError::Busy => {
            ActionError::transient(ActionErrorCode::Printer, "the print port is busy")
        }
        PrintError::Unavailable => ActionError::transient(
            ActionErrorCode::Printer,
            "the print port is temporarily unavailable",
        ),
    }
}

/// The batch as the run last knew it: just created, so pending or (auto start) running. A
/// batch that already existed (a repeated key) has no state known here.
fn batch_ref(r: &PrintReceipt, auto_start: bool) -> BatchRef {
    let mut b = BatchRef::new(&r.batch);
    if r.created {
        b.final_state = Some(if auto_start {
            BatchState::Running
        } else {
            BatchState::Pending
        });
    }
    b
}

fn issue(code: &'static str, pointer: &str) -> ParamIssue {
    ParamIssue::new(code, pointer)
}

/// Checks that `params` is an object with exactly the `required` and at most the
/// `optional` members.
fn shape_issues(params: &Value, required: &[&str], optional: &[&str]) -> Vec<ParamIssue> {
    let Some(m) = params.as_object() else {
        return vec![issue("bad_param", "")];
    };
    let mut out = Vec::new();
    for r in required {
        if !m.contains_key(*r) {
            out.push(issue("missing_param", &format!("/{r}")));
        }
    }
    for k in m.keys() {
        if !required.contains(&k.as_str()) && !optional.contains(&k.as_str()) {
            out.push(issue("unknown_param", &format!("/{k}")));
        }
    }
    out
}

fn alias_of(m: &Map<String, Value>, key: &str) -> Result<Alias, ActionError> {
    m.get(key)
        .and_then(Value::as_str)
        .and_then(Alias::parse)
        .ok_or_else(|| permanent(ActionErrorCode::Invalid, "an alias parameter is invalid"))
}

fn object(params: &Value) -> Result<&Map<String, Value>, ActionError> {
    params
        .as_object()
        .ok_or_else(|| permanent(ActionErrorCode::Invalid, "the parameters are not an object"))
}

// ---------------------------------------------------------------------------------------

/// `set_variable`: `{ name, value }`, output `{ "value": value }`. The engine stores the
/// variable after the step succeeds (the executor has no access to the run's variables).
#[derive(Clone, Copy, Debug, Default)]
pub struct SetVariableAction;

impl ActionExecutor for SetVariableAction {
    fn kind(&self) -> &'static str {
        "set_variable"
    }

    fn validate(&self, params: &Value) -> Vec<ParamIssue> {
        shape_issues(params, &["name", "value"], &[])
    }

    fn execute<'a>(
        &'a self,
        _cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let m = object(&params)?;
            let ok = m
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| crate::ids::is_ident(n, limits::MAX_VAR_NAME));
            if !ok {
                return Err(permanent(
                    ActionErrorCode::Invalid,
                    "the variable name is invalid",
                ));
            }
            let v = m.get("value").cloned().unwrap_or(Value::Null);
            Ok(ActionOutput::new(json!({ "value": v })))
        })
    }

    fn dry_run<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        self.execute(cx, params)
    }

    fn defaults(&self) -> ActionDefaults {
        ActionDefaults {
            max_attempts: 1,
            timeout_ms: 1_000,
            idempotent: true,
        }
    }
}

// ---------------------------------------------------------------------------------------

/// `print_label`: `{ template, printer, data, copies }` over a [`PrintPort`].
pub struct PrintLabelAction {
    port: Arc<dyn PrintPort>,
}

impl std::fmt::Debug for PrintLabelAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrintLabelAction")
    }
}

impl PrintLabelAction {
    /// An executor that prints through `port`.
    #[must_use]
    pub fn new(port: Arc<dyn PrintPort>) -> Self {
        Self { port }
    }

    fn request(params: &Value, pending: bool) -> Result<PrintRequest, ActionError> {
        let m = object(params)?;
        let data = match m.get("data") {
            Some(Value::Object(d)) => d.clone(),
            _ => {
                return Err(permanent(
                    ActionErrorCode::Invalid,
                    "data must be an object",
                ));
            }
        };
        let copies = match m.get("copies") {
            None => 1,
            Some(v) => v
                .as_u64()
                .and_then(|c| u32::try_from(c).ok())
                .ok_or_else(|| permanent(ActionErrorCode::Invalid, "copies is invalid"))?,
        };
        let req = PrintRequest::new(
            alias_of(m, "template")?,
            alias_of(m, "printer")?,
            vec![data],
            copies,
        )
        .map_err(print_error)?;
        Ok(req.untrusted(true).pending(pending))
    }
}

impl ActionExecutor for PrintLabelAction {
    fn kind(&self) -> &'static str {
        "print_label"
    }

    fn validate(&self, params: &Value) -> Vec<ParamIssue> {
        shape_issues(params, &["template", "printer", "data"], &["copies"])
    }

    fn plan_prints<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<u32>, ActionError>> {
        Box::pin(async move {
            let plan = self
                .port
                .plan(Self::request(params, true)?)
                .await
                .map_err(print_error)?;
            Ok(plan.physical_labels)
        })
    }

    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let req = Self::request(&params, !cx.auto_start)?;
            let receipt = self
                .port
                .start(req, &cx.batch_key)
                .await
                .map_err(print_error)?;
            let mut out =
                ActionOutput::new(json!({ "batch": receipt.batch, "labels": receipt.labels }));
            out.prints = receipt.labels;
            out.batches.push(batch_ref(&receipt, cx.auto_start));
            Ok(out)
        })
    }

    fn dry_run<'a>(
        &'a self,
        _cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let plan = self
                .port
                .plan(Self::request(&params, true)?)
                .await
                .map_err(print_error)?;
            Ok(ActionOutput::new(
                json!({ "batch": null, "labels": plan.labels }),
            ))
        })
    }

    fn defaults(&self) -> ActionDefaults {
        ActionDefaults {
            max_attempts: 3,
            timeout_ms: 30_000,
            idempotent: true,
        }
    }
}

// ---------------------------------------------------------------------------------------

/// `run_batch`: `{ template, printer, rows, mapping, chunk }` over a [`PrintPort`].
///
/// In a flow file `rows` is a path and `mapping` holds deferred placeholders; the engine
/// resolves both (it alone holds the run's data) and calls `execute` with `rows` replaced
/// by the array of mapped row objects. `validate` checks the file shape.
pub struct RunBatchAction {
    port: Arc<dyn PrintPort>,
}

impl std::fmt::Debug for RunBatchAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunBatchAction")
    }
}

impl RunBatchAction {
    /// An executor that prints through `port`.
    #[must_use]
    pub fn new(port: Arc<dyn PrintPort>) -> Self {
        Self { port }
    }

    fn request(params: &Value, pending: bool) -> Result<PrintRequest, ActionError> {
        let m = object(params)?;
        let rows = match m.get("rows") {
            Some(Value::Array(a)) if a.len() <= limits::MAX_PRINT_ROWS => a
                .iter()
                .map(|r| r.as_object().cloned())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| permanent(ActionErrorCode::Invalid, "a row is not an object"))?,
            _ => return Err(permanent(ActionErrorCode::Invalid, "rows are invalid")),
        };
        let req = PrintRequest::new(alias_of(m, "template")?, alias_of(m, "printer")?, rows, 1)
            .map_err(print_error)?;
        Ok(req.untrusted(true).pending(pending))
    }
}

impl ActionExecutor for RunBatchAction {
    fn kind(&self) -> &'static str {
        "run_batch"
    }

    fn validate(&self, params: &Value) -> Vec<ParamIssue> {
        shape_issues(
            params,
            &["template", "printer", "rows", "mapping"],
            &["chunk"],
        )
    }

    fn plan_prints<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<u32>, ActionError>> {
        Box::pin(async move {
            let plan = self
                .port
                .plan(Self::request(params, true)?)
                .await
                .map_err(print_error)?;
            Ok(plan.physical_labels)
        })
    }

    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let req = Self::request(&params, !cx.auto_start)?;
            let rows = req.rows.len();
            let key: &BatchKey = &cx.batch_key;
            let receipt = self.port.start(req, key).await.map_err(print_error)?;
            let mut out = ActionOutput::new(
                json!({ "batch": receipt.batch, "rows": rows, "labels": receipt.labels }),
            );
            out.prints = receipt.labels;
            out.batches.push(batch_ref(&receipt, cx.auto_start));
            Ok(out)
        })
    }

    fn dry_run<'a>(
        &'a self,
        _cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let req = Self::request(&params, true)?;
            let rows = req.rows.len();
            let plan = self.port.plan(req).await.map_err(print_error)?;
            Ok(ActionOutput::new(
                json!({ "batch": null, "rows": rows, "labels": plan.labels }),
            ))
        })
    }

    fn defaults(&self) -> ActionDefaults {
        ActionDefaults {
            max_attempts: 3,
            timeout_ms: 120_000,
            idempotent: true,
        }
    }
}
