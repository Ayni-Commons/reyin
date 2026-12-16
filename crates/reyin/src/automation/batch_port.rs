//! [`BatchPrintPort`]: the flow engine's [`PrintPort`] over the batch layer.
//!
//! A flow never prints by itself. A `print_label` or `run_batch` step asks this port for a
//! batch, and the port creates it in the batch journal through a [`BatchHost`] (the daemon's
//! batch service, or any host that owns the runners). The rules, each with a test:
//!
//! * **Submit once.** The batch carries the step key (`flow:<run_id>:<step_id>`) as its
//!   idempotency key. A repeated key with the same plan returns the existing batch
//!   (`created: false`) and prints nothing; a repeated key with another plan is
//!   [`PrintError::KeyConflict`]. The port keeps no state of its own, so a restart cannot
//!   lose or repeat a start.
//! * **Fail closed.** Every plan is made *unattended*: the port never holds a proof that a
//!   person started the batch, so values are untrusted whatever the request says, raw
//!   printer-command elements and drivers that have not passed the hostile-value tests are
//!   refused, and so is any plan with an invalid row, a secret or a physical label count
//!   the driver cannot prove. Nothing is partly printed: one bad row refuses the request.
//! * **No blind resend.** The port never retries. A failure that may be transient
//!   ([`PrintError::Busy`], [`PrintError::Unavailable`]) goes back to the engine, which asks
//!   again with the same key; the journal then returns the batch made the first time.
//! * **Caps stay with the engine.** The port reports the encoded label count
//!   ([`PrintPlan::physical_labels`]) for the caps and starts a batch pending unless the
//!   engine says otherwise; [`PrintPort::release`] is how a confirmed run begins printing.
//! * **Status is not a reprint signal.** [`PrintPort::status`] shows rows whose outcome is
//!   unknown (`interrupted`) as failed, never as printed. A caller must not turn that failed
//!   count into an automatic reprint: an `on_error` retry under a new step id would print a
//!   possibly printed row again. Retries must reuse the step key, or surface the batch as
//!   needing attention (a condition of the host wiring in the automation module).
//! * **A pause is not visible in the status.** A paused, canceling or restart-paused batch
//!   reads as running, and so does any batch state added later. It may wait for a person
//!   for ever. A condition of the automation module, met in two ways: the flow engine never reads
//!   [`PrintPort::status`] (a run ends when the print step is accepted, so nothing waits; the
//!   test `no_engine_path_reads_the_print_status` keeps it so), and `flow.run_status` shows
//!   the batch's own state (`paused`, `canceling`) to the owner. A future caller that waits on
//!   `status` must add a deadline first.
//! * **No values in text.** Errors are fixed sentences and no type here prints a row, a
//!   key's value or a template. `Debug` shows counts and nothing else.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, CorePlanHost, PlanOrigin, RowCounts,
    SLUG_DRIVER_NOT_AUTOMATION_SAFE, SLUG_LABEL_COUNT_UNPROVEN,
    SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH, StartMode, TemplateRef, plan_batch,
};
use reyin_data::{
    Budget, CellKind, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_flow::{
    Alias, BatchKey, BatchState, BoxFuture, PrintError, PrintPlan, PrintPort, PrintReceipt,
    PrintRequest, PrintStatus,
};
use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;
use reyin_model::label::{LabelDocument, VariableKind};
use serde_json::Value;

use crate::Manager;

/// What the port needs from the host that owns the batch runners.
///
/// The host resolves the aliases of a flow (it alone knows which template and printer an
/// alias stands for) and owns the runners; the port owns the planning and the mapping of
/// answers. The daemon implements this over its batch service.
pub trait BatchHost: Send + Sync {
    /// The print engine, for planning.
    fn manager(&self) -> &Manager;

    /// The batch layer's settings (caps, window).
    fn config(&self) -> &BatchConfig;

    /// The printer a flow alias stands for, or `None` when the host has no such binding.
    fn printer(&self, alias: &Alias) -> Option<PrinterId>;

    /// The template a flow alias stands for, or `None` when the host has no such template.
    fn template<'a>(&'a self, alias: &'a Alias) -> BoxFuture<'a, Option<LabelDocument>>;

    /// Creates the batch for `plan` in the journal under `key`, once. A second call with the
    /// same key and an equal plan returns the existing batch with `created: false` and
    /// starts no second runner; with another plan (the plan fingerprint differs, not just
    /// the key) it is [`BatchError::IdempotencyConflict`]. The key is the plan's
    /// idempotency key.
    ///
    /// Implementers MUST use the journal's single create-or-find call
    /// (`CoreStore::start_batch`) and MUST NOT look the key up first and then create: the
    /// gap between the two is a double print.
    fn start_plan<'a>(
        &'a self,
        plan: &'a mut BatchPlan,
        key: &'a str,
        mode: StartMode,
    ) -> BoxFuture<'a, Result<HostStart, BatchError>>;

    /// The state and row counts of a batch.
    fn progress<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>>;

    /// Starts a batch that was created pending.
    fn release<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>>;
}

/// What [`BatchHost::start_plan`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostStart {
    /// The batch, new or the existing one for the key.
    pub id: BatchId,
    /// False when the key already named an equal batch.
    pub created: bool,
}

impl HostStart {
    /// An answer.
    #[must_use]
    pub const fn new(id: BatchId, created: bool) -> Self {
        Self { id, created }
    }
}

/// The state and row counts of a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostProgress {
    /// The batch state.
    pub state: reyin_batch::BatchState,
    /// Rows by state.
    pub counts: RowCounts,
}

impl HostProgress {
    /// An answer.
    #[must_use]
    pub const fn new(state: reyin_batch::BatchState, counts: RowCounts) -> Self {
        Self { state, counts }
    }
}

/// The flow engine's print port over a [`BatchHost`]. Cheap to clone.
#[derive(Clone)]
pub struct BatchPrintPort {
    host: Arc<dyn BatchHost>,
}

impl BatchPrintPort {
    /// A port over `host`.
    #[must_use]
    pub fn new(host: Arc<dyn BatchHost>) -> Self {
        Self { host }
    }

    /// Plans `req`. With a key the plan carries it as its idempotency key.
    async fn build(
        &self,
        req: &PrintRequest,
        key: Option<&BatchKey>,
    ) -> Result<BatchPlan, PrintError> {
        req.check()?;
        let host = &*self.host;
        let doc = host
            .template(&req.template)
            .await
            .ok_or(PrintError::NotFound)?;
        let printer = host.printer(&req.printer).ok_or(PrintError::NotFound)?;
        let records = records_of(&doc, &req.rows)?;
        let mut spec = BatchSpec::new(TemplateRef::Document(Box::new(doc)), records, printer);
        spec.copies = req.copies;
        spec.header_confirmed = true;
        spec.title = "flow batch".to_owned();
        spec.idempotency_key = key.map(|k| k.as_str().to_owned());
        // Always unattended: there is no local-user or typed-by-a-person proof here, so the
        // batch layer treats every value as untrusted and refuses what an unattended batch
        // may not print. `req.untrusted_values` can only ask for more care, never less.
        let plan = plan_batch(
            &CorePlanHost::new(host.manager()),
            &crate::templates::Engine::new(),
            spec,
            host.config(),
            PlanOrigin::unattended(),
            &Budget::default(),
        )
        .await
        .map_err(|e| print_error(&e))?;
        let p = plan.preview();
        if let Some(b) = p.blocking.first() {
            return Err(match b.slug {
                SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH => PrintError::RawElement,
                SLUG_DRIVER_NOT_AUTOMATION_SAFE => PrintError::UnsafeDriver,
                _ => PrintError::Invalid,
            });
        }
        // All or nothing: a skipped row, a secret or a row left out would print a
        // different batch from the one the flow asked for. The `ready` count is defence in
        // depth: today a row that is not ready is also counted in `invalid`, so no test can
        // tell the two guards apart (they are equivalent); it stays in case the planner
        // ever drops a row without an issue.
        if !p.startable
            || p.invalid != 0
            || p.contains_secrets
            || usize::try_from(p.ready).ok() != Some(req.rows.len())
        {
            return Err(PrintError::Invalid);
        }
        Ok(plan)
    }
}

impl fmt::Debug for BatchPrintPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchPrintPort").finish_non_exhaustive()
    }
}

impl PrintPort for BatchPrintPort {
    fn plan<'a>(&'a self, req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>> {
        Box::pin(async move {
            let plan = self.build(&req, None).await?;
            let p = plan.preview();
            let rows = u32::try_from(req.rows.len()).map_err(|_| PrintError::TooLarge)?;
            let labels = req.labels().ok_or(PrintError::TooLarge)?;
            let out = PrintPlan::new(rows, labels);
            // An unproven or oversized count stays unknown, and the engine then refuses.
            let proven = !p
                .notices
                .iter()
                .any(|n| n.slug == SLUG_LABEL_COUNT_UNPROVEN);
            Ok(match u32::try_from(p.physical_labels) {
                Ok(n) if proven => out.with_physical_labels(n),
                _ => out,
            })
        })
    }

    fn start<'a>(
        &'a self,
        req: PrintRequest,
        key: &'a BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>> {
        Box::pin(async move {
            if !key.as_str().starts_with("flow:") {
                return Err(PrintError::Invalid);
            }
            let mut plan = self.build(&req, Some(key)).await?;
            let mode = if req.start_pending() {
                StartMode::Pending
            } else {
                StartMode::Immediate
            };
            let labels =
                u32::try_from(plan.preview().physical_labels).map_err(|_| PrintError::TooLarge)?;
            // The host's own journal call decides "new or the same": this port never
            // looks a key up first and then creates, which would leave a gap.
            let started = self
                .host
                .start_plan(&mut plan, key.as_str(), mode)
                .await
                .map_err(|e| print_error(&e))?;
            Ok(PrintReceipt::new(
                started.id.as_str(),
                started.created,
                labels,
            ))
        })
    }

    fn status<'a>(&'a self, r: &'a PrintReceipt) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async move {
            let id: BatchId = r.batch.parse().map_err(|_| PrintError::NotFound)?;
            let p = self.host.progress(&id).await.map_err(|e| print_error(&e))?;
            Ok(status_of(&p))
        })
    }

    fn release<'a>(
        &'a self,
        r: &'a PrintReceipt,
    ) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async move {
            let id: BatchId = r.batch.parse().map_err(|_| PrintError::NotFound)?;
            let p = self.host.release(&id).await.map_err(|e| print_error(&e))?;
            Ok(status_of(&p))
        })
    }
}

fn status_of(p: &HostProgress) -> PrintStatus {
    use reyin_batch::BatchState as B;
    // A paused or canceling batch can still change, so the flow sees it as running.
    let state = match p.state {
        B::Pending => BatchState::Pending,
        B::Completed => BatchState::Completed,
        B::CompletedWithFailures => BatchState::CompletedWithFailures,
        B::Failed => BatchState::Failed,
        B::Canceled => BatchState::Canceled,
        _ => BatchState::Running,
    };
    // A row whose outcome is unknown is reported as failed: never as printed.
    PrintStatus::new(
        state,
        p.counts.printed,
        p.counts.failed.saturating_add(p.counts.interrupted),
    )
}

/// Maps a batch error to a fixed answer. Anything the port cannot name is `Unavailable`,
/// which the engine retries under the same key (the journal makes that safe).
fn print_error(e: &BatchError) -> PrintError {
    match e {
        BatchError::IdempotencyConflict => PrintError::KeyConflict,
        BatchError::Unknown => PrintError::NotFound,
        BatchError::Busy => PrintError::Busy,
        BatchError::TooLarge { .. } => PrintError::TooLarge,
        BatchError::Data(_) | BatchError::Template(_) | BatchError::InvalidSpec { .. } => {
            PrintError::Invalid
        }
        BatchError::Core(c)
            if matches!(
                c.code,
                ErrorCode::EUnsupportedOption | ErrorCode::EInvalidDocument
            ) =>
        {
            PrintError::Invalid
        }
        _ => PrintError::Unavailable,
    }
}

/// Builds the records of a request: one column per key, cells as text. A value that is a
/// list or an object is refused (a label takes scalars), so nothing is guessed.
///
/// Only the variables the request feeds are bound. A variable it leaves out has no column,
/// so the template engine's own rules apply to it (a default, an empty value when optional, a
/// counter's next number, a refusal when required). A key that is not a declared variable, or
/// that names a variable a text cell cannot feed (a counter, a QR code), refuses the whole
/// request: a value is never dropped silently.
fn records_of(
    doc: &LabelDocument,
    rows: &[serde_json::Map<String, Value>],
) -> Result<reyin_data::MappedRecords, PrintError> {
    let keys: BTreeSet<&str> = rows
        .iter()
        .flat_map(|r| r.keys().map(String::as_str))
        .collect();
    let keys: Vec<&str> = keys.into_iter().collect();
    // The first declaration of a key wins, as in the data layer.
    let mut fed = Vec::with_capacity(keys.len());
    for k in &keys {
        let decl = doc.variables.iter().find(|v| v.key == *k);
        match decl {
            Some(d) if CellKind::for_variable(&d.kind).is_some() => fed.push(d),
            _ => return Err(PrintError::UnknownVariable),
        }
    }
    let invalid = |_| PrintError::Invalid;
    let mut b = TableBuilder::new(SourceInfo::new(Format::Json), Limits::default());
    b.headers(keys.iter().copied()).map_err(invalid)?;
    for (i, row) in rows.iter().enumerate() {
        let mut cells = Vec::with_capacity(keys.len());
        for (k, d) in keys.iter().zip(&fed) {
            cells.push(cell_of(
                row.get(*k),
                matches!(d.kind, VariableKind::Number { .. }),
            )?);
        }
        b.push_row(i as u64 + 2, cells).map_err(invalid)?;
    }
    let mapping = ColumnMapping::new(
        fed.iter()
            .map(|v| ColumnBinding::new(v.key.clone(), ColumnRef::ByHeader(v.key.clone())))
            .collect(),
    );
    let mut o = ValidateOptions::default();
    o.untrusted = true;
    map(&b.finish(), &mapping, &doc.variables, &o).map_err(invalid)
}

fn cell_of(v: Option<&Value>, number_variable: bool) -> Result<reyin_data::Cell, PrintError> {
    use reyin_data::{Cell, SourceKind, json_text_cell};
    Ok(match v {
        None | Some(Value::Null) => Cell::empty(),
        Some(Value::String(s)) => json_text_cell(s, number_variable),
        Some(Value::Bool(b)) => Cell::text(b.to_string()),
        // A JSON number is a number cell, the same kind a text decimal gets.
        Some(Value::Number(n)) => Cell::typed(n.to_string(), SourceKind::Number),
        Some(Value::Array(_) | Value::Object(_)) => return Err(PrintError::Invalid),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_batch::BatchState as B;

    // `RowCounts` is non-exhaustive: it can only be built from its default.
    #[allow(clippy::field_reassign_with_default)]
    fn counts(printed: u32, failed: u32, interrupted: u32) -> RowCounts {
        let mut c = RowCounts::default();
        c.printed = printed;
        c.failed = failed;
        c.interrupted = interrupted;
        c
    }

    fn state_of(s: B) -> BatchState {
        status_of(&HostProgress::new(s, RowCounts::default())).state
    }

    // Mutation checked: dropping `interrupted` from the failed count, or mapping a paused
    // batch to anything but running, fails these tests.
    #[test]
    fn every_batch_state_maps_as_documented() {
        assert_eq!(state_of(B::Pending), BatchState::Pending);
        assert_eq!(state_of(B::Running), BatchState::Running);
        assert_eq!(state_of(B::Paused), BatchState::Running);
        assert_eq!(state_of(B::Canceling), BatchState::Running);
        assert_eq!(state_of(B::Canceled), BatchState::Canceled);
        assert_eq!(state_of(B::Completed), BatchState::Completed);
        assert_eq!(
            state_of(B::CompletedWithFailures),
            BatchState::CompletedWithFailures
        );
        assert_eq!(state_of(B::Failed), BatchState::Failed);
    }

    #[test]
    fn an_unknown_outcome_counts_as_failed_never_as_printed() {
        let s = status_of(&HostProgress::new(B::Paused, counts(3, 1, 2)));
        assert_eq!((s.printed, s.failed), (3, 3));
        let s = status_of(&HostProgress::new(B::Failed, counts(0, 0, 4)));
        assert_eq!((s.printed, s.failed), (0, 4));
        let s = status_of(&HostProgress::new(B::Completed, counts(5, 0, 0)));
        assert_eq!((s.printed, s.failed), (5, 0));
    }
}
