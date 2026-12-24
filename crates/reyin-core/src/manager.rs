//! The [`Manager`]: registry of printers, driver/transport injection, the
//! discovery task and startup reload.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};

use reyin_model::device::DeviceProfile;
use reyin_model::driver::Driver;
use reyin_model::event::{Event, JobState, PauseReason};
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::transport::{DeviceAddress, DeviceEvent, DiscoveredDevice, TransportProvider};
use reyin_model::{Error, ErrorCode};

use reyin_profiles::Catalog;

use crate::ResumePolicyDefaults;
use crate::actor::{self, Command};
use crate::bus::EventBus;
use crate::identify;
use crate::journal::{self, PrinterRow};
use crate::submit::{DiscoveryResult, Job, JobFilter, JobInfo, Printer, PrinterInfo};

/// Default poll intervals (spec: 10 s USB, 30 s BLE).
const POLL_USB: Duration = Duration::from_secs(10);
const POLL_BLE: Duration = Duration::from_secs(30);
/// Terminal jobs are pruned after 7 days (spec; configurable per builder).
const PRUNE_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Shared state behind every handle.
pub(crate) struct Inner {
    /// Set by `shutdown`: no actor may start afterwards, because the data
    /// directory lock is released and another manager may own the queue.
    pub(crate) closed: std::sync::atomic::AtomicBool,
    pub(crate) shared: std::sync::Arc<journal::Shared>,
    pub(crate) bus: EventBus,
    /// Wakes actors when the last `Inner` is dropped, so a manager that is only
    /// dropped stops its actors and releases the data-dir lock without an
    /// explicit `shutdown`.
    pub(crate) stop: tokio::sync::watch::Sender<bool>,
    pub(crate) drivers: Vec<Arc<dyn Driver>>,
    pub(crate) providers: Vec<Arc<dyn TransportProvider>>,
    pub(crate) catalog: Catalog,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) poll_usb: Duration,
    pub(crate) poll_ble: Duration,
    pub(crate) resume_policy: ResumePolicyDefaults,
    /// `None` means PDF input is off (the default, SE-AR1).
    #[cfg(feature = "pdf")]
    pub(crate) pdf_backend: Option<Arc<dyn reyin_pdf::PdfBackend>>,
    pub(crate) actors: Mutex<HashMap<PrinterId, mpsc::Sender<Command>>>,
    lifecycle: Mutex<HashMap<PrinterId, Weak<tokio::sync::Mutex<()>>>>,
    #[cfg(test)]
    pub(crate) teardown_gate: Mutex<Option<actor::TeardownGate>>,
    /// Makes every attempt's producer stop at this point (SE-3 M3 tests).
    #[cfg(test)]
    pub(crate) producer_fault: Mutex<Option<crate::pipeline::ProducerFault>>,
    /// Moves the wall clock that pause expiry is measured against, so a test ages a
    /// paused job without waiting a day.
    #[cfg(test)]
    pub(crate) clock_skew: Mutex<time::Duration>,
    /// Documents of `contains_secrets` jobs, kept in memory only.
    pub(crate) secrets: Mutex<HashMap<JobId, Bytes>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Unblock actors waiting on their mailbox; they then see the weak
        // manager gone and exit, dropping the journal handle and its lock.
        let _ = self.stop.send(true);
    }
}

impl Inner {
    /// Serialize registration, actor lookup and forgetting for one identity.
    /// Weak entries do not retain every printer ever seen by a long-lived manager.
    pub(crate) async fn lifecycle(&self, id: &PrinterId) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = crate::error::lock(&self.lifecycle);
            gates.retain(|_, gate| gate.strong_count() != 0);
            if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
                gate
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                gates.insert(id.clone(), Arc::downgrade(&gate));
                gate
            }
        };
        gate.lock_owned().await
    }

    pub(crate) async fn profile_and_driver(
        &self,
        id: &PrinterId,
    ) -> Result<(DeviceProfile, Arc<dyn Driver>), Error> {
        let row = self.shared.journal.printer_row(id).await?;
        let profile = self
            .catalog
            .device(&row.profile_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EProfileNotFound,
                    format!("no such profile: {}", row.profile_id),
                )
            })?;
        let driver = self
            .drivers
            .iter()
            .find(|d| d.id() == profile.driver)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EDriverNotFound,
                    format!("no driver registered for profile {}", row.profile_id),
                )
            })?;
        Ok((profile, driver))
    }
}

/// The counter values a template's next label will take, as journaled
/// (counter name to next value). Empty when the template has no counter state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CounterSnapshot {
    /// The next value of each counter.
    pub next: std::collections::BTreeMap<String, i64>,
}

/// Something with a place in the print queue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueueItem {
    /// A job submitted held.
    Job(JobId),
    /// A batch or label pack run, by batch id.
    Batch(String),
}

/// A transport provider whose discovery pass failed ([`Manager::discover_tolerant`]).
#[derive(Debug)]
pub struct ProviderFailure {
    /// The provider's link kind.
    pub kind: reyin_model::transport::TransportKind,
    /// Why its pass failed.
    pub error: Error,
}

/// The engine entry point; cheap to clone.
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

impl Manager {
    /// Start configuring a manager.
    pub fn builder() -> ManagerBuilder {
        ManagerBuilder::default()
    }

    /// Whether this manager accepts PDF documents: only when the host turned PDF
    /// input on by installing a backend ([`ManagerBuilder::pdf_backend`]).
    #[must_use]
    pub fn pdf_input(&self) -> bool {
        #[cfg(feature = "pdf")]
        return self.inner.pdf_backend.is_some();
        #[cfg(not(feature = "pdf"))]
        false
    }

    /// Discover printers: one pass over every transport provider, identifying
    /// each device and recording it in the journal.
    pub async fn discover(&self, timeout: Duration) -> Result<Vec<PrinterInfo>, Error> {
        Ok(self
            .discover_with_candidates(timeout)
            .await?
            .into_iter()
            .map(|result| result.printer)
            .collect())
    }

    /// Discover once and return owned identification hints with each printer.
    ///
    /// Uses the same scan and identification path as [`Self::discover`]. Candidate
    /// snapshots do not select profiles and are not persisted in the journal.
    pub async fn discover_with_candidates(
        &self,
        timeout: Duration,
    ) -> Result<Vec<DiscoveryResult>, Error> {
        let (found, failures) = self.discover_each(timeout, true).await?;
        debug_assert!(failures.is_empty());
        Ok(found)
    }

    /// Discover once, tolerating providers that fail: each provider whose pass fails is
    /// reported in the second list (its kind and error) and the pass continues with the
    /// others. A journal error still fails the whole call.
    pub async fn discover_tolerant(
        &self,
        timeout: Duration,
    ) -> Result<(Vec<PrinterInfo>, Vec<ProviderFailure>), Error> {
        let (found, failures) = self.discover_each(timeout, false).await?;
        Ok((found.into_iter().map(|r| r.printer).collect(), failures))
    }

    /// How many transport providers this manager runs.
    #[must_use]
    pub fn provider_count(&self) -> usize {
        self.inner.providers.len()
    }

    async fn discover_each(
        &self,
        timeout: Duration,
        strict: bool,
    ) -> Result<(Vec<DiscoveryResult>, Vec<ProviderFailure>), Error> {
        let mut found = Vec::new();
        let mut failures = Vec::new();
        for provider in &self.inner.providers {
            let devices = match provider.discover(timeout).await {
                Ok(devices) => devices,
                Err(e) => {
                    let error = Error::retryable(
                        ErrorCode::EPrinterOffline,
                        format!("discovery failed: {e}"),
                    );
                    if strict {
                        return Err(error);
                    }
                    failures.push(ProviderFailure {
                        kind: provider.kind(),
                        error,
                    });
                    continue;
                }
            };
            for device in devices {
                if let Some(info) = self.record_device(&device).await? {
                    found.push(DiscoveryResult {
                        printer: info,
                        ids: device.ids.clone(),
                        candidates: identify::identification_candidates(
                            &device.ids,
                            &self.inner.catalog,
                        ),
                    });
                }
            }
        }
        Ok((found, failures))
    }

    /// All known printers: journal rows (present or not).
    pub async fn printers(&self) -> Vec<PrinterInfo> {
        match self.inner.shared.journal.printers().await {
            Ok(rows) => rows.into_iter().map(PrinterInfo::from).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// A printer handle, connecting (spawning the actor) on demand.
    pub async fn printer(&self, id: &PrinterId) -> Result<Printer, Error> {
        actor::ensure_actor(&self.inner, id).await?;
        Ok(Printer {
            id: id.clone(),
            inner: Arc::clone(&self.inner),
        })
    }

    /// Whether this printer can print the media of `doc` with `options`, by the rule
    /// [`Printer::preflight_label`] applies first: the options and media size the driver
    /// offers, and stock no wider than the head. It checks no element, symbol or text.
    ///
    /// Unlike [`Manager::printer`] it never connects: it reads the printer's journal row
    /// (settings and loaded media) and the profile catalog, starts no actor, opens no
    /// transport, moves no counter and creates no job.
    ///
    /// # Errors
    /// - `E_UNSUPPORTED_OPTION`: the printer cannot print this media (the verdict).
    /// - `E_NOT_FOUND`, `E_PROFILE_NOT_FOUND`, `E_DRIVER_NOT_FOUND`: the printer, its profile or
    ///   its driver is unknown, so the answer cannot be given; this is not a verdict.
    #[cfg(feature = "render")]
    pub async fn media_fits(
        &self,
        id: &PrinterId,
        doc: &reyin_model::label::LabelDocument,
        options: &reyin_model::options::PrintOptions,
    ) -> Result<(), Error> {
        self.inner.media_check(id, doc, options).await.map(|_| ())
    }

    /// Register a printer by hand at a known address with a known profile.
    ///
    /// If discovery already recorded a printer at the same address (its id is
    /// derived from the serial/vendor), that row is updated instead of adding a
    /// second one.
    pub async fn add_manual(
        &self,
        addr: DeviceAddress,
        profile_id: &str,
    ) -> Result<PrinterInfo, Error> {
        if addr.address.trim().is_empty() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "address must not be empty",
            ));
        }
        // USB/BT/BLE/simulator store the transport prefix in the address; a bare
        // serial/MAC would register a row no transport can open. TCP is bare
        // host:port. Keep this in sync with the CLI/daemon/FFI surfaces.
        let prefix = match addr.kind {
            reyin_model::transport::TransportKind::Usb => Some("usb:"),
            reyin_model::transport::TransportKind::Sim => Some("sim:"),
            reyin_model::transport::TransportKind::BtClassic => Some("bt:"),
            reyin_model::transport::TransportKind::Ble => Some("ble:"),
            reyin_model::transport::TransportKind::Tcp => None,
        };
        if let Some(prefix) = prefix
            && !addr.address.starts_with(prefix)
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("address for {:?} must start with {prefix:?}", addr.kind),
            ));
        }
        let profile = self
            .inner
            .catalog
            .device(profile_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EProfileNotFound,
                    format!("no such profile: {profile_id}"),
                )
            })?;
        // Discovery ids are serial/vendor based and manual ids are
        // `{kind}:{address}`, so match an existing row by address first.
        let rows = self.inner.shared.journal.printers().await?;
        let existing_id = rows
            .iter()
            .find(|row| row.address == addr)
            .map(|row| row.id.clone());
        let id = existing_id.unwrap_or_else(|| {
            PrinterId(format!(
                "{}:{}",
                serde_json::to_string(&addr.kind)
                    .map(|s| s.trim_matches('"').to_string())
                    .unwrap_or_else(|_| "unknown".into()),
                addr.address
            ))
        });
        let _lifecycle = self.inner.lifecycle(&id).await;
        let existing = self.inner.shared.journal.printer_row(&id).await.ok();
        let name = existing
            .as_ref()
            .map(|r| r.name.clone())
            .unwrap_or_else(|| format!("{} {}", profile.vendor, profile.model));
        let serial = existing.as_ref().and_then(|r| r.serial.clone());
        let settings = existing
            .as_ref()
            .map(|r| r.settings.clone())
            .unwrap_or_default();
        let created = existing
            .as_ref()
            .map_or_else(OffsetDateTime::now_utc, |r| r.created);
        let row = PrinterRow {
            id: id.clone(),
            name,
            profile_id: profile_id.to_string(),
            address: addr,
            serial,
            settings,
            resume_policy: self.inner.resume_policy,
            created,
            last_seen: Some(OffsetDateTime::now_utc()),
            needs_setup: false,
        };
        self.inner.shared.journal.upsert_printer(&row).await?;
        self.inner
            .bus
            .publish(Event::PrinterAdded { id: id.clone() });
        Ok(PrinterInfo::from(row))
    }

    /// Remove a printer and its queued jobs after its actor has stopped.
    /// Once polled, cleanup continues even if the caller drops its future.
    pub async fn forget(&self, id: &PrinterId) -> Result<(), Error> {
        // Once started, forgetting must finish even if its caller drops the future:
        // releasing the gate before journal deletion would race re-registration.
        let manager = self.clone();
        let id = id.clone();
        self.inner
            .runtime
            .spawn(async move { manager.forget_inner(&id).await })
            .await
            .map_err(|e| crate::error::internal(format!("forget task failed: {e}")))?
    }

    async fn forget_inner(&self, id: &PrinterId) -> Result<(), Error> {
        let _lifecycle = self.inner.lifecycle(id).await;
        self.stop_actor(id).await;
        // Drop any spooled documents of its jobs.
        let mut filter = JobFilter {
            printer: Some(id.clone()),
            ..Default::default()
        };
        filter.limit = 0;
        if let Ok(jobs) = self.inner.shared.journal.jobs(&filter).await {
            for job in jobs {
                self.inner.shared.spool.remove(job.id).await;
                crate::error::lock(&self.inner.secrets).remove(&job.id);
            }
        }
        let batches = self.inner.shared.journal.delete_printer(id).await?;
        for batch in batches {
            self.inner.shared.spool.remove_batch_dir(&batch).await;
        }
        self.inner
            .bus
            .publish(Event::PrinterRemoved { id: id.clone() });
        Ok(())
    }

    /// Move the wall clock that pause expiry is checked against (tests only).
    #[cfg(test)]
    pub(crate) fn skew_clock(&self, by: time::Duration) {
        *crate::error::lock(&self.inner.clock_skew) = by;
    }

    /// Subscribe to engine events.
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<Event> {
        self.inner.bus.subscribe()
    }

    /// A job handle by id.
    pub async fn job(&self, id: &JobId) -> Result<Job, Error> {
        self.inner.shared.journal.job(id).await?;
        Ok(Job {
            id: *id,
            inner: Arc::clone(&self.inner),
        })
    }

    /// Filtered job list.
    pub async fn jobs(&self, filter: JobFilter) -> Result<Vec<JobInfo>, Error> {
        self.inner.shared.journal.jobs(&filter).await
    }

    /// The batch log: the narrow, template-agnostic API over the journal's
    /// batch tables and the batch spool (spec CORE-4). It bypasses the printer
    /// actors and writes through the journal thread.
    pub fn batch_log(&self) -> crate::batch_log::BatchLog {
        crate::batch_log::BatchLog {
            inner: Arc::clone(&self.inner),
        }
    }

    /// The journaled counter state of a template, read with one `SELECT`: it
    /// allocates nothing and writes nothing (spec CORE-8). A template that
    /// never printed a counter has an empty snapshot. Counters are allocated
    /// at submit, so the values a later job gets can differ from what this
    /// returns if another job prints the same template in between.
    pub async fn peek_counters(&self, template_id: &str) -> Result<CounterSnapshot, Error> {
        let template_id = template_id.to_owned();
        self.inner
            .shared
            .journal
            .call(move |c| {
                use rusqlite::OptionalExtension as _;
                let stored: Option<String> = c
                    .query_row(
                        "SELECT next_json FROM label_counters WHERE template_id = ?1",
                        [&template_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(crate::error::from_sqlite)?;
                let next = match stored {
                    Some(json) => serde_json::from_str(&json)
                        .map_err(|_| crate::error::journal("invalid counter state"))?,
                    None => std::collections::BTreeMap::new(),
                };
                Ok(CounterSnapshot { next })
            })
            .await
    }

    /// Held jobs in print-queue order: by `queue_seq`, then those without one
    /// by creation time. A job submitted held without a sequence is given the
    /// next one at submit (spec CORE-Q1).
    pub async fn held_jobs(&self) -> Result<Vec<JobInfo>, Error> {
        let rows = self
            .inner
            .shared
            .journal
            .call(journal::queries::held_jobs)
            .await?;
        Ok(rows.into_iter().map(JobInfo::from).collect())
    }

    /// Set the position of a held job or a batch in the print queue.
    pub async fn set_queue_seq(&self, item: &QueueItem, seq: i64) -> Result<(), Error> {
        match item {
            QueueItem::Job(id) => {
                let id = *id;
                self.inner
                    .shared
                    .journal
                    .call(move |c| journal::queries::set_job_queue_seq(c, &id, seq))
                    .await
            }
            QueueItem::Batch(id) => self.batch_log().set_queue_seq(id, Some(seq)).await,
        }
    }

    /// The position of a held job or a batch in the print queue, if it has one.
    pub async fn queue_seq(&self, item: &QueueItem) -> Result<Option<i64>, Error> {
        match item {
            QueueItem::Job(id) => {
                let id = *id;
                self.inner
                    .shared
                    .journal
                    .call(move |c| journal::queries::job_queue_seq(c, &id))
                    .await
            }
            QueueItem::Batch(id) => Ok(self.batch_log().info(id).await?.queue_seq),
        }
    }

    /// Stop the current actors, leaving running jobs paused in the journal.
    /// Once polled, cleanup continues even if the caller drops its future.
    pub async fn shutdown(self) -> Result<(), Error> {
        let runtime = self.inner.runtime.clone();
        runtime
            .spawn(async move { self.shutdown_inner().await })
            .await
            .map_err(|e| crate::error::internal(format!("shutdown task failed: {e}")))?
    }

    async fn shutdown_inner(&self) -> Result<(), Error> {
        // Do not drain first: forget must still find an actor whose teardown
        // is in flight. Removal and full teardown share the same identity gate.
        let ids: Vec<_> = crate::error::lock(&self.inner.actors)
            .keys()
            .cloned()
            .collect();
        for id in ids {
            let _lifecycle = self.inner.lifecycle(&id).await;
            self.stop_actor(&id).await;
        }
        // A stopped manager gives the data directory back, even while stale
        // printer or job handles are still around; those can no longer start
        // actors (`ensure_actor`), so they cannot resume jobs another manager owns.
        self.inner
            .closed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.shared.journal.release_lock();
        Ok(())
    }

    /// The caller owns the printer lifecycle gate through full teardown.
    async fn stop_actor(&self, id: &PrinterId) {
        let sender = crate::error::lock(&self.inner.actors).remove(id);
        if let Some(tx) = sender {
            let (reply, rx) = oneshot::channel();
            if tx.send(Command::Shutdown { reply }).await.is_ok() {
                let _ = rx.await;
            }
        }
    }

    /// Identify a discovered device and record it; returns its public info.
    async fn record_device(&self, device: &DiscoveredDevice) -> Result<Option<PrinterInfo>, Error> {
        // A row may already exist at this address under a different id scheme
        // (for example a manual registration): reuse it so discovery updates it
        // instead of inserting a second row.
        let rows = self.inner.shared.journal.printers().await?;
        let matched = rows
            .iter()
            .find(|row| {
                // The same address with a different serial is another device
                // (for example a swapped USB unit), so it must not reuse the row
                // or reconnect the old printer's jobs.
                row.address == device.address
                    && (row.serial.is_none()
                        || device.ids.serial.is_none()
                        || row.serial.as_deref() == device.ids.serial.as_deref())
            })
            .map(|row| row.id.clone());
        let id = matched.unwrap_or_else(|| {
            identify::stable_printer_id(
                device.ids.serial.as_deref(),
                device.ids.usb_vid.map_or("sim", |_| "usb"),
                "printer",
                &device.address,
            )
        });
        let identification = identify::identify(
            device,
            &self.inner.providers,
            &self.inner.drivers,
            &self.inner.catalog,
        )
        .await;
        let _lifecycle = self.inner.lifecycle(&id).await;
        let existing = self.inner.shared.journal.printer_row(&id).await.ok();
        // Discovery refreshes the observation (address, serial) but never
        // overrides an existing profile or setup decision, so an applied setup
        // stays in effect across scans.
        let identified_profile = identification
            .profile_id
            .clone()
            .unwrap_or_else(|| "unknown".into());
        let profile_id = existing
            .as_ref()
            .map(|r| r.profile_id.clone())
            .unwrap_or(identified_profile);
        let identified_name = if identification.name.is_empty() {
            profile_id.clone()
        } else {
            identification.name.clone()
        };
        let name = existing
            .as_ref()
            .map(|r| r.name.clone())
            .unwrap_or(identified_name);
        let serial = identification
            .serial
            .clone()
            .or_else(|| existing.as_ref().and_then(|r| r.serial.clone()));
        let needs_setup = existing
            .as_ref()
            .map_or(identification.needs_setup, |r| r.needs_setup);
        let row = PrinterRow {
            id: id.clone(),
            name,
            profile_id,
            address: device.address.clone(),
            serial,
            settings: existing
                .as_ref()
                .map(|r| r.settings.clone())
                .unwrap_or_default(),
            resume_policy: self.inner.resume_policy,
            created: existing
                .as_ref()
                .map(|r| r.created)
                .unwrap_or_else(OffsetDateTime::now_utc),
            last_seen: Some(OffsetDateTime::now_utc()),
            needs_setup,
        };
        let is_new = existing.is_none();
        self.inner.shared.journal.upsert_printer(&row).await?;
        if is_new {
            self.inner
                .bus
                .publish(Event::PrinterAdded { id: id.clone() });
        }
        // A known printer back at (possibly) a new address: wake its actor.
        let sender = crate::error::lock(&self.inner.actors).get(&id).cloned();
        if let Some(tx) = sender {
            let _ = tx
                .send(Command::DeviceBack {
                    address: device.address.clone(),
                })
                .await;
        }
        Ok(Some(PrinterInfo::from(row)))
    }
}

/// Builds a [`Manager`].
#[derive(Default)]
pub struct ManagerBuilder {
    data_dir: Option<PathBuf>,
    drivers: Vec<Arc<dyn Driver>>,
    providers: Vec<Arc<dyn TransportProvider>>,
    catalog: Option<Catalog>,
    runtime: Option<tokio::runtime::Handle>,
    resume_policy: ResumePolicyDefaults,
    poll_usb: Duration,
    poll_ble: Duration,
    #[cfg(feature = "pdf")]
    pdf_backend: Option<Arc<dyn reyin_pdf::PdfBackend>>,
}

impl ManagerBuilder {
    /// Where the journal and spool live.
    pub fn data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// Register a driver (repeatable).
    pub fn driver(mut self, d: Arc<dyn Driver>) -> Self {
        self.drivers.push(d);
        self
    }

    /// Register a transport provider (repeatable).
    pub fn transport(mut self, t: Arc<dyn TransportProvider>) -> Self {
        self.providers.push(t);
        self
    }

    /// The device/media catalog (default: built-in).
    pub fn catalog(mut self, c: Catalog) -> Self {
        self.catalog = Some(c);
        self
    }

    /// The runtime actors and discovery run on (default: `Handle::current()`).
    pub fn runtime(mut self, h: tokio::runtime::Handle) -> Self {
        self.runtime = Some(h);
        self
    }

    /// Default resume behaviour after faults.
    pub fn resume_policy(mut self, p: ResumePolicyDefaults) -> Self {
        self.resume_policy = p;
        self
    }

    /// Idle status poll intervals (defaults 10 s USB, 30 s BLE).
    pub fn poll_intervals(mut self, usb: Duration, ble: Duration) -> Self {
        self.poll_usb = usb;
        self.poll_ble = ble;
        self
    }

    /// Turn PDF input on with this backend. Without one, PDF input is off and a
    /// PDF job is refused with [`PDF_INPUT_OFF`]: every PDF
    /// engine parses untrusted bytes with no sandbox, so each host turns it on only on an explicit setting. Prefer
    /// `reyin_pdf::worker::WorkerBackend` over an in-process engine.
    #[cfg(feature = "pdf")]
    pub fn pdf_backend(mut self, b: Arc<dyn reyin_pdf::PdfBackend>) -> Self {
        self.pdf_backend = Some(b);
        self
    }

    /// Open the journal, run migrations and reload interrupted jobs.
    pub async fn build(self) -> Result<Manager, Error> {
        let data_dir = self
            .data_dir
            .unwrap_or_else(|| std::env::temp_dir().join("reyin"));
        let runtime = self.runtime.unwrap_or_else(tokio::runtime::Handle::current);
        let lock = journal::lock_data_dir(&data_dir).await?;
        let (journal, spool) = runtime
            .spawn_blocking(move || journal::Journal::open_locked(&data_dir, lock))
            .await
            .map_err(|e| crate::error::journal(format!("spawn journal opener: {e}")))??;
        let shared = journal::Shared::new(journal, spool);
        let inner = Arc::new(Inner {
            closed: std::sync::atomic::AtomicBool::new(false),
            shared: shared.clone(),
            bus: EventBus::new(),
            stop: tokio::sync::watch::channel(false).0,
            drivers: self.drivers,
            providers: self.providers,
            catalog: self.catalog.unwrap_or_else(|| Catalog::builtin().clone()),
            runtime: runtime.clone(),
            poll_usb: if self.poll_usb.is_zero() {
                POLL_USB
            } else {
                self.poll_usb
            },
            poll_ble: if self.poll_ble.is_zero() {
                POLL_BLE
            } else {
                self.poll_ble
            },
            resume_policy: self.resume_policy,
            #[cfg(feature = "pdf")]
            pdf_backend: self.pdf_backend,
            actors: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(HashMap::new()),
            #[cfg(test)]
            teardown_gate: Mutex::new(None),
            #[cfg(test)]
            producer_fault: Mutex::new(None),
            #[cfg(test)]
            clock_skew: Mutex::new(time::Duration::ZERO),
            secrets: Mutex::new(HashMap::new()),
        });

        startup_reload(&inner).await;
        if let Ok(rows) = inner
            .shared
            .journal
            .jobs_in_states(&[JobState::Paused])
            .await
        {
            for row in rows {
                actor::ensure_actor(&inner, &row.printer).await?;
            }
        }
        // Before any `create` can run: a spool directory without a batch row is
        // the leftover of a create that crashed after its files and before its
        // row (spec RR-03). The data directory lock means no other manager can
        // have one in flight, so no grace period applies here.
        crate::batch_log::sweep(&inner.shared, None)
            .await
            .log_err()
            .ok();
        prune(&inner).await;
        spawn_discovery(&inner);

        Ok(Manager { inner })
    }
}

/// Boot-time recovery: jobs interrupted by a host restart move to
/// `paused(host-restarted)`; jobs still waiting to start move to
/// `held(host-restarted)`; jobs whose data was never written to disk move
/// to `held(secrets-not-retained)`.
///
/// After a restart nothing prints until a person acts: a pending job left in
/// the journal would otherwise start as soon as its printer's actor is free,
/// for example when a paused job ahead of it expires to `held`.
async fn startup_reload(inner: &Arc<Inner>) {
    let non_terminal = [
        JobState::Pending,
        JobState::Processing,
        JobState::Paused,
        JobState::Reconnecting,
        JobState::Held,
    ];
    let Ok(rows) = inner.shared.journal.jobs_in_states(&non_terminal).await else {
        return;
    };
    for mut row in rows {
        if row.contains_secrets {
            row.state = JobState::Held;
            row.pause_reason = Some(PauseReason::SecretsNotRetained);
        } else if matches!(row.state, JobState::Processing | JobState::Reconnecting) {
            row.state = JobState::Paused;
            row.pause_reason = Some(PauseReason::HostRestarted);
        } else if row.state == JobState::Pending {
            row.state = JobState::Held;
            row.pause_reason = Some(PauseReason::HostRestarted);
        } else {
            continue;
        }
        let job = row.id;
        if inner
            .shared
            .journal
            .update_job(&row)
            .await
            .log_err()
            .is_ok()
            && let Some(reason) = &row.pause_reason
        {
            inner.bus.publish(Event::JobPaused {
                job,
                reason: reason.clone(),
            });
        }
    }
}

/// Delete terminal jobs older than the retention window and their spool.
async fn prune(inner: &Arc<Inner>) {
    let cutoff = OffsetDateTime::now_utc() - PRUNE_AFTER;
    let Ok(ids) = inner.shared.journal.prune(cutoff).await else {
        return;
    };
    for id in ids {
        inner.shared.spool.remove(id).await;
    }
    // Terminal batches follow the same retention window as jobs, with their
    // records file (spec CORE-6).
    crate::batch_log::prune(&inner.shared, cutoff)
        .await
        .log_err()
        .ok();
}

/// Merge watch() streams of every provider into one channel and process
/// arrivals/removals forever.
///
/// The loop holds the manager only weakly: a manager that every caller dropped
/// must release its journal (and the data directory lock) instead of being kept
/// alive by this task for as long as a provider keeps watching.
fn spawn_discovery(inner: &Arc<Inner>) {
    let (tx, mut rx) = mpsc::channel::<DeviceEvent>(256);
    for provider in &inner.providers {
        let stream = provider.watch();
        let tx = tx.clone();
        inner.runtime.spawn(async move {
            let mut stream = stream;
            while let Some(event) = stream.next().await {
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let runtime = inner.runtime.clone();
    let weak = Arc::downgrade(inner);
    runtime.spawn(async move {
        while let Some(event) = rx.recv().await {
            let Some(inner) = weak.upgrade() else {
                break;
            };
            handle_device_event(&inner, event).await;
        }
    });
}

async fn handle_device_event(inner: &Arc<Inner>, event: DeviceEvent) {
    match event {
        DeviceEvent::Added(device) => {
            let manager = Manager {
                inner: Arc::clone(inner),
            };
            let _ = manager.record_device(&device).await.log_err().ok();
        }
        DeviceEvent::Removed(address) => {
            // Mark the matching printer unseen; the actor's own link watch
            // notices the loss if it is connected.
            let Ok(rows) = inner.shared.journal.printers().await else {
                return;
            };
            for row in rows {
                if row.address == address {
                    let _ = inner.shared.journal.touch_printer(&row.id).await;
                }
            }
        }
        // DeviceEvent is non_exhaustive: future discovery events are ignored until
        // the manager learns to handle them.
        _ => {}
    }
}

trait LogErr<T> {
    fn log_err(self) -> Self;
}

impl<T> LogErr<T> for Result<T, Error> {
    fn log_err(self) -> Self {
        if let Err(e) = &self {
            tracing::warn!(error = %e, "journal operation failed");
        }
        self
    }
}

/// The refusal for a PDF job when the host left PDF input off: why it is off
/// and how to turn it on. Each host names its switch "PDF input".
pub const PDF_INPUT_OFF: &str = "PDF input is off: PDF files are parsed by a renderer that \
     has no sandbox, so PDF is off by default. Print the label as \
     PNG, JPEG, PWG or URF, or turn PDF input on in this host (reyind: `[pdf] input = true` \
     or REYIN_PDF_INPUT=1; CLI: `--pdf-input`; bindings: the `pdf_input` / `pdfInput` \
     manager option) if you trust the files";

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod lifecycle_tests {
    use super::*;
    use reyin_driver_zpl::ZplDriver;
    use reyin_sim::{Emulator, SimDevice, SimProvider};

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_actor_lookup_returns_one_mailbox() {
        let dir = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "actor-race");
        provider.add(device);
        let manager = Manager::builder()
            .data_dir(dir.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        let printer = manager
            .discover(Duration::from_millis(50))
            .await
            .unwrap()
            .remove(0);
        let barrier = Arc::new(tokio::sync::Barrier::new(32));
        let mut tasks = Vec::new();
        for _ in 0..32 {
            let inner = manager.inner.clone();
            let id = printer.id.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                actor::ensure_actor(&inner, &id).await.unwrap()
            }));
        }
        let first = tasks.remove(0).await.unwrap();
        for task in tasks {
            assert!(first.same_channel(&task.await.unwrap()));
        }
        assert_eq!(crate::error::lock(&manager.inner.actors).len(), 1);
        manager.shutdown().await.unwrap();
    }

    async fn fixture() -> (tempfile::TempDir, Manager, SimDevice, PrinterId) {
        let dir = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "forget-race");
        provider.add(device.clone());
        let manager = Manager::builder()
            .data_dir(dir.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        let printer = manager
            .record_device(&device.discovered())
            .await
            .unwrap()
            .unwrap();
        (dir, manager, device, printer.id)
    }

    /// A manager without a PDF backend refuses a PDF at submit
    /// and says how to turn PDF input on; installing a backend renders it.
    #[cfg(feature = "pdf")]
    #[tokio::test]
    async fn pdf_input_is_off_until_the_host_installs_a_backend() {
        let pdf = || crate::Document::Bytes {
            format: crate::DocumentFormat::Pdf,
            data: reyin_fixtures::input("vector_2x1in.pdf").into(),
        };
        let options = || crate::PrintOptions {
            media_size: Some(crate::MediaSize {
                width: crate::Um::from_mm(51),
                length: Some(crate::Um::from_mm(25)),
            }),
            ..Default::default()
        };
        let (_dir, manager, _device, id) = fixture().await;
        assert!(!manager.pdf_input());
        let printer = manager.printer(&id).await.unwrap();
        let refused = printer.submit(pdf(), options()).await.err().unwrap();
        assert_eq!(refused.code, crate::ErrorCode::EUnsupportedFormat);
        assert!(refused.message.contains("PDF input is off"), "{refused}");
        assert!(refused.message.contains("--pdf-input"), "{refused}");
        manager.shutdown().await.unwrap();

        let dir = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "pdf-on");
        provider.add(device.clone());
        let manager = Manager::builder()
            .data_dir(dir.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider))
            .pdf_backend(Arc::new(reyin_pdf::hayro::HayroBackend))
            .build()
            .await
            .unwrap();
        assert!(manager.pdf_input());
        let id = manager
            .record_device(&device.discovered())
            .await
            .unwrap()
            .unwrap()
            .id;
        let job = manager
            .printer(&id)
            .await
            .unwrap()
            .submit(pdf(), options())
            .await
            .unwrap();
        let info = tokio::time::timeout(Duration::from_secs(30), job.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.state, JobState::Completed, "{info:?}");
        assert!(!device.printed().is_empty());
        manager.shutdown().await.unwrap();
    }

    /// SE-AR1: a PDF journaled while PDF input was on is refused, never
    /// rendered, after the manager is rebuilt over the same data dir without a
    /// backend.
    #[cfg(feature = "pdf")]
    #[tokio::test]
    async fn a_journaled_pdf_fails_when_pdf_input_is_off_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "pdf-restart");
        provider.add(device.clone());
        let build = |pdf: bool| {
            let builder = Manager::builder()
                .data_dir(dir.path())
                .driver(Arc::new(ZplDriver))
                .transport(Arc::new(provider.clone()));
            let builder = if pdf {
                builder.pdf_backend(Arc::new(reyin_pdf::hayro::HayroBackend))
            } else {
                builder
            };
            builder.build()
        };
        let manager = build(true).await.unwrap();
        let info = manager
            .add_manual(device.discovered().address, "zebra-zd421-203")
            .await
            .unwrap();
        let job = manager
            .printer(&info.id)
            .await
            .unwrap()
            .submit_with(crate::SubmitRequest {
                document: crate::Document::Bytes {
                    format: crate::DocumentFormat::Pdf,
                    data: reyin_fixtures::input("vector_2x1in.pdf").into(),
                },
                options: crate::PrintOptions {
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(51),
                        length: Some(crate::Um::from_mm(25)),
                    }),
                    ..Default::default()
                },
                title: String::new(),
                origin: crate::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        let id = job.id();
        drop(job);
        manager.shutdown().await.unwrap();

        let manager = build(false).await.unwrap();
        let job = manager.job(&id).await.unwrap();
        job.release().await.unwrap();
        let info = tokio::time::timeout(Duration::from_secs(30), job.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.state, JobState::Failed, "{info:?}");
        assert_eq!(info.error, Some(crate::ErrorCode::EUnsupportedFormat));
        assert!(device.printed().is_empty());
        manager.shutdown().await.unwrap();
    }

    /// Print a PNG while the producer stops at `fault`; returns the job's end state
    /// and every write the printer received.
    async fn print_with_producer_fault(
        fault: crate::pipeline::ProducerFault,
    ) -> (JobInfo, Vec<usize>, usize) {
        let (_dir, manager, device, id) = fixture().await;
        *crate::error::lock(&manager.inner.producer_fault) = Some(fault);
        let job = manager
            .printer(&id)
            .await
            .unwrap()
            .submit_with(crate::SubmitRequest {
                document: crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                options: crate::PrintOptions {
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(20),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
                title: String::new(),
                origin: crate::JobOrigin::Api,
                hold: false,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        let info = tokio::time::timeout(Duration::from_secs(30), job.wait())
            .await
            .unwrap()
            .unwrap();
        let writes = device
            .timeline()
            .into_iter()
            .filter_map(|event| match event {
                reyin_sim::SimEvent::Received(n) => Some(n),
                _ => None,
            })
            .collect();
        let printed = device.printed().len();
        manager.shutdown().await.unwrap();
        (info, writes, printed)
    }

    /// SE-3 M3: a producer that panics, or whose stream closes without `End`
    /// (before `Begin`, inside a page or between pages), fails the job with an
    /// internal error. When it stops before a page ended, no byte of the job
    /// (header or open page) reaches the printer: only 3-byte `~HS` and `~HI`
    /// queries do. A page that ended before the close may have been sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_producer_that_stops_early_fails_the_job_and_sends_no_page_bytes() {
        use crate::pipeline::ProducerFault;
        for fault in [
            ProducerFault::PanicMidPage,
            ProducerFault::PanicBeforeBegin,
            ProducerFault::CloseMidPage,
            ProducerFault::CloseBeforeBegin,
            ProducerFault::CloseBetweenPages,
        ] {
            let (info, writes, printed) = print_with_producer_fault(fault).await;
            assert_eq!(info.state, JobState::Failed, "{fault:?}: {info:?}");
            assert_eq!(info.error, Some(ErrorCode::EInternal), "{fault:?}");
            if !matches!(fault, ProducerFault::CloseBetweenPages) {
                assert_eq!(printed, 0, "{fault:?}");
                assert!(writes.iter().all(|&n| n <= 3), "{fault:?}: {writes:?}");
            }
        }
    }

    fn pause_teardown(inner: &Inner) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, reached_rx) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        *crate::error::lock(&inner.teardown_gate) = Some(actor::TeardownGate {
            reached,
            release: release_rx,
        });
        (reached_rx, release)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn forget_finishes_after_caller_cancellation_before_reregistration() {
        use futures_util::FutureExt;
        let (_dir, manager, device, id) = fixture().await;
        let old = actor::ensure_actor(&manager.inner, &id).await.unwrap();
        let (reached, release) = pause_teardown(&manager.inner);
        let caller = {
            let manager = manager.clone();
            let id = id.clone();
            tokio::spawn(async move { manager.forget(&id).await })
        };
        reached.await.unwrap();
        // The old implementation acknowledged shutdown before teardown and let
        // both lookup and registration create work that forget could then erase.
        assert!(manager.inner.lifecycle(&id).now_or_never().is_none());
        assert!(
            actor::ensure_actor(&manager.inner, &id)
                .now_or_never()
                .is_none()
        );
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        let registration = {
            let manager = manager.clone();
            let discovered = device.discovered();
            tokio::spawn(async move { manager.record_device(&discovered).await })
        };
        release.send(()).unwrap();
        assert_eq!(registration.await.unwrap().unwrap().unwrap().id, id);
        let replacement = actor::ensure_actor(&manager.inner, &id).await.unwrap();
        assert!(!old.same_channel(&replacement));
        assert!(old.is_closed());
        assert!(manager.inner.shared.journal.printer_row(&id).await.is_ok());
        assert!(
            crate::error::lock(&manager.inner.actors)
                .get(&id)
                .unwrap()
                .same_channel(&replacement)
        );
        manager.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn teardown_acknowledges_cleanup_without_removing_another_mailbox() {
        let (_dir, manager, _device, id) = fixture().await;
        let old = actor::ensure_actor(&manager.inner, &id).await.unwrap();
        let (reached, release) = pause_teardown(&manager.inner);
        let (reply, mut ack) = oneshot::channel();
        old.send(Command::Shutdown { reply }).await.unwrap();
        reached.await.unwrap();
        assert!(matches!(
            ack.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        // Model replacement after an independent registry drain (e.g. shutdown).
        let (replacement, _rx) = mpsc::channel(1);
        crate::error::lock(&manager.inner.actors).insert(id.clone(), replacement.clone());
        release.send(()).unwrap();
        ack.await.unwrap();
        assert!(old.is_closed());
        assert!(
            crate::error::lock(&manager.inner.actors)
                .get(&id)
                .unwrap()
                .same_channel(&replacement)
        );
        crate::error::lock(&manager.inner.actors).remove(&id);
        manager.shutdown().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn canceled_shutdown_serializes_forget_and_paused_job_cleanup() {
        use futures_util::FutureExt;
        let (dir, manager, device, id) = fixture().await;
        let device = device.with_faults(vec![reyin_sim::Fault::PaperOutAfterLabels(1)]);
        let printer = manager.printer(&id).await.unwrap();
        let job = printer
            .submit(
                crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                reyin_model::options::PrintOptions {
                    copies: Some(2),
                    media_size: Some(crate::MediaSize {
                        width: reyin_model::units::Um::from_mm(100),
                        length: Some(reyin_model::units::Um::from_mm(150)),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut paused = false;
        for _ in 0..1000 {
            if job.info().await.unwrap().state == JobState::Paused {
                paused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(paused, "fixture must reach a real media-empty pause");
        let spool = dir.path().join("spool").join(job.id().0.to_string());
        assert!(spool.exists());
        let old = actor::ensure_actor(&manager.inner, &id).await.unwrap();
        let (reached, release) = pause_teardown(&manager.inner);
        let caller = tokio::spawn(manager.clone().shutdown());
        reached.await.unwrap();
        assert!(manager.inner.lifecycle(&id).now_or_never().is_none());
        assert!(
            actor::ensure_actor(&manager.inner, &id)
                .now_or_never()
                .is_none()
        );
        assert!(
            manager
                .inner
                .shared
                .journal
                .job_row(&job.id())
                .await
                .is_ok()
        );
        assert!(spool.exists());
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        // A canceled shutdown caller must not release the old actor's gate.
        assert!(manager.inner.lifecycle(&id).now_or_never().is_none());
        let forgetting = {
            let manager = manager.clone();
            let id = id.clone();
            tokio::spawn(async move { manager.forget(&id).await })
        };
        release.send(()).unwrap();
        forgetting.await.unwrap().unwrap();
        assert!(old.is_closed());
        assert!(!spool.exists());
        assert!(
            manager
                .inner
                .shared
                .journal
                .job_row(&job.id())
                .await
                .is_err()
        );
        manager
            .record_device(&device.discovered())
            .await
            .unwrap()
            .unwrap();
        assert!(manager.inner.shared.journal.printer_row(&id).await.is_ok());
        // The abandoned shutdown still ran to the end: the manager is closed, so no
        // new actor may start (the data directory lock has been released).
        let mut closed = false;
        for _ in 0..1000 {
            if manager
                .inner
                .closed
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            closed,
            "the shutdown task must finish after its caller left"
        );
        assert!(actor::ensure_actor(&manager.inner, &id).await.is_err());
        manager.shutdown().await.unwrap();
    }
    #[cfg(feature = "formats")]
    #[tokio::test(start_paused = true)]
    async fn expired_restart_job_is_held_without_deleting_spool() {
        let directory = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "expiry");
        provider.add(device.clone());
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider.clone()))
            .build()
            .await
            .unwrap();
        let info = manager
            .add_manual(device.discovered().address, "zebra-zd421-203")
            .await
            .unwrap();
        let printer = manager.printer(&info.id).await.unwrap();
        let input = reyin_fixtures::input("gradient_400x300.png");
        let job = printer
            .submit_with(crate::SubmitRequest {
                document: crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: input.clone().into(),
                },
                options: crate::PrintOptions {
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(20),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
                title: String::new(),
                origin: crate::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        manager.clone().shutdown().await.unwrap();
        let mut row = manager
            .inner
            .shared
            .journal
            .job_row(&job.id())
            .await
            .unwrap();
        row.state = JobState::Paused;
        row.pause_reason = Some(PauseReason::NeedsUser {
            doubtful_from: 1,
            doubtful_to: 1,
        });
        row.expires = Some(OffsetDateTime::UNIX_EPOCH);
        manager.inner.shared.journal.update_job(&row).await.unwrap();
        drop(job);
        drop(printer);
        drop(manager);
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        let job = manager.job(&row.id).await.unwrap();
        let events = job.events();
        futures_util::pin_mut!(events);
        loop {
            let info = job.info().await.unwrap();
            if info.state == JobState::Held {
                assert_eq!(info.pause_reason, Some(PauseReason::Expired));
                break;
            }
            assert!(!info.state.is_terminal());
            assert!(events.next().await.is_some());
        }
        assert_eq!(
            &*manager
                .inner
                .shared
                .spool
                .read_document(row.id)
                .await
                .unwrap(),
            &input
        );
        assert!(device.printed().is_empty());
        manager.shutdown().await.unwrap();
    }
    /// A job cut off before its first label was counted waits for a person with the restart
    /// reason (no doubtful range) and sends nothing by itself; a person's resume prints it once.
    /// Core must not start resending on its own unnoticed.
    #[cfg(feature = "formats")]
    #[tokio::test(start_paused = true)]
    async fn restart_before_the_first_label_waits_for_a_person_and_sends_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "unwritten");
        provider.add(device.clone());
        let build = |provider: &SimProvider| {
            Manager::builder()
                .data_dir(directory.path())
                .driver(Arc::new(ZplDriver))
                .transport(Arc::new(provider.clone()))
                .build()
        };
        let manager = build(&provider).await.unwrap();
        let info = manager
            .add_manual(device.discovered().address, "zebra-zd421-203")
            .await
            .unwrap();
        let printer = manager.printer(&info.id).await.unwrap();
        let job = printer
            .submit_with(crate::SubmitRequest {
                document: crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                options: crate::PrintOptions {
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(20),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
                title: String::new(),
                origin: crate::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        manager.clone().shutdown().await.unwrap();
        // The host died while the job was being sent, before any label was counted.
        let mut row = manager
            .inner
            .shared
            .journal
            .job_row(&job.id())
            .await
            .unwrap();
        row.state = JobState::Processing;
        row.pause_reason = None;
        row.labels_sent = 0;
        row.labels_confirmed = 0;
        manager.inner.shared.journal.update_job(&row).await.unwrap();
        drop(job);
        drop(printer);
        drop(manager);
        let manager = build(&provider).await.unwrap();
        let mut bus = manager.events();
        let job = manager.job(&row.id).await.unwrap();
        let events = job.events();
        futures_util::pin_mut!(events);
        loop {
            let info = job.info().await.unwrap();
            if info.state == JobState::Paused {
                break;
            }
            assert!(!info.state.is_terminal(), "{info:?}");
            assert!(events.next().await.is_some());
        }
        // Many polls later it still waits and nothing was sent. The boot row is already
        // paused, so also prove the printer actor adopted and polled the job (its poll
        // publishes the printer status); it runs on its own tasks, so give it bounded time.
        let mut polled = false;
        for round in 0..2000 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            while let Ok(event) = bus.try_recv() {
                polled |= matches!(event, Event::PrinterStatus { .. });
            }
            if round >= 40 && polled {
                break;
            }
            // Virtual time does not wait for tasks on other threads: give them real time.
            std::thread::sleep(std::time::Duration::from_millis(2));
            tokio::task::yield_now().await;
        }
        assert!(polled, "the printer actor never polled the paused job");
        let info = job.info().await.unwrap();
        assert_eq!(info.state, JobState::Paused, "{info:?}");
        assert_eq!(
            info.pause_reason,
            Some(PauseReason::HostRestarted),
            "nothing is doubtful, so no doubt range"
        );
        assert_eq!((info.labels_sent, info.labels_confirmed), (0, 0));
        assert!(device.printed().is_empty(), "nothing is sent by itself");
        // A person's choice prints it, once.
        job.resume(crate::ResumeFrom::FirstUnconfirmed)
            .await
            .unwrap();
        let done = job.wait().await.unwrap();
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(device.printed().len(), 1);
        manager.shutdown().await.unwrap();
    }
    /// Let the test supply discovery metadata independently from transport I/O.
    struct QuietProvider {
        inner: SimProvider,
        gate: Option<Arc<WriteGate>>,
    }
    struct WriteGate {
        reached: tokio::sync::Notify,
        release: tokio::sync::Notify,
        armed: std::sync::atomic::AtomicBool,
    }
    struct GatedLink {
        inner: Box<dyn reyin_model::transport::Transport>,
        gate: Arc<WriteGate>,
    }
    #[async_trait::async_trait]
    impl reyin_model::transport::Transport for GatedLink {
        fn info(&self) -> &reyin_model::transport::TransportInfo {
            self.inner.info()
        }
        async fn write_all(
            &self,
            bytes: &[u8],
        ) -> Result<(), reyin_model::transport::TransportError> {
            self.inner.write_all(bytes).await?;
            if bytes.len() > 64
                && self
                    .gate
                    .armed
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.gate.reached.notify_one();
                self.gate.release.notified().await;
            }
            Ok(())
        }
        async fn read(
            &self,
            bytes: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, reyin_model::transport::TransportError> {
            self.inner.read(bytes, timeout).await
        }
        async fn soft_reset(&self) -> Result<(), reyin_model::transport::TransportError> {
            self.inner.soft_reset().await
        }
        fn link_state(&self) -> tokio::sync::watch::Receiver<reyin_model::transport::LinkState> {
            self.inner.link_state()
        }
        async fn close(&self) -> Result<(), reyin_model::transport::TransportError> {
            self.inner.close().await
        }
    }
    #[async_trait::async_trait]
    impl TransportProvider for QuietProvider {
        fn kind(&self) -> reyin_model::transport::TransportKind {
            self.inner.kind()
        }
        async fn discover(
            &self,
            timeout: Duration,
        ) -> Result<Vec<DiscoveredDevice>, reyin_model::transport::TransportError> {
            self.inner.discover(timeout).await
        }
        fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
            Box::pin(futures_util::stream::pending())
        }
        async fn open(
            &self,
            address: &DeviceAddress,
            tuning: &reyin_model::device::TransportTuning,
        ) -> Result<
            Box<dyn reyin_model::transport::Transport>,
            reyin_model::transport::TransportError,
        > {
            let inner = self.inner.open(address, tuning).await?;
            Ok(if let Some(gate) = &self.gate {
                Box::new(GatedLink {
                    inner,
                    gate: gate.clone(),
                })
            } else {
                inner
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn another_identity_at_old_address_does_not_reconnect_the_job() {
        use reyin_sim::Fault;
        let directory = tempfile::tempdir().unwrap();
        let payload = b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ";
        let device =
            SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "original").with_faults(vec![
                Fault::UnplugAt {
                    after_bytes: 3 + payload.len() as u64 + 1,
                    replug_after: None,
                    new_port: false,
                },
            ]);
        let provider = SimProvider::new();
        provider.add(device.clone());
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(QuietProvider {
                inner: provider,
                gate: None,
            }))
            .build()
            .await
            .unwrap();
        let original = manager
            .record_device(&device.discovered())
            .await
            .unwrap()
            .unwrap();
        let printer = manager.printer(&original.id).await.unwrap();
        let clock_guard = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        let job = printer
            .submit(
                crate::Document::Bytes {
                    format: crate::DocumentFormat::Raw(crate::Language::Zpl),
                    data: payload.as_slice().into(),
                },
                crate::PrintOptions {
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(20),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let events = job.events();
        futures_util::pin_mut!(events);
        loop {
            if matches!(events.next().await.unwrap(), Event::JobReconnecting { .. }) {
                break;
            }
        }
        assert_eq!(device.printed().len(), 1);
        device.replug(false);
        let mut impostor = device.discovered();
        impostor.ids.serial = Some("different-printer".into());
        let replacement = manager.record_device(&impostor).await.unwrap().unwrap();
        assert_ne!(original.id, replacement.id);
        assert_eq!(original.address, replacement.address);
        assert_eq!(job.info().await.unwrap().state, JobState::Reconnecting);
        assert_eq!(
            device.printed().len(),
            1,
            "another identity must not receive the old job"
        );
        clock_guard.abort();
        loop {
            let info = job.info().await.unwrap();
            if info.state == JobState::Paused {
                assert_eq!(info.pause_reason, Some(PauseReason::Offline));
                break;
            }
            assert!(!info.state.is_terminal());
            assert!(events.next().await.is_some());
        }
        assert_eq!(device.printed().len(), 1);
        manager.shutdown().await.unwrap();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropping_the_manager_stops_actors_and_releases_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "drop-cycle");
        provider.add(device.clone());
        {
            let manager = Manager::builder()
                .data_dir(dir.path())
                .driver(Arc::new(ZplDriver))
                .transport(Arc::new(provider))
                .build()
                .await
                .unwrap();
            let info = manager
                .add_manual(device.discovered().address, "zebra-zd421-203")
                .await
                .unwrap();
            let printer = manager.printer(&info.id).await.unwrap();
            let _ = printer.status().await;
            // Drop every strong handle; no shutdown call.
            drop(printer);
            drop(manager);
        }
        // The actor must stop on its own and release the exclusive data-dir lock.
        let mut reopened = None;
        for _ in 0..20 {
            let provider = SimProvider::new();
            provider.add(SimDevice::new(
                Emulator::Zpl,
                "zebra-zd421-203",
                "drop-cycle-2",
            ));
            match Manager::builder()
                .data_dir(dir.path())
                .driver(Arc::new(ZplDriver))
                .transport(Arc::new(provider))
                .build()
                .await
            {
                Ok(manager) => {
                    reopened = Some(manager);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        let manager = reopened.expect("dropping the manager must release the data-dir lock");
        manager.shutdown().await.unwrap();
    }

    #[cfg(feature = "formats")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropping_the_manager_mid_write_pauses_the_job_and_releases_the_dir() {
        let directory = tempfile::tempdir().unwrap();
        let device = SimDevice::new(Emulator::BrotherQl, "brother-ql-820nwb", "drop-mid-write");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let gate = Arc::new(WriteGate {
            reached: Default::default(),
            release: Default::default(),
            armed: std::sync::atomic::AtomicBool::new(true),
        });
        let job_id;
        {
            let manager = Manager::builder()
                .data_dir(directory.path())
                .driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver))
                .transport(Arc::new(QuietProvider {
                    inner: provider,
                    gate: Some(gate.clone()),
                }))
                .build()
                .await
                .unwrap();
            let info = manager
                .add_manual(device.discovered().address, "brother-ql-820nwb")
                .await
                .unwrap();
            let printer = manager.printer(&info.id).await.unwrap();
            let job = printer
                .submit(
                    crate::Document::Bytes {
                        format: crate::DocumentFormat::Png,
                        data: reyin_fixtures::input("gradient_400x300.png").into(),
                    },
                    crate::PrintOptions {
                        copies: Some(3),
                        media_size: Some(crate::MediaSize {
                            width: crate::Um::from_mm(62),
                            length: Some(crate::Um::from_mm(10)),
                        }),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            job_id = job.id();
            gate.reached.notified().await;
            // Drop every strong handle while the write is gated; do not release
            // the gate or call shutdown.
            drop(job);
            drop(printer);
            drop(manager);
        }
        // The actor must abort the pending write, leave the job paused (spool
        // intact) and release the data-dir lock.
        let mut reopened = None;
        for _ in 0..40 {
            let provider = SimProvider::new();
            provider.add(SimDevice::new(
                Emulator::BrotherQl,
                "brother-ql-820nwb",
                "drop-2",
            ));
            match Manager::builder()
                .data_dir(directory.path())
                .driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver))
                .transport(Arc::new(provider))
                .build()
                .await
            {
                Ok(manager) => {
                    reopened = Some(manager);
                    break;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        let manager = reopened.expect("dropping mid-write must release the data-dir lock");
        let row = manager.inner.shared.journal.job_row(&job_id).await.unwrap();
        assert_eq!(
            row.state,
            JobState::Paused,
            "the job must be resumable, not failed"
        );
        // The gated write may already have reached the printer: the aborted page
        // must be persisted as possibly sent, so resume's doubtful range covers it
        // instead of silently reprinting. The gate blocks the first label, so
        // exactly one label is sent and none confirmed.
        assert_eq!((row.labels_sent, row.labels_confirmed), (1, 0));
        assert!(
            directory
                .path()
                .join("spool")
                .join(job_id.0.to_string())
                .exists()
        );
        manager.shutdown().await.unwrap();
    }

    #[cfg(feature = "formats")]
    #[tokio::test(start_paused = true)]
    async fn status_command_preserves_active_page_completions() {
        let directory = tempfile::tempdir().unwrap();
        let device = SimDevice::new(Emulator::BrotherQl, "brother-ql-820nwb", "status-race");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let gate = Arc::new(WriteGate {
            reached: Default::default(),
            release: Default::default(),
            armed: std::sync::atomic::AtomicBool::new(true),
        });
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver))
            .transport(Arc::new(QuietProvider {
                inner: provider,
                gate: Some(gate.clone()),
            }))
            .build()
            .await
            .unwrap();
        let info = manager
            .add_manual(device.discovered().address, "brother-ql-820nwb")
            .await
            .unwrap();
        let printer = manager.printer(&info.id).await.unwrap();
        let job = printer
            .submit(
                crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                crate::PrintOptions {
                    copies: Some(3),
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(62),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        gate.reached.notified().await;
        assert_eq!(device.printed().len(), 1);
        // Enqueue the same mailbox command used by Printer::status while the
        // write is gated. This proves the ordering without sleeps or luck.
        let sender = actor::ensure_actor(&manager.inner, &info.id).await.unwrap();
        let (reply, response) = oneshot::channel();
        sender.send(Command::Status { reply }).await.unwrap();
        // The status command must be answered while the write is still gated,
        // not only after the transport returns.
        let response = tokio::time::timeout(std::time::Duration::from_secs(1), response)
            .await
            .expect("status must reply while the write is gated")
            .unwrap();
        assert!(response.is_ok(), "{response:?}");
        gate.release.notify_one();
        let events = job.events();
        futures_util::pin_mut!(events);
        loop {
            let state = job.info().await.unwrap().state;
            if state == JobState::Completed {
                break;
            }
            assert!(
                !matches!(
                    state,
                    JobState::Reconnecting | JobState::Paused | JobState::Failed
                ),
                "status read stole a completion: {state:?}"
            );
            assert!(events.next().await.is_some());
        }
        assert_eq!(job.info().await.unwrap().labels_confirmed, 3);
        assert_eq!(device.printed().len(), 3);
        manager.shutdown().await.unwrap();
    }

    #[cfg(feature = "formats")]
    #[tokio::test]
    async fn shutdown_while_a_write_is_gated_is_acknowledged() {
        let directory = tempfile::tempdir().unwrap();
        let device = SimDevice::new(Emulator::BrotherQl, "brother-ql-820nwb", "shutdown-write");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let gate = Arc::new(WriteGate {
            reached: Default::default(),
            release: Default::default(),
            armed: std::sync::atomic::AtomicBool::new(true),
        });
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(reyin_driver_brother_ql::BrotherQlDriver))
            .transport(Arc::new(QuietProvider {
                inner: provider,
                gate: Some(gate.clone()),
            }))
            .build()
            .await
            .unwrap();
        let info = manager
            .add_manual(device.discovered().address, "brother-ql-820nwb")
            .await
            .unwrap();
        let printer = manager.printer(&info.id).await.unwrap();
        let job = printer
            .submit(
                crate::Document::Bytes {
                    format: crate::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                crate::PrintOptions {
                    copies: Some(3),
                    media_size: Some(crate::MediaSize {
                        width: crate::Um::from_mm(62),
                        length: Some(crate::Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        gate.reached.notified().await;
        // Shutdown arrives while the transport write is still gated.
        let sender = actor::ensure_actor(&manager.inner, &info.id).await.unwrap();
        let (reply, ack) = oneshot::channel();
        sender.send(Command::Shutdown { reply }).await.unwrap();
        gate.release.notify_one();
        // It must be acknowledged at the next checkpoint/teardown, not after the
        // whole job (or never).
        tokio::time::timeout(std::time::Duration::from_secs(5), ack)
            .await
            .expect("shutdown must be acknowledged after the gated write")
            .unwrap();
        // Inline shutdown is observed at the next checkpoint: the remaining
        // labels are not printed (the gate already printed label 1), and the job
        // is left paused rather than completed.
        assert_eq!(device.printed().len(), 1);
        assert_eq!(job.info().await.unwrap().state, JobState::Paused);
        manager.shutdown().await.unwrap();
    }

    /// A provider whose discovery always fails (no Bluetooth adapter, no BlueZ).
    struct FailingProvider;
    #[async_trait::async_trait]
    impl TransportProvider for FailingProvider {
        fn kind(&self) -> reyin_model::transport::TransportKind {
            reyin_model::transport::TransportKind::Ble
        }
        async fn discover(
            &self,
            _: Duration,
        ) -> Result<Vec<DiscoveredDevice>, reyin_model::transport::TransportError> {
            Err(reyin_model::transport::TransportError::Timeout)
        }
        fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
            Box::pin(futures_util::stream::pending())
        }
        async fn open(
            &self,
            _: &DeviceAddress,
            _: &reyin_model::device::TransportTuning,
        ) -> Result<
            Box<dyn reyin_model::transport::Transport>,
            reyin_model::transport::TransportError,
        > {
            Err(reyin_model::transport::TransportError::Gone)
        }
    }

    #[tokio::test]
    async fn discover_tolerant_reports_a_failing_provider_and_keeps_the_others() {
        let directory = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "tolerant"));
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(FailingProvider))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        // The strict pass still fails on the first failing provider.
        assert!(manager.discover(Duration::from_millis(50)).await.is_err());
        let (printers, failures) = manager
            .discover_tolerant(Duration::from_millis(50))
            .await
            .unwrap();
        assert_eq!(printers.len(), 1);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].kind, reyin_model::transport::TransportKind::Ble);
        assert_eq!(failures[0].error.code, ErrorCode::EPrinterOffline);
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn discover_tolerant_reports_every_provider_when_all_fail() {
        let directory = tempfile::tempdir().unwrap();
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(FailingProvider))
            .transport(Arc::new(FailingProvider))
            .build()
            .await
            .unwrap();
        assert_eq!(manager.provider_count(), 2);
        let (printers, failures) = manager
            .discover_tolerant(Duration::from_millis(50))
            .await
            .unwrap();
        assert!(printers.is_empty());
        assert_eq!(failures.len(), manager.provider_count());
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn discover_tolerant_still_fails_on_a_journal_error() {
        let directory = tempfile::tempdir().unwrap();
        let provider = SimProvider::new();
        provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "journal"));
        let manager = Manager::builder()
            .data_dir(directory.path())
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(FailingProvider))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        // Break the journal from a second connection: recording the found device then
        // fails, and that error is returned, not tolerated like a provider failure.
        rusqlite::Connection::open(directory.path().join("journal.sqlite"))
            .unwrap()
            .execute_batch("ALTER TABLE printers RENAME TO printers_gone;")
            .unwrap();
        assert!(
            manager
                .discover_tolerant(Duration::from_millis(50))
                .await
                .is_err()
        );
        manager.shutdown().await.unwrap();
    }
}
