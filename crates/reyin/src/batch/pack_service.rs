//! The pack service: planning, running and queueing label packs in process.
//!
//! One [`PackService`] runs over a built [`Manager`](crate::Manager). It owns one
//! [`PackRuns`], one [`QueueService`] over it and one background loop, so no caller drives a
//! run: the loop pumps the queue and drives every running pack run. The rules:
//!
//! * A restart never resumes printing: pack runs and queue items come back paused (or still
//!   pending) and a person resumes or prints them. `auto_resume` is forced off.
//! * Shutdown stops the loop, pauses the queue and pauses every running pack run before the
//!   engine stops. Chunks already in the engine stay the engine's.
//! * Every plan and run is unattended unless the host says otherwise. A person-start enters
//!   only as the plan origin the host passes to [`PackService::plan_pack_with_origin`] and as
//!   the hook of [`PackService::start_pack_with`]. This module names no proof type, builds no
//!   person origin and stores no person-start.
//! * One service per engine. Two services over one manager would run a run twice; the
//!   blocking handle enforces this, but the async caller must not call
//!   [`PackService::start`] twice for one manager.
//! * A service and a [`BatchService`](super::BatchService) can share one journal: each loads
//!   only the rows of its own kind.
//!
//! # What a person-start covers
//!
//! The hook of [`PackService::start_pack_with`] receives a **fresh** [`PackRuns`] built for
//! that one call, never the service's own. Whatever the hook sets on it (a person's value
//! source, say) lives and dies with the run it starts: the service's own [`PackRuns`], and so
//! every later call, the queue and every run the loop reloads, never see it. There is nothing
//! to restore on an error or a panic, because nothing of the service was changed. The start
//! is serialized with every other start of the service, and a plan whose idempotency key
//! already names a run never goes through the hook: it returns that run (a person-start does
//! not create a second handle on a run that exists).
//!
//! # One handle per run
//!
//! A run is live in exactly one place: the person map of the service (started with a hook) or
//! the service's own run service (everything else, the queue's included). Every start, retry,
//! resume and lookup asks the person map first and only then the run service, and a key that
//! names a person-started run returns that run's handle (a queue add for it is refused with
//! `IdempotencyConflict`), so a run is never loaded from the journal a second time while a
//! handle is live. The start gate also covers the queue's release (the loop and every queue
//! call that pumps take it), so a queue release and a start cannot interleave.
//!
//! # Shutdown, failure and memory
//!
//! `shutdown` waits for the calls in flight, keeps new ones out and then pauses what runs, so
//! nothing is running or submitting when it returns. If the background loop panics the
//! service is failed: every later call except the stopping ones (`pause`, `cancel`,
//! `queue_pause_all`, `shutdown`) returns an error, and only a fixed message is logged, never
//! row values. The newest [`KEEP_FINISHED`] finished person-started runs stay in memory; older
//! ones are forgotten and reload from the journal, unattended, when asked for. Runs the
//! queue or the service's own run service hold are not trimmed (the queue keeps its own
//! handle on them, and a second one would be a second handle on a run).
//!
//! A run started with a hook keeps the host the hook built for as long as the process holds
//! it, as a batch does for `pause`, `resume` and `resolve_interrupted`. A retry of a finished
//! run runs on a run reloaded from the journal, which is unattended. A run the queue holds is
//! never a person's start: the queue has no hook.
//!
//! # The queue contract (decision D2)
//!
//! The service is the editor's way to the one native print queue: besides the pack calls it
//! wraps the contract operations of `reyin_model::queue` (`queue_add_picture`,
//! `queue_add_label`, `queue_set_copies`, `queue_note_loaded`, `queue_pause_group`,
//! `queue_resume_item`, `queue_clear_done`, `queue_totals`, `queue_revision`,
//! `queue_capabilities`, `queue_print_all_confirmed`, `queue_continue_group` and
//! `queue_events`). They return the contract's [`QueueError`]. A label's values are trusted
//! only when the caller built the [`LabelRequest`] with the sealed proof of a person's typing
//! (`LabelRequest::typed_by_person` consumes it): this module names no proof type, and an
//! untrusted label with a raw printer-command element is refused by core. A release asks for
//! a [`ConfirmationToken`] taken from `queue_totals` (or `queue_revision`): a token from an
//! older revision releases nothing and returns `Changed`. The caller owns the native question.

//! Errors, logs and events hold identifiers, states and counts, never a value. A secret
//! enters only as a [`SecretText`] and no returned type holds one.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reyin_batch::pack::{PackPlan, PackSpec, Page, plan_pack};
use reyin_batch::pack_run::{PackRun, PackRuns, PrinterShare};
use reyin_batch::queue::{
    ItemId, LabelRequest, PrintScope, QueueGroup, QueueItem, QueueLimits, QueueService,
    ReleaseOutcome,
};
use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPauseReason, BatchState, CorePlanHost, CoreStore, Doubt,
    PlanOrigin, ResumeFrom, RetryOptions, RetryReport, RowCounts, RowState, StartOptions,
};
use reyin_data::Budget;
use reyin_data::pack::SecretText;
use reyin_model::queue::{
    self as contract, ConfirmationToken, CopiesChange, PictureJob, PrintQueueContract,
    QueueCapabilities, QueueError, QueueEvents, QueueItemId, QueueRevision, QueueTotals,
};
use tokio::sync::watch;

use super::service::{DEFAULT_TICK, MIN_TICK};
use crate::{MediaSize, PrinterId};

/// A shut-down or failed service as the contract's error: a code, no value. Every other
/// error comes from the queue's own mapping (`reyin-batch`'s contract methods).
fn contract_err(e: BatchError) -> QueueError {
    QueueError::Backend {
        message: e.code().as_str().to_owned(),
    }
}

/// What the pack service needs to start.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PackSettings {
    /// The batch layer's settings (window, caps, retention). `auto_resume` is ignored: the
    /// service never resumes a run by itself.
    pub config: BatchConfig,
    /// How often the loop pumps the queue and drives the runs, at least
    /// [`MIN_TICK`](super::MIN_TICK).
    pub tick: Duration,
    /// Finished person-started runs kept in memory, the newest ones, at least 1 (default
    /// [`KEEP_FINISHED`]).
    pub keep_finished: usize,
    /// Where the queue stores picture items that hold no secret, so they survive a restart
    /// (`QueueService::set_picture_store`). `None` (the default): only pictures with
    /// `contains_secrets` are accepted, in memory; any other is refused as `Unsupported`.
    pub picture_store: Option<std::path::PathBuf>,
}

impl Default for PackSettings {
    fn default() -> Self {
        Self {
            config: BatchConfig::default(),
            tick: DEFAULT_TICK,
            keep_finished: KEEP_FINISHED,
            picture_store: None,
        }
    }
}

/// A pack run just started.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartedPack {
    /// The run. The same idempotency key and plan return the run that exists.
    pub id: BatchId,
    /// The state after the start.
    pub state: BatchState,
}

/// The state a control call left a run in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackSnapshot {
    /// The state.
    pub state: BatchState,
    /// Entries by state.
    pub counts: RowCounts,
}

/// A pack run as the service holds it. Ids, states and counts only: never a value.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PackRunStatus {
    /// The run.
    pub id: BatchId,
    /// The title the plan was given (never derived from a value).
    pub title: String,
    /// The state.
    pub state: BatchState,
    /// Why the run is paused.
    pub pause_reason: Option<BatchPauseReason>,
    /// Entries by state.
    pub counts: RowCounts,
    /// What the doubtful labels of a paused run wait for, when it has some, or whether a part
    /// that core no longer resumes leaves anything that can go on ([`Doubt::ExpiredUnsent`]).
    /// Only [`Doubt::NeedsChoice`] can be answered with
    /// [`resolve_interrupted`](PackService::resolve_interrupted).
    pub doubt: Option<Doubt>,
    /// The run carries a secret: it lives in this process only and does not resume after a
    /// restart.
    pub contains_secrets: bool,
    /// What each printer takes from the run.
    pub shares: Vec<PrinterShare>,
    /// Bytes of the run's spool.
    pub spool_bytes: u64,
    /// A template of the run has a counter.
    pub has_counter: bool,
    /// Printers that wait for a person to confirm a roll, with the label size to load.
    pub held_printers: Vec<(PrinterId, MediaSize)>,
    /// The run is paused because a printer reports a problem.
    pub printer_problem: bool,
    /// Printers on which an entry failed or is doubtful.
    pub failed_printers: Vec<PrinterId>,
}

/// A refused [`PackService::supply_secret`]: the error, and the plan back, unchanged.
///
/// The plan is cancel-safe: a refused value leaves it as it was, so the caller can ask again.
#[non_exhaustive]
pub struct SupplyRefused<E> {
    /// Why the value was refused.
    pub error: E,
    /// The plan, as it was before the call.
    pub plan: Box<PackPlan>,
}

impl<E: std::fmt::Debug> std::fmt::Debug for SupplyRefused<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupplyRefused")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<E: std::fmt::Display> std::fmt::Display for SupplyRefused<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl<E: std::error::Error + 'static> std::error::Error for SupplyRefused<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Finished person-started runs kept in memory (the newest); older ones reload from the
/// journal on demand.
pub const KEEP_FINISHED: usize = 64;

/// How often a blocking queue-event subscriber that missed events is offered `Resync` again
/// while its channel is full.
pub const RESYNC_RETRY: Duration = Duration::from_millis(100);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn shut_down() -> BatchError {
    BatchError::Core(reyin_model::Error::new(
        reyin_model::ErrorCode::EBatchState,
        "the pack service is shut down",
    ))
}

/// The pack service. Create it with [`PackService::start`].
///
/// ```no_run
/// use reyin::batch::{BatchError, PackService, PackSettings, StartMode, StartOptions};
/// use reyin::batch::pack::PackSpec;
///
/// # async fn demo(manager: reyin::Manager, spec: PackSpec) -> Result<(), BatchError> {
/// let svc = PackService::start(manager, PackSettings::default()).await?;
/// let plan = svc.plan_pack(spec).await?;
/// let mut opts = StartOptions::default();
/// opts.start_mode = StartMode::Immediate;
/// let started = svc.start_pack(plan, opts).await?;
/// println!("{}", svc.status(&started.id).await?.state);
/// svc.shutdown().await;
/// # Ok(())
/// # }
/// ```
pub struct PackService {
    manager: crate::Manager,
    config: BatchConfig,
    runs: PackRuns,
    queue: QueueService,
    engine: crate::templates::Engine,
    /// Runs started with a person-start hook, by id. They keep the host the hook built.
    person: Mutex<HashMap<String, PackRun>>,
    /// Serializes every start (and queue add), so the key check and the create cannot
    /// interleave with another start of this service.
    start_gate: tokio::sync::Mutex<()>,
    /// Serializes retries, so a finished person run is replaced by one reloaded unattended
    /// without two handles acting on one run.
    retry_gate: tokio::sync::Mutex<()>,
    /// Every state-changing call holds it shared while it runs; `shutdown` takes it
    /// exclusively, so it waits for calls in flight and no call starts after it.
    calls: tokio::sync::RwLock<()>,
    /// Set when the background loop panicked: every later call is an error.
    failed: Arc<AtomicBool>,
    /// Test seam: make the next tick panic.
    #[cfg(feature = "test-util")]
    panic_tick: AtomicBool,
    /// Test seam: milliseconds a state-changing call waits after it was admitted.
    #[cfg(feature = "test-util")]
    enter_delay_ms: std::sync::atomic::AtomicU64,
    /// Finished runs in the order they were first seen finished (the newest are kept).
    finished: Mutex<VecDeque<String>>,
    keep_finished: usize,
    stop: watch::Sender<bool>,
    closed: AtomicBool,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
    recovered_runs: usize,
    recovered_items: usize,
}

impl std::fmt::Debug for PackService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackService").finish_non_exhaustive()
    }
}

impl PackService {
    /// Start the service over a built engine: recover the journal's unfinished pack runs and
    /// the queue (paused, never resumed), run the retention pass and start the background
    /// loop. Needs a Tokio runtime.
    ///
    /// # Errors
    /// An invalid configuration, or a journal that cannot be read.
    pub async fn start(
        manager: crate::Manager,
        settings: PackSettings,
    ) -> Result<Arc<Self>, BatchError> {
        let PackSettings {
            mut config,
            tick,
            keep_finished,
            picture_store,
        } = settings;
        if keep_finished == 0 {
            return Err(BatchError::InvalidSpec {
                field: "keep_finished",
            });
        }
        if tick < MIN_TICK {
            return Err(BatchError::InvalidSpec { field: "tick" });
        }
        // A restart is never a resume: whatever the caller asked, nothing resumes by itself.
        config.auto_resume = false;
        config.validate()?;
        if let Err(e) = CoreStore::new(&manager)
            .prune_expired(config.retention, time::OffsetDateTime::now_utc())
            .await
        {
            tracing::warn!(code = e.code().as_str(), "pack retention pass failed");
        }
        let runs = PackRuns::new(&manager, config.clone())?;
        let queue = QueueService::with_runs(&manager, runs.clone())?;
        if let Some(dir) = picture_store {
            // Before the recovery, which loads the stored pictures.
            queue.set_picture_store(dir)?;
        }
        queue.recover().await?;
        let recovered_runs = runs.runs().len();
        let recovered_items = queue.list().await?.len();
        let (stop, _) = watch::channel(false);
        let failed = Arc::new(AtomicBool::new(false));
        let service = Arc::new(Self {
            manager,
            config,
            runs,
            queue,
            engine: crate::templates::Engine::new(),
            person: Mutex::new(HashMap::new()),
            start_gate: tokio::sync::Mutex::new(()),
            retry_gate: tokio::sync::Mutex::new(()),
            calls: tokio::sync::RwLock::new(()),
            failed: Arc::clone(&failed),
            #[cfg(feature = "test-util")]
            panic_tick: AtomicBool::new(false),
            #[cfg(feature = "test-util")]
            enter_delay_ms: std::sync::atomic::AtomicU64::new(0),
            finished: Mutex::new(VecDeque::new()),
            keep_finished,
            stop,
            closed: AtomicBool::new(false),
            driver: Mutex::new(None),
            recovered_runs,
            recovered_items,
        });
        let weak = Arc::downgrade(&service);
        let mut stopped = service.stop.subscribe();
        let inner = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(tick) => {}
                    _ = stopped.changed() => break,
                }
                let Some(service) = weak.upgrade() else { break };
                service.tick().await;
            }
        });
        // A panic in the loop must not be silent: the service reports itself failed and
        // every later call is an error. Only a fixed message is logged, never the payload.
        let flag = Arc::clone(&failed);
        let handle = tokio::spawn(async move {
            if let Err(e) = inner.await
                && e.is_panic()
            {
                flag.store(true, Ordering::Release);
                tracing::error!("the pack service loop panicked; the service is failed");
            }
        });
        *lock(&service.driver) = Some(handle);
        Ok(service)
    }

    /// Pack runs the start-up recovery loaded (each paused, or still pending).
    #[must_use]
    pub fn recovered_runs(&self) -> usize {
        self.recovered_runs
    }

    /// Queue items present after the start-up recovery.
    #[must_use]
    pub fn recovered_items(&self) -> usize {
        self.recovered_items
    }

    /// The batch layer's configuration in force (`auto_resume` is always false).
    #[must_use]
    pub fn config(&self) -> &BatchConfig {
        &self.config
    }

    /// Whether the service accepts a call: not shut down and not failed.
    fn check(&self) -> Result<(), BatchError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(shut_down());
        }
        if self.failed.load(Ordering::Acquire) {
            return Err(BatchError::Core(reyin_model::Error::new(
                reyin_model::ErrorCode::EBatchState,
                "the pack service failed and must be restarted",
            )));
        }
        Ok(())
    }

    /// Enter a state-changing call: shared with other calls, exclusive of `shutdown`.
    async fn enter(&self) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, BatchError> {
        let guard = self.calls.read().await;
        self.check()?;
        #[cfg(feature = "test-util")]
        {
            let delay = self.enter_delay_ms.load(Ordering::Acquire);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        Ok(guard)
    }

    /// A person-started run that the plan's idempotency key names, if any. A run lives in
    /// exactly one registry: the person map here, or the service's own run service.
    async fn person_by_key(&self, plan: &PackPlan) -> Result<Option<PackRun>, BatchError> {
        let Some(key) = plan.idempotency_key() else {
            return Ok(None);
        };
        let Some(rec) = self
            .manager
            .batch_log()
            .find_by_key(key)
            .await
            .map_err(BatchError::Core)?
        else {
            return Ok(None);
        };
        Ok(lock(&self.person).get(rec.id.as_str()).cloned())
    }

    /// How many live handles this service holds on a run (a test seam: it must be 0 or 1).
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    #[must_use]
    pub fn live_handles(&self, id: &BatchId) -> usize {
        usize::from(lock(&self.person).contains_key(id.as_str()))
            + self
                .runs
                .runs()
                .iter()
                .filter(|r| r.id().as_str() == id.as_str())
                .count()
    }

    /// Test seam: every state-changing call waits this long after it was admitted, so a
    /// test can hold calls in flight while `shutdown` starts.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn delay_calls_for_tests(&self, ms: u64) {
        self.enter_delay_ms.store(ms, Ordering::Release);
    }

    /// Test seam: the next tick of the loop panics.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn panic_next_tick_for_tests(&self) {
        self.panic_tick.store(true, Ordering::Release);
    }

    /// Every run the loop drives: the service's own and the person-started ones.
    fn held(&self) -> Vec<PackRun> {
        let mut all = self.runs.runs();
        let seen: HashSet<String> = all.iter().map(|r| r.id().to_string()).collect();
        all.extend(
            lock(&self.person)
                .iter()
                .filter(|(id, _)| !seen.contains(*id))
                .map(|(_, r)| r.clone()),
        );
        all
    }

    async fn tick(&self) {
        #[cfg(feature = "test-util")]
        assert!(
            !self.panic_tick.swap(false, Ordering::AcqRel),
            "pack loop test panic"
        );
        {
            // The queue's release can create a run: it takes the gate every start takes.
            let _start = self.start_gate.lock().await;
            if let Err(e) = self.queue.pump().await {
                tracing::warn!(code = e.code().as_str(), "pack queue pump failed");
            }
        }
        for run in self.held() {
            // Expires a secret that waited too long; a no-op for a run without secrets.
            if let Err(e) = run.expire_secrets(Instant::now()).await {
                tracing::warn!(run = %run.id(), code = e.code().as_str(), "pack expiry failed");
            }
            if matches!(
                run.state().await,
                BatchState::Running | BatchState::Canceling
            ) && let Err(e) = run.drive().await
            {
                tracing::warn!(run = %run.id(), code = e.code().as_str(), "pack drive failed");
            }
        }
        self.trim_finished().await;
    }

    /// Keep the newest `keep_finished` finished person-started runs in memory: the older
    /// ones are forgotten and, if asked for again, reload from the journal (unattended).
    ///
    /// Only the person map is trimmed. A run the queue holds, or that the service's own run
    /// service holds for any other reason, is never forgotten: the queue keeps its own handle
    /// on it, and a second handle would let a retry act on a handle the queue does not see.
    /// Trimming takes the retry gate, so it cannot forget a run a retry just took. The order
    /// list holds only ids of the person map.
    async fn trim_finished(&self) {
        let _retry = self.retry_gate.lock().await;
        let people: Vec<PackRun> = lock(&self.person).values().cloned().collect();
        let mut finished = HashSet::new();
        for run in &people {
            if run.state().await.is_finished() {
                finished.insert(run.id().to_string());
            }
        }
        let excess: Vec<String> = {
            let person = lock(&self.person);
            let mut order = lock(&self.finished);
            // Forget ids that left the map (retried, or trimmed) and note new finishes.
            order.retain(|id| person.contains_key(id) && finished.contains(id));
            for id in &finished {
                if !order.contains(id) {
                    order.push_back(id.clone());
                }
            }
            let over = order.len().saturating_sub(self.keep_finished);
            order.drain(..over).collect()
        };
        let mut person = lock(&self.person);
        for id in excess {
            person.remove(&id);
        }
    }

    /// Stop the loop, pause the queue and leave every running pack run paused for the next
    /// start. Call it before the engine stops. Idempotent. After it, calls that would start
    /// or advance a run are refused.
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.stop.send(true);
        let handle = lock(&self.driver).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        // Wait for calls in flight and keep new ones out: after this, nothing can start,
        // resume or drive a run until the pauses below are done.
        let _calls = self.calls.write().await;
        let _start = self.start_gate.lock().await;
        let _retry = self.retry_gate.lock().await;
        self.queue.pause_all().await;
        for run in self.held() {
            if matches!(run.state().await, BatchState::Running) {
                if let Err(e) = run.pause().await {
                    tracing::warn!(run = %run.id(), code = e.code().as_str(), "pack shutdown pause failed");
                }
                // One last round records what the engine reports; nothing is submitted
                // while the run is paused.
                let _ = run.drive().await;
            }
        }
    }

    // ---- planning -------------------------------------------------------------------

    /// Plan a pack as an unattended start: values are untrusted and the batch layer's caps
    /// apply. Nothing is stored or sent; check the plan's preview before starting.
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub async fn plan_pack(&self, spec: PackSpec) -> Result<PackPlan, BatchError> {
        self.plan_pack_with_origin(spec, PlanOrigin::unattended(), &Budget::default())
            .await
    }

    /// Plan a pack with an explicit origin and budget. The origin is whatever the host got
    /// from its person-start; this module builds none.
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub async fn plan_pack_with_origin(
        &self,
        spec: PackSpec,
        origin: PlanOrigin,
        budget: &Budget,
    ) -> Result<PackPlan, BatchError> {
        self.check()?;
        plan_pack(
            &CorePlanHost::new(&self.manager),
            &self.engine,
            spec,
            &self.config,
            origin,
            budget,
        )
        .await
    }

    /// Supply (or replace) the value of a prompt of a plan that waits for one. The plan goes
    /// in and comes back, because a blocking caller cannot hold `&mut` across the worker. A
    /// refused value returns the plan unchanged inside the error. The service keeps no copy.
    ///
    /// # Errors
    /// `InvalidSpec` (`secrets`) for an unknown member or prompt, `PackSecretInMetadata`,
    /// `PackSecretUntrusted` for an unattended plan, and core errors.
    pub async fn supply_secret(
        &self,
        plan: PackPlan,
        member: &str,
        key: &str,
        value: SecretText,
        budget: &Budget,
    ) -> Result<PackPlan, SupplyRefused<BatchError>> {
        let mut plan = plan;
        match plan
            .supply_secret(
                &CorePlanHost::new(&self.manager),
                &self.engine,
                member,
                key,
                value,
                budget,
            )
            .await
        {
            Ok(()) => Ok(plan),
            Err(error) => Err(SupplyRefused {
                error,
                plan: Box::new(plan),
            }),
        }
    }

    // ---- starting -------------------------------------------------------------------

    /// Start an unattended pack run from a plan. The loop drives it; no caller does.
    ///
    /// # Errors
    /// `PackNeedsSecret`, `PackSecretTransport`, `IdempotencyConflict`, `InvalidSpec`,
    /// `TooLarge` and journal errors, as [`PackRuns::start_pack`].
    pub async fn start_pack(
        &self,
        plan: PackPlan,
        opts: StartOptions,
    ) -> Result<StartedPack, BatchError> {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        // A key that names a person-started run returns that run's handle: one handle
        // per run, never a second one loaded from the journal.
        let run = match self.person_by_key(&plan).await? {
            Some(run) => run,
            None => self.runs.start_pack(plan, opts).await?,
        };
        Ok(StartedPack {
            id: run.id().clone(),
            state: run.state().await,
        })
    }

    /// Start a pack run with a hook on a run service built for this call. A person's start
    /// passes `move |r| r.with_local_user(&user)`: the closure must be `'static`, and it
    /// shapes a [`PackRuns`] that exists for this one start (see the module notes), so what
    /// it sets cannot outlive the run it starts. The hook is not called when the plan's
    /// idempotency key already names a run: that run is returned and nothing new starts.
    ///
    /// # Errors
    /// As [`start_pack`](Self::start_pack).
    pub async fn start_pack_with<F>(
        &self,
        plan: PackPlan,
        opts: StartOptions,
        hook: F,
    ) -> Result<StartedPack, BatchError>
    where
        F: FnOnce(PackRuns) -> PackRuns + Send + 'static,
    {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        if let Some(run) = self.person_by_key(&plan).await? {
            return Ok(StartedPack {
                id: run.id().clone(),
                state: run.state().await,
            });
        }
        if let Some(key) = plan.idempotency_key()
            && self
                .manager
                .batch_log()
                .find_by_key(key)
                .await
                .map_err(BatchError::Core)?
                .is_some()
        {
            // The key names a run of the service's own run service (the person map was
            // checked above): it finds or loads it there, so no second handle exists on
            // it. The hook is not used.
            let run = self.runs.start_pack(plan, opts).await?;
            return Ok(StartedPack {
                id: run.id().clone(),
                state: run.state().await,
            });
        }
        let scoped = hook(PackRuns::new(&self.manager, self.config.clone())?);
        // A person's plan (a local file, or records typed in the editor) starts only with the
        // person's host, and an unattended plan only without one. Checked before the journal
        // is touched; plain booleans, so this module names no proof type.
        let origin = plan.preview().origin;
        if origin.is_person() != scoped.is_local_user() {
            return Err(BatchError::InvalidSpec { field: "origin" });
        }
        let run = scoped.start_pack(plan, opts).await?;
        let started = StartedPack {
            id: run.id().clone(),
            state: run.state().await,
        };
        lock(&self.person).insert(run.id().to_string(), run);
        Ok(started)
    }

    // ---- one run --------------------------------------------------------------------

    /// The run of an id: a person-started run this service holds, one of its own, or one
    /// loaded from the journal (unattended).
    async fn run_for(&self, id: &BatchId) -> Result<PackRun, BatchError> {
        let held = lock(&self.person).get(id.as_str()).cloned();
        match held {
            Some(run) => Ok(run),
            None => self.runs.load(id).await,
        }
    }

    async fn snapshot(run: &PackRun) -> PackSnapshot {
        PackSnapshot {
            state: run.state().await,
            counts: run.counts().await,
        }
    }

    /// One round after a transition that already committed: an error here must not turn the
    /// call into a refusal, so it is logged and the loop tries again at the next tick.
    async fn drive_quiet(run: &PackRun) {
        if let Err(e) = run.drive().await {
            tracing::warn!(
                code = e.code().as_str(),
                "pack drive after a control call failed"
            );
        }
    }

    /// One run as the service holds it.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND`, `Unknown` for a row that is not a pack run, and journal errors.
    pub async fn status(&self, id: &BatchId) -> Result<PackRunStatus, BatchError> {
        self.check()?;
        let run = self.run_for(id).await?;
        let state = run.state().await;
        let doubt = match state {
            BatchState::Paused => run.doubt().await?,
            _ => None,
        };
        Ok(PackRunStatus {
            id: run.id().clone(),
            title: run.title().to_owned(),
            state,
            doubt,
            pause_reason: run.pause_reason().await,
            counts: run.counts().await,
            contains_secrets: run.contains_secrets(),
            shares: run.shares().to_vec(),
            spool_bytes: run.spool_bytes(),
            has_counter: run.has_counter(),
            held_printers: run.held_printers().await,
            printer_problem: run.printer_problem().await,
            failed_printers: run.failed_printers().await,
        })
    }

    /// One page of a run's entries: the entry number and its state. The limit is 1 to
    /// [`Page::MAX_LIMIT`] (1,000 entries of the plan's page, not the journal's
    /// `MAX_ROW_PAGE`).
    ///
    /// # Errors
    /// `InvalidSpec` for a limit outside the range, and the errors of [`status`](Self::status).
    pub async fn entries(
        &self,
        id: &BatchId,
        page: Page,
    ) -> Result<Vec<(u32, RowState)>, BatchError> {
        self.check()?;
        if page.limit == 0 || page.limit > Page::MAX_LIMIT {
            return Err(BatchError::InvalidSpec { field: "limit" });
        }
        let run = self.run_for(id).await?;
        Ok(run
            .entries()
            .await
            .into_iter()
            .skip(page.offset)
            .take(page.limit)
            .collect())
    }

    /// Pause a run (a person's pause: it stays paused until resumed).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn pause(&self, id: &BatchId) -> Result<PackSnapshot, BatchError> {
        let run = self.run_for(id).await?;
        run.pause().await?;
        Ok(Self::snapshot(&run).await)
    }

    /// Resume a paused run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resume(&self, id: &BatchId) -> Result<PackSnapshot, BatchError> {
        let _call = self.enter().await?;
        let run = self.run_for(id).await?;
        run.resume().await?;
        Self::drive_quiet(&run).await;
        Ok(Self::snapshot(&run).await)
    }

    /// Release a pending run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn release(&self, id: &BatchId) -> Result<PackSnapshot, BatchError> {
        let _call = self.enter().await?;
        let run = self.run_for(id).await?;
        run.release().await?;
        Self::drive_quiet(&run).await;
        Ok(Self::snapshot(&run).await)
    }

    /// Cancel a run.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn cancel(&self, id: &BatchId) -> Result<PackSnapshot, BatchError> {
        let run = self.run_for(id).await?;
        run.cancel().await?;
        Ok(Self::snapshot(&run).await)
    }

    /// Put failed entries (and, when asked, entries with an unknown outcome) into new chunks.
    /// A run that finished is reloaded from the journal first, so the retry is unattended
    /// whatever started the run.
    ///
    /// # Errors
    /// The batch layer's errors; `PackNeedsSecret` for a run whose secret was used.
    pub async fn retry_failed(
        &self,
        id: &BatchId,
        options: RetryOptions,
    ) -> Result<(RetryReport, PackSnapshot), BatchError> {
        let _call = self.enter().await?;
        let _retry = self.retry_gate.lock().await;
        let held = lock(&self.person).get(id.as_str()).cloned();
        let run = match held {
            Some(run) if run.state().await.is_finished() => {
                lock(&self.person).remove(id.as_str());
                self.runs.load(id).await?
            }
            Some(run) => run,
            None => self.runs.load(id).await?,
        };
        let report = run.retry_failed(options).await?;
        Self::drive_quiet(&run).await;
        Ok((report, Self::snapshot(&run).await))
    }

    /// A person's explicit choice for a run that waits on a doubtful label. **A label can
    /// print twice** (see [`ResumeFrom`]).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resolve_interrupted(
        &self,
        id: &BatchId,
        from: ResumeFrom,
    ) -> Result<PackSnapshot, BatchError> {
        let _call = self.enter().await?;
        let run = self.run_for(id).await?;
        run.resolve_interrupted(from).await?;
        Self::drive_quiet(&run).await;
        Ok(Self::snapshot(&run).await)
    }

    /// Confirm the roll of `printer` (see [`PackRunStatus::held_printers`]): its held chunk
    /// is sent on the next round.
    ///
    /// # Errors
    /// `InvalidSpec` for a printer the run does not use, and the batch layer's errors.
    pub async fn resume_printer(
        &self,
        id: &BatchId,
        printer: &PrinterId,
    ) -> Result<PackSnapshot, BatchError> {
        let _call = self.enter().await?;
        let run = self.run_for(id).await?;
        run.resume_printer(printer).await?;
        Self::drive_quiet(&run).await;
        Ok(Self::snapshot(&run).await)
    }

    // ---- the queue ------------------------------------------------------------------

    /// Add a plan to the queue; nothing prints until a person calls
    /// [`queue_print_all_confirmed`](Self::queue_print_all_confirmed) with a fresh token.
    ///
    /// # Errors
    /// `TooLarge` (`queue-*`), `PackSecretLinkRefused`, `PackSecretTransport` and the errors
    /// of [`start_pack`](Self::start_pack).
    pub async fn queue_add(
        &self,
        plan: PackPlan,
        opts: StartOptions,
    ) -> Result<ItemId, BatchError> {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        if self.person_by_key(&plan).await?.is_some() {
            // The key names a run a person started: a queue item for it would load a
            // second handle on that run.
            return Err(BatchError::IdempotencyConflict);
        }
        self.queue.add(plan, opts).await
    }

    /// The items in queue order.
    ///
    /// # Errors
    /// Core errors while reading job states.
    pub async fn queue_list(&self) -> Result<Vec<QueueItem>, BatchError> {
        self.check()?;
        self.queue.list().await
    }

    /// The items grouped by printer.
    ///
    /// # Errors
    /// Core errors while reading job states.
    pub async fn queue_groups(&self) -> Result<Vec<QueueGroup>, BatchError> {
        self.check()?;
        self.queue.groups().await
    }

    /// Move an item before another (or to the end with `None`). Only items that have not
    /// started can move.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item, and a refusal for one that started.
    pub async fn queue_move(
        &self,
        item: &ItemId,
        before: Option<&ItemId>,
    ) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.move_item(item, before).await
    }

    /// Remove an item that has not started, or that ended.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is running.
    pub async fn queue_remove(&self, item: &ItemId) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.remove(item).await
    }

    /// Remove every item that has not started, except a waiting part of a run or batch that can
    /// still print it (see [`QueueService::clear`](reyin_batch::queue::QueueService::clear)).
    ///
    /// # Errors
    /// As [`queue_remove`](Self::queue_remove).
    pub async fn queue_clear(&self) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.clear().await
    }

    /// Pause every printer group. Items already printing finish.
    pub async fn queue_pause_all(&self) {
        self.queue.pause_all().await;
    }

    /// Print: release items in queue order. The loop carries on.
    ///
    /// # Errors
    /// Core and journal errors.
    #[cfg(any(test, feature = "test-util"))]
    #[deprecated(note = "use queue_print_all_confirmed")]
    pub async fn queue_print_all(&self, scope: PrintScope) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        // print_all pumps, and a pump can release (create) a run: same gate as every start.
        let _start = self.start_gate.lock().await;
        self.queue.print_all(scope).await
    }

    /// Compare and release in one step, once: `still_current` is asked about the queue as it is
    /// under the queue's own lock, and only a yes releases the items of `scope`. Nothing stays
    /// switched on afterwards, so an item added later waits for its own confirmation.
    ///
    /// # Errors
    /// Core and journal errors.
    pub async fn queue_release_confirmed<F>(
        &self,
        scope: PrintScope,
        still_current: F,
    ) -> Result<ReleaseOutcome, BatchError>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool,
    {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        self.queue.release_confirmed(scope, still_current).await
    }

    /// As [`queue_release_confirmed`](Self::queue_release_confirmed), for a printer group
    /// after its pause.
    ///
    /// # Errors
    /// Core errors.
    pub async fn queue_resume_group_confirmed<F>(
        &self,
        printer: &PrinterId,
        still_current: F,
    ) -> Result<ReleaseOutcome, BatchError>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool,
    {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        self.queue
            .resume_group_confirmed(printer, still_current)
            .await
    }

    /// Continue a printer group after its pause (a failure acknowledged, a roll confirmed).
    ///
    /// # Errors
    /// Core errors.
    #[cfg(any(test, feature = "test-util"))]
    #[deprecated(note = "use queue_resume_group_confirmed")]
    pub async fn queue_resume_group(&self, printer: &PrinterId) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        let _start = self.start_gate.lock().await;
        self.queue.resume_group(printer).await
    }

    /// Resume an item a restart left paused.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item, and run errors.
    pub async fn queue_resume_item(&self, item: &ItemId) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.resume_item(item).await
    }

    /// Confirm, for the next release only, that the secret of a queued pack may travel over a
    /// link that is not protected. The caller owns the native question.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is not a queued secret pack.
    pub async fn queue_confirm_secret_transport(&self, item: &ItemId) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.confirm_secret_transport(item).await
    }

    /// Supply the value of a prompt of a queued secret pack. The value stays in this process
    /// and waits at most 15 minutes for its turn.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or prompt, and the errors of
    /// [`supply_secret`](Self::supply_secret).
    pub async fn queue_supply_secret(
        &self,
        item: &ItemId,
        member: &str,
        key: &str,
        value: SecretText,
    ) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.supply_secret(item, member, key, value).await
    }

    /// Set the queue limits (before any item is added).
    ///
    /// # Errors
    /// A shut-down service.
    pub async fn queue_set_limits(&self, limits: QueueLimits) -> Result<(), BatchError> {
        let _call = self.enter().await?;
        self.queue.set_limits(limits).await;
        Ok(())
    }

    // ---- the queue contract (D2) ---------------------------------------------------------

    /// Enter a contract call: as [`enter`](Self::enter), with the contract's error.
    async fn enter_q(&self) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, QueueError> {
        self.enter().await.map_err(contract_err)
    }

    /// What the queue supports (`PrintQueueContract::capabilities`).
    #[must_use]
    pub fn queue_capabilities(&self) -> QueueCapabilities {
        self.queue.capabilities()
    }

    /// The queue's revision now: put it in a [`ConfirmationToken`] when a person confirms
    /// what they were shown.
    ///
    /// # Errors
    /// A shut-down or failed service.
    pub async fn queue_revision(&self) -> Result<QueueRevision, QueueError> {
        self.check().map_err(contract_err)?;
        Ok(QueueRevision(self.queue.revision().await))
    }

    /// Totals and the revision (`PrintQueueContract::totals`).
    ///
    /// # Errors
    /// Core errors while reading job states, and a shut-down service.
    pub async fn queue_totals(&self) -> Result<QueueTotals, QueueError> {
        self.check().map_err(contract_err)?;
        self.queue.totals().await
    }

    /// Queue a rendered picture (`PrintQueueContract::add_picture`). A job with
    /// `contains_secrets` (the default) stays in memory only; any other is stored.
    ///
    /// # Errors
    /// `TooLarge`, `Unsupported` (`pictures`) without a picture store, and backend errors.
    pub async fn queue_add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        let _call = self.enter_q().await?;
        self.queue.add_picture(job).await
    }

    /// Queue a label (`NativeQueueOps::add_label`): a held core job. Its values are trusted
    /// only when the request carries a person's typing proof; otherwise core refuses raw
    /// printer-command elements and drivers that have not passed the hostile-value set.
    ///
    /// # Errors
    /// `TooLarge`; a core refusal is `Unsupported` (raw elements or a driver that has not
    /// passed the hostile-value set: `E_UNSUPPORTED_OPTION`) or `InvalidState` (the code as
    /// the reason).
    pub async fn queue_add_label(&self, request: LabelRequest) -> Result<QueueItemId, QueueError> {
        let _call = self.enter_q().await?;
        self.queue.add_label_contract(request).await
    }

    /// Set the copies of a label or picture item (`PrintQueueContract::set_copies`).
    ///
    /// # Errors
    /// `UnknownItem`, `InvalidState`, `CopiesBelowSent` and `TooLarge`.
    pub async fn queue_set_copies(
        &self,
        item: &QueueItemId,
        copies: u32,
    ) -> Result<CopiesChange, QueueError> {
        let _call = self.enter_q().await?;
        self.queue.set_item_copies(item, copies).await
    }

    /// Note the label size a person loaded on a printer (`PrintQueueContract::note_loaded`).
    ///
    /// # Errors
    /// A shut-down service.
    pub async fn queue_note_loaded(
        &self,
        printer: &PrinterId,
        size: MediaSize,
    ) -> Result<(), QueueError> {
        let _call = self.enter_q().await?;
        self.queue.note_loaded(printer, size).await
    }

    /// Pause one printer group and withdraw its unused releases
    /// (`PrintQueueContract::pause_group`). A stopping call: it works on a shut-down or failed
    /// service too.
    ///
    /// # Errors
    /// None today; the contract keeps the `Result`.
    pub async fn queue_pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        self.queue.pause_group(printer).await
    }

    /// Resume an item a restart left paused (`PrintQueueContract::resume_item`).
    ///
    /// # Errors
    /// `UnknownItem` and backend errors.
    pub async fn queue_resume_item_by_id(&self, item: &QueueItemId) -> Result<(), QueueError> {
        let _call = self.enter_q().await?;
        self.queue.resume_item_contract(item).await
    }

    /// Remove every completed item (`PrintQueueContract::clear_done`).
    ///
    /// # Errors
    /// Backend errors.
    pub async fn queue_clear_done(&self) -> Result<(), QueueError> {
        let _call = self.enter_q().await?;
        self.queue.clear_done().await
    }

    /// Release the items of `scope` once, if `confirmation` names the queue's current
    /// revision (`PrintQueueContract::print_all`, Q1). A stale token releases nothing and
    /// returns `Changed`.
    ///
    /// # Errors
    /// `Unsupported` for an unknown scope, and backend errors.
    pub async fn queue_print_all_confirmed(
        &self,
        scope: contract::PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<contract::ReleaseOutcome, QueueError> {
        let _call = self.enter_q().await?;
        // A release can create a run: the gate every start takes.
        let _start = self.start_gate.lock().await;
        self.queue.print_all_confirmed(scope, confirmation).await
    }

    /// Continue a paused printer group once, if `confirmation` is current
    /// (`PrintQueueContract::continue_group`).
    ///
    /// # Errors
    /// Backend errors.
    pub async fn queue_continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<contract::ReleaseOutcome, QueueError> {
        let _call = self.enter_q().await?;
        let _start = self.start_gate.lock().await;
        self.queue.continue_group(printer, confirmation).await
    }

    /// The contract's events (`PrintQueueContract::events`): ids and counts only; a lagging
    /// subscriber receives `Resync` and reads the queue again.
    ///
    /// # Errors
    /// A shut-down or failed service.
    pub fn queue_events(&self) -> Result<QueueEvents, QueueError> {
        self.check().map_err(contract_err)?;
        Ok(PrintQueueContract::events(&self.queue))
    }

    /// The contract's events forwarded into a bounded standard channel by a task on the
    /// ambient runtime (the blocking handle's owned worker). The task ends when the receiver
    /// is dropped (noticed at the next event or retry) or the service stops (the channel then
    /// closes). A full channel drops events; while such a gap is pending, `Resync` is retried
    /// every [`RESYNC_RETRY`] even when the queue is quiet, and sent before the next event.
    #[cfg(feature = "blocking")]
    pub(crate) fn queue_events_std(
        &self,
        bound: usize,
    ) -> Result<std::sync::mpsc::Receiver<contract::QueueEvent>, QueueError> {
        use tokio::sync::broadcast::error::RecvError;
        self.check().map_err(contract_err)?;
        let mut input = self.queue.contract_events();
        let mut stop = self.stop.subscribe();
        let (tx, rx) = std::sync::mpsc::sync_channel(bound.max(1));
        tokio::spawn(async move {
            let mut gap = false;
            loop {
                let event = tokio::select! {
                    biased;
                    _ = stop.changed() => break,
                    r = input.recv() => match r {
                        Ok(e) => Some(e),
                        Err(RecvError::Lagged(_)) => Some(contract::QueueEvent::Resync),
                        Err(RecvError::Closed) => break,
                    },
                    () = tokio::time::sleep(RESYNC_RETRY), if gap => None,
                };
                // A lag is a gap too: it is covered by one `Resync`.
                let event = match event {
                    Some(contract::QueueEvent::Resync) => {
                        gap = true;
                        None
                    }
                    e => e,
                };
                if gap {
                    match tx.try_send(contract::QueueEvent::Resync) {
                        Ok(()) => gap = false,
                        Err(std::sync::mpsc::TrySendError::Full(_)) => continue,
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                    }
                }
                let Some(event) = event else { continue };
                match tx.try_send(event) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::TrySendError::Full(_)) => gap = true,
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
        });
        Ok(rx)
    }
}
