//! The print engine adapters over `reyin-core` (feature `core`): [`CorePlanHost`] for
//! planning, [`CoreRunnerHost`] for the runner, and [`LocalUser`] for the sealed
//! user-started origin.
//!
//! Safety rules kept here:
//!
//! * Every chunk is submitted with `untrusted_values` as the runner sets it (always true for
//!   a batch: core refuses a batch job without it) and with the value source of the host.
//!   The default host is `Unattended`; the only way to a user-started source is a
//!   [`LocalUser`], which can be built only from core's `LocalUserStart` token. This crate
//!   never names the local-origin proof crate and never builds a token.
//! * A chunk is expanded by this host, copies included, into one record per physical label
//!   and sent with `copies = 1`. The count of labels core will print is therefore the length
//!   of that list. Before a chunk is sent, it is re-checked against the driver's own count of
//!   the labels its encoder will print (the count includes any copy command inside the printer
//!   language): the chunk goes out only when the expansion, the plan and the driver count all
//!   agree and the driver is `automation_safe`. An unknown count or any difference is refused
//!   (fail closed, see [`recheck_chunk`]).
//! * Errors carry codes and fixed text only, never a cell value.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use reyin_core::batch_log::BatchLog;
use reyin_core::{Document, JobOrigin, Manager, SubmitRequest, ValueSource};
use reyin_data::Record;
use reyin_model::driver::PhysicalLabels;
use reyin_model::event::JobState;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::label::LabelDocument;
use reyin_model::options::PrintOptions;
use reyin_model::{Error, ErrorCode};

use crate::host::{EditorTypedProof, LocalFileProof};
use crate::limits::MAX_LABELS_PER_CHUNK;
use crate::planner::record_bytes;
use crate::stored::StoredRecords;
use crate::{
    BatchId, BatchPlan, ChunkSubmission, JobSnapshot, PlanHost, PlanOrigin, ResumeFrom, RetryRow,
    RunnerHost,
};

// ---- planning --------------------------------------------------------------------------

/// [`PlanHost`] over a core [`Manager`].
///
/// `automation_safe` is core's answer for the printer's driver (CORE-9); a printer core does
/// not know is an error, and the plan then fails instead of assuming safety.
#[derive(Clone)]
pub struct CorePlanHost {
    manager: Manager,
}

impl std::fmt::Debug for CorePlanHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CorePlanHost").finish_non_exhaustive()
    }
}

impl CorePlanHost {
    /// A plan host over `manager`.
    pub fn new(manager: &Manager) -> Self {
        Self {
            manager: manager.clone(),
        }
    }
}

impl PlanHost for CorePlanHost {
    async fn automation_safe(&self, printer: &PrinterId) -> Result<bool, Error> {
        self.manager.printer(printer).await?.automation_safe().await
    }

    async fn peek_counters(&self, template_id: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(self.manager.peek_counters(template_id).await?.next)
    }

    async fn preflight_label(
        &self,
        printer: &PrinterId,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
    ) -> Result<(), Error> {
        self.manager
            .printer(printer)
            .await?
            .preflight_label(doc, label, options)
            .await
    }

    async fn preflight_label_at(
        &self,
        printer: &PrinterId,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
        now: time::OffsetDateTime,
    ) -> Result<(), Error> {
        self.manager
            .printer(printer)
            .await?
            .preflight_label_at(doc, label, options, now)
            .await
    }
}

// ---- the user-started origin -------------------------------------------------------------

/// A person's start of a batch from a local file, built from core's token.
///
/// It carries both halves of the origin: the plan origin (no gate bypass of raw elements, only
/// the driver notice, BAT-78) and the value source for the chunks. There is no other
/// constructor and no way to build a token here, so a flow, webhook, poll or control-API
/// call, which never holds a `LocalUserStart`, cannot make one.
///
/// ```compile_fail
/// let _ = reyin_batch::LocalUser { origin: todo!(), typed: todo!(), source: todo!() };
/// ```
///
/// ```compile_fail
/// fn needs_copy<T: Copy>() {}
/// needs_copy::<reyin_batch::LocalUser>();
/// ```
///
/// ```compile_fail
/// fn needs_default<T: Default>() {}
/// needs_default::<reyin_batch::LocalUser>();
/// ```
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>() {}
/// needs_serialize::<reyin_batch::LocalUser>();
/// ```
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<reyin_batch::LocalUser>();
/// ```
///
/// ```compile_fail
/// fn needs_deserialize<T: serde::de::DeserializeOwned>() {}
/// needs_deserialize::<reyin_batch::LocalUser>();
/// ```
#[derive(Debug)]
#[must_use = "an origin that is not used starts nothing"]
pub struct LocalUser {
    origin: PlanOrigin,
    typed: Option<PlanOrigin>,
    source: ValueSource,
}

impl LocalUser {
    /// Consume the token of the Print button or of the interactive command line start.
    pub fn from_start(start: reyin_core::LocalUserStart) -> Self {
        let origin = PlanOrigin::local_file(LocalFileProof::from_token(&start));
        // One token, one start: both origins come from the same token, so no second token (and
        // no second confirmation) is needed to type records.
        // Only a start of the editor can type records; a command-line start has no form, so its
        // `LocalUser` carries no typed origin at all.
        let typed = (start.entry_point() == reyin_core::EntryPoint::Editor)
            .then(|| PlanOrigin::editor_typed(EditorTypedProof::from_token(&start)));
        let source = ValueSource::local_user(start);
        Self {
            origin,
            typed,
            source,
        }
    }

    /// The origin to give to [`plan_batch`](crate::plan_batch).
    pub fn plan_origin(&self) -> PlanOrigin {
        self.origin
    }

    /// The origin of records the person typed in the editor (no data source). It is the only
    /// production path to [`PlanOrigin::editor_typed`], and the only origin that can plan
    /// trusted values (`untrusted_values = false` in the spec, and no provenance on the table;
    /// anything else is refused by the planner). Given by the same start as
    /// [`plan_origin`](Self::plan_origin): a host that plans with it must start with the same
    /// [`LocalUser`]. `None` unless the start came from the editor: the command line's
    /// `LocalUser` can never produce it.
    pub fn typed_plan_origin(&self) -> Option<PlanOrigin> {
        self.typed
    }

    /// The value source for the [`CoreRunnerHost`] of this batch.
    pub fn value_source(&self) -> ValueSource {
        self.source
    }
}

// ---- running ---------------------------------------------------------------------------

/// What the host needs to build the job of a chunk.
struct Material {
    printer: PrinterId,
    options: PrintOptions,
    title: String,
    reprint_safe: bool,
    template: LabelDocument,
    records: StoredRecords,
    /// For values a caller supplied with [`CoreRunnerHost::prime`]: what the journal must
    /// agree with before the values are used. `None` for values read from the store.
    claim: Option<Claim>,
    /// The claim was checked against the journal and matched.
    verified: std::sync::atomic::AtomicBool,
}

/// The identity of a primed plan: the digest that covers printer, template, options, title,
/// pinned time, row numbers, copies and the non-secret values (never a secret value), and the
/// mapping hash.
struct Claim {
    digest: String,
    mapping_sha256: Option<String>,
}

/// [`RunnerHost`] over a core [`Manager`].
#[derive(Clone)]
pub struct CoreRunnerHost {
    manager: Manager,
    log: BatchLog,
    source: ValueSource,
    materials: Arc<Mutex<HashMap<String, Arc<Material>>>>,
}

impl std::fmt::Debug for CoreRunnerHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreRunnerHost")
            .field("local_user", &self.source.is_local_user())
            .finish_non_exhaustive()
    }
}

fn state_err(msg: &'static str) -> Error {
    Error::new(ErrorCode::EBatchState, msg)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The BAT-75 chunk re-check, pure.
///
/// A chunk is proven to print exactly the planned labels only when all of these hold: this
/// host's expansion equals the plan, the driver's own count of physical labels (DRV-9,
/// from its encoder's copies and page model, so a copy command inside the printer language
/// is included) is known and equals the plan, and the driver is `automation_safe`. An
/// unknown count, a count that differs in either direction and a driver that has not passed
/// the corpus are all refused (fail closed); a user-started batch on such a driver is
/// refused too.
///
/// # Errors
/// `E_UNSUPPORTED_OPTION` (a definite refusal, no job exists).
pub(crate) fn recheck_chunk(
    planned: u32,
    expanded: usize,
    driver_count: PhysicalLabels,
    automation_safe: bool,
) -> Result<(), Error> {
    if expanded != planned as usize || planned > MAX_LABELS_PER_CHUNK {
        return Err(Error::new(
            ErrorCode::EUnsupportedOption,
            "the chunk's labels differ from the plan",
        ));
    }
    match driver_count {
        PhysicalLabels::Known(n) if n == u64::from(planned) => {}
        PhysicalLabels::Known(_) => {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "the driver would print a different number of labels than the plan",
            ));
        }
        PhysicalLabels::Unknown => {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "the driver's physical label count is unknown",
            ));
        }
    }
    if !automation_safe {
        return Err(Error::new(
            ErrorCode::EUnsupportedOption,
            "the driver has not passed the corpus",
        ));
    }
    Ok(())
}

impl CoreRunnerHost {
    /// A host that sends every chunk as `Unattended`.
    pub fn new(manager: &Manager) -> Self {
        Self {
            manager: manager.clone(),
            log: manager.batch_log(),
            source: ValueSource::unattended(),
            materials: Arc::default(),
        }
    }

    /// The same host with the value source of a person's start (BAT-78). A resumed batch uses
    /// [`CoreRunnerHost::new`]: a restart is never a person's start.
    #[must_use]
    pub fn with_local_user(mut self, user: &LocalUser) -> Self {
        self.source = user.value_source();
        self
    }

    /// Whether this host sends its chunks as a person's start ([`with_local_user`](Self::with_local_user)):
    /// the gate a plan read from a local file needs (BAT-78). A host from [`new`](Self::new) is
    /// not one.
    pub fn is_local_user(&self) -> bool {
        self.source.is_local_user()
    }

    /// Keep the template and records of a plan in memory for its batch. Required for a batch
    /// with secrets (nothing of it is stored); for other batches it saves a read. The values
    /// are held only as long as the host, or until [`forget`](Self::forget).
    ///
    /// The plan is **checked against the batch before its values are used**: its digest (which
    /// covers the printer, template, options, title, pinned time, row numbers, copies and the
    /// non-secret values, never a secret value) and its mapping hash must equal the ones the
    /// journal holds. A plan of another batch, or of the same data with another printer,
    /// template, row set or copies, is refused with `E_BATCH_STATE` (a retry reports
    /// [`BatchError::NotResumable`](crate::BatchError)) and nothing is sent. The secret
    /// values themselves cannot be checked (nothing derived from them is stored): supplying
    /// the right ones is the caller's responsibility.
    pub fn prime(&self, batch: &BatchId, plan: &BatchPlan) {
        let mut copies: BTreeMap<u32, u32> = BTreeMap::new();
        for c in plan.chunks() {
            copies.extend(c.rows.iter().copied().zip(c.row_copies.iter().copied()));
        }
        let records = StoredRecords::from_rows(plan.ready_records().map(|(n, r)| {
            (
                n,
                copies.get(&n).copied().unwrap_or(plan.copies()),
                r.clone(),
            )
        }));
        let m = Material {
            printer: plan.printer().clone(),
            options: plan.options().clone(),
            title: plan.title().to_owned(),
            reprint_safe: plan.reprint_safe(),
            template: plan.template().clone(),
            records,
            claim: Some(Claim {
                digest: plan.digest().to_owned(),
                mapping_sha256: plan.mapping_sha256().map(str::to_owned),
            }),
            verified: std::sync::atomic::AtomicBool::new(false),
        };
        lock(&self.materials).insert(batch.to_string(), Arc::new(m));
    }

    /// Drop what is held for a batch (call when it finishes).
    pub fn forget(&self, batch: &BatchId) {
        lock(&self.materials).remove(batch.as_str());
    }

    /// Check that primed values describe this batch (see [`prime`](Self::prime)).
    async fn verify(&self, batch: &BatchId, m: &Material) -> Result<(), Error> {
        let mismatch = || state_err("the supplied values do not belong to this batch");
        let Some(claim) = &m.claim else {
            return Ok(());
        };
        let info = self.log.info(batch.as_str()).await?;
        let stored: StoredOptionsView = serde_json::from_str(&info.options_json)
            .map_err(|_| Error::new(ErrorCode::EJournal, "stored options are unreadable"))?;
        // The journal's own columns first (cheap, and not part of the digest's stored form).
        if info.printer != m.printer
            || stored.title != m.title
            || stored.reprint_safe != m.reprint_safe
            || info.mapping_sha256 != claim.mapping_sha256
        {
            return Err(mismatch());
        }
        if stored.plan_digest.is_empty() || stored.plan_digest != claim.digest {
            return Err(mismatch());
        }
        Ok(())
    }

    async fn material(&self, batch: &BatchId) -> Result<Arc<Material>, Error> {
        let held = lock(&self.materials).get(batch.as_str()).map(Arc::clone);
        if let Some(m) = held {
            if m.claim.is_some() && !m.verified.load(std::sync::atomic::Ordering::SeqCst) {
                if let Err(e) = self.verify(batch, &m).await {
                    // Never keep values that do not belong to the batch.
                    lock(&self.materials).remove(batch.as_str());
                    return Err(e);
                }
                m.verified.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            return Ok(m);
        }
        let info = self.log.info(batch.as_str()).await?;
        if info.contains_secrets {
            // Secrets are never stored: after a restart there is nothing to send.
            return Err(state_err("the records of this batch are not available"));
        }
        // Core verifies both hashes when it reads (BAT-54).
        let template = self.log.read_template(batch.as_str()).await?;
        let records = self.log.read_records(batch.as_str()).await?;
        let template: LabelDocument = serde_json::from_slice(&template)
            .map_err(|_| Error::new(ErrorCode::EJournal, "stored template is not a label"))?;
        let records = StoredRecords::parse(&records).map_err(Error::from)?;
        let stored: StoredOptionsView = serde_json::from_str(&info.options_json)
            .map_err(|_| Error::new(ErrorCode::EJournal, "stored options are unreadable"))?;
        let m = Arc::new(Material {
            printer: info.printer,
            options: serde_json::from_value(stored.options)
                .map_err(|_| Error::new(ErrorCode::EJournal, "stored options are unreadable"))?,
            title: stored.title,
            reprint_safe: stored.reprint_safe,
            template,
            records,
            claim: None,
            verified: std::sync::atomic::AtomicBool::new(true),
        });
        lock(&self.materials).insert(batch.to_string(), Arc::clone(&m));
        Ok(m)
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOptionsView {
    title: String,
    reprint_safe: bool,
    options: serde_json::Value,
    #[serde(default)]
    plan_digest: String,
}

impl RunnerHost for CoreRunnerHost {
    async fn submit_chunk(&self, chunk: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        let m = self.material(chunk.batch).await?;
        // One record per physical label, record major (the copies of a row adjacent).
        let mut data: Vec<Record> = Vec::with_capacity(chunk.labels as usize);
        for (&row_no, &copies) in chunk.rows.iter().zip(chunk.row_copies) {
            let Some((stored_copies, values)) = m.records.get(row_no) else {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "a chunk row is missing from the stored records",
                ));
            };
            if *stored_copies != copies {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "a chunk row's copies differ from the stored records",
                ));
            }
            for _ in 0..copies {
                data.push(values.clone());
            }
        }
        let mut options = m.options.clone();
        // The expansion above already holds every copy.
        options.copies = Some(1);
        let printer = self.manager.printer(&m.printer).await?;
        let safe = printer.automation_safe().await?;
        // The expansion is sent with one copy per record, so the driver is asked for
        // `data.len()` pages of one copy each.
        let pages = u32::try_from(data.len()).map_err(|_| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                "the chunk's labels differ from the plan",
            )
        })?;
        let count = printer
            .physical_labels(&options, Some(&m.template), pages, 1)
            .await?;
        recheck_chunk(chunk.labels, data.len(), count, safe)?;

        let title: String = if m.title.is_empty() {
            "Batch".to_owned()
        } else {
            m.title.chars().take(100).collect()
        };
        let request = SubmitRequest {
            document: Document::Label {
                doc: Box::new(m.template.clone()),
                data,
            },
            options,
            title: format!("{title} (chunk {})", chunk.chunk_no),
            origin: JobOrigin::Batch {
                batch: chunk.batch.to_string(),
                chunk: chunk.chunk_no,
            },
            hold: false,
            reprint_safe: m.reprint_safe,
            contains_secrets: chunk.contains_secrets,
            render_time: Some(chunk.render_time),
            untrusted_values: chunk.untrusted_values,
            value_source: self.source,
        };
        Ok(printer.submit_with(request).await?.id())
    }

    async fn find_chunk_job(&self, batch: &BatchId, chunk_no: u32) -> Result<Option<JobId>, Error> {
        self.log.job_for_chunk(batch.as_str(), chunk_no).await
    }

    async fn job_snapshot(&self, job: &JobId) -> Result<JobSnapshot, Error> {
        let info = self.manager.job(job).await?.info().await?;
        let mut snap = JobSnapshot::new(info.state, info.labels_confirmed);
        snap.pause_reason = info.pause_reason;
        snap.labels_sent = info.labels_sent;
        snap.error = info.error;
        Ok(snap)
    }

    async fn cancel_job(&self, job: &JobId) -> Result<(), Error> {
        let handle = self.manager.job(job).await?;
        if handle.info().await?.state.is_terminal() {
            return Ok(());
        }
        match handle.cancel().await {
            Ok(()) => Ok(()),
            // The job may have ended between the read and the cancel.
            Err(e) => match handle.info().await {
                Ok(i)
                    if matches!(
                        i.state,
                        JobState::Completed | JobState::Failed | JobState::Canceled
                    ) =>
                {
                    Ok(())
                }
                _ => Err(e),
            },
        }
    }

    async fn resume_job(&self, job: &JobId, from: ResumeFrom) -> Result<(), Error> {
        let from = match from {
            ResumeFrom::FirstUnconfirmed => reyin_core::ResumeFrom::FirstUnconfirmed,
            ResumeFrom::Label(n) => reyin_core::ResumeFrom::Label(n),
            ResumeFrom::Skip => reyin_core::ResumeFrom::Skip,
        };
        self.manager.job(job).await?.resume(from).await
    }

    async fn release_job(&self, job: &JobId) -> Result<(), Error> {
        self.manager.job(job).await?.release().await
    }

    async fn retry_rows(&self, batch: &BatchId, rows: &[u32]) -> Result<Vec<RetryRow>, Error> {
        // Held values, or the hashed snapshot of a batch that stores them. A batch with
        // secrets that is not held in memory fails here (`material`): its values are never
        // read from disk, and a caller supplies them again with `prime`.
        let m = self.material(batch).await?;
        let mut out = Vec::with_capacity(rows.len());
        for &n in rows {
            let Some((copies, values)) = m.records.get(n) else {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "a retried row is missing from the stored records",
                ));
            };
            out.push(RetryRow::new(*copies, record_bytes(values)));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K4: PhysicalLabels = PhysicalLabels::Known(4);

    #[test]
    fn recheck_is_fail_closed() {
        assert!(recheck_chunk(4, 4, K4, true).is_ok());
        // The expansion differs from the plan.
        assert!(recheck_chunk(4, 5, K4, true).is_err());
        assert!(recheck_chunk(4, 3, K4, true).is_err());
        // A driver that has not passed the corpus.
        assert!(recheck_chunk(4, 4, K4, false).is_err());
        // Above the per-chunk label limit.
        assert!(recheck_chunk(1001, 1001, PhysicalLabels::Known(1001), true).is_err());
    }

    #[test]
    fn recheck_compares_the_driver_count_both_ways() {
        // Unknown is a refusal, never zero or the plan.
        assert!(recheck_chunk(4, 4, PhysicalLabels::Unknown, true).is_err());
        // More labels than planned (a copy command the plan did not see).
        assert!(recheck_chunk(4, 4, PhysicalLabels::Known(5), true).is_err());
        // Fewer is refused too: the plan and the printer disagree.
        assert!(recheck_chunk(4, 4, PhysicalLabels::Known(3), true).is_err());
        assert!(recheck_chunk(4, 4, PhysicalLabels::Known(0), true).is_err());
        assert!(recheck_chunk(4, 4, PhysicalLabels::Known(u64::MAX), true).is_err());
    }
}
