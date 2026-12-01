use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use super::lock;
use crate::ports::{
    BatchKey, BatchState, BoxFuture, PrintError, PrintPlan, PrintPort, PrintReceipt, PrintRequest,
    PrintStatus,
};

const MAX_BATCHES: usize = 10_000;

struct Batch {
    req: PrintRequest,
    receipt: PrintReceipt,
    state: BatchState,
    printed: u32,
}

#[derive(Default)]
struct Inner {
    batches: HashMap<String, Batch>,
    by_id: HashMap<String, String>,
    unsafe_printers: HashSet<String>,
    raw_templates: HashSet<String>,
    hidden_counts: HashSet<String>,
    copies_in_command: HashMap<String, u32>,
    script: VecDeque<PrintError>,
    start_script: VecDeque<PrintError>,
    created: HashMap<String, u32>,
    start_calls: usize,
    last_flags: Option<(bool, bool)>,
}

/// A print port in memory. It never prints. It keeps the request of each batch key so a
/// repeated key with the same request returns the same batch (`created: false`) and a
/// different request is a `KeyConflict`.
#[derive(Default)]
pub struct FakePrintPort {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for FakePrintPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakePrintPort")
            .field("batches", &lock(&self.inner).batches.len())
            .finish()
    }
}

impl FakePrintPort {
    /// An empty port.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the driver of this printer alias refuse requests with untrusted values.
    pub fn refuse_untrusted_on(&self, printer: &str) {
        lock(&self.inner).unsafe_printers.insert(printer.to_owned());
    }

    /// Makes the driver treat this template as holding a raw printer-command element:
    /// `plan` and `start` answer [`PrintError::RawElement`].
    pub fn refuse_raw_on(&self, template: &str) {
        lock(&self.inner).raw_templates.insert(template.to_owned());
    }

    /// Makes `plan` leave the physical count unknown for this printer alias.
    pub fn hide_counts_on(&self, printer: &str) {
        lock(&self.inner).hidden_counts.insert(printer.to_owned());
    }

    /// Makes every label of this template print `n` physical labels (a copy count carried
    /// inside a printer command).
    pub fn copies_in_command_for(&self, template: &str, n: u32) {
        lock(&self.inner)
            .copies_in_command
            .insert(template.to_owned(), n);
    }

    /// Makes the next `start` call fail with `e` (queued), after its `plan` succeeded.
    pub fn fail_next_start(&self, e: PrintError) {
        lock(&self.inner).start_script.push_back(e);
    }

    /// Makes the next `plan`, `start` or `status` call fail with `e` (queued).
    pub fn fail_next(&self, e: PrintError) {
        lock(&self.inner).script.push_back(e);
    }

    /// How many batches were created for `key` (never more than 1).
    #[must_use]
    pub fn created_for(&self, key: &BatchKey) -> u32 {
        lock(&self.inner)
            .created
            .get(key.as_str())
            .copied()
            .unwrap_or(0)
    }

    /// The labels of every batch created, as the receipts reported them.
    #[must_use]
    pub fn labels_submitted(&self) -> u64 {
        lock(&self.inner)
            .batches
            .values()
            .map(|b| u64::from(b.receipt.labels))
            .sum()
    }

    /// How many batches exist.
    #[must_use]
    pub fn batches(&self) -> usize {
        lock(&self.inner).batches.len()
    }

    /// What was asked of the port, one entry per batch in creation order: the batch key,
    /// template and printer aliases, the rows, the copies and the label count. For golden
    /// transcripts; it holds the row values, so it is for tests only.
    #[must_use]
    pub fn transcript(&self) -> Vec<serde_json::Value> {
        let g = lock(&self.inner);
        let mut v: Vec<(usize, serde_json::Value)> = g
            .batches
            .iter()
            .map(|(key, b)| {
                let n = b
                    .receipt
                    .batch
                    .trim_start_matches("batch-")
                    .parse::<usize>()
                    .unwrap_or(0);
                (
                    n,
                    serde_json::json!({
                        "batch_key": key,
                        "template": b.req.template.as_str(),
                        "printer": b.req.printer.as_str(),
                        "rows": b.req.rows,
                        "copies": b.req.copies,
                        "labels": b.receipt.labels,
                    }),
                )
            })
            .collect();
        v.sort_by_key(|(n, _)| *n);
        v.into_iter().map(|(_, j)| j).collect()
    }

    /// How many `start` calls were made, whatever they returned.
    #[must_use]
    pub fn start_calls(&self) -> usize {
        lock(&self.inner).start_calls
    }

    /// `(untrusted_values, start_pending)` of the last request given to `start`.
    #[must_use]
    pub fn last_flags(&self) -> Option<(bool, bool)> {
        lock(&self.inner).last_flags
    }

    /// Sets the state of a batch, as a printer would.
    pub fn set_state(&self, batch: &str, state: BatchState) {
        let mut g = lock(&self.inner);
        if let Some(key) = g.by_id.get(batch).cloned()
            && let Some(b) = g.batches.get_mut(&key)
        {
            b.state = state;
            if state == BatchState::Completed {
                b.printed = b.receipt.labels;
            }
        }
    }
}

impl PrintPort for FakePrintPort {
    fn plan<'a>(&'a self, req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>> {
        Box::pin(async move {
            let g = &mut *lock(&self.inner);
            if let Some(e) = g.script.pop_front() {
                return Err(e);
            }
            req.check()?;
            if req.untrusted_values() && g.unsafe_printers.contains(req.printer.as_str()) {
                return Err(PrintError::UnsafeDriver);
            }
            if g.raw_templates.contains(req.template.as_str()) {
                return Err(PrintError::RawElement);
            }
            let labels = req.labels().ok_or(PrintError::Invalid)?;
            let rows = u32::try_from(req.rows.len()).map_err(|_| PrintError::Invalid)?;
            let plan = PrintPlan::new(rows, labels);
            if g.hidden_counts.contains(req.printer.as_str()) {
                return Ok(plan);
            }
            let mult = g
                .copies_in_command
                .get(req.template.as_str())
                .copied()
                .unwrap_or(1);
            Ok(plan.with_physical_labels(labels.saturating_mul(mult)))
        })
    }

    fn start<'a>(
        &'a self,
        req: PrintRequest,
        key: &'a BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>> {
        Box::pin(async move {
            let g = &mut *lock(&self.inner);
            g.start_calls += 1;
            if let Some(e) = g.script.pop_front() {
                return Err(e);
            }
            if let Some(e) = g.start_script.pop_front() {
                return Err(e);
            }
            req.check()?;
            g.last_flags = Some((req.untrusted_values(), req.start_pending()));
            if let Some(b) = g.batches.get(key.as_str()) {
                return if b.req == req {
                    let mut r = b.receipt.clone();
                    r.created = false;
                    Ok(r)
                } else {
                    Err(PrintError::KeyConflict)
                };
            }
            if req.untrusted_values() && g.unsafe_printers.contains(req.printer.as_str()) {
                return Err(PrintError::UnsafeDriver);
            }
            if g.batches.len() >= MAX_BATCHES {
                return Err(PrintError::Unavailable);
            }
            if g.raw_templates.contains(req.template.as_str()) {
                return Err(PrintError::RawElement);
            }
            let mult = g
                .copies_in_command
                .get(req.template.as_str())
                .copied()
                .unwrap_or(1);
            let labels = req
                .labels()
                .ok_or(PrintError::Invalid)?
                .saturating_mul(mult);
            let id = format!("batch-{}", g.batches.len() + 1);
            let receipt = PrintReceipt {
                batch: id.clone(),
                created: true,
                labels,
            };
            let (state, printed) = if req.start_pending() {
                (BatchState::Pending, 0)
            } else {
                (BatchState::Completed, labels)
            };
            g.by_id.insert(id, key.as_str().to_owned());
            *g.created.entry(key.as_str().to_owned()).or_insert(0) += 1;
            g.batches.insert(
                key.as_str().to_owned(),
                Batch {
                    req,
                    receipt: receipt.clone(),
                    state,
                    printed,
                },
            );
            Ok(receipt)
        })
    }

    fn status<'a>(&'a self, r: &'a PrintReceipt) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async move {
            let g = &mut *lock(&self.inner);
            if let Some(e) = g.script.pop_front() {
                return Err(e);
            }
            let b = g
                .by_id
                .get(&r.batch)
                .and_then(|k| g.batches.get(k))
                .ok_or(PrintError::NotFound)?;
            Ok(PrintStatus {
                state: b.state,
                printed: b.printed,
                failed: 0,
            })
        })
    }

    fn release<'a>(
        &'a self,
        r: &'a PrintReceipt,
    ) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async move {
            let g = &mut *lock(&self.inner);
            let key = g.by_id.get(&r.batch).cloned().ok_or(PrintError::NotFound)?;
            let b = g.batches.get_mut(&key).ok_or(PrintError::NotFound)?;
            if b.state == BatchState::Pending {
                b.state = BatchState::Completed;
                b.printed = b.receipt.labels;
            }
            Ok(PrintStatus {
                state: b.state,
                printed: b.printed,
                failed: 0,
            })
        })
    }
}
