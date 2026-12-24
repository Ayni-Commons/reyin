//! Pack runs over the print engine (feature `core`): `start_pack`, the per-printer window,
//! submit once, restart from the stored snapshot, retry, and the secret rules of key packs
//! (the label-pack specification, the run and the key-pack sections).
//!
//! A pack run is a batch of kind `pack` in the same journal and spool as any batch: one row
//! record per entry, the same states, pause, cancel, retry and restart rules. The runner is
//! the one of [`crate::Runner`]; this module adds what is pack specific.
//!
//! # What is stored
//!
//! * the **snapshot** (the journal's template file): the manifest (member to template
//!   snapshot, printer, lane and media) and every distinct template, one file, hashed by
//!   core when it is written and checked when it is read;
//! * the **records file** (not for a run with secrets): one line per ready entry with its
//!   member, copies and the values of the variables its template declares;
//! * one row per entry, ready or not, with its state; an entry that is not ready carries
//!   the code that says why (`issue_kind`), a ready one has none.
//!
//! A run **with secrets** stores no records file, no digest of its data and no value derived
//! from a secret: all its records (secret or not) live in memory and the run is not
//! resumable. Its idempotency check compares a keyed MAC held in memory
//! ([`SecretMac`]); after a restart the run does not exist and the
//! same key is a conflict.
//!
//! # Submit once and the window
//!
//! As [`Runner`]: record the chunk's rows as queued, submit one core job whose origin is
//! `Batch { batch, chunk }`, record the job. The window is two chunks per printer and eight in
//! flight per run. A chunk that needs another media size than the last one sent to
//! its printer waits until that printer has drained and a person confirms the roll with
//! [`PackRun::resume_printer`]; other printers go on.
//!
//! # Decisions taken on ambiguous points
//!
//! * One snapshot file holds the manifest and all templates (core stores one template file
//!   per batch), instead of one file per member.
//! * Chunks are submitted to core with `untrusted_values = true` whatever the plan origin:
//!   core refuses a batch-origin job without it. Typed key text still counts as typed by a
//!   person for the secret rules; that is a planning rule, not a flag on the job.
//! * A run with secrets sets `contains_secrets` on every chunk of the run, not only on the
//!   secret chunks: nothing of the run can be resumed after a restart anyway.
//! * Retrying a run that has a secret entry, after its chunks ended, needs the secret again:
//!   the whole retry is refused with `PackNeedsSecret` (a retry of the plain entries alone
//!   is not offered).
//! * `StartOptions::accept_invalid` is enforced: a plan with invalid entries starts only with
//!   it.
//! * A retry of a run with a used secret asks again for the whole retry; plain entries of the same
//!   run are not retried alone.
//! * Whether a link is encrypted and authenticated comes from a [`LinkProbe`]; without one
//!   the state of the link is unknown. A plaintext network link (raw TCP, LPD, plain IPP,
//!   unknown) is refused for a secret unless the printer carries the host flag, and then it
//!   needs the confirmation; unbonded Bluetooth is refused; USB and IPPS need nothing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reyin_core::batch_log::{
    BatchKind, BatchLog, BatchRecord, BatchRowRecord, NewBatch, NewRow, RecordsBlob, RowFilter,
    RowState as CoreRow, TemplateBlob,
};
use reyin_core::{Document, JobOrigin, Manager, SubmitRequest, ValueSource};
use reyin_data::Record;
use reyin_model::event::JobState;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::label::LabelDocument;
use reyin_model::media::MediaSize;
use reyin_model::options::PrintOptions;
use reyin_model::transport::TransportKind;
use reyin_model::{Error, ErrorCode};
use serde::{Deserialize, Serialize};

use crate::host_core::{LocalUser, recheck_chunk};
use crate::limits::{MAX_COPIES, MAX_LABELS_PER_CHUNK, MAX_RECORD_BYTES};
use crate::pack::{
    ChunkInput, PackPlan, RunEntryKind, RunMember, RunView, SecretMac, build_chunks,
};
use crate::planner::record_bytes;
use crate::queue::PartFate;
use crate::stored::{from_core_row, from_core_state, parse_reason, to_core_state};
use crate::{
    BatchConfig, BatchError, BatchId, BatchPauseReason, BatchState, Chunk, ChunkSubmission,
    CoreStore, Doubt, DriveOutcome, JobSnapshot, Lane, RecoveredBatch, RecoveredChunk, ResumeFrom,
    RetryOptions, RetryReport, RetryRow, RowCounts, RowState, Runner, RunnerHost, RunnerSetup,
    StartMode, StartOptions,
};

/// How long a secret waits for a convenient moment (a default that the owners may change):
/// every held secret expires after this: a value held by a pending or unreleased item, a
/// pending or paused run, or a paused or held secret job.
pub const SECRET_EXPIRY: Duration = Duration::from_secs(15 * 60);

/// Largest snapshot: core's limit of one template file.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const MANIFEST_FORMAT: &str = "reyin-pack-run";

// ---- the link rule of a secret ------------------------------------------

/// What a transport reports about the protection of its link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkSecurity {
    /// The link is encrypted and the peer is authenticated (a bonded Bluetooth LE link with
    /// LE Secure Connections and encryption, Classic with Secure Simple Pairing and
    /// encryption, IPPS).
    EncryptedAuthenticated,
    /// The link is known not to be protected.
    NotProtected,
    /// The transport cannot say. Treated as not protected.
    Unknown,
}

/// What the host knows about the link of a printer.
pub trait LinkProbe: Send + Sync {
    /// The state of the link to `printer` of this `kind`. The default is `Unknown`.
    fn link(&self, printer: &PrinterId, kind: TransportKind) -> LinkSecurity {
        let _ = (printer, kind);
        LinkSecurity::Unknown
    }
}

/// The probe that knows nothing: every link is `Unknown`.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnknownLinks;

impl LinkProbe for UnknownLinks {}

/// The kind of a printer link, as the secret rule sees it (LP-830).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkKind {
    /// USB.
    Usb,
    /// The loopback simulator.
    Simulator,
    /// Bluetooth LE or Classic.
    Bluetooth,
    /// Raw TCP (port 9100).
    Tcp,
    /// LPD.
    Lpd,
    /// IPP without TLS.
    Ipp,
    /// IPP over TLS.
    Ipps,
    /// Any link the host cannot name. Treated as a plaintext network link.
    Unknown,
}

impl From<TransportKind> for LinkKind {
    fn from(kind: TransportKind) -> Self {
        match kind {
            TransportKind::Usb => Self::Usb,
            TransportKind::BtClassic | TransportKind::Ble => Self::Bluetooth,
            TransportKind::Tcp => Self::Tcp,
            TransportKind::Sim => Self::Simulator,
        }
    }
}

/// What the secret rule decides for one printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretLinkVerdict {
    /// The secret may travel; no confirmation.
    Allowed,
    /// The secret may travel only with the per-run confirmation.
    NeedsConfirmation,
    /// The secret may not travel on this link, whatever the run says.
    Refused,
}

/// The link rule for a secret member (LP-830).
///
/// * USB and IPPS: allowed.
/// * Bluetooth: allowed only when reported bonded, encrypted and authenticated; otherwise
///   refused (the host flag does not apply).
/// * Raw TCP, LPD, plain IPP and any unknown link (plaintext network): refused unless the
///   printer carries the host-config flag (`flagged`); with the flag the per-run
///   confirmation is still needed. A probe's claim never lifts this.
/// * The simulator (loopback only): the confirmation, unless reported protected.
///
/// `flagged` comes only from the host's own configuration, never from run, flow or job input.
#[must_use]
pub fn secret_link_verdict(kind: LinkKind, link: LinkSecurity, flagged: bool) -> SecretLinkVerdict {
    let protected = link == LinkSecurity::EncryptedAuthenticated;
    match kind {
        LinkKind::Usb | LinkKind::Ipps => SecretLinkVerdict::Allowed,
        LinkKind::Bluetooth if protected => SecretLinkVerdict::Allowed,
        LinkKind::Bluetooth => SecretLinkVerdict::Refused,
        LinkKind::Simulator if protected => SecretLinkVerdict::Allowed,
        LinkKind::Simulator => SecretLinkVerdict::NeedsConfirmation,
        // Everything else, including kinds added later: plaintext network, fail closed.
        _ if flagged => SecretLinkVerdict::NeedsConfirmation,
        _ => SecretLinkVerdict::Refused,
    }
}

/// The result of the link rule over the printers of a run: a refusal never depends on the
/// confirmation; a confirmation is needed only for printers that allow it.
///
/// # Errors
/// `PackSecretLinkRefused` for any refused printer; `PackSecretTransport` when a printer needs
/// the confirmation and `ack` is false.
pub fn judge_secret_links(
    judged: &[(String, SecretLinkVerdict)],
    ack: bool,
) -> Result<(), BatchError> {
    let mut need: Vec<&str> = Vec::new();
    let mut refused: Vec<&str> = Vec::new();
    for (name, v) in judged {
        let list = match v {
            SecretLinkVerdict::Allowed => continue,
            SecretLinkVerdict::NeedsConfirmation => &mut need,
            SecretLinkVerdict::Refused => &mut refused,
        };
        if !list.contains(&name.as_str()) {
            list.push(name);
        }
    }
    if !refused.is_empty() {
        return Err(BatchError::PackSecretLinkRefused {
            printers: refused.join(", "),
        });
    }
    if !need.is_empty() && !ack {
        return Err(BatchError::PackSecretTransport {
            printers: need.join(", "),
        });
    }
    Ok(())
}

fn transport_name(kind: TransportKind) -> &'static str {
    match kind {
        TransportKind::Usb => "usb",
        TransportKind::BtClassic => "bluetooth-classic",
        TransportKind::Ble => "bluetooth-le",
        TransportKind::Tcp => "tcp",
        TransportKind::Sim => "simulator",
    }
}

// ---- stored forms --------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManifestMember {
    id: String,
    snapshot: usize,
    lane: u32,
    media: u32,
    printer: String,
    /// The names of the prompts (never a label text or a value).
    #[serde(default)]
    prompts: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    format: String,
    version: u32,
    pack: String,
    printers: Vec<String>,
    sizes: Vec<MediaSize>,
    members: Vec<ManifestMember>,
    templates: Vec<LabelDocument>,
}

/// The values `options_json` keeps. No cell value and no secret.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOptions {
    title: String,
    reprint_safe: bool,
    untrusted: bool,
    origin: String,
    plan_digest: String,
    options: serde_json::Value,
    pack: String,
    /// `{member, key}` of each prompt of a run with secrets (names only).
    #[serde(default)]
    prompts: Vec<StoredPrompt>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredPrompt {
    member: String,
    key: String,
}

/// One line of the records file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEntry {
    entry: u32,
    member: u32,
    copies: u32,
    values: Record,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn state_err(msg: &'static str) -> Error {
    Error::new(ErrorCode::EBatchState, msg)
}

fn core(e: Error) -> BatchError {
    BatchError::Core(e)
}

fn store_err(msg: &str) -> BatchError {
    BatchError::Store(msg.to_owned())
}

// ---- the records a run holds ---------------------------------------------------------------

struct MatEntry {
    member: u32,
    copies: u32,
    secret: bool,
    wiped: bool,
    record: Record,
}

/// What a run needs to build the job of a chunk. Held in memory; overwritten when dropped
/// (best effort, see `wipe`).
struct PackMaterial {
    /// Bytes of the records file (0 for a run with secrets).
    spool_bytes: u64,
    options: PrintOptions,
    title: String,
    reprint_safe: bool,
    templates: Vec<LabelDocument>,
    members: Vec<RunMember>,
    entries: Mutex<BTreeMap<u32, MatEntry>>,
}

impl Drop for PackMaterial {
    fn drop(&mut self) {
        for e in lock(&self.entries).values_mut() {
            crate::wipe::wipe_record(&mut e.record);
        }
    }
}

/// One chunk, ready to hand to core.
struct Built {
    printer: PrinterId,
    template: LabelDocument,
    data: Vec<Record>,
}

impl PackMaterial {
    fn build(&self, chunk: &ChunkSubmission<'_>) -> Result<Built, Error> {
        let invalid = |m: &'static str| Error::new(ErrorCode::EInvalidDocument, m);
        let st = lock(&self.entries);
        let mut data: Vec<Record> = Vec::with_capacity(chunk.labels as usize);
        let mut first: Option<(usize, PrinterId, bool)> = None;
        for (&n, &copies) in chunk.rows.iter().zip(chunk.row_copies) {
            let Some(e) = st.get(&n) else {
                return Err(invalid("a chunk entry is missing from the run's records"));
            };
            if e.wiped {
                return Err(state_err("the records of this entry are not available"));
            }
            if e.copies != copies {
                return Err(invalid(
                    "a chunk entry's copies differ from the run's records",
                ));
            }
            let m = &self.members[e.member as usize];
            match &first {
                None => first = Some((m.snapshot, m.printer.clone(), e.secret)),
                Some((s, p, sec)) => {
                    if *s != m.snapshot || *p != m.printer || *sec != e.secret {
                        return Err(invalid("a chunk mixes templates, printers or secrets"));
                    }
                }
            }
            for _ in 0..copies {
                data.push(e.record.clone());
            }
        }
        let (snapshot, printer, _) = first.ok_or_else(|| invalid("a chunk has no entry"))?;
        Ok(Built {
            printer,
            template: self.templates[snapshot].clone(),
            data,
        })
    }

    /// Overwrite the secret entries of `rows`.
    fn wipe_secret_rows(&self, rows: &[u32]) {
        let mut st = lock(&self.entries);
        for n in rows {
            if let Some(e) = st.get_mut(n)
                && e.secret
                && !e.wiped
            {
                crate::wipe::wipe_record(&mut e.record);
                e.wiped = true;
            }
        }
    }

    fn wipe_all_secret(&self) {
        let mut st = lock(&self.entries);
        for e in st.values_mut() {
            if e.secret && !e.wiped {
                crate::wipe::wipe_record(&mut e.record);
                e.wiped = true;
            }
        }
    }

    #[cfg(feature = "test-util")]
    fn secret_count(&self) -> usize {
        lock(&self.entries).values().filter(|e| e.secret).count()
    }

    #[cfg(feature = "test-util")]
    fn all_secret_wiped(&self) -> bool {
        lock(&self.entries).values().filter(|e| e.secret).all(|e| {
            e.wiped
                && e.record
                    .values()
                    .all(|v| v.as_str().is_none_or(str::is_empty))
        })
    }
}

// ---- the host ------------------------------------------------------------------------------

/// [`RunnerHost`] of a pack run over a core [`Manager`].
#[derive(Clone)]
pub struct PackHost {
    manager: Manager,
    log: BatchLog,
    source: ValueSource,
    mat: Option<Arc<PackMaterial>>,
    #[cfg(feature = "test-util")]
    refuse: Option<(u32, Arc<std::sync::atomic::AtomicBool>)>,
}

impl std::fmt::Debug for PackHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackHost")
            .field("records_held", &self.mat.is_some())
            .finish_non_exhaustive()
    }
}

impl PackHost {
    fn new(manager: &Manager, mat: Option<Arc<PackMaterial>>) -> Self {
        Self {
            manager: manager.clone(),
            log: manager.batch_log(),
            source: ValueSource::unattended(),
            mat,
            #[cfg(feature = "test-util")]
            refuse: None,
        }
    }

    fn material(&self) -> Result<&Arc<PackMaterial>, Error> {
        self.mat
            .as_ref()
            .ok_or_else(|| state_err("the records of this run are not available"))
    }
}

impl RunnerHost for PackHost {
    async fn submit_chunk(&self, chunk: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        #[cfg(feature = "test-util")]
        if let Some((no, on)) = &self.refuse
            && *no == chunk.chunk_no
            && on.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "refused by the test",
            ));
        }
        let m = self.material()?;
        let built = m.build(chunk)?;
        let printer = self.manager.printer(&built.printer).await?;
        let safe = printer.automation_safe().await?;
        let mut options = m.options.clone();
        // The expansion above already holds every copy.
        options.copies = Some(1);
        // A chunk holds one template (`build` refuses a mix), sent with one copy per
        // record, so the driver is asked for `data.len()` pages of one copy each.
        let pages = u32::try_from(built.data.len()).map_err(|_| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                "the chunk's labels differ from the plan",
            )
        })?;
        let count = printer
            .physical_labels(&options, Some(&built.template), pages, 1)
            .await?;
        recheck_chunk(chunk.labels, built.data.len(), count, safe)?;
        let title: String = if m.title.is_empty() {
            "Pack".to_owned()
        } else {
            m.title.chars().take(100).collect()
        };
        let request = SubmitRequest {
            document: Document::Label {
                doc: Box::new(built.template),
                data: built.data,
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

    fn chunk_ended(&self, _batch: &BatchId, _chunk_no: u32, rows: &[u32]) {
        if let Some(m) = &self.mat {
            m.wipe_secret_rows(rows);
        }
    }

    fn run_ended(&self, _batch: &BatchId) {
        if let Some(m) = &self.mat {
            m.wipe_all_secret();
        }
    }

    async fn retry_rows(&self, _batch: &BatchId, rows: &[u32]) -> Result<Vec<RetryRow>, Error> {
        let m = self.material()?;
        let st = lock(&m.entries);
        let mut out = Vec::with_capacity(rows.len());
        for n in rows {
            let Some(e) = st.get(n) else {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "a retried entry is missing from the run's records",
                ));
            };
            if e.wiped {
                // A secret that was used is gone; the person is asked again.
                return Err(state_err("the records of this entry are not available"));
            }
            let mem = &m.members[e.member as usize];
            let bytes = record_bytes(&e.record).saturating_mul(e.copies as usize);
            let group = ((mem.snapshot as u64) << 1) | u64::from(e.secret);
            out.push(
                RetryRow::new(e.copies, bytes).with_class(group, Lane::new(mem.lane, mem.media)),
            );
        }
        Ok(out)
    }
}

// ---- the run -------------------------------------------------------------------------------

/// What one printer takes from a run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrinterShare {
    /// The printer.
    pub printer: PrinterId,
    /// Labels the run prints on it.
    pub prints: u64,
    /// The label size of the first chunk on it.
    pub first_media: MediaSize,
    /// The label size of the last chunk on it.
    pub last_media: MediaSize,
}

struct RunInner {
    id: BatchId,
    title: String,
    secrets: bool,
    shares: Vec<PrinterShare>,
    printers: Vec<PrinterId>,
    sizes: Vec<MediaSize>,
    counter: bool,
    mat: Option<Arc<PackMaterial>>,
    runner: tokio::sync::Mutex<Runner<CoreStore, PackHost>>,
    /// Since when the run has waited on a person (paused or a roll to confirm).
    waiting_since: Mutex<Option<Instant>>,
    manager: Manager,
}

/// A pack run: the handle of [`PackRuns::start_pack`]. Cheap to clone.
#[derive(Clone)]
pub struct PackRun {
    inner: Arc<RunInner>,
}

impl std::fmt::Debug for PackRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Ids and counts only.
        f.debug_struct("PackRun")
            .field("id", &self.inner.id)
            .field("secrets", &self.inner.secrets)
            .finish_non_exhaustive()
    }
}

impl PackRun {
    /// The run's id (a batch id).
    pub fn id(&self) -> &BatchId {
        &self.inner.id
    }

    /// The title the run was started with (never derived from a value).
    pub fn title(&self) -> &str {
        &self.inner.title
    }

    /// The run holds secret values: all its records are in memory and it cannot resume
    /// after a restart.
    pub fn contains_secrets(&self) -> bool {
        self.inner.secrets
    }

    /// What each printer takes from the run.
    pub fn shares(&self) -> &[PrinterShare] {
        &self.inner.shares
    }

    /// Bytes the run keeps in its spool (the records file; none for a run with secrets).
    pub fn spool_bytes(&self) -> u64 {
        self.inner.mat.as_ref().map_or(0, |m| m.spool_bytes)
    }

    /// A template of the run has a counter: its values are assigned when a chunk is sent.
    pub fn has_counter(&self) -> bool {
        self.inner.counter
    }

    /// The label size of the first chunk `printer` takes, and of its last.
    pub fn media_of(&self, printer: &PrinterId) -> Option<(MediaSize, MediaSize)> {
        self.inner
            .shares
            .iter()
            .find(|s| &s.printer == printer)
            .map(|s| (s.first_media, s.last_media))
    }

    /// The run's state.
    pub async fn state(&self) -> BatchState {
        self.inner.runner.lock().await.state()
    }

    /// Why the run is paused.
    pub async fn pause_reason(&self) -> Option<BatchPauseReason> {
        self.inner.runner.lock().await.pause_reason().cloned()
    }

    /// Entry counts by state.
    pub async fn counts(&self) -> RowCounts {
        self.inner.runner.lock().await.counts()
    }

    /// The state of each ready entry, by entry number.
    pub async fn entries(&self) -> Vec<(u32, RowState)> {
        self.inner.runner.lock().await.rows().collect()
    }

    fn track_wait(&self, state: BatchState, held: bool) {
        let mut w = lock(&self.inner.waiting_since);
        // A secret run that sits `Pending` (started for a later release) waits on a person too.
        if matches!(state, BatchState::Paused | BatchState::Pending) || held {
            w.get_or_insert_with(Instant::now);
        } else {
            *w = None;
        }
    }

    /// One round (see [`Runner::drive`]).
    pub async fn drive(&self) -> Result<DriveOutcome, BatchError> {
        let mut r = self.inner.runner.lock().await;
        let out = r.drive().await;
        let held = !r.lane_holds().is_empty();
        let state = r.state();
        drop(r);
        self.track_wait(state, held);
        out
    }

    /// Stop new submissions; chunks already in core finish.
    pub async fn pause(&self) -> Result<(), BatchError> {
        self.inner.runner.lock().await.pause().await
    }

    /// Carry on after a pause. After a restart this is the person's choice.
    pub async fn resume(&self) -> Result<(), BatchError> {
        self.inner.runner.lock().await.resume().await
    }

    /// Start a `Pending` run (the queue releases runs).
    pub async fn release(&self) -> Result<(), BatchError> {
        self.inner.runner.lock().await.release().await
    }

    /// Cancel the run: nothing more is sent, live jobs are canceled, secret records are
    /// overwritten.
    pub async fn cancel(&self) -> Result<(), BatchError> {
        let mut r = self.inner.runner.lock().await;
        let res = r.cancel().await;
        drop(r);
        if let Some(m) = &self.inner.mat {
            m.wipe_all_secret();
        }
        res
    }

    /// Retry the failed entries in new chunks. A run with a secret entry whose value
    /// was used asks again: [`BatchError::PackNeedsSecret`].
    pub async fn retry_failed(&self, opts: RetryOptions) -> Result<RetryReport, BatchError> {
        let mut r = self.inner.runner.lock().await;
        match r.retry_failed(opts).await {
            Err(BatchError::NotResumable) if self.inner.secrets => Err(BatchError::PackNeedsSecret),
            other => other,
        }
    }

    /// What the doubtful labels wait for (see [`Runner::doubt`]).
    pub async fn doubt(&self) -> Result<Option<Doubt>, BatchError> {
        self.inner.runner.lock().await.doubt().await
    }

    /// Resolve doubtful labels (see [`Runner::resolve_interrupted`]).
    pub async fn resolve_interrupted(&self, from: ResumeFrom) -> Result<(), BatchError> {
        self.inner
            .runner
            .lock()
            .await
            .resolve_interrupted(from)
            .await
    }

    /// Printers that wait for a person to confirm a roll, with the label size to load
    ///.
    pub async fn held_printers(&self) -> Vec<(PrinterId, MediaSize)> {
        let r = self.inner.runner.lock().await;
        r.lane_holds()
            .into_iter()
            .filter_map(|l| {
                Some((
                    self.inner.printers.get(l.id as usize)?.clone(),
                    *self.inner.sizes.get(l.media as usize)?,
                ))
            })
            .collect()
    }

    /// Confirm the roll of `printer`: its held chunk is sent on the next round.
    pub async fn resume_printer(&self, printer: &PrinterId) -> Result<(), BatchError> {
        let Some(lane) = self.inner.printers.iter().position(|p| p == printer) else {
            return Err(BatchError::InvalidSpec { field: "printer" });
        };
        self.inner
            .runner
            .lock()
            .await
            .resume_lane(lane as u32)
            .await
    }

    /// The run is paused because a printer reports a problem (media out, cover open, offline).
    pub async fn printer_problem(&self) -> bool {
        let r = self.inner.runner.lock().await;
        r.state() == BatchState::Paused
            && matches!(r.pause_reason(), Some(BatchPauseReason::Printer { .. }))
    }

    /// The printers on which an entry of the run failed or is doubtful.
    pub async fn failed_printers(&self) -> Vec<PrinterId> {
        let r = self.inner.runner.lock().await;
        r.failed_lanes()
            .into_iter()
            .filter_map(|l| self.inner.printers.get(l as usize).cloned())
            .collect()
    }

    /// Whether the run still has something to send or wait for on `printer`.
    pub async fn printer_active(&self, printer: &PrinterId) -> bool {
        let Some(lane) = self.inner.printers.iter().position(|p| p == printer) else {
            return false;
        };
        let r = self.inner.runner.lock().await;
        !r.state().is_finished() && r.lane_active(lane as u32)
    }

    /// Drive the run until it needs a person (paused, a roll to confirm), or ends. Waits
    /// for core's events between rounds, with a short real-time fallback.
    pub async fn drive_until_stable(&self) -> Result<BatchState, BatchError> {
        let mut events = self.inner.manager.events();
        loop {
            let out = self.drive().await?;
            if out.state != BatchState::Running {
                return Ok(out.state);
            }
            if out.in_flight == 0 && out.submitted == 0 && !self.held_printers().await.is_empty() {
                return Ok(out.state);
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), events.recv()).await;
        }
    }

    /// Cancel a secret run that has waited on a person for [`SECRET_EXPIRY`]: it is
    /// paused, or a roll waits to be confirmed. The records are overwritten. Returns whether
    /// it expired. `now` is passed in so a caller (and a test) controls the clock.
    pub async fn expire_secrets(&self, now: Instant) -> Result<bool, BatchError> {
        if !self.inner.secrets {
            return Ok(false);
        }
        // Read the run's state first, so the wait is noticed (a paused run is not driven).
        let _ = self.drive().await;
        let since = *lock(&self.inner.waiting_since);
        if since.is_none_or(|s| now.saturating_duration_since(s) < SECRET_EXPIRY) {
            return Ok(false);
        }
        self.cancel().await?;
        // Let the cancel settle; a job still ending is picked up by the next round.
        let _ = self.drive().await;
        Ok(true)
    }

    /// Whether every secret entry has been overwritten (tests only).
    #[cfg(feature = "test-util")]
    pub fn secret_records_wiped_for_tests(&self) -> bool {
        self.inner.mat.as_ref().is_none_or(|m| m.all_secret_wiped())
    }

    /// How many entries hold secrets in memory (tests only).
    #[cfg(feature = "test-util")]
    pub fn secret_entries_for_tests(&self) -> usize {
        self.inner.mat.as_ref().map_or(0, |m| m.secret_count())
    }
}

// ---- the service ---------------------------------------------------------------------------

/// What [`PackRuns::recover`] did.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct PackRecovery {
    /// Runs loaded, each paused with reason `restart` until a person resumes (or `Pending`).
    pub loaded: Vec<PackRun>,
    /// Ids of runs set to `Failed` for a proven defect of their files or rows.
    pub failed: Vec<String>,
    /// Ids of runs left alone because the fault proves nothing; tried again at the next start.
    pub deferred: Vec<String>,
}

struct RunsInner {
    manager: Manager,
    store: CoreStore,
    config: BatchConfig,
    link: Arc<dyn LinkProbe>,
    /// Printers a person flagged in the host configuration as allowed to carry a secret over
    /// a plaintext network link. Set at construction by the host, never from run input.
    plaintext_secret: HashSet<PrinterId>,
    source: Mutex<Option<ValueSource>>,
    /// Tests only: these runs count as a person's host for the origin check, with no value
    /// source (see [`PackRuns::with_test_person_host`]).
    #[cfg(feature = "test-util")]
    test_person: Mutex<bool>,
    #[cfg(feature = "test-util")]
    refuse: Mutex<Option<(u32, Arc<std::sync::atomic::AtomicBool>)>>,
    runs: Mutex<HashMap<String, PackRun>>,
    macs: Mutex<HashMap<String, SecretMac>>,
}

/// Starts, finds and recovers pack runs.
#[derive(Clone)]
pub struct PackRuns {
    inner: Arc<RunsInner>,
}

impl std::fmt::Debug for PackRuns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackRuns").finish_non_exhaustive()
    }
}

fn ready_of(rows: &[BatchRowRecord]) -> Vec<&BatchRowRecord> {
    rows.iter().filter(|r| r.issue_kind.is_none()).collect()
}

impl PackRuns {
    /// A service over `manager`. Runs are sent as `Unattended` unless
    /// [`with_local_user`](Self::with_local_user) is used; links are `Unknown` unless
    /// [`with_link_probe`](Self::with_link_probe) is used.
    pub fn new(manager: &Manager, config: BatchConfig) -> Result<Self, BatchError> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(RunsInner {
                manager: manager.clone(),
                store: CoreStore::new(manager),
                config,
                link: Arc::new(UnknownLinks),
                plaintext_secret: HashSet::new(),
                source: Mutex::new(None),
                #[cfg(feature = "test-util")]
                test_person: Mutex::new(false),
                #[cfg(feature = "test-util")]
                refuse: Mutex::new(None),
                runs: Mutex::new(HashMap::new()),
                macs: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// The same service with a probe of link protection.
    #[must_use]
    pub fn with_link_probe(self, probe: Arc<dyn LinkProbe>) -> Self {
        // The service is cheap; rebuild it around the probe, keeping nothing started.
        Self {
            inner: Arc::new(RunsInner {
                manager: self.inner.manager.clone(),
                store: CoreStore::new(&self.inner.manager),
                config: self.inner.config.clone(),
                link: probe,
                plaintext_secret: self.inner.plaintext_secret.clone(),
                source: Mutex::new(*lock(&self.inner.source)),
                #[cfg(feature = "test-util")]
                test_person: Mutex::new(*lock(&self.inner.test_person)),
                #[cfg(feature = "test-util")]
                refuse: Mutex::new(None),
                runs: Mutex::new(HashMap::new()),
                macs: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The same service with the printers that a person flagged, once and outside any run, in
    /// the host configuration as allowed to carry a secret over a plaintext network link
    /// (raw TCP, LPD, plain IPP, unknown). The flag is not a start option, a
    /// plan field or a job field: only the host's own code can call this. The per-run
    /// confirmation is still needed. Unbonded Bluetooth is refused whatever the flag.
    #[must_use]
    pub fn with_plaintext_secret_printers(
        self,
        printers: impl IntoIterator<Item = PrinterId>,
    ) -> Self {
        let set: HashSet<PrinterId> = printers.into_iter().collect();
        Self {
            inner: Arc::new(RunsInner {
                manager: self.inner.manager.clone(),
                store: CoreStore::new(&self.inner.manager),
                config: self.inner.config.clone(),
                link: self.inner.link.clone(),
                plaintext_secret: set,
                source: Mutex::new(*lock(&self.inner.source)),
                #[cfg(feature = "test-util")]
                test_person: Mutex::new(*lock(&self.inner.test_person)),
                #[cfg(feature = "test-util")]
                refuse: Mutex::new(None),
                runs: Mutex::new(HashMap::new()),
                macs: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Send the runs started by this service as a person's start.
    pub fn with_local_user(self, user: &LocalUser) -> Self {
        *lock(&self.inner.source) = Some(user.value_source());
        self
    }

    /// Whether these runs carry a person's value source ([`with_local_user`](Self::with_local_user)
    /// was used). A plain boolean, so a caller can compare it with a plan's origin without
    /// naming a proof type.
    pub fn is_local_user(&self) -> bool {
        #[cfg(feature = "test-util")]
        if *lock(&self.inner.test_person) {
            return true;
        }
        lock(&self.inner.source).is_some()
    }

    /// Tests only (feature `test-util`): count these runs as a person's host for the origin
    /// check of every start path, without a value source. It names no proof type and builds no
    /// token, so it cannot make a person's start of anything; chunks stay untrusted.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_test_person_host(self) -> Self {
        *lock(&self.inner.test_person) = true;
        self
    }

    /// The plan's origin and these runs' host must agree where it matters: records typed in the
    /// editor start only with a person's host (a typed plan can take a key and plan trusted
    /// values), and an unattended plan never with one. Every start path calls this: a direct
    /// start, a scoped start and the queue (whose own runs carry no person, so a typed plan is
    /// refused there). A plan from a local file keeps its older rule, checked by the service that
    /// starts it, because the queue legitimately holds such plans. Plain booleans, no proof type.
    pub(crate) fn check_origin(&self, plan: &PackPlan) -> Result<(), BatchError> {
        let origin = plan.preview().origin;
        let person_host = self.is_local_user();
        if (origin.is_editor_typed() && !person_host) || (!origin.is_person() && person_host) {
            return Err(BatchError::InvalidSpec { field: "origin" });
        }
        Ok(())
    }

    fn host(&self, mat: Option<Arc<PackMaterial>>, user_started: bool) -> PackHost {
        let mut h = PackHost::new(&self.inner.manager, mat);
        if user_started && let Some(s) = *lock(&self.inner.source) {
            h.source = s;
        }
        #[cfg(feature = "test-util")]
        {
            h.refuse = lock(&self.inner.refuse).clone();
        }
        h
    }

    /// Refuse chunk `chunk_no` of runs started later while `on` is set (tests only).
    #[cfg(feature = "test-util")]
    pub fn refuse_chunk_for_tests(&self, chunk_no: u32, on: Arc<std::sync::atomic::AtomicBool>) {
        *lock(&self.inner.refuse) = Some((chunk_no, on));
    }

    /// The run with this id, if this process holds it.
    pub fn run(&self, id: &BatchId) -> Option<PackRun> {
        lock(&self.inner.runs).get(id.as_str()).cloned()
    }

    /// Forget a finished run: its records (and the MAC of its secrets) are dropped and
    /// overwritten. A run that is not finished stays.
    pub async fn forget(&self, id: &BatchId) -> bool {
        let Some(run) = self.run(id) else {
            return false;
        };
        if !run.state().await.is_finished() {
            return false;
        }
        lock(&self.inner.runs).remove(id.as_str());
        lock(&self.inner.macs).remove(id.as_str());
        true
    }

    pub(crate) async fn check_plan_transport(
        &self,
        plan: &PackPlan,
        opts: StartOptions,
    ) -> Result<(), BatchError> {
        let view = plan.run_view();
        self.check_transport(&view, opts).await
    }

    /// Delete a finished run and its spool (retention, or a person's removal).
    pub(crate) async fn delete(&self, id: &BatchId) -> Result<(), BatchError> {
        self.inner.store.delete(id).await?;
        lock(&self.inner.runs).remove(id.as_str());
        lock(&self.inner.macs).remove(id.as_str());
        Ok(())
    }

    /// Every run this process holds.
    pub fn runs(&self) -> Vec<PackRun> {
        lock(&self.inner.runs).values().cloned().collect()
    }

    /// `start_pack`: persist the run and return its handle. Nothing
    /// is sent here: drive the run (it is `Running` for [`StartMode::Immediate`], `Pending`
    /// for [`StartMode::Pending`], which waits for [`PackRun::release`]).
    ///
    /// Order: the plan must be startable (it does not wait for a secret, nothing blocks it,
    /// and invalid entries are accepted); a secret run needs the confirmation of a link that
    /// is not protected; the same idempotency key and plan digest returns the existing run,
    /// another digest (or, for a secret run, another secret) is `IdempotencyConflict`; then the
    /// snapshot and records are written, and the rows after them (one transaction).
    ///
    /// The plan is consumed. A caller that keeps a plan (the queue) uses a plan it can
    /// `forget_secrets` on.
    ///
    /// # Errors
    /// `PackNeedsSecret`, `PackSecretTransport`, `IdempotencyConflict`, `InvalidSpec`
    /// (`accept_invalid`, `ready`, `state`), `TooLarge` (`snapshot`, `records`), `Core` for the
    /// journal and `E_UNSUPPORTED_OPTION` for a blocking finding.
    pub async fn start_pack(
        &self,
        plan: PackPlan,
        opts: StartOptions,
    ) -> Result<PackRun, BatchError> {
        let mut plan = plan;
        self.start_from(&mut plan, opts, None).await
    }

    /// Start from a plan the caller keeps: the supplied prompt values move to the run and
    /// the plan returns to awaiting them.
    pub(crate) async fn start_from(
        &self,
        plan: &mut PackPlan,
        opts: StartOptions,
        queue_seq: Option<i64>,
    ) -> Result<PackRun, BatchError> {
        self.check_origin(plan)?;
        plan.ensure_startable()?;
        if plan.preview().ready == 0 {
            return Err(BatchError::InvalidSpec { field: "ready" });
        }
        if plan.preview().invalid > 0 && !opts.accept_invalid {
            return Err(BatchError::InvalidSpec {
                field: "accept_invalid",
            });
        }
        let initial = match opts.start_mode {
            StartMode::Immediate => BatchState::Running,
            StartMode::Pending => BatchState::Pending,
        };
        let secrets = plan.contains_secrets();
        let view = plan.run_view();
        if secrets {
            self.check_transport(&view, opts).await?;
        }
        // The idempotency check.
        let mac = if secrets { plan.secret_mac()? } else { None };
        if let Some(key) = plan.idempotency_key()
            && let Some(existing) = self
                .inner
                .store
                .log()
                .find_by_key(key)
                .await
                .map_err(core)?
        {
            return self.same_run(existing, plan.digest(), mac.as_ref()).await;
        }
        let id = BatchId::new();
        let user_started = plan.origin_is_person();
        let (new, rows, records, template, material) =
            self.parts(plan, &view, &id, initial, queue_seq)?;
        let log = self.inner.store.log();
        if let Err(e) = log.create(new, rows, records, template).await {
            // Two starts with one key can race: the loser finds the winner's run.
            if let Some(key) = plan.idempotency_key()
                && let Ok(Some(existing)) = log.find_by_key(key).await
            {
                return self.same_run(existing, plan.digest(), mac.as_ref()).await;
            }
            return Err(core(e));
        }
        let run = self.build_run(&id, &view, plan, initial, material, secrets, user_started)?;
        if let Some(mac) = mac {
            lock(&self.inner.macs).insert(id.to_string(), mac);
        }
        // The values now live in the run; the plan asks for them again.
        if plan.has_supplied_secret() {
            plan.forget_secrets();
        }
        lock(&self.inner.runs).insert(id.to_string(), run.clone());
        Ok(run)
    }

    pub(crate) async fn check_transport(
        &self,
        view: &RunView,
        opts: StartOptions,
    ) -> Result<(), BatchError> {
        let infos = self.inner.manager.printers().await;
        let mut judged: Vec<(String, SecretLinkVerdict)> = Vec::new();
        for m in &view.members {
            let secret_member = !m.prompts.is_empty()
                || view
                    .entries
                    .iter()
                    .any(|e| e.secret && e.member as usize == view_member_index(view, m));
            if !secret_member {
                continue;
            }
            let kind = infos
                .iter()
                .find(|i| i.id == m.printer)
                .map(|i| i.address.kind);
            // An unknown printer cannot be judged: it is an unknown link, refused unless
            // flagged, and core refuses it later anyway.
            let flagged = self.inner.plaintext_secret.contains(&m.printer);
            let verdict = match kind {
                Some(k) => {
                    secret_link_verdict(k.into(), self.inner.link.link(&m.printer, k), flagged)
                }
                None => secret_link_verdict(LinkKind::Unknown, LinkSecurity::Unknown, flagged),
            };
            let name = format!(
                "{} ({})",
                m.printer.0,
                kind.map_or("unknown", transport_name)
            );
            judged.push((name, verdict));
        }
        judge_secret_links(&judged, opts.secret_transport_ack)
    }

    async fn same_run(
        &self,
        existing: BatchRecord,
        digest: &str,
        mac: Option<&SecretMac>,
    ) -> Result<PackRun, BatchError> {
        let stored: Option<StoredOptions> = serde_json::from_str(&existing.options_json).ok();
        if existing.kind != BatchKind::Pack || !stored.is_some_and(|o| o.plan_digest == digest) {
            return Err(BatchError::IdempotencyConflict);
        }
        let id: BatchId = existing.id.parse()?;
        if existing.contains_secrets {
            // Only this process can tell whether the secret is the same, and only while the
            // run exists. After a restart the run does not exist: a conflict.
            let ok = mac.is_some_and(|m| {
                lock(&self.inner.macs)
                    .get(id.as_str())
                    .is_some_and(|held| held.matches(m))
            });
            if !ok {
                return Err(BatchError::IdempotencyConflict);
            }
        }
        match self.run(&id) {
            Some(r) => Ok(r),
            None if !existing.contains_secrets => self.load(&id).await,
            None => Err(BatchError::IdempotencyConflict),
        }
    }

    #[allow(clippy::type_complexity)]
    fn parts(
        &self,
        plan: &PackPlan,
        view: &RunView,
        id: &BatchId,
        initial: BatchState,
        queue_seq: Option<i64>,
    ) -> Result<
        (
            NewBatch,
            Vec<NewRow>,
            Option<RecordsBlob>,
            TemplateBlob,
            Arc<PackMaterial>,
        ),
        BatchError,
    > {
        let secrets = plan.contains_secrets();
        let preview = plan.preview();
        // Sizes and lanes were numbered by the plan, in member order.
        let mut sizes: Vec<MediaSize> = Vec::new();
        for m in &view.members {
            let s = view.templates[m.snapshot].media.size;
            if sizes.len() <= m.media as usize {
                sizes.resize(m.media as usize + 1, s);
            }
            sizes[m.media as usize] = s;
        }
        let manifest = Manifest {
            format: MANIFEST_FORMAT.to_owned(),
            version: 1,
            pack: preview.pack_id.clone(),
            printers: view.printers.iter().map(|p| p.0.clone()).collect(),
            sizes,
            members: view
                .members
                .iter()
                .map(|m| ManifestMember {
                    id: m.id.clone(),
                    snapshot: m.snapshot,
                    lane: m.lane,
                    media: m.media,
                    printer: m.printer.0.clone(),
                    prompts: m.prompts.clone(),
                })
                .collect(),
            templates: view.templates.clone(),
        };
        let snapshot = serde_json::to_vec(&manifest)
            .map_err(|_| store_err("the pack snapshot is not serializable"))?;
        if snapshot.len() > MAX_SNAPSHOT_BYTES {
            return Err(BatchError::TooLarge {
                what: "snapshot",
                limit: MAX_SNAPSHOT_BYTES as u64,
            });
        }
        // Filtered records: only the variables the member's template declares.
        let declared: Vec<Vec<&str>> = view
            .members
            .iter()
            .map(|m| {
                view.templates[m.snapshot]
                    .variables
                    .iter()
                    .map(|v| v.key.as_str())
                    .collect()
            })
            .collect();
        let mut stored_lines: Vec<u8> = Vec::new();
        let mut mat_entries: BTreeMap<u32, MatEntry> = BTreeMap::new();
        let mut inputs: Vec<ChunkInput> = Vec::new();
        let mut rows: Vec<NewRow> = Vec::with_capacity(view.entries.len());
        let mut prints: u64 = 0;
        for e in &view.entries {
            let (state, code, reason, issue) = match &e.kind {
                RunEntryKind::Ready => (CoreRow::Pending, None, None, None),
                RunEntryKind::Invalid(c, ec) => (
                    CoreRow::Skipped,
                    Some(*ec),
                    Some("invalid".to_owned()),
                    Some(c.chars().take(64).collect::<String>()),
                ),
                RunEntryKind::Skipped(why) => (
                    CoreRow::Skipped,
                    None,
                    Some((*why).to_owned()),
                    Some((*why).to_owned()),
                ),
            };
            rows.push(NewRow {
                row_no: e.entry_no,
                state,
                error_code: code,
                skip_reason: reason,
                source_line: None,
                issue_kind: issue,
                member: Some(e.member),
                group_no: Some(e.group_no),
            });
            let RunEntryKind::Ready = e.kind else {
                continue;
            };
            let Some(record) = &e.record else {
                return Err(store_err("a ready entry has no record"));
            };
            let mem = &view.members[e.member as usize];
            let kept: Record = record
                .iter()
                .filter(|(k, _)| declared[e.member as usize].contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let bytes = record_bytes(&kept).saturating_mul(e.copies as usize);
            if !secrets {
                serde_json::to_writer(
                    &mut stored_lines,
                    &StoredEntry {
                        entry: e.entry_no,
                        member: e.member,
                        copies: e.copies,
                        values: kept.clone(),
                    },
                )
                .map_err(|_| store_err("records file: cannot serialize"))?;
                stored_lines.push(b'\n');
                if stored_lines.len() > MAX_RECORD_BYTES {
                    return Err(BatchError::TooLarge {
                        what: "records",
                        limit: MAX_RECORD_BYTES as u64,
                    });
                }
            }
            inputs.push(ChunkInput {
                entry_no: e.entry_no,
                snapshot: mem.snapshot,
                printer: mem.printer.clone(),
                secret: e.secret,
                copies: e.copies,
                bytes,
            });
            prints += u64::from(e.copies);
            mat_entries.insert(
                e.entry_no,
                MatEntry {
                    member: e.member,
                    copies: e.copies,
                    secret: e.secret,
                    wiped: false,
                    record: kept,
                },
            );
        }
        // The chunks come from the stored form, so a restart rebuilds the same ones.
        let chunks = build_chunks(&inputs)?;
        let _ = chunks;
        let options = StoredOptions {
            title: plan.title().to_owned(),
            reprint_safe: plan.reprint_safe(),
            untrusted: plan.untrusted_values(),
            origin: if plan.origin_is_person() {
                "person".into()
            } else {
                "unattended".into()
            },
            plan_digest: plan.digest().to_owned(),
            options: serde_json::to_value(plan.options())
                .map_err(|_| store_err("options are not serializable"))?,
            pack: preview.pack_id.clone(),
            prompts: if secrets {
                view.members
                    .iter()
                    .flat_map(|m| {
                        m.prompts.iter().map(|k| StoredPrompt {
                            member: m.id.clone(),
                            key: k.clone(),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            },
        };
        let options_json = serde_json::to_string(&options)
            .map_err(|_| store_err("options are not serializable"))?;
        let first_printer = view
            .printers
            .first()
            .cloned()
            .ok_or_else(|| store_err("a run has a printer"))?;
        let new = NewBatch {
            id: id.to_string(),
            title: plan.title().to_owned(),
            kind: BatchKind::Pack,
            template_id: None,
            printer: first_printer,
            state: to_core_state(initial),
            pause_reason: None,
            chunk_size: MAX_LABELS_PER_CHUNK,
            copies: 1,
            render_time: plan.render_time(),
            options_json,
            idempotency_key: plan.idempotency_key().map(str::to_owned),
            label_total: prints,
            // No digest of the data of a pack run: for one with secrets it would be derived
            // from them, and the plan digest covers the rest.
            source_sha256: None,
            mapping_sha256: None,
            resumable: !secrets,
            contains_secrets: secrets,
            queue_seq,
        };
        let records = (!secrets).then(|| RecordsBlob(Bytes::from(stored_lines)));
        let material = Arc::new(PackMaterial {
            spool_bytes: records.as_ref().map_or(0, |r| r.0.len() as u64),
            options: plan.options().clone(),
            title: plan.title().to_owned(),
            reprint_safe: plan.reprint_safe(),
            templates: view.templates.clone(),
            members: view.members.clone(),
            entries: Mutex::new(mat_entries),
        });
        Ok((
            new,
            rows,
            records,
            TemplateBlob(Bytes::from(snapshot)),
            material,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_run(
        &self,
        id: &BatchId,
        view: &RunView,
        plan: &PackPlan,
        initial: BatchState,
        material: Arc<PackMaterial>,
        secrets: bool,
        user_started: bool,
    ) -> Result<PackRun, BatchError> {
        // Chunks from the entries the material holds (the stored form).
        let mut inputs: Vec<ChunkInput> = Vec::new();
        {
            let st = lock(&material.entries);
            for (n, e) in st.iter() {
                let mem = &view.members[e.member as usize];
                inputs.push(ChunkInput {
                    entry_no: *n,
                    snapshot: mem.snapshot,
                    printer: mem.printer.clone(),
                    secret: e.secret,
                    copies: e.copies,
                    bytes: record_bytes(&e.record).saturating_mul(e.copies as usize),
                });
            }
        }
        let chunks = build_chunks(&inputs)?;
        let mut lanes: BTreeMap<u32, Lane> = BTreeMap::new();
        let plain: Vec<Chunk> = chunks
            .iter()
            .map(|c| {
                let mem = view
                    .members
                    .iter()
                    .find(|m| m.printer == *c.printer() && m.snapshot == c.snapshot());
                if let Some(m) = mem {
                    lanes.insert(c.chunk().chunk_no, Lane::new(m.lane, m.media));
                }
                c.chunk().clone()
            })
            .collect();
        let mut setup = RunnerSetup::new(id.clone(), plan.render_time(), true, secrets);
        setup.window = self.inner.config.window;
        setup.max_consecutive_chunk_failures = self.inner.config.max_consecutive_chunk_failures;
        setup.auto_resume = self.inner.config.auto_resume;
        setup.chunk_size = MAX_LABELS_PER_CHUNK;
        setup.max_attempts = self.inner.config.max_attempts;
        let host = self.host(Some(Arc::clone(&material)), user_started);
        let runner =
            Runner::new(self.inner.store.clone(), host, setup, plain, initial)?.with_lanes(&lanes);
        let shares = shares_of(
            &view.printers,
            &sizes_of(view),
            chunks.iter().map(|c| {
                let l = lanes.get(&c.chunk().chunk_no).copied().unwrap_or_default();
                (l, u64::from(c.chunk().labels))
            }),
        );
        Ok(PackRun {
            inner: Arc::new(RunInner {
                id: id.clone(),
                title: plan.title().to_owned(),
                secrets,
                shares,
                printers: view.printers.clone(),
                sizes: sizes_of(view),
                counter: view.templates.iter().any(crate::plan::has_counter),
                mat: Some(material),
                runner: tokio::sync::Mutex::new(runner),
                // A secret run waits from the moment it exists, unless it starts at once.
                waiting_since: Mutex::new(secrets.then(Instant::now)),
                manager: self.inner.manager.clone(),
            }),
        })
    }

    // ---- restart --------------------------------------------------------------------

    /// Recover the pack runs a restart left behind: each unfinished run is read from
    /// its own snapshot and records, never from a live template. A run with secrets has no
    /// records: its unfinished entries become `Interrupted` and it ends. Others are paused
    /// with reason `restart` until a person resumes them (or `Pending`, still waiting for its
    /// release). A run whose files are missing or altered, or whose rows do not fit them, is
    /// set to `Failed` with `E_JOURNAL` and nothing of it is sent; any other fault leaves it
    /// untouched for the next start.
    ///
    /// Call it once at start, before or after [`CoreStore::recover`] for plain batches.
    ///
    /// # Errors
    /// `Core` when the journal cannot be read.
    pub async fn recover(&self) -> Result<PackRecovery, BatchError> {
        let mut out = PackRecovery::default();
        for rec in self
            .inner
            .store
            .log()
            .load_unfinished()
            .await
            .map_err(core)?
        {
            if rec.kind != BatchKind::Pack {
                continue;
            }
            let id = rec.id.clone();
            match self.load_record(rec, true).await {
                Ok(run) => out.loaded.push(run),
                Err(Fault::Proven) => {
                    self.inner
                        .store
                        .log()
                        .set_state(
                            &id,
                            reyin_core::batch_log::BatchState::Failed,
                            None,
                            Some(ErrorCode::EJournal),
                        )
                        .await
                        .map_err(core)?;
                    out.failed.push(id);
                }
                Err(Fault::Other(BatchError::Core(e))) if e.code == ErrorCode::EInternal => {
                    return Err(BatchError::Core(e));
                }
                Err(Fault::Other(_)) => out.deferred.push(id),
            }
        }
        Ok(out)
    }

    /// What may still become of a chunk job core holds or paused, when the run `id` it belongs
    /// to is not among the pack runs loaded here. It only reads: a plain batch is checked with
    /// its own recovery's rules, so the answer is the same whether that recovery
    /// ([`CoreStore::recover`]) ran before, runs later or never runs. `values_lost` says that
    /// core holds a job of the run because its secret values were not kept.
    pub(crate) async fn part_fate(&self, id: &str, values_lost: bool) -> PartFate {
        use reyin_core::batch_log::BatchState as Stored;
        let Ok(batch) = id.parse::<BatchId>() else {
            return PartFate::Lost;
        };
        let rec = match self.inner.store.log().info(id).await {
            Ok(rec) => rec,
            // The journal's clean-up removes old ended batches, never their jobs.
            Err(e) if e.code == ErrorCode::EBatchNotFound => return PartFate::Lost,
            Err(_) => return PartFate::MayRecover,
        };
        let open = matches!(
            rec.state,
            Stored::Pending | Stored::Running | Stored::Paused
        );
        // An ended or stopping run sends nothing more, and lost values cannot be sent.
        if !open || values_lost {
            return PartFate::Lost;
        }
        // An open pack run that is not loaded was put off until the next start.
        if rec.kind == BatchKind::Pack {
            return PartFate::MayRecover;
        }
        // Core still has the values, so the batch runs in this process, beside the queue. It
        // has no records on disk to check.
        if rec.contains_secrets {
            return PartFate::Printable;
        }
        match self
            .inner
            .store
            .load_batch(&batch, &self.inner.config)
            .await
        {
            Ok(_) => PartFate::Printable,
            // Its files cannot be trusted: recovery fails such a batch.
            Err(BatchError::Store(_)) => PartFate::Lost,
            Err(_) => PartFate::MayRecover,
        }
    }

    /// Load one run by id, whatever its state: the way to retry a finished run after a
    /// restart. Nothing is changed in the journal.
    ///
    /// # Errors
    /// `Unknown` for another kind of batch, `Store` when the stored files are not
    /// trustworthy, `Core` for journal errors.
    pub async fn load(&self, id: &BatchId) -> Result<PackRun, BatchError> {
        if let Some(r) = self.run(id) {
            return Ok(r);
        }
        let rec = self
            .inner
            .store
            .log()
            .info(id.as_str())
            .await
            .map_err(core)?;
        if rec.kind != BatchKind::Pack {
            return Err(BatchError::Unknown);
        }
        self.load_record(rec, false).await.map_err(|f| match f {
            Fault::Proven => store_err("the stored files or rows of this run cannot be trusted"),
            Fault::Other(e) => e,
        })
    }

    async fn load_record(&self, rec: BatchRecord, recovering: bool) -> Result<PackRun, Fault> {
        let log = self.inner.store.log();
        let id: BatchId = rec.id.parse().map_err(|_| Fault::Proven)?;
        if let Some(run) = self.run(&id) {
            return Ok(run);
        }
        let mut rows: Vec<BatchRowRecord> = Vec::new();
        let mut from = None;
        loop {
            let page = log
                .rows(
                    &rec.id,
                    RowFilter {
                        states: Vec::new(),
                        from_row: from,
                        limit: 1000,
                    },
                )
                .await
                .map_err(|e| Fault::Other(core(e)))?;
            let last = page.last().map(|r| r.row_no);
            let full = page.len() == 1000;
            rows.extend(page);
            match (full, last) {
                (true, Some(n)) => from = Some(n + 1),
                _ => break,
            }
        }
        let snapshot = log
            .read_template_checked(&rec)
            .await
            .map_err(Fault::from_file)?;
        let manifest: Manifest = serde_json::from_slice(&snapshot).map_err(|_| Fault::Proven)?;
        if manifest.format != MANIFEST_FORMAT || manifest.version != 1 {
            return Err(Fault::Proven);
        }
        let members = members_of(&manifest).map_err(|_| Fault::Proven)?;
        let ready = ready_of(&rows);
        let mut spool_bytes_read = 0u64;
        let stored = if rec.contains_secrets {
            None
        } else {
            let bytes = log
                .read_records_checked(&rec)
                .await
                .map_err(Fault::from_file)?;
            spool_bytes_read = bytes.len() as u64;
            Some(parse_entries(&bytes, members.len()).map_err(|_| Fault::Proven)?)
        };
        let chunks = match &stored {
            Some(s) => chunks_from_records(&members, &manifest, &rec, &ready, s),
            None => chunks_from_journal(&rec, &ready),
        }
        .map_err(|_| Fault::Proven)?;
        let mut setup = RunnerSetup::new(id.clone(), rec.render_time, true, rec.contains_secrets);
        setup.window = self.inner.config.window;
        setup.max_consecutive_chunk_failures = self.inner.config.max_consecutive_chunk_failures;
        setup.auto_resume = self.inner.config.auto_resume;
        setup.chunk_size = MAX_LABELS_PER_CHUNK;
        setup.max_attempts = self.inner.config.max_attempts;
        let state = from_core_state(rec.state);
        let recovered = RecoveredBatch::new(
            state,
            parse_reason(rec.pause_reason.as_deref()),
            chunks.iter().map(|c| c.0.clone()).collect(),
        )
        .with_last_chunk(rec.last_chunk);
        let material = stored.map(|s| {
            Arc::new(PackMaterial {
                spool_bytes: spool_bytes_read,
                options: serde_json::from_str::<StoredOptions>(&rec.options_json)
                    .ok()
                    .and_then(|o| serde_json::from_value(o.options).ok())
                    .unwrap_or_default(),
                title: rec.title.clone(),
                reprint_safe: serde_json::from_str::<StoredOptions>(&rec.options_json)
                    .is_ok_and(|o| o.reprint_safe),
                templates: manifest.templates.clone(),
                members: members.clone(),
                entries: Mutex::new(s),
            })
        });
        // A restart is never a person's start: unattended.
        let host = self.host(material.clone(), false);
        let runner = Runner::recover(self.inner.store.clone(), host, setup, recovered)
            .await
            .map_err(Fault::Other)?;
        let printers: Vec<PrinterId> = manifest.printers.iter().cloned().map(PrinterId).collect();
        let shares = shares_of(
            &printers,
            &manifest.sizes,
            chunks
                .iter()
                .filter(|c| !c.0.retry)
                .map(|c| (c.0.lane, u64::from(c.0.chunk.labels))),
        );
        let run = PackRun {
            inner: Arc::new(RunInner {
                id: id.clone(),
                title: rec.title.clone(),
                secrets: rec.contains_secrets,
                shares,
                printers,
                sizes: manifest.sizes.clone(),
                counter: manifest.templates.iter().any(crate::plan::has_counter),
                mat: material,
                runner: tokio::sync::Mutex::new(runner),
                waiting_since: Mutex::new(None),
                manager: self.inner.manager.clone(),
            }),
        };
        let _ = recovering;
        lock(&self.inner.runs).insert(id.to_string(), run.clone());
        Ok(run)
    }
}

fn view_member_index(view: &RunView, m: &RunMember) -> usize {
    view.members
        .iter()
        .position(|x| x.id == m.id)
        .unwrap_or(usize::MAX)
}

fn sizes_of(view: &RunView) -> Vec<MediaSize> {
    let mut sizes: Vec<MediaSize> = Vec::new();
    for m in &view.members {
        let s = view.templates[m.snapshot].media.size;
        if sizes.len() <= m.media as usize {
            sizes.resize(m.media as usize + 1, s);
        }
        sizes[m.media as usize] = s;
    }
    sizes
}

/// What each printer takes from the chunks `(lane, labels)`, in chunk order.
fn shares_of(
    printers: &[PrinterId],
    sizes: &[MediaSize],
    chunks: impl Iterator<Item = (Lane, u64)>,
) -> Vec<PrinterShare> {
    let mut out: Vec<Option<PrinterShare>> = vec![None; printers.len()];
    for (lane, labels) in chunks {
        let (Some(p), Some(size)) = (
            printers.get(lane.id as usize),
            sizes.get(lane.media as usize),
        ) else {
            continue;
        };
        match &mut out[lane.id as usize] {
            Some(s) => {
                s.prints += labels;
                s.last_media = *size;
            }
            slot @ None => {
                *slot = Some(PrinterShare {
                    printer: p.clone(),
                    prints: labels,
                    first_media: *size,
                    last_media: *size,
                });
            }
        }
    }
    out.into_iter().flatten().collect()
}

// ---- reading a stored run back --------------------------------------------------------------

enum Fault {
    Proven,
    Other(BatchError),
}

impl Fault {
    fn from_file(f: reyin_core::batch_log::StoredFileFault) -> Self {
        match f {
            reyin_core::batch_log::StoredFileFault::Integrity(_) => Fault::Proven,
            reyin_core::batch_log::StoredFileFault::Unavailable(e) => Fault::Other(core(e)),
            other => Fault::Other(core(other.into_error())),
        }
    }
}

fn members_of(m: &Manifest) -> Result<Vec<RunMember>, BatchError> {
    let bad = || store_err("the pack snapshot is not consistent");
    if m.members.is_empty() || m.templates.is_empty() {
        return Err(bad());
    }
    m.members
        .iter()
        .map(|x| {
            if x.snapshot >= m.templates.len()
                || (x.lane as usize) >= m.printers.len()
                || (x.media as usize) >= m.sizes.len()
                || m.printers.get(x.lane as usize) != Some(&x.printer)
            {
                return Err(bad());
            }
            Ok(RunMember {
                id: x.id.clone(),
                printer: PrinterId(x.printer.clone()),
                snapshot: x.snapshot,
                lane: x.lane,
                media: x.media,
                prompts: x.prompts.clone(),
            })
        })
        .collect()
}

/// Parse the records file: ascending entry numbers, members and copies in range. The message
/// never quotes a line.
fn parse_entries(bytes: &[u8], members: usize) -> Result<BTreeMap<u32, MatEntry>, BatchError> {
    let bad = |why: &str| store_err(&format!("records file: {why}"));
    let mut out = BTreeMap::new();
    let mut prev = 0u32;
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let e: StoredEntry =
            serde_json::from_slice(line).map_err(|_| bad("a line is not an entry"))?;
        if e.entry == 0 || e.entry <= prev {
            return Err(bad("entries are not ascending"));
        }
        if (e.member as usize) >= members {
            return Err(bad("a member is out of range"));
        }
        if !(1..=MAX_COPIES).contains(&e.copies) {
            return Err(bad("copies out of range"));
        }
        prev = e.entry;
        out.insert(
            e.entry,
            MatEntry {
                member: e.member,
                copies: e.copies,
                secret: false,
                wiped: false,
                record: e.values,
            },
        );
    }
    Ok(out)
}

type Recovered = Vec<(RecoveredChunk, ())>;

/// Rebuild the planned chunks from the stored records by the same builder, and the chunks
/// retries made from the journal's rows.
fn chunks_from_records(
    members: &[RunMember],
    manifest: &Manifest,
    rec: &BatchRecord,
    ready: &[&BatchRowRecord],
    stored: &BTreeMap<u32, MatEntry>,
) -> Result<Vec<(RecoveredChunk, ())>, BatchError> {
    let _ = (manifest, rec);
    let mismatch = || store_err("stored rows do not match the records file");
    if stored.len() != ready.len() {
        return Err(mismatch());
    }
    let inputs: Vec<ChunkInput> = stored
        .iter()
        .map(|(n, e)| {
            let m = &members[e.member as usize];
            ChunkInput {
                entry_no: *n,
                snapshot: m.snapshot,
                printer: m.printer.clone(),
                secret: false,
                copies: e.copies,
                bytes: record_bytes(&e.record).saturating_mul(e.copies as usize),
            }
        })
        .collect();
    let planned = build_chunks(&inputs)?;
    let planned_last = planned.len() as u32;
    let by_row: BTreeMap<u32, &BatchRowRecord> = ready.iter().map(|r| (r.row_no, *r)).collect();
    let lane_of = |entry: u32| -> Lane {
        stored
            .get(&entry)
            .map(|e| {
                let m = &members[e.member as usize];
                Lane::new(m.lane, m.media)
            })
            .unwrap_or_default()
    };
    let mut out: Recovered = Vec::new();
    for pc in &planned {
        let chunk = pc.chunk().clone();
        let mut states = Vec::new();
        let mut attempts = Vec::new();
        let mut gone = Vec::new();
        let mut job: Option<JobId> = None;
        for n in &chunk.rows {
            let row = by_row.get(n).ok_or_else(mismatch)?;
            let taken = match row.chunk_no {
                None => false,
                Some(c) if c == chunk.chunk_no => false,
                Some(c) if c > planned_last => true,
                Some(_) => return Err(mismatch()),
            };
            if !taken {
                job = job.or(row.job);
            }
            states.push(from_core_row(row));
            attempts.push(row.attempts);
            gone.push(taken);
        }
        let lane = lane_of(chunk.rows[0]);
        out.push((
            RecoveredChunk::new(chunk, job, states)
                .with_attempts(attempts)
                .with_superseded(gone)
                .with_lane(lane),
            (),
        ));
    }
    let mut groups: BTreeMap<u32, Vec<&BatchRowRecord>> = BTreeMap::new();
    for row in ready {
        if let Some(c) = row.chunk_no.filter(|c| *c > planned_last) {
            groups.entry(c).or_default().push(row);
        }
    }
    for (no, mut rows) in groups {
        rows.sort_unstable_by_key(|r| r.row_no);
        let mut chunk = Chunk {
            chunk_no: no,
            rows: Vec::with_capacity(rows.len()),
            labels: 0,
            row_copies: Vec::with_capacity(rows.len()),
            record_bytes: 0,
        };
        for r in &rows {
            let e = stored.get(&r.row_no).ok_or_else(mismatch)?;
            chunk.rows.push(r.row_no);
            chunk.row_copies.push(e.copies);
            chunk.labels = chunk.labels.saturating_add(e.copies);
            chunk.record_bytes = chunk
                .record_bytes
                .saturating_add(record_bytes(&e.record).saturating_mul(e.copies as usize));
        }
        let lane = lane_of(rows[0].row_no);
        let job = rows.iter().find_map(|r| r.job);
        let states = rows.iter().map(|r| from_core_row(r)).collect();
        out.push((
            RecoveredChunk::new(chunk, job, states)
                .with_attempts(rows.iter().map(|r| r.attempts).collect())
                .with_lane(lane)
                .from_retry(),
            (),
        ));
    }
    Ok(out)
}

/// A run with secrets has no records: its chunks come from the journal's rows alone. Their
/// entries are never sent again (they become `Interrupted`), so only the shape matters.
fn chunks_from_journal(
    rec: &BatchRecord,
    ready: &[&BatchRowRecord],
) -> Result<Vec<(RecoveredChunk, ())>, BatchError> {
    let mut grouped: BTreeMap<u32, Vec<&BatchRowRecord>> = BTreeMap::new();
    let mut unqueued: Vec<&BatchRowRecord> = Vec::new();
    for r in ready {
        match r.chunk_no {
            Some(n) => grouped.entry(n).or_default().push(r),
            None => unqueued.push(*r),
        }
    }
    let mut out: Recovered = Vec::new();
    let mut highest = 0u32;
    for (no, rows) in grouped {
        let chunk = Chunk {
            chunk_no: no,
            rows: rows.iter().map(|r| r.row_no).collect(),
            labels: rows.len() as u32,
            row_copies: vec![1; rows.len()],
            record_bytes: 0,
        };
        let retry = rows.first().is_some_and(|r| r.row_no <= highest);
        highest = highest.max(rows.last().map_or(0, |r| r.row_no));
        let job = rows.iter().find_map(|r| r.job);
        let states = rows.iter().map(|r| from_core_row(r)).collect();
        let c = RecoveredChunk::new(chunk, job, states)
            .with_attempts(rows.iter().map(|r| r.attempts).collect());
        out.push((if retry { c.from_retry() } else { c }, ()));
    }
    if !unqueued.is_empty() {
        let planned: Vec<crate::PlannedRow> = unqueued
            .iter()
            .map(|r| crate::PlannedRow::new(r.row_no, 0))
            .collect();
        let base = out
            .last()
            .map_or(0, |c| c.0.chunk.chunk_no)
            .max(rec.last_chunk);
        for mut chunk in crate::plan_chunks(&planned, 1, MAX_LABELS_PER_CHUNK)? {
            chunk.chunk_no += base;
            let states: Vec<RowState> = chunk
                .rows
                .iter()
                .map(|n| {
                    unqueued
                        .iter()
                        .find(|r| r.row_no == *n)
                        .map_or(RowState::Pending, |r| from_core_row(r))
                })
                .collect();
            let attempts = chunk
                .rows
                .iter()
                .map(|n| {
                    unqueued
                        .iter()
                        .find(|r| r.row_no == *n)
                        .map_or(0, |r| r.attempts)
                })
                .collect();
            out.push((
                RecoveredChunk::new(chunk, None, states).with_attempts(attempts),
                (),
            ));
        }
    }
    Ok(out)
}

/// What each printer would take from `plan`, for a queue item that has not started.
pub(crate) fn plan_shares(plan: &PackPlan) -> (Vec<PrinterShare>, bool) {
    let mut out: Vec<PrinterShare> = Vec::new();
    for c in plan.chunks() {
        let Some(t) = plan.snapshot(c.snapshot()) else {
            continue;
        };
        let size = t.media.size;
        let labels = u64::from(c.chunk().labels);
        match out.iter_mut().find(|s| &s.printer == c.printer()) {
            Some(s) => {
                s.prints += labels;
                s.last_media = size;
            }
            None => out.push(PrinterShare {
                printer: c.printer().clone(),
                prints: labels,
                first_media: size,
                last_media: size,
            }),
        }
    }
    let counter = (0..)
        .map_while(|i| plan.snapshot(i))
        .any(crate::plan::has_counter);
    (out, counter)
}
