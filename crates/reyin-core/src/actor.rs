//! The `PrinterActor`: one Tokio task per known printer. It owns the
//! transport and the job queue, runs one job at a time, polls status, and
//! drives the recovery state machine (pause → resume, reconnect, cancel).
//!
//! All public methods on [`crate::Printer`] send a [`Command`] over an mpsc
//! channel and await a oneshot reply; no locks are held across `.await`.

use bytes::Bytes;
use sha2::Digest as _;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use tokio::sync::{mpsc, oneshot, watch};

use reyin_model::Error;
use reyin_model::ErrorCode;
use reyin_model::event::{Event, JobState, PauseReason};
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::media::MediaProfile;
use reyin_model::options::{MediaTracking, PrintOptions, Roll};
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};
use reyin_model::transport::{DeviceAddress, LinkState, Transport, TransportError};
use reyin_model::units::Um;

use crate::bus::EventBus;
use crate::journal::{JobRow, PrinterRow, Shared};
use crate::manager::Inner;
use crate::recovery;
use crate::submit::{ResumeFrom, SubmitRequest};
use crate::{attempt, error};

/// Mailbox capacity per actor; a full mailbox means the printer is busy and
/// the command is rejected (`E_INTERNAL` is never returned to users for this;
/// the caller gets a busy error).
const MAILBOX: usize = 64;

/// How often a paused job re-polls the printer (spec: every 2 s).
pub(crate) const FAULT_POLL: Duration = Duration::from_secs(2);
/// Default time a paused job waits before moving to `held` (spec: 24 h).
const PAUSE_EXPIRY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an idle actor keeps the transport open (spec: 60 s).
const IDLE_TRANSPORT: Duration = Duration::from_secs(60);

/// Commands sent to a printer actor.
pub(crate) enum Command {
    Submit {
        req: SubmitRequest,
        reply: oneshot::Sender<Result<JobId, Error>>,
    },
    Status {
        reply: oneshot::Sender<Result<PrinterStatus, Error>>,
    },
    SetMedia {
        roll: Roll,
        media: MediaProfile,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    ApplySettings {
        opts: PrintOptions,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    Calibrate {
        /// The stock to calibrate for; `None` sends the driver's plain calibration.
        tracking: Option<MediaTracking>,
        reply: oneshot::Sender<Result<Option<Um>, Error>>,
    },
    Identify {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    CancelJob {
        job: JobId,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    HoldJob {
        job: JobId,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    ReleaseJob {
        job: JobId,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    ResumeJob {
        job: JobId,
        from: ResumeFrom,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// The device is back (possibly at a new address) after a disconnect.
    DeviceBack {
        address: DeviceAddress,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Send one command to an actor, spawning it on first use.
pub(crate) async fn command<T>(
    inner: &Arc<Inner>,
    printer: &PrinterId,
    make: impl FnOnce(oneshot::Sender<Result<T, Error>>) -> Command,
) -> Result<T, Error> {
    let tx = ensure_actor(inner, printer).await?;
    let (reply, rx) = oneshot::channel();
    tx.send(make(reply))
        .await
        .map_err(|_| error::internal("printer actor is gone"))?;
    rx.await
        .map_err(|_| error::internal("printer actor dropped the reply"))?
}

/// The actor for `printer`, spawning it from the journal row if needed.
pub(crate) async fn ensure_actor(
    inner: &Arc<Inner>,
    printer: &PrinterId,
) -> Result<mpsc::Sender<Command>, Error> {
    if inner.closed.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(error::internal("the manager has shut down"));
    }
    let _lifecycle = inner.lifecycle(printer).await;
    if let Some(tx) = inner
        .actors
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(printer)
    {
        return Ok(tx.clone());
    }
    let row = inner.shared.journal.printer_row(printer).await?;
    // The journal await allows another caller to win. Recheck while holding
    // the map lock and publish the sender in the same critical section.
    let mut actors = crate::error::lock(&inner.actors);
    if let Some(tx) = actors.get(printer) {
        return Ok(tx.clone());
    }
    let tx = Actor::spawn(Arc::clone(inner), row);
    actors.insert(printer.clone(), tx.clone());
    Ok(tx)
}

/// The reason to hold a paused job for the person.
///
/// `NeedsUser` carries a doubt range and is only built when at least one
/// label is doubtful (`from <= to`). With nothing doubtful, such as a host
/// restart before any label was sent, the existing reason is kept
/// (`HostRestarted` after a restart) and the person still decides.
///
/// The kept reason may be stale: the printer is ready here, but the row can
/// still carry `Printer { .. }` or `Offline` from while it was faulty, so it
/// can read "paper out" while the job waits for a person. This is deliberate
/// and safe: `needs_user` is set by the caller, so only an explicit resume
/// moves the job, and nothing is doubtful, so a resume cannot reprint.
fn held_reason(parked: &ParkedJob) -> PauseReason {
    let from = parked.resume_label.saturating_add(1);
    let to = parked.row.labels_sent;
    if from <= to {
        return PauseReason::NeedsUser {
            doubtful_from: from,
            doubtful_to: to,
        };
    }
    match &parked.row.pause_reason {
        Some(reason) if !matches!(reason, PauseReason::NeedsUser { .. }) => reason.clone(),
        _ => PauseReason::HostRestarted,
    }
}

/// A job the actor is waiting on: paused after a fault, or reconnecting.
struct ParkedJob {
    row: JobRow,
    resume_label: u32,
    retry_at: Instant,
    expires: Option<time::OffsetDateTime>,
    /// `true` once the job waits for a user decision (`NeedsUser`).
    needs_user: bool,
    /// Only replies on this unchanged connection may confirm the old attempt.
    generation: Option<u64>,
    host_restart: bool,
}

#[cfg(test)]
pub(crate) struct TeardownGate {
    pub(crate) reached: oneshot::Sender<()>,
    pub(crate) release: oneshot::Receiver<()>,
}

pub(crate) struct Actor {
    pub(crate) shared: Shared,
    pub(crate) bus: EventBus,
    pub(crate) row: PrinterRow,
    rx: mpsc::Receiver<Command>,
    mailbox: mpsc::WeakSender<Command>,
    shutdown_reply: Option<oneshot::Sender<()>>,
    pub(crate) transport: Option<Arc<dyn Transport>>,
    pub(crate) link_rx: Option<watch::Receiver<LinkState>>,
    pub(crate) last_status: Option<PrinterStatus>,
    /// Printer fault seen before a job starts (jobs stay pending).
    pub(crate) awaiting_media: Option<Vec<StateReason>>,
    /// Set when a cancel arrives for the in-flight job (checked at
    /// checkpoints by the attempt).
    canceled_flag: Option<JobId>,
    paused: Option<ParkedJob>,
    reconnect: Option<(JobId, Instant)>,
    idle_poll_at: Instant,
    transport_idle_at: Option<Instant>,
    pub(crate) transport_generation: u64,
    /// Device-back notifications arriving mid-attempt; processed by the main
    /// loop (processing them inside an attempt would recurse).
    device_back_queue: Vec<reyin_model::transport::DeviceAddress>,
    /// Commands that arrived during a blocked write and must wait for the main
    /// loop (they may need the transport that the write owns).
    deferred: std::collections::VecDeque<Command>,
    /// The mailbox closed while a write was in progress.
    rx_closed: bool,
    shutdown: bool,
    /// Weak on purpose: the actor must not keep the manager (and its journal
    /// lock) alive. Dropping the last manager stops the actor through `stop_rx`.
    inner: std::sync::Weak<Inner>,
    catalog: reyin_profiles::Catalog,
    drivers: Vec<Arc<dyn reyin_model::driver::Driver>>,
    providers: Vec<Arc<dyn reyin_model::transport::TransportProvider>>,
    poll_usb: Duration,
    poll_ble: Duration,
    stop_rx: watch::Receiver<bool>,
    runtime: tokio::runtime::Handle,
    #[cfg(feature = "pdf")]
    pdf_backend: Option<Arc<dyn reyin_pdf::PdfBackend>>,
}

impl Actor {
    fn spawn(inner: Arc<Inner>, row: PrinterRow) -> mpsc::Sender<Command> {
        let (tx, rx) = mpsc::channel(MAILBOX);
        let shared = (*inner.shared).clone();
        let bus = inner.bus.clone();
        let runtime = inner.runtime.clone();
        let catalog = inner.catalog.clone();
        let drivers = inner.drivers.clone();
        let providers = inner.providers.clone();
        let poll_usb = inner.poll_usb;
        let poll_ble = inner.poll_ble;
        let stop_rx = inner.stop.subscribe();
        #[cfg(feature = "pdf")]
        let pdf_backend = inner.pdf_backend.clone();
        let actor = Self {
            shared,
            bus,
            row,
            rx,
            mailbox: tx.downgrade(),
            shutdown_reply: None,
            inner: Arc::downgrade(&inner),
            catalog,
            drivers,
            providers,
            poll_usb,
            poll_ble,
            stop_rx,
            runtime: runtime.clone(),
            #[cfg(feature = "pdf")]
            pdf_backend,
            transport: None,
            link_rx: None,
            last_status: None,
            awaiting_media: None,
            canceled_flag: None,
            paused: None,
            reconnect: None,
            idle_poll_at: Instant::now(),
            transport_idle_at: None,
            transport_generation: 0,
            device_back_queue: Vec::new(),
            deferred: std::collections::VecDeque::new(),
            rx_closed: false,
            shutdown: false,
        };
        runtime.spawn(actor.run());
        tx
    }

    async fn run(mut self) {
        tracing::debug!(printer = %self.row.id, "printer actor started");
        loop {
            if self.shutdown {
                break;
            }
            // The last manager was dropped: stop and release its journal lock.
            if self.manager_gone() {
                break;
            }
            // Commands deferred by a blocked write are handled first, before any
            // new work, in arrival order.
            while let Some(cmd) = self.deferred.pop_front() {
                self.handle_command(cmd).await;
                if self.shutdown {
                    break;
                }
            }
            if self.shutdown {
                break;
            }
            while let Some(address) = self.device_back_queue.pop() {
                self.on_device_back(address).await;
            }
            self.expire_parked().await;
            if self.paused.is_none() && self.reconnect.is_none() {
                self.adopt_parked().await;
            }
            // Work priority: reconnect > paused resume > next queued job.
            if self.reconnect.is_some() {
                // Wait for DeviceBack or the deadline (handled by the timer).
            } else if self.paused.is_some() {
                // Resume decisions happen in `on_timer`.
            } else {
                let pending = self.next_pending_job().await;
                match pending {
                    Ok(Some(row)) => match self.start_job(row).await {
                        Ok(()) | Err(StartError::Done) => continue,
                        Err(StartError::Wait) => {}
                    },
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(printer = %self.row.id, error = %e, "queue query failed");
                    }
                }
            }
            let deadline = self.next_deadline();
            tokio::select! {
                cmd = self.rx.recv() => {
                    match cmd {
                        Some(cmd) => self.handle_command(cmd).await,
                        None => break, // all senders dropped
                    }
                }
                _ = self.stop_rx.changed() => break,
                _ = tokio::time::sleep_until(deadline) => self.on_timer().await,
            }
        }
        self.teardown().await;
    }

    // ---- job starting ----------------------------------------------------

    async fn next_pending_job(&self) -> Result<Option<JobRow>, Error> {
        self.shared.journal.next_pending(&self.row.id).await
    }

    /// Pre-flight: if the printer reports a blocking fault, park the queue
    /// instead of starting; the timer polls every 2 s.
    async fn start_job(&mut self, row: JobRow) -> Result<(), StartError> {
        // The manager may have been dropped between the loop check and here;
        // leave the job pending rather than starting on a released data dir.
        if self.manager_gone() {
            return Err(StartError::Wait);
        }
        let preflight = (|| {
            let profile = self.profile()?;
            let driver = self.driver()?;
            attempt::resolve_print_geometry(&*driver, &profile, &row).map(|_| ())
        })();
        if let Err(error) = preflight {
            // A manager drop in this window must not mark a resumable job Failed.
            if self.manager_gone() {
                return Err(StartError::Wait);
            }
            self.handle_outcome(row, attempt::Outcome::Failed(error))
                .await;
            return Err(StartError::Done);
        }
        if self.awaiting_media.is_none()
            && let Some(status) = self.query_status().await
            && !recovery::blocking_reasons(&status).is_empty()
        {
            let reasons = recovery::blocking_reasons(&status);
            self.awaiting_media = Some(reasons);
            self.bus.publish(Event::PrinterStatus {
                id: self.row.id.clone(),
                status,
            });
        }
        if self.awaiting_media.is_some() {
            tracing::info!(printer = %self.row.id, "printer fault blocks the queue");
            return Err(StartError::Wait);
        }
        if self.manager_gone() {
            return Err(StartError::Wait);
        }
        let outcome = attempt::run(self, &row, 0).await;
        self.handle_outcome(row, outcome).await;
        Err(StartError::Done)
    }

    async fn handle_outcome(&mut self, row: JobRow, outcome: attempt::Outcome) {
        // Re-read the row: the attempt flushed the latest counters and we
        // must not write back a stale snapshot.
        let mut row = self.shared.journal.job_row(&row.id).await.unwrap_or(row);
        match outcome {
            attempt::Outcome::Completed => {
                row.state = JobState::Completed;
                self.shared.journal.update_job(&row).await.log_err().ok();
                self.shared.spool.remove(row.id).await;
                if let Some(inner) = self.inner.upgrade() {
                    crate::error::lock(&inner.secrets).remove(&row.id);
                }
                self.shared
                    .journal
                    .record_event(row.id, "completed", serde_json::json!({}))
                    .await
                    .log_err()
                    .ok();
                self.bus.publish(Event::JobCompleted { job: row.id });
            }
            attempt::Outcome::Canceled => {
                row.state = JobState::Canceled;
                row.pause_reason = None;
                self.shared.journal.update_job(&row).await.log_err().ok();
                self.shared.spool.remove(row.id).await;
                if let Some(inner) = self.inner.upgrade() {
                    crate::error::lock(&inner.secrets).remove(&row.id);
                }
                self.bus.publish(Event::JobCanceled { job: row.id });
            }
            attempt::Outcome::Failed(e) => {
                row.state = JobState::Failed;
                row.pause_reason = None;
                row.error_code = Some(e.code);
                self.shared.journal.update_job(&row).await.log_err().ok();
                self.shared.spool.remove(row.id).await;
                if let Some(inner) = self.inner.upgrade() {
                    crate::error::lock(&inner.secrets).remove(&row.id);
                }
                self.bus.publish(Event::JobFailed {
                    job: row.id,
                    error: e.code,
                });
            }
            attempt::Outcome::Paused(reason) => {
                let job = row.id;
                // Re-read: the attempt flushed the latest counters.
                let mut row = self.shared.journal.job_row(&job).await.unwrap_or(row);
                let confirmed = row.labels_confirmed.min(row.labels_sent);
                row.state = JobState::Paused;
                row.pause_reason = Some(reason.clone());
                row.expires = Some(time::OffsetDateTime::now_utc() + PAUSE_EXPIRY);
                self.shared.journal.update_job(&row).await.log_err().ok();
                self.paused = Some(ParkedJob {
                    resume_label: confirmed,
                    retry_at: Instant::now() + FAULT_POLL,
                    expires: row.expires,
                    needs_user: matches!(reason, PauseReason::NeedsUser { .. }),
                    generation: Some(self.transport_generation),
                    host_restart: matches!(reason, PauseReason::HostRestarted),
                    row,
                });
                self.bus.publish(Event::JobPaused { job, reason });
            }
            attempt::Outcome::Reconnecting => {
                let job = row.id;
                let mut row = self.shared.journal.job_row(&job).await.unwrap_or(row);
                row.state = JobState::Reconnecting;
                row.pause_reason = None;
                self.shared.journal.update_job(&row).await.log_err().ok();
                self.reconnect = Some((job, Instant::now() + recovery::RECONNECT_WINDOW));
                self.bus.publish(Event::JobReconnecting { job });
            }
        }
    }

    // ---- timers ----------------------------------------------------------

    fn next_deadline(&self) -> Instant {
        let now = Instant::now();
        let mut next = now + IDLE_TRANSPORT.max(self.poll_interval());
        if let Some(paused) = &self.paused {
            next = next.min(paused.retry_at);
        }
        if let Some((_, deadline)) = &self.reconnect {
            next = next.min(*deadline);
        }
        if self.awaiting_media.is_some() {
            next = next.min(now + FAULT_POLL);
        }
        if self.transport.is_some() && self.paused.is_none() && self.reconnect.is_none() {
            if let Some(idle_at) = self.transport_idle_at {
                next = next.min(idle_at);
            } else {
                next = next.min(now + IDLE_TRANSPORT);
            }
        }
        next.max(now + Duration::from_millis(10))
    }

    async fn on_timer(&mut self) {
        let now = Instant::now();
        if let Some(rx) = &mut self.link_rx {
            match rx.has_changed() {
                Ok(true) => {
                    self.transport_generation = self.transport_generation.wrapping_add(1);
                    let state = *rx.borrow_and_update();
                    if state == LinkState::Down {
                        self.on_link_state(state).await;
                    }
                }
                Ok(false) => {}
                Err(_) => self.link_rx = None,
            }
        }
        if self.awaiting_media.is_some()
            && let Some(status) = self.query_status().await
        {
            let reasons = recovery::blocking_reasons(&status);
            self.bus.publish(Event::PrinterStatus {
                id: self.row.id.clone(),
                status: status.clone(),
            });
            self.last_status = Some(status);
            if reasons.is_empty() {
                self.awaiting_media = None;
            } else {
                self.awaiting_media = Some(reasons);
                return;
            }
        }
        if let Some(paused) = &self.paused
            && now >= paused.retry_at
        {
            self.poll_paused().await;
            return;
        }
        if self.paused.is_some() {
            return;
        }
        if let Some((job, deadline)) = &self.reconnect
            && now >= *deadline
        {
            let job = *job;
            self.reconnect = None;
            self.pause_offline(job).await;
            return;
        }
        // Idle housekeeping: status poll, transport close.
        if self.paused.is_none() && self.reconnect.is_none() && now >= self.idle_poll_at {
            self.idle_poll_at = now + self.poll_interval();
            if let Some(status) = self.query_status().await {
                self.last_status = Some(status.clone());
                self.bus.publish(Event::PrinterStatus {
                    id: self.row.id.clone(),
                    status,
                });
            }
        }
        if self.paused.is_none()
            && self.reconnect.is_none()
            && let Some(idle_at) = self.transport_idle_at
            && now >= idle_at
            && self.next_pending_job().await.ok().flatten().is_none()
        {
            self.close_transport().await;
            self.transport_idle_at = None;
        }
    }

    async fn poll_paused(&mut self) {
        let Some(mut paused) = self.paused.take() else {
            return;
        };
        let status = self.refresh_paused(&mut paused).await;
        if status.is_none() {
            paused.retry_at = Instant::now() + FAULT_POLL;
            self.paused = Some(paused);
            return;
        }
        let reasons = status
            .as_ref()
            .map(recovery::blocking_reasons)
            .unwrap_or_default();
        if let Some(status) = status {
            self.last_status = Some(status.clone());
            self.bus.publish(Event::PrinterStatus {
                id: self.row.id.clone(),
                status,
            });
        }
        if !reasons.is_empty() {
            // Still faulty: keep waiting (unless the user must decide).
            paused.retry_at = Instant::now() + FAULT_POLL;
            if !paused.needs_user && !paused.host_restart {
                let reason = pause_reason_for(&reasons);
                self.set_pause_reason(&paused.row, reason.clone()).await;
                paused.row.pause_reason = Some(reason.clone());
                self.bus.publish(Event::JobPaused {
                    job: paused.row.id,
                    reason,
                });
            }
            self.paused = Some(paused);
            return;
        }
        // Printer is ready.
        let policy = if paused.host_restart {
            self.row.resume_policy.host_restart
        } else {
            self.row.resume_policy.printer_fault
        };
        let no_doubt = paused.resume_label >= paused.row.labels_sent || paused.row.reprint_safe;
        if paused.needs_user {
            // Only a ResumeJob command moves it (handled in handle_command).
            self.paused = Some(paused);
            return;
        }
        match policy {
            crate::ResumePolicy::Auto if no_doubt => {
                let label = paused.resume_label;
                self.resume_attempt(paused, label).await.log_err().ok();
            }
            crate::ResumePolicy::Auto => {
                // Doubtful labels and not reprint-safe: ask the user.
                let reason = PauseReason::NeedsUser {
                    doubtful_from: paused.resume_label + 1,
                    doubtful_to: paused.row.labels_sent,
                };
                self.set_pause_reason(&paused.row, reason.clone()).await;
                paused.row.pause_reason = Some(reason.clone());
                paused.needs_user = true;
                self.bus.publish(Event::JobPaused {
                    job: paused.row.id,
                    reason,
                });
                self.paused = Some(paused);
            }
            crate::ResumePolicy::Ask => {
                let reason = held_reason(&paused);
                self.set_pause_reason(&paused.row, reason.clone()).await;
                paused.row.pause_reason = Some(reason.clone());
                self.bus.publish(Event::JobPaused {
                    job: paused.row.id,
                    reason,
                });
                paused.needs_user = true;
                self.paused = Some(paused);
            }
        }
    }

    async fn adopt_parked(&mut self) {
        let filter = crate::submit::JobFilter {
            printer: Some(self.row.id.clone()),
            states: vec![JobState::Paused],
            limit: 0,
            ..Default::default()
        };
        let Ok(mut jobs) = self.shared.journal.jobs(&filter).await else {
            return;
        };
        jobs.reverse();
        let Some(job) = jobs.first() else {
            return;
        };
        let Ok(row) = self.shared.journal.job_row(&job.id).await else {
            return;
        };
        self.paused = Some(ParkedJob {
            resume_label: row.labels_confirmed.min(row.labels_sent),
            retry_at: Instant::now(),
            expires: row.expires,
            needs_user: matches!(row.pause_reason, Some(PauseReason::NeedsUser { .. })),
            generation: None,
            host_restart: matches!(row.pause_reason, Some(PauseReason::HostRestarted)),
            row,
        });
    }

    async fn refresh_paused(&mut self, paused: &mut ParkedJob) -> Option<PrinterStatus> {
        let before = self.transport_generation;
        let statuses = self.query_statuses().await?;
        let status = statuses.last()?.clone();
        let link_unchanged = self
            .link_rx
            .as_ref()
            .is_some_and(|rx| !rx.has_changed().unwrap_or(true));
        if paused.generation == Some(before)
            && before == self.transport_generation
            && link_unchanged
            && let Ok(driver) = self.driver()
        {
            let mut tracker = crate::track::Tracker::new(driver.confirmation());
            tracker.sent = paused.row.labels_sent;
            tracker.confirmed = paused.row.labels_confirmed;
            let mut advanced = false;
            for reply in &statuses {
                advanced |= tracker.on_status(reply);
            }
            if advanced {
                paused.row.labels_confirmed = tracker.confirmed;
                paused.resume_label = tracker.confirmed;
                self.shared
                    .journal
                    .update_job(&paused.row)
                    .await
                    .log_err()
                    .ok();
            }
        }
        Some(status)
    }

    async fn prepare_resume(
        &mut self,
        parked: &ParkedJob,
        media_reload: bool,
    ) -> Result<(), Error> {
        let driver = self.driver()?;
        let profile = self.profile()?;
        attempt::resolve_print_geometry(&*driver, &profile, &parked.row)?;
        let link = self.ensure_transport().await?;
        if parked.row.labels_confirmed < parked.row.labels_sent {
            let mut out = Vec::new();
            if driver.cancel_commands(&mut out).is_none() {
                return Err(Error::unsupported("cannot clear interrupted printer queue"));
            }
            // Clearing the queue makes its remaining counter unrelated to
            // old confirmations, including when the following feed fails.
            self.transport_generation = self.transport_generation.wrapping_add(1);
            self.write_with_retry(Arc::clone(&link), &out)
                .await
                .map_err(recovery::recover_err)?;
        }
        if profile.quirks.feed_after_reload && media_reload && !parked.host_restart {
            let mut out = Vec::new();
            if driver.feed_commands(&mut out).is_none() {
                return Err(Error::unsupported(
                    "feed after reload is unsupported by this driver",
                ));
            }
            // Never retry an uncertain feed: even a failed write may have moved
            // media. Require an explicit user decision before another attempt.
            link.write_all(&out).await.map_err(Error::from)?;
        }
        Ok(())
    }

    async fn resume_attempt(&mut self, parked: ParkedJob, start_label: u32) -> Result<(), Error> {
        let media_reload = matches!(
            parked.row.pause_reason,
            Some(PauseReason::Printer { .. } | PauseReason::NeedsUser { .. })
        );
        self.resume_prepared(parked, start_label, media_reload)
            .await
    }

    async fn resume_prepared(
        &mut self,
        mut parked: ParkedJob,
        start_label: u32,
        media_reload: bool,
    ) -> Result<(), Error> {
        let job = parked.row.id;
        if let Err(e) = self.prepare_resume(&parked, media_reload).await {
            parked.row.state = JobState::Paused;
            parked.needs_user = true;
            let reason = held_reason(&parked);
            self.set_pause_reason(&parked.row, reason.clone()).await;
            parked.row.pause_reason = Some(reason.clone());
            self.bus.publish(Event::JobPaused { job, reason });
            self.paused = Some(parked);
            return Err(e);
        }
        let mut row = parked.row.clone();
        row.state = JobState::Processing;
        row.pause_reason = None;
        row.expires = None;
        if self
            .shared
            .journal
            .update_job(&row)
            .await
            .log_err()
            .is_err()
        {
            parked.needs_user = true;
            self.paused = Some(parked);
            return Err(error::journal("failed to persist resumed job"));
        }
        self.bus.publish(Event::JobResumed { job });
        self.awaiting_media = None;
        let outcome = attempt::run(self, &row, start_label).await;
        self.handle_outcome(row, outcome).await;
        Ok(())
    }

    async fn pause_offline(&mut self, job: JobId) {
        let Ok(mut row) = self.shared.journal.job_row(&job).await else {
            return;
        };
        row.state = JobState::Paused;
        row.pause_reason = Some(PauseReason::Offline);
        row.expires = Some(time::OffsetDateTime::now_utc() + PAUSE_EXPIRY);
        self.shared.journal.update_job(&row).await.log_err().ok();
        let confirmed = row.labels_confirmed.min(row.labels_sent);
        self.paused = Some(ParkedJob {
            resume_label: confirmed,
            retry_at: Instant::now() + FAULT_POLL,
            expires: row.expires,
            needs_user: false,
            generation: None,
            host_restart: false,
            row,
        });
        self.bus.publish(Event::JobPaused {
            job,
            reason: PauseReason::Offline,
        });
    }

    async fn expire_parked(&mut self) {
        let now = self.wall_now();
        let expired = self
            .paused
            .as_ref()
            .is_some_and(|p| p.expires.is_some_and(|e| e <= now));
        if !expired {
            return;
        }
        let Some(parked) = self.paused.take() else {
            return;
        };
        let mut row = parked.row.clone();
        row.state = JobState::Held;
        row.pause_reason = Some(PauseReason::Expired);
        // The later parts of the same batch already waiting here are held with it, before
        // the printer is free: printed now, they would come out after the labels this job
        // never sent, a day later and with no one watching. Jobs of other batches and
        // single jobs still print, so one abandoned print never blocks the printer.
        let held = match self.shared.journal.expire_job(&row).await.log_err() {
            Ok(held) => held,
            Err(_) => {
                // Nothing was written: keep the printer occupied and try again.
                self.paused = Some(parked);
                return;
            }
        };
        for job in std::iter::once(row.id).chain(held) {
            self.bus.publish(Event::JobPaused {
                job,
                reason: PauseReason::Expired,
            });
        }
    }

    async fn set_pause_reason(&self, row: &JobRow, reason: PauseReason) {
        let mut row = row.clone();
        row.pause_reason = Some(reason);
        self.shared.journal.update_job(&row).await.log_err().ok();
    }

    // ---- commands --------------------------------------------------------

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Submit { req, reply } => {
                let _ = reply.send(self.submit(req).await);
            }
            Command::Status { reply } => {
                let result = match self.query_status().await {
                    Some(status) => {
                        self.last_status = Some(status.clone());
                        Ok(status)
                    }
                    None => self.last_status.clone().ok_or_else(|| {
                        Error::new(
                            ErrorCode::EPrinterOffline,
                            "printer is offline and no status is known",
                        )
                    }),
                };
                let _ = reply.send(result);
            }
            Command::SetMedia { roll, media, reply } => {
                let result = self
                    .shared
                    .journal
                    .set_media(&self.row.id, roll, &media)
                    .await;
                let _ = reply.send(result);
            }
            Command::ApplySettings { opts, reply } => {
                let _ = reply.send(self.apply_settings(&opts).await);
            }
            Command::Calibrate { tracking, reply } => {
                let _ = reply.send(self.calibrate(tracking).await);
            }
            Command::Identify { reply } => {
                let _ = reply.send(self.identify().await);
            }
            Command::CancelJob { job, reply } => {
                let _ = reply.send(self.cancel_job(job).await);
            }
            Command::HoldJob { job, reply } => {
                let _ = reply.send(self.hold_job(job).await);
            }
            Command::ReleaseJob { job, reply } => {
                let _ = reply.send(self.release_job(job).await);
            }
            Command::ResumeJob { job, from, reply } => {
                let _ = reply.send(self.resume_job(job, from).await);
            }
            Command::DeviceBack { address } => {
                self.on_device_back(address).await;
            }
            Command::Shutdown { reply } => {
                // The current job, if any, is left to the journal: the actor
                // stops accepting work and exits after this command.
                self.shutdown = true;
                self.shutdown_reply = Some(reply);
            }
        }
    }

    #[cfg_attr(not(feature = "render"), allow(unused_mut))]
    async fn submit(&mut self, mut req: SubmitRequest) -> Result<JobId, Error> {
        // Refuse before anything is read, allocated or written: no counter,
        // spool file or journal row exists for a refused job.
        req.origin.validate()?;
        // One job per batch chunk: a second submission of the same `(batch, chunk)` is
        // refused here, before a counter is allocated or a file written (the journal
        // checks again when it writes the row).
        if let crate::JobOrigin::Batch { batch, chunk } = &req.origin {
            let (batch, chunk) = (batch.clone(), i64::from(*chunk));
            let taken = self
                .shared
                .journal
                .call(move |c| crate::journal::queries::batch_chunk_taken(c, &batch, chunk))
                .await?;
            if taken {
                return Err(crate::journal::queries::chunk_taken());
            }
        }
        // Fail closed (MD-16, CUR-01 S1): every batch chunk carries values from an
        // external source, so a batch job whose caller left the flag lowered is
        // refused, never printed as if its values were trusted.
        if matches!(req.origin, crate::JobOrigin::Batch { .. }) && !req.untrusted_values {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "a batch job must set untrusted_values: batch values come from an external source",
            ));
        }
        if req.untrusted_values {
            let driver = self.driver()?;
            // A person-started local-file batch may use a driver that has not passed the
            // corpus (escape-only profile, DRV-11); nothing else may (CORE-9).
            if !driver.automation_safe()
                && !(req.value_source.is_local_user()
                    && matches!(req.origin, crate::JobOrigin::Batch { .. }))
            {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!(
                        "values from an untrusted source cannot be printed with driver {}: it has not passed the hostile-value corpus (automation_safe is false)",
                        driver.id()
                    ),
                ));
            }
        }
        // Layer order per the spec: printer defaults < media < job.
        let media = self
            .active_media_for(req.options.roll.unwrap_or(reyin_model::options::Roll::Main))
            .await;
        let mut options = layered_options(&req.options, None, media.as_ref(), &self.row.settings);
        let profile = self.profile()?;
        let driver = self.driver()?;
        let capabilities = driver.capabilities(&profile);
        // A raw job is printer commands sent as bytes: never for untrusted values
        // (MD-16, CUR-01). A declared raw format is refused before the document is
        // opened; a sniffed one right after it is read. Either way before the
        // counters, spool and journal are touched.
        if req.untrusted_values && declares_raw(&req.document) {
            return Err(untrusted_raw_job());
        }
        let (format, mut data) = read_document(&req.document).await?;
        if req.untrusted_values && matches!(format, reyin_model::document::DocumentFormat::Raw(_)) {
            return Err(untrusted_raw_job());
        }
        #[cfg(feature = "render")]
        if format == reyin_model::document::DocumentFormat::Label {
            let template = crate::labels::defaults(&req.document, &data)?;
            options = layered_options(
                &req.options,
                Some(template),
                media.as_ref(),
                &self.row.settings,
            );
        }
        // Persist the complete resolved defaults, so later settings changes
        // cannot alter an already queued job or its recovery replay.
        let _resolved = options.resolve(&capabilities).map_err(|violations| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                violations
                    .iter()
                    .map(|v| format!("{}: {} (allowed: {})", v.field, v.value, v.allowed))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        // Pin capability defaults as explicit option values as well as the
        // user/media layers. The shapes intentionally share the same serde keys.
        options = serde_json::from_value(
            serde_json::to_value(&_resolved)
                .map_err(|_| error::internal("snapshot resolved options"))?,
        )
        .map_err(|_| error::internal("snapshot print options"))?;
        if let reyin_model::document::DocumentFormat::Raw(lang) = &format
            && lang != &driver.language()
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedFormat,
                format!(
                    "raw document is {} but the printer speaks {}",
                    serde_json::to_string(lang).unwrap_or_default(),
                    serde_json::to_string(&driver.language()).unwrap_or_default()
                ),
            ));
        }
        // A raw job is checked against the driver's allow-list before the counters, spool
        // and journal are touched (spec DRV-10). The encoder checks the same
        // bytes again when it writes them.
        if matches!(format, reyin_model::document::DocumentFormat::Raw(_)) {
            let Some(filter) = driver.raw_filter(&profile) else {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    "raw payload refused: raw printer commands are not supported by this printer",
                ));
            };
            filter(reyin_model::driver::RawScope::Job, &data).map_err(Error::from)?;
        }
        if format == reyin_model::document::DocumentFormat::Label {
            #[cfg(feature = "render")]
            {
                let raw_policy = crate::labels::RawPolicy::of(&*driver, &profile);
                let now = req
                    .render_time
                    .unwrap_or_else(time::OffsetDateTime::now_utc);
                let (resolved, secrets) = crate::labels::prepare(
                    &req.document,
                    &data,
                    _resolved.copies,
                    now,
                    reyin_templates::local_timezone(),
                    req.untrusted_values,
                    &raw_policy,
                    &self.shared.journal,
                )
                .await?;
                data = resolved;
                req.contains_secrets |= secrets;
                req.render_time = Some(now);
                // Copies are resolved separately so counters advance per copy.
                options.copies = Some(1);
            }
            #[cfg(not(feature = "render"))]
            return Err(error::unsupported_format("label documents require render"));
        }
        #[cfg(not(feature = "formats"))]
        if matches!(
            format,
            reyin_model::document::DocumentFormat::Png
                | reyin_model::document::DocumentFormat::Jpeg
                | reyin_model::document::DocumentFormat::PwgRaster
                | reyin_model::document::DocumentFormat::Urf
        ) {
            return Err(error::unsupported_format(
                "image formats need the `formats` feature",
            ));
        }
        #[cfg(not(feature = "pdf"))]
        if format == reyin_model::document::DocumentFormat::Pdf {
            return Err(error::unsupported_format("PDF needs the `pdf` feature"));
        }
        #[cfg(feature = "pdf")]
        if format == reyin_model::document::DocumentFormat::Pdf && self.pdf_backend.is_none() {
            return Err(error::unsupported_format(crate::manager::PDF_INPUT_OFF));
        }
        let id = JobId::new();
        // CORE-S1 (LP-822): a digest of a document that holds secret values would
        // let anyone with the data directory confirm or brute-force a short
        // secret offline, so secret jobs store a fixed marker instead.
        let source_sha256 = if req.contains_secrets {
            crate::journal::SECRET_JOB_SOURCE_MARKER.to_string()
        } else {
            format!("{:x}", sha2::Sha256::digest(&data))
        };
        let spool_document = if req.contains_secrets {
            let Some(inner) = self.inner.upgrade() else {
                return Err(error::internal("the manager was dropped"));
            };
            // The buffer is zeroed when its last handle drops (CORE-S1).
            let held = crate::secret::SecretDocument::new(std::mem::take(&mut data)).into_bytes();
            crate::error::lock(&inner.secrets).insert(id, held);
            None
        } else {
            Some(self.shared.spool.write_document(id, &data).await?)
        };
        let row = JobRow {
            id,
            printer: self.row.id.clone(),
            state: if req.hold {
                JobState::Held
            } else {
                JobState::Pending
            },
            title: if req.title.is_empty() {
                format!("{format:?}")
            } else {
                req.title.clone()
            },
            origin: req.origin.clone(),
            format,
            options: options.clone(),
            source_sha256,
            spool_document,
            render_time: req
                .render_time
                .unwrap_or_else(time::OffsetDateTime::now_utc),
            labels_total: None,
            labels_sent: 0,
            labels_confirmed: 0,
            contains_secrets: req.contains_secrets,
            reprint_safe: req.reprint_safe,
            pause_reason: if req.hold {
                Some(PauseReason::UserHold)
            } else {
                None
            },
            error_code: None,
            created: time::OffsetDateTime::now_utc(),
            updated: time::OffsetDateTime::now_utc(),
            expires: None,
        };
        if let Err(e) = self.shared.journal.insert_job(&row).await {
            if let Some(inner) = self.inner.upgrade() {
                crate::error::lock(&inner.secrets).remove(&id);
            }
            self.shared.spool.remove(id).await;
            return Err(e);
        }
        self.bus.publish(Event::JobQueued {
            job: id,
            printer: self.row.id.clone(),
        });
        Ok(id)
    }

    /// A secret document kept in manager memory (the manager is alive while a
    /// job runs; `None` means it was dropped).
    pub(crate) fn secrets_document(&self, id: &JobId) -> Option<Bytes> {
        self.inner
            .upgrade()
            .and_then(|inner| crate::error::lock(&inner.secrets).get(id).cloned())
    }

    /// Tokio handle for the producer; copied at spawn so it remains valid while
    /// a job finishes after the manager was dropped.
    pub(crate) fn runtime(&self) -> tokio::runtime::Handle {
        self.runtime.clone()
    }

    /// The producer fault a test armed on the manager, if any.
    #[cfg(test)]
    pub(crate) fn producer_fault(&self) -> Option<crate::pipeline::ProducerFault> {
        let inner = self.inner.upgrade()?;
        *crate::error::lock(&inner.producer_fault)
    }

    /// The wall clock a pause expiry is checked against; a test can move it forward.
    fn wall_now(&self) -> time::OffsetDateTime {
        let now = time::OffsetDateTime::now_utc();
        #[cfg(test)]
        if let Some(inner) = self.inner.upgrade() {
            return now + *crate::error::lock(&inner.clock_skew);
        }
        now
    }

    #[cfg(feature = "pdf")]
    pub(crate) fn pdf_backend(&self) -> Option<Arc<dyn reyin_pdf::PdfBackend>> {
        self.pdf_backend.clone()
    }

    /// The last manager handle is gone: finish the current checkpoint/job as a
    /// host restart instead of running on a released data dir.
    pub(crate) fn manager_gone(&self) -> bool {
        self.inner.strong_count() == 0
    }

    /// Persistent stop state (the watch is edge-triggered; `borrow` is not lost
    /// when the mailbox-closed branch wins the same select).
    pub(crate) fn stop_requested(&self) -> bool {
        self.manager_gone() || *self.stop_rx.borrow()
    }

    pub(crate) fn profile(&self) -> Result<reyin_model::device::DeviceProfile, Error> {
        self.catalog
            .device(&self.row.profile_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EProfileNotFound,
                    format!("no such profile: {}", self.row.profile_id),
                )
            })
    }

    pub(crate) fn driver(&self) -> Result<Arc<dyn reyin_model::driver::Driver>, Error> {
        let driver_id = self.profile().map(|p| p.driver).unwrap_or_default();
        self.drivers
            .iter()
            .find(|d| d.id() == driver_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EDriverNotFound,
                    format!("no driver registered for profile {}", self.row.profile_id),
                )
            })
    }

    async fn active_media_for(&self, roll: Roll) -> Option<MediaProfile> {
        self.shared
            .journal
            .media(&self.row.id, roll)
            .await
            .ok()
            .flatten()
    }

    async fn apply_settings(&mut self, opts: &PrintOptions) -> Result<(), Error> {
        let profile = self.profile()?;
        let driver = self.driver()?;
        let capabilities = driver.capabilities(&profile);
        // Layer the job over what is stored, then resolve.
        let merged = opts.clone().over(&self.row.settings);
        let resolved = merged.resolve(&capabilities).map_err(|violations| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                violations
                    .iter()
                    .map(|v| format!("{}: {} (allowed: {})", v.field, v.value, v.allowed))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        let transport = self.ensure_transport().await?;
        let mut out = Vec::new();
        driver.settings_commands(&profile, &resolved, &mut out)?;
        self.write_with_retry(Arc::clone(&transport), &out)
            .await
            .map_err(recovery::recover_err)?;
        // Persist.
        self.row.settings = merged;
        self.shared.journal.upsert_printer(&self.row).await?;
        Ok(())
    }

    async fn calibrate(&mut self, tracking: Option<MediaTracking>) -> Result<Option<Um>, Error> {
        let driver = self.driver()?;
        // For a named stock, the shared rule also checks the profile's sensor.
        let out = match tracking {
            Some(tracking) => {
                reyin_model::driver::calibration_commands(&*driver, &self.profile()?, tracking)
            }
            None => {
                let mut out = Vec::new();
                driver.calibrate_commands(&mut out).map(|()| out)
            }
        }
        .ok_or_else(|| Error::unsupported("calibration on this printer"))?;
        let transport = self.ensure_transport().await?;
        self.write_with_retry(Arc::clone(&transport), &out)
            .await
            .map_err(recovery::recover_err)?;
        // Wait for idle, then read the length if the language reports it.
        let deadline = tokio::time::Instant::now() + recovery::CALIBRATE_TIMEOUT;
        loop {
            match self.query_status().await {
                Some(status)
                    if status.state != PrinterState::Processing
                        && recovery::blocking_reasons(&status).is_empty() =>
                {
                    return Ok(status.media.and_then(|m| m.length).or_else(|| {
                        self.last_status
                            .as_ref()
                            .and_then(|s| s.media.clone())
                            .and_then(|m| m.length)
                    }));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err(Error::new(
                        ErrorCode::ETransportTimeout,
                        "calibration did not finish within 30 s",
                    ));
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    async fn identify(&mut self) -> Result<(), Error> {
        let driver = self.driver()?;
        let mut out = Vec::new();
        if driver.identify_commands(&mut out).is_none() {
            return Err(Error::unsupported("identify on this printer"));
        }
        let transport = self.ensure_transport().await?;
        self.write_with_retry(Arc::clone(&transport), &out)
            .await
            .map_err(recovery::recover_err)?;
        Ok(())
    }

    async fn cancel_job(&mut self, job: JobId) -> Result<(), Error> {
        let mut row = self.shared.journal.job_row(&job).await?;
        if row.state.is_terminal() {
            return Ok(());
        }
        match row.state {
            JobState::Processing => {
                // The attempt checks the flag at its next checkpoint.
                row.pause_reason = None;
                self.shared.journal.update_job(&row).await?;
                self.canceled_flag = Some(job);
            }
            JobState::Paused => {
                if self.paused.as_ref().is_some_and(|p| p.row.id == job) {
                    self.paused = None;
                }
                self.finish_cancel(row).await;
            }
            JobState::Reconnecting => {
                if self.reconnect.as_ref().is_some_and(|(j, _)| *j == job) {
                    self.reconnect = None;
                }
                self.finish_cancel(row).await;
            }
            JobState::Pending | JobState::Held => {
                self.finish_cancel(row).await;
            }
            JobState::Completed | JobState::Canceled | JobState::Failed => {}
            // JobState is non_exhaustive: refuse to cancel a state this build
            // does not understand instead of guessing.
            _ => return Err(error::internal("unknown job state")),
        }
        Ok(())
    }

    async fn finish_cancel(&mut self, mut row: JobRow) {
        // Ask the printer to cancel the current job, if the driver knows how.
        if matches!(
            row.state,
            JobState::Processing | JobState::Paused | JobState::Reconnecting
        ) && let Ok(driver) = self.driver()
            && let Ok(transport) = self.ensure_transport().await
        {
            let mut out = Vec::new();
            if driver.cancel_commands(&mut out).is_some() {
                let _ = self.write_with_retry(Arc::clone(&transport), &out).await;
            }
        }
        row.state = JobState::Canceled;
        row.pause_reason = None;
        self.shared.journal.update_job(&row).await.log_err().ok();
        self.shared.spool.remove(row.id).await;
        if let Some(inner) = self.inner.upgrade() {
            crate::error::lock(&inner.secrets).remove(&row.id);
        }
        self.bus.publish(Event::JobCanceled { job: row.id });
    }

    async fn hold_job(&mut self, job: JobId) -> Result<(), Error> {
        let mut row = self.shared.journal.job_row(&job).await?;
        if row.state != JobState::Pending {
            return Err(Error::new(
                ErrorCode::EJobNotFound,
                format!("job {} is not pending", job.0),
            ));
        }
        row.state = JobState::Held;
        row.pause_reason = Some(PauseReason::UserHold);
        self.shared.journal.update_job(&row).await?;
        Ok(())
    }

    async fn release_job(&mut self, job: JobId) -> Result<(), Error> {
        let mut row = self.shared.journal.job_row(&job).await?;
        if row.state != JobState::Held {
            return Err(Error::new(
                ErrorCode::EJobNotFound,
                format!("job {} is not held", job.0),
            ));
        }
        row.state = JobState::Pending;
        row.pause_reason = None;
        self.shared.journal.update_job(&row).await?;
        Ok(())
    }

    async fn resume_job(&mut self, job: JobId, from: ResumeFrom) -> Result<(), Error> {
        if self.paused.as_ref().map(|p| p.row.id) != Some(job) {
            // Adopt a job paused by a previous actor instance (the journal is
            // the source of truth).
            let row = self.shared.journal.job_row(&job).await?;
            if row.state != JobState::Paused {
                return Err(Error::new(
                    ErrorCode::EJobNotFound,
                    format!("job {} is not paused", job.0),
                ));
            }
            let confirmed = row.labels_confirmed.min(row.labels_sent);
            self.paused = Some(ParkedJob {
                resume_label: confirmed,
                retry_at: Instant::now() + FAULT_POLL,
                expires: row.expires,
                needs_user: true,
                generation: None,
                host_restart: matches!(row.pause_reason, Some(PauseReason::HostRestarted)),
                row,
            });
        }
        let mut parked = self.paused.take().expect("just ensured");
        let status = self.refresh_paused(&mut parked).await;
        if status
            .as_ref()
            .is_none_or(|s| !recovery::blocking_reasons(s).is_empty())
        {
            self.paused = Some(parked);
            return Err(Error::new(
                ErrorCode::EPrinterOffline,
                "printer is not ready to resume",
            ));
        }
        let sent = parked.row.labels_sent;
        let confirmed = parked.row.labels_confirmed.min(sent);
        let label = match from {
            ResumeFrom::FirstUnconfirmed => confirmed,
            ResumeFrom::Label(n) => n.saturating_sub(1).clamp(confirmed, sent),
            ResumeFrom::Skip => sent,
        };
        self.resume_attempt(parked, label).await
    }

    async fn on_device_back(&mut self, address: DeviceAddress) {
        let Some((job, _)) = self.reconnect.take() else {
            return;
        };
        self.row.address = address.clone();
        self.shared
            .journal
            .upsert_printer(&self.row)
            .await
            .log_err()
            .ok();
        self.close_transport().await;
        // Reopen and re-apply stored settings (the printer may have lost
        // power while disconnected).
        if self.ensure_transport().await.is_ok() {
            if let (Ok(profile), Ok(driver)) = (self.profile(), self.driver()) {
                let capabilities = driver.capabilities(&profile);
                if let Ok(resolved) = self.row.settings.resolve(&capabilities) {
                    let mut out = Vec::new();
                    if driver
                        .settings_commands(&profile, &resolved, &mut out)
                        .is_ok()
                        && !out.is_empty()
                        && let Ok(transport) = self.ensure_transport().await
                    {
                        let _ = self.write_with_retry(Arc::clone(&transport), &out).await;
                    }
                }
            }
            let Ok(row) = self.shared.journal.job_row(&job).await else {
                return;
            };
            let confirmed = row.labels_confirmed.min(row.labels_sent);
            let mut parked = ParkedJob {
                resume_label: confirmed,
                retry_at: Instant::now() + FAULT_POLL,
                expires: row.expires,
                needs_user: false,
                generation: None,
                host_restart: false,
                row,
            };
            // A new connection cannot tell whether unconfirmed output printed
            // before the old link disappeared. Clearing its buffer does not
            // resolve that uncertainty; only the caller can authorize replay.
            if confirmed < parked.row.labels_sent && !parked.row.reprint_safe {
                let reason = PauseReason::NeedsUser {
                    doubtful_from: confirmed.saturating_add(1),
                    doubtful_to: parked.row.labels_sent,
                };
                parked.row.state = JobState::Paused;
                parked.row.pause_reason = Some(reason.clone());
                parked.row.expires = Some(time::OffsetDateTime::now_utc() + PAUSE_EXPIRY);
                parked.expires = parked.row.expires;
                parked.needs_user = true;
                self.shared
                    .journal
                    .update_job(&parked.row)
                    .await
                    .log_err()
                    .ok();
                self.bus.publish(Event::JobPaused { job, reason });
                self.paused = Some(parked);
                return;
            }
            self.resume_prepared(parked, confirmed, false)
                .await
                .log_err()
                .ok();
        } else {
            self.reconnect = Some((job, Instant::now() + recovery::RECONNECT_WINDOW));
        }
    }

    // ---- transport ---------------------------------------------------------

    pub(crate) async fn ensure_transport(&mut self) -> Result<Arc<dyn Transport>, Error> {
        // A rapid down/up may leave the watch value Up while invalidating
        // counters from the previous connection. Never confirm across it.
        if let Some(rx) = &mut self.link_rx
            && rx.has_changed().unwrap_or(true)
        {
            let _ = rx.borrow_and_update();
            self.transport_generation = self.transport_generation.wrapping_add(1);
        }
        if let Some(t) = &self.transport {
            if *t.link_state().borrow() != LinkState::Down {
                self.transport_idle_at = Some(Instant::now() + IDLE_TRANSPORT);
                return Ok(Arc::clone(t));
            }
            self.close_transport().await;
        }
        let provider = self
            .providers
            .iter()
            .find(|p| p.kind() == self.row.address.kind)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("no transport provider for {:?}", self.row.address.kind),
                )
            })?;
        let profile = self.profile()?;
        let link = provider
            .open(&self.row.address, &profile.transport)
            .await
            .map_err(reyin_model::Error::from)?;
        let link: Arc<dyn Transport> = Arc::from(link);
        self.transport_generation = self.transport_generation.wrapping_add(1);
        self.link_rx = Some(link.link_state());
        self.transport = Some(Arc::clone(&link));
        self.transport_idle_at = Some(Instant::now() + IDLE_TRANSPORT);
        Ok(link)
    }

    pub(crate) async fn close_transport(&mut self) {
        self.link_rx = None;
        // Keep last_status: the public status contract falls back to the last
        // known snapshot when the link is down.
        if let Some(t) = self.transport.take() {
            let _ = t.close().await;
        }
    }

    fn poll_interval(&self) -> Duration {
        match self.row.address.kind {
            reyin_model::transport::TransportKind::Ble => self.poll_ble,
            _ => self.poll_usb,
        }
    }

    /// Query live status: driver status query first, transport port status as
    /// fallback. Returns `None` when the link is down or the printer cannot
    /// answer.
    pub(crate) async fn query_status(&mut self) -> Option<PrinterStatus> {
        let status = self.query_statuses().await?.pop()?;
        self.last_status = Some(status.clone());
        Some(status)
    }

    async fn query_statuses(&mut self) -> Option<Vec<PrinterStatus>> {
        let driver = self.driver().ok()?;
        let link = self.ensure_transport().await.ok()?;
        if let Some(query) = driver.status_query() {
            if matches!(
                driver.confirmation(),
                reyin_model::driver::Confirmation::PageReplies
            ) {
                let statuses = fresh_page_reply_status(&*link, &*driver, &query).await;
                if statuses.is_none() {
                    self.close_transport().await;
                }
                return statuses;
            }
            match write_and_read(&*link, query.request, &query.reply, query.timeout_ms).await {
                Ok(Some(reply)) => match driver.parse_status(&reply) {
                    Ok(reyin_model::driver::StatusParse::Complete(status)) => {
                        return Some(vec![status]);
                    }
                    _ => return None,
                },
                Ok(None) => return None,
                Err(_) => return None,
            }
        }
        // Fallback: USB GET_PORT_STATUS style out-of-band status.
        match link.port_status().await {
            Ok(Some(port)) => {
                let mut status = PrinterStatus::idle();
                if port.paper_empty {
                    status.state = PrinterState::Stopped;
                    status.reasons.insert(StateReason::MediaEmpty);
                }
                if port.error {
                    status.state = PrinterState::Stopped;
                }
                Some(vec![status])
            }
            _ => None,
        }
    }

    pub(crate) async fn write_with_retry(
        &mut self,
        link: Arc<dyn Transport>,
        bytes: &[u8],
    ) -> Result<(), recovery::Recover> {
        let mut attempt = 0u32;
        loop {
            // Poll the mailbox while the transport write is pending, so a stalled
            // printer does not block cancel/status until the write returns. The
            // write owns the transport, so only commands that do not write can run
            // now; everything else is deferred to the main loop in arrival order.
            if self.stop_requested() {
                return Err(recovery::Recover::Stop);
            }
            let mut write = Box::pin(link.write_all(bytes));
            let result = loop {
                // Re-check every iteration: the mailbox closing and the stop
                // signal can be ready in the same select; the watch is
                // edge-triggered, so never depend on the select picking it.
                if self.stop_requested() {
                    return Err(recovery::Recover::Stop);
                }
                if self.rx_closed {
                    tokio::select! {
                        result = &mut write => break result,
                        _ = self.stop_rx.changed() => return Err(recovery::Recover::Stop),
                    }
                } else {
                    tokio::select! {
                        result = &mut write => break result,
                        _ = self.stop_rx.changed() => return Err(recovery::Recover::Stop),
                        command = self.rx.recv() => match command {
                            Some(command) => self.handle_writing_command(command).await,
                            None => self.rx_closed = true,
                        },
                    }
                }
            };
            match result {
                Ok(()) => return Ok(()),
                Err(e) => {
                    if recovery::needs_soft_reset(&e) {
                        self.transport_generation = self.transport_generation.wrapping_add(1);
                        let _ = link.soft_reset().await;
                        // A reset may discard earlier queued pages. A new
                        // attempt must reconstruct the unconfirmed remainder.
                        return Err(recovery::Recover::Reopen);
                    }
                    match recovery::classify_transport(e, attempt) {
                        recovery::Recover::Retry { backoff } => {
                            tokio::time::sleep(backoff).await;
                            attempt += 1;
                        }
                        other => return Err(other),
                    }
                }
            }
        }
    }

    /// Handle a command that arrives while a transport write owns the link.
    async fn handle_writing_command(&mut self, command: Command) {
        match command {
            Command::CancelJob { job, reply } => {
                // Only a *Processing* job can be canceled inline: that path just
                // sets the flag/journal (no transport). Paused/Reconnecting cancels
                // call finish_cancel, which writes driver cancel commands through
                // the transport the pending write already owns — re-entering it
                // would deadlock on the USB write mutex or corrupt the wire.
                let processing = self
                    .shared
                    .journal
                    .job_row(&job)
                    .await
                    .map(|row| row.state == JobState::Processing)
                    .unwrap_or(false);
                if processing {
                    let result = Box::pin(self.cancel_job(job)).await;
                    let _ = reply.send(result);
                } else {
                    self.defer_command(Command::CancelJob { job, reply });
                }
            }
            Command::Status { reply } => {
                // A live query would steal completion frames from the write, so
                // answer from the last known snapshot.
                let _ = reply.send(self.last_status.clone().ok_or_else(|| {
                    Error::retryable(
                        ErrorCode::ETransportBusy,
                        "no status known yet while writing",
                    )
                }));
            }
            Command::Shutdown { reply } => {
                // Stop the run loop without queueing (a stalled writer must not
                // grow the queue); the reply is acknowledged after teardown.
                self.shutdown = true;
                self.shutdown_reply = Some(reply);
            }
            other => self.defer_command(other),
        }
    }

    /// Queue a command for the main loop, bounded by the mailbox capacity so a
    /// stalled write cannot grow memory without bound.
    fn defer_command(&mut self, command: Command) {
        if self.deferred.len() < MAILBOX {
            self.deferred.push_back(command);
            return;
        }
        let busy = || {
            Error::retryable(
                ErrorCode::ETransportBusy,
                "printer is busy writing; retry shortly",
            )
        };
        match command {
            Command::Submit { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::Status { reply } => {
                let _ = reply.send(Err(busy()));
            }
            Command::SetMedia { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::ApplySettings { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::Calibrate { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::Identify { reply } => {
                let _ = reply.send(Err(busy()));
            }
            Command::CancelJob { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::HoldJob { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::ReleaseJob { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            Command::ResumeJob { reply, .. } => {
                let _ = reply.send(Err(busy()));
            }
            // Discovery wake-ups are redundant if dropped; a full queue already
            // has work that will re-check links.
            Command::DeviceBack { .. } => {}
            // Shutdown is handled inline before this point.
            Command::Shutdown { reply } => {
                self.shutdown = true;
                self.shutdown_reply = Some(reply);
            }
        }
    }

    pub(crate) fn canceled_current(&self) -> Option<JobId> {
        self.canceled_flag
    }

    /// Whether a shutdown arrived while a write owned the link.
    pub(crate) fn shutting_down(&self) -> bool {
        self.shutdown
    }

    pub(crate) fn clear_canceled(&mut self, job: JobId) {
        if self.canceled_flag == Some(job) {
            self.canceled_flag = None;
        }
    }

    async fn on_link_state(&mut self, state: LinkState) {
        if state == LinkState::Down {
            self.transport_generation = self.transport_generation.wrapping_add(1);
            // The running attempt notices failed writes itself; a parked job
            // just keeps polling (status queries fail → None → keep waiting).
            if self.reconnect.is_none() && self.paused.is_none() {
                self.close_transport().await;
            }
        }
    }

    async fn teardown(&mut self) {
        #[cfg(test)]
        {
            if let Some(inner) = self.inner.upgrade() {
                let gate = crate::error::lock(&inner.teardown_gate).take();
                if let Some(gate) = gate {
                    let _ = gate.reached.send(());
                    let _ = gate.release.await;
                }
            }
        }
        self.close_transport().await;
        if let Some(mut paused) = self.paused.take() {
            // Leave the job paused for the next start (host-restart handling
            // on boot makes the state explicit).
            paused
                .row
                .pause_reason
                .get_or_insert(PauseReason::HostRestarted);
            paused.row.state = JobState::Paused;
            self.shared
                .journal
                .update_job(&paused.row)
                .await
                .log_err()
                .ok();
        }
        if let Some((job, _)) = self.reconnect.take()
            && let Ok(mut row) = self.shared.journal.job_row(&job).await
        {
            row.state = JobState::Paused;
            row.pause_reason = Some(PauseReason::HostRestarted);
            self.shared.journal.update_job(&row).await.log_err().ok();
        }
        if let Some(inner) = self.inner.upgrade() {
            let mut actors = crate::error::lock(&inner.actors);
            if let Some(mailbox) = self.mailbox.upgrade()
                && actors
                    .get(&self.row.id)
                    .is_some_and(|current| current.same_channel(&mailbox))
            {
                actors.remove(&self.row.id);
            }
        }
        // Reject further sends before acknowledging cleanup to its waiter.
        self.rx.close();
        // Forget may now delete the journal row without any old actor writing it.
        if let Some(reply) = self.shutdown_reply.take() {
            let _ = reply.send(());
        }
        tracing::debug!(printer = %self.row.id, "printer actor stopped");
    }
}

/// Read the next queued job command batch (non-blocking) inside an attempt.
pub(crate) struct Checkpoint {
    pub(crate) cancel_current: bool,
    pub(crate) shutdown: bool,
}

/// Drain pending commands from inside a running attempt.
pub(crate) async fn drain(actor: &mut Actor) -> Checkpoint {
    let mut out = Checkpoint {
        cancel_current: false,
        shutdown: false,
    };
    // Commands deferred during a write arrived first; handle them in order, then
    // the mailbox. Each batch is bounded by MAILBOX so a flood cannot starve the
    // job or the actor's timers.
    for _ in 0..MAILBOX {
        let Some(cmd) = actor.deferred.pop_front() else {
            break;
        };
        handle_drained(actor, cmd, &mut out).await;
        if out.shutdown {
            break;
        }
    }
    if out.shutdown {
        return out;
    }
    for _ in 0..MAILBOX {
        let Ok(cmd) = actor.rx.try_recv() else {
            break;
        };
        handle_drained(actor, cmd, &mut out).await;
        if out.shutdown {
            break;
        }
    }
    out
}

/// The retryable refusal for a device-writing command that arrives while a job prints.
fn busy_printing(action: &str) -> Error {
    Error::retryable(
        ErrorCode::ETransportBusy,
        format!("the printer is printing a job; {action} when it has finished"),
    )
}

/// Handle one command drained from the mailbox or the deferred queue.
async fn handle_drained(actor: &mut Actor, cmd: Command, out: &mut Checkpoint) {
    match cmd {
        Command::Submit { req, reply } => {
            let _ = reply.send(actor.submit(req).await);
        }
        Command::CancelJob { job, reply } => {
            let current = actor.canceled_flag == Some(job);
            let result = actor.cancel_job(job).await;
            let _ = reply.send(result);
            out.cancel_current |= current;
        }
        Command::HoldJob { job, reply } => {
            let _ = reply.send(actor.hold_job(job).await);
        }
        Command::ReleaseJob { job, reply } => {
            let _ = reply.send(actor.release_job(job).await);
        }
        Command::ResumeJob {
            job: _,
            from: _,
            reply,
        } => {
            // A resume can only apply between attempts (the actor runs one
            // job at a time and parked jobs live in the main loop); ask
            // the caller to retry once the current label finishes.
            let _ = reply.send(Err(Error::new(
                ErrorCode::EJobNotFound,
                "job is not paused (the printer is busy); retry shortly",
            )));
        }
        Command::Status { reply } => {
            // The active tracker owns per-page completion frames. A live
            // side query would steal those one-shot acknowledgements.
            let page_replies = actor.driver().is_ok_and(|driver| {
                matches!(
                    driver.confirmation(),
                    reyin_model::driver::Confirmation::PageReplies
                )
            });
            let status = if page_replies {
                actor.last_status.clone()
            } else {
                actor
                    .query_status()
                    .await
                    .or_else(|| actor.last_status.clone())
            };
            let _ = reply.send(
                status.ok_or_else(|| Error::new(ErrorCode::EPrinterOffline, "no status known")),
            );
        }
        Command::SetMedia { roll, media, reply } => {
            let _ = reply.send(
                actor
                    .shared
                    .journal
                    .set_media(&actor.row.id, roll, &media)
                    .await,
            );
        }
        // Commands that write to the device (settings, calibration, identify) never run
        // between two pages of a running job: they are refused as retryable busy.
        Command::ApplySettings { reply, .. } => {
            let _ = reply.send(Err(busy_printing("change settings")));
        }
        Command::Calibrate { reply, .. } => {
            let _ = reply.send(Err(busy_printing("calibrate")));
        }
        Command::Identify { reply } => {
            let _ = reply.send(Err(busy_printing("identify")));
        }
        Command::DeviceBack { address } => {
            actor.device_back_queue.push(address);
        }
        Command::Shutdown { reply } => {
            actor.shutdown = true;
            actor.shutdown_reply = Some(reply);
            out.shutdown = true;
        }
    }
}

/// Drain unsolicited frames before requesting current readiness. Preserve every
/// completion for the paused tracker; only the latest queried snapshot controls
/// readiness. Bound both frame count and time on a continuously talking device.
async fn fresh_page_reply_status(
    link: &dyn Transport,
    driver: &dyn reyin_model::driver::Driver,
    query: &reyin_model::driver::StatusQuery,
) -> Option<Vec<PrinterStatus>> {
    const MAX_FRAMES: usize = 32;
    let mut statuses = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(u64::from(query.timeout_ms));
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let reply = attempt::read_reply(
            link,
            &query.reply,
            remaining.as_millis().max(1).min(u128::from(u32::MAX)) as u32,
        )
        .await
        .ok()?;
        let Some(reply) = reply else {
            break;
        };
        let reyin_model::driver::StatusParse::Complete(status) =
            driver.parse_status(&reply).ok()?
        else {
            return None;
        };
        statuses.push(status);
        if statuses.len() >= MAX_FRAMES {
            return None;
        }
    }
    link.write_all(query.request).await.ok()?;
    let deadline = Instant::now() + Duration::from_millis(u64::from(query.timeout_ms));
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let reply = attempt::read_reply(
            link,
            &query.reply,
            remaining.as_millis().max(1).min(u128::from(u32::MAX)) as u32,
        )
        .await
        .ok()??;
        let reyin_model::driver::StatusParse::Complete(status) =
            driver.parse_status(&reply).ok()?
        else {
            return None;
        };
        let completed = status.page_completed;
        statuses.push(status);
        if statuses.len() >= MAX_FRAMES {
            return None;
        }
        if !completed {
            return Some(statuses);
        }
    }
}

/// Write a request and read one frame; an empty timeout is `Ok(None)`,
/// while a partial-frame timeout is a typed pipe error.
pub(crate) async fn write_and_read(
    link: &dyn Transport,
    request: &[u8],
    framing: &reyin_model::driver::ReplyFraming,
    timeout_ms: u32,
) -> Result<Option<Vec<u8>>, TransportError> {
    link.write_all(request).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let mut buf: Vec<u8> = Vec::new();
    let mut scratch = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(TransportError::Pipe("partial reply timed out".into()))
            };
        }
        // A fixed reply can be followed immediately by another completion
        // notification. Never consume bytes belonging to that next frame.
        let read_len = match framing {
            reyin_model::driver::ReplyFraming::Fixed(len) => {
                len.saturating_sub(buf.len()).min(scratch.len())
            }
            _ => scratch.len(),
        };
        let n = link.read(&mut scratch[..read_len], remaining).await?;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(TransportError::Pipe("partial reply timed out".into()))
            };
        }
        buf.extend_from_slice(&scratch[..n]);
        match framing.complete_len(&buf) {
            Ok(Some(_)) => return Ok(Some(buf)),
            Ok(None) => continue,
            Err(e) => {
                return Err(TransportError::Pipe(e.message));
            }
        }
    }
}

fn pause_reason_for(reasons: &[StateReason]) -> PauseReason {
    PauseReason::Printer {
        reasons: reasons.to_vec(),
    }
}

enum StartError {
    Done,
    Wait,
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

/// The layer order of a print: printer settings < loaded media < label document
/// defaults (labels only) < the job's own options. Shared by submit and preflight
/// so both resolve the same options.
pub(crate) fn layered_options(
    job: &reyin_model::options::PrintOptions,
    label_defaults: Option<reyin_model::options::PrintOptions>,
    media: Option<&reyin_model::media::MediaProfile>,
    printer_settings: &reyin_model::options::PrintOptions,
) -> reyin_model::options::PrintOptions {
    let media = media
        .map(|m| {
            let mut options = m.options.clone();
            options.media_size = Some(m.size);
            if let reyin_model::media::DpiChoice::Fixed(dpi) = m.dpi {
                options.resolution = Some(dpi);
            }
            options
        })
        .unwrap_or_default()
        .over(printer_settings);
    match label_defaults {
        Some(template) => job.clone().over(&template.over(&media)),
        None => job.clone().over(&media),
    }
}

/// Extract (format, bytes) from a document.
/// Whether the document names a raw format up front (no sniffing needed).
fn declares_raw(document: &reyin_model::document::Document) -> bool {
    use reyin_model::document::{Document, DocumentFormat};
    matches!(
        document,
        Document::Bytes {
            format: DocumentFormat::Raw(_),
            ..
        } | Document::File {
            format: Some(DocumentFormat::Raw(_)),
            ..
        }
    )
}

fn untrusted_raw_job() -> Error {
    Error::new(
        ErrorCode::EUnsupportedOption,
        "raw printer-command jobs cannot be printed when values come from an untrusted source",
    )
}

async fn read_document(
    doc: &reyin_model::document::Document,
) -> Result<(reyin_model::document::DocumentFormat, bytes::Bytes), Error> {
    use reyin_model::document::Document;
    match doc {
        Document::Bytes { format, data } => Ok((format.clone(), data.clone())),
        Document::File { format, path } => {
            use tokio::io::AsyncReadExt as _;
            let file = tokio::fs::File::open(path)
                .await
                .map_err(|e| error::invalid(format!("open {}: {e}", path.display())))?;
            let mut data = Vec::new();
            file.take(crate::journal::spool::MAX_SPOOL_BYTES + 1)
                .read_to_end(&mut data)
                .await
                .map_err(|e| error::invalid(format!("read {}: {e}", path.display())))?;
            if data.len() as u64 > crate::journal::spool::MAX_SPOOL_BYTES {
                return Err(error::too_large("document exceeds spool limit"));
            }
            let format = match format {
                Some(f) => f.clone(),
                None => sniff(&data).await?,
            };
            Ok((format, data.into()))
        }
        Document::Label { .. } => Ok((
            reyin_model::document::DocumentFormat::Label,
            bytes::Bytes::new(),
        )),
        // Document is non_exhaustive: refuse a future document kind this build
        // cannot spool instead of guessing.
        _ => Err(error::invalid("unsupported document kind")),
    }
}

async fn sniff(data: &[u8]) -> Result<reyin_model::document::DocumentFormat, Error> {
    #[cfg(feature = "formats")]
    {
        reyin_formats::sniff(data)
            .ok_or_else(|| error::unsupported_format("could not detect the document format"))
    }
    #[cfg(not(feature = "formats"))]
    {
        let _ = data;
        Err(error::unsupported_format(
            "format detection needs the `formats` feature",
        ))
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;
    use reyin_model::{
        driver::ReplyFraming,
        testing::LoopbackTransport,
        transport::{TransportInfo, TransportKind},
    };

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn fixed_query_preserves_coalesced_completion_frames() {
        let link = LoopbackTransport::new(TransportInfo {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "frames".into(),
            },
            mtu: None,
            bidirectional: true,
        });
        link.push_reply([vec![1; 32], vec![2; 32], vec![3; 32]].concat());
        for value in 1..=3 {
            assert_eq!(
                write_and_read(&link, b"", &ReplyFraming::Fixed(32), 100)
                    .await
                    .unwrap(),
                Some(vec![value; 32])
            );
        }
    }
    struct QueryReplyLink(LoopbackTransport);
    #[async_trait::async_trait]
    impl Transport for QueryReplyLink {
        fn info(&self) -> &TransportInfo {
            self.0.info()
        }
        async fn write_all(&self, bytes: &[u8]) -> Result<(), TransportError> {
            self.0.write_all(bytes).await?;
            self.0
                .push_reply(reyin_sim::brother::status_reply(false, false, false));
            Ok(())
        }
        async fn read(&self, bytes: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
            self.0.read(bytes, timeout).await
        }
        async fn soft_reset(&self) -> Result<(), TransportError> {
            self.0.soft_reset().await
        }
        fn link_state(&self) -> watch::Receiver<LinkState> {
            self.0.link_state()
        }
        async fn close(&self) -> Result<(), TransportError> {
            self.0.close().await
        }
    }
    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn readiness_drains_old_faults_but_retains_completion_counts() {
        use reyin_model::driver::Driver;
        let link = QueryReplyLink(LoopbackTransport::new(TransportInfo {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "freshness".into(),
            },
            mtu: None,
            bidirectional: true,
        }));
        link.0.push_reply(
            [
                reyin_sim::brother::status_reply(false, true, false),
                reyin_sim::brother::status_reply(true, false, false),
                reyin_sim::brother::status_reply(true, false, false),
            ]
            .concat(),
        );
        let driver = reyin_driver_brother_ql::BrotherQlDriver;
        let statuses = fresh_page_reply_status(&link, &driver, &driver.status_query().unwrap())
            .await
            .unwrap();
        assert_eq!(statuses.len(), 4);
        assert!(!recovery::blocking_reasons(&statuses[0]).is_empty());
        assert_eq!(
            statuses
                .iter()
                .filter(|status| status.page_completed)
                .count(),
            2
        );
        assert!(recovery::blocking_reasons(statuses.last().unwrap()).is_empty());
        assert_eq!(link.0.written(), b"\x1biS");
    }
}
