//! The batch service: planning, starting and controlling batches in process.
//!
//! One [`BatchService`] runs over a built [`Manager`](crate::Manager). At start it recovers the
//! batches the journal still holds and keeps one [`Runner`] per unfinished batch; a single
//! background loop drives them. The rules:
//!
//! * A restart never resumes printing: a batch that was running comes back paused, and the
//!   service ignores `auto_resume` (it is forced off). A person resumes it.
//! * Shutdown pauses running batches before the engine stops. Chunks already in the engine
//!   stay the engine's; an outcome that is unknown stays `interrupted` for a person.
//! * Every plan and run is unattended unless the host says otherwise. A person-start is a
//!   [`LocalUser`](reyin_batch::LocalUser) the host owns: its origin goes to
//!   [`BatchService::plan_with_origin`] and the value source reaches the one batch it starts
//!   through the hook of [`BatchService::start_plan_with`]. The service names no proof type,
//!   stores no start and never applies one to a batch it reloads.
//! * One service per engine. Two services over one manager would run a batch twice; the
//!   blocking handle enforces this, but nothing in the async API can tell managers apart, so
//!   the async caller must not call [`BatchService::start`] twice for one manager.
//!
//! Errors, logs and events hold identifiers, states and counts, never a row value.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, BatchState, CorePlanHost,
    CoreRunnerHost, CoreStore, PlanOrigin, ResumeFrom, RetryOptions, RetryReport, RowCounts,
    Runner, RunnerSetup, StartMode, plan_batch,
};
use reyin_core::batch_log::{BatchRecord, BatchRowRecord, RowFilter};
use reyin_data::Budget;
use tokio::sync::watch;

use super::events::{BatchEvent, BatchEvents, EVENT_QUEUE, Hub, MAX_EVENT_QUEUE};

type Rn = Runner<CoreStore, CoreRunnerHost>;

/// The default period of the background loop.
pub const DEFAULT_TICK: Duration = Duration::from_millis(200);
/// Shortest period accepted for the loop.
pub const MIN_TICK: Duration = Duration::from_millis(5);
/// Most rows a page of [`BatchService::rows`] may ask for.
pub const MAX_ROW_PAGE: u32 = 100;
/// How often finished batches past their retention are deleted while the service runs.
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

/// What the service needs to start.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Settings {
    /// The batch layer's settings (window, caps, retention). `auto_resume` is ignored: the
    /// service never resumes a batch by itself.
    pub config: BatchConfig,
    /// How often the loop drives the runners, at least [`MIN_TICK`].
    pub tick: Duration,
    /// Events each subscriber may have waiting, 1 to [`MAX_EVENT_QUEUE`]; more are dropped.
    pub event_queue: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            config: BatchConfig::default(),
            tick: DEFAULT_TICK,
            event_queue: EVENT_QUEUE,
        }
    }
}

/// What a recovery at start found (counts only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecoverySummary {
    /// Batches loaded and waiting under a runner.
    pub loaded: usize,
    /// Batches set to failed because their stored files cannot be trusted.
    pub failed: usize,
    /// Batches left alone for the next start (a read failed for a reason that proves nothing).
    pub deferred: usize,
}

/// A started batch.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartedBatch {
    /// The batch.
    pub id: BatchId,
    /// False when the key already named a batch: nothing was created and nothing prints twice.
    pub created: bool,
    /// The state after the start.
    pub state: BatchState,
    /// The change counter.
    pub seq: u64,
}

/// The state a control call left a batch in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchSnapshot {
    /// The state.
    pub state: BatchState,
    /// The change counter.
    pub seq: u64,
}

/// A batch as the journal holds it, with the service's change counter.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BatchStatus {
    /// The state, as the batch layer names it (a journal state this version does not know
    /// reads as `Failed`, the state that prints nothing).
    pub state: BatchState,
    /// The journal's record (pause reason, row counts, times).
    pub record: BatchRecord,
    /// The change counter of the held batch; 1 for a batch the service does not hold.
    pub seq: u64,
}

#[derive(Clone, Copy)]
struct View {
    state: BatchState,
    counts: RowCounts,
    seq: u64,
}

/// A runner behind its lock, with the mark that the service no longer holds it. The mark is
/// set under the lock, so a caller that waited on the lock can tell that the entry it found
/// was dropped meanwhile and must be looked up again.
struct Gate<R> {
    runner: Arc<tokio::sync::Mutex<R>>,
    retired: AtomicBool,
}

impl<R> Gate<R> {
    fn new(runner: R) -> Self {
        Self {
            runner: Arc::new(tokio::sync::Mutex::new(runner)),
            retired: AtomicBool::new(false),
        }
    }
}

/// Lock the runner of the entry `find` returns, looking again when the entry was retired
/// while the caller waited (`gate` reaches an entry's gate; `drop_entry` removes a retired
/// entry that is still in the service's map). Landing on a retired entry would run the call
/// on a runner that nothing drives any more.
async fn lock_live<E, R, Fut>(
    mut find: impl FnMut() -> Fut,
    gate: impl Fn(&E) -> &Gate<R>,
    drop_entry: impl Fn(&Arc<E>),
) -> Result<(Arc<E>, tokio::sync::OwnedMutexGuard<R>), BatchError>
where
    Fut: std::future::Future<Output = Result<Arc<E>, BatchError>>,
{
    for _ in 0..8 {
        let entry = find().await?;
        let guard = Arc::clone(&gate(&entry).runner).lock_owned().await;
        if !gate(&entry).retired.load(Ordering::Acquire) {
            return Ok((entry, guard));
        }
        drop(guard);
        drop_entry(&entry);
    }
    Err(BatchError::Core(reyin_model::Error::new(
        reyin_model::ErrorCode::EBatchState,
        "the batch kept changing hands",
    )))
}

struct Entry {
    id: BatchId,
    gate: Gate<Rn>,
    view: Mutex<View>,
    hub: Arc<Hub>,
}

impl Entry {
    fn new(id: BatchId, runner: Rn, hub: Arc<Hub>) -> Arc<Self> {
        let view = View {
            state: runner.state(),
            counts: runner.counts(),
            seq: 1,
        };
        Arc::new(Self {
            id,
            gate: Gate::new(runner),
            view: Mutex::new(view),
            hub,
        })
    }

    /// Record what the runner shows; a change bumps the counter and is published (never
    /// waiting for a subscriber).
    fn refresh(&self, r: &Rn, force: bool) -> View {
        let (view, changed) = {
            let mut v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
            let (state, counts) = (r.state(), r.counts());
            let changed = v.state != state || v.counts != counts;
            if force || changed {
                v.seq += 1;
            }
            v.state = state;
            v.counts = counts;
            (*v, changed)
        };
        if changed {
            self.hub.publish(&BatchEvent {
                batch: self.id.clone(),
                state: view.state,
                counts: view.counts,
                seq: view.seq,
            });
        }
        view
    }

    fn seq(&self) -> u64 {
        self.view.lock().unwrap_or_else(PoisonError::into_inner).seq
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn state_of(s: reyin_core::batch_log::BatchState) -> BatchState {
    use reyin_core::batch_log::BatchState as C;
    match s {
        C::Pending => BatchState::Pending,
        C::Running => BatchState::Running,
        C::Paused => BatchState::Paused,
        C::Canceling => BatchState::Canceling,
        C::Canceled => BatchState::Canceled,
        C::Completed => BatchState::Completed,
        C::CompletedWithFailures => BatchState::CompletedWithFailures,
        _ => BatchState::Failed,
    }
}

/// A plan read from a local file needs a person's host, and any other plan an unattended one.
/// A plan typed in the editor is not a person's file plan, so it needs the default host too
/// (a person's host is refused: fail closed).
/// Both flags are plain booleans, so this module never names the proof types.
fn origin_agrees(plan_is_person: bool, host_is_person: bool) -> bool {
    plan_is_person == host_is_person
}

fn shut_down() -> BatchError {
    BatchError::Core(reyin_model::Error::new(
        reyin_model::ErrorCode::EBatchState,
        "the batch service is shut down",
    ))
}

/// The batch service. Create it with [`BatchService::start`].
///
/// ```no_run
/// use reyin::batch::{BatchError, BatchService, BatchSpec, Settings, StartMode};
///
/// # async fn demo(manager: reyin::Manager, spec: BatchSpec) -> Result<(), BatchError> {
/// let svc = BatchService::start(manager, Settings::default()).await?;
/// let plan = svc.plan(spec).await?;
/// if plan.preview().startable {
///     let started = svc.start_plan(plan, "labels-2026-11", StartMode::Immediate).await?;
///     println!("{}", svc.status(&started.id).await?.state);
/// }
/// svc.shutdown().await;
/// # Ok(())
/// # }
/// ```
pub struct BatchService {
    manager: crate::Manager,
    store: CoreStore,
    config: BatchConfig,
    runners: Mutex<HashMap<String, Arc<Entry>>>,
    load_gate: tokio::sync::Mutex<()>,
    start_gate: tokio::sync::Mutex<()>,
    stop: watch::Sender<bool>,
    closed: AtomicBool,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
    hub: Arc<Hub>,
    recovery: RecoverySummary,
    last_prune: Mutex<Instant>,
    /// Journal lookups by key, counted so a test can prove that a start does not look the key
    /// up before it creates.
    key_lookups: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for BatchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchService").finish_non_exhaustive()
    }
}

impl BatchService {
    /// Start the service over a built engine: recover the journal's unfinished batches (they
    /// come back paused, never resumed) and start the background loop. Needs a Tokio runtime.
    ///
    /// # Errors
    /// An invalid configuration, or a journal that cannot be read.
    pub async fn start(
        manager: crate::Manager,
        settings: Settings,
    ) -> Result<Arc<Self>, BatchError> {
        let Settings {
            mut config,
            tick,
            event_queue,
        } = settings;
        if tick < MIN_TICK {
            return Err(BatchError::InvalidSpec { field: "tick" });
        }
        if !(1..=MAX_EVENT_QUEUE).contains(&event_queue) {
            return Err(BatchError::InvalidSpec {
                field: "event_queue",
            });
        }
        // A restart is never a resume: whatever the caller asked, nothing resumes by itself.
        config.auto_resume = false;
        config.validate()?;
        let store = CoreStore::new(&manager);
        let found = store.recover(&config).await?;
        let mut summary = RecoverySummary {
            loaded: 0,
            failed: found.failed.len(),
            deferred: found.deferred.len(),
        };
        let hub = Arc::new(Hub::new(event_queue));
        let mut runners = HashMap::new();
        for stored in found.loaded {
            let id = stored.id.clone();
            let host = CoreRunnerHost::new(&manager);
            match Runner::recover(store.clone(), host, stored.setup, stored.recovered).await {
                Ok(runner) => {
                    runners.insert(id.to_string(), Entry::new(id, runner, Arc::clone(&hub)));
                    summary.loaded += 1;
                }
                Err(e) => {
                    // Left as the journal has it; tried again at the next start.
                    summary.deferred += 1;
                    tracing::warn!(batch = %id, code = e.code().as_str(), "batch recovery deferred");
                }
            }
        }
        if let Err(e) = store
            .prune_expired(config.retention, time::OffsetDateTime::now_utc())
            .await
        {
            tracing::warn!(code = e.code().as_str(), "batch retention pass failed");
        }
        let (stop, _) = watch::channel(false);
        let service = Arc::new(Self {
            manager,
            store,
            config,
            runners: Mutex::new(runners),
            load_gate: tokio::sync::Mutex::new(()),
            start_gate: tokio::sync::Mutex::new(()),
            stop,
            closed: AtomicBool::new(false),
            driver: Mutex::new(None),
            hub,
            recovery: summary,
            last_prune: Mutex::new(Instant::now()),
            key_lookups: std::sync::atomic::AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&service);
        let mut stopped = service.stop.subscribe();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(tick) => {}
                    _ = stopped.changed() => break,
                }
                let Some(service) = weak.upgrade() else { break };
                service.tick().await;
            }
        });
        *lock(&service.driver) = Some(handle);
        Ok(service)
    }

    /// What the start-up recovery found.
    #[must_use]
    pub fn recovery(&self) -> &RecoverySummary {
        &self.recovery
    }

    /// The batch layer's configuration in force (`auto_resume` is always false).
    #[must_use]
    pub fn config(&self) -> &BatchConfig {
        &self.config
    }

    /// Subscribe to batch changes. The stream is bounded and lossy; see [`BatchEvents`].
    ///
    /// # Errors
    /// `BatchError::Busy` when too many subscribers are open.
    pub fn events(&self) -> Result<BatchEvents, BatchError> {
        self.open()?;
        self.hub.subscribe()
    }

    /// The same subscription for a blocking handle.
    #[cfg(feature = "blocking")]
    pub(crate) fn events_std(
        &self,
    ) -> Result<
        (
            std::sync::mpsc::Receiver<BatchEvent>,
            Arc<std::sync::atomic::AtomicU64>,
        ),
        BatchError,
    > {
        self.open()?;
        self.hub.subscribe_std()
    }

    fn open(&self) -> Result<(), BatchError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(shut_down());
        }
        Ok(())
    }

    fn entries(&self) -> Vec<Arc<Entry>> {
        lock(&self.runners).values().cloned().collect()
    }

    fn unfinished(&self) -> usize {
        lock(&self.runners)
            .values()
            .filter(|e| !lock(&e.view).state.is_finished())
            .count()
    }

    async fn tick(&self) {
        let due = {
            let mut last = lock(&self.last_prune);
            let due = last.elapsed() >= PRUNE_EVERY;
            if due {
                *last = Instant::now();
            }
            due
        };
        if due
            && let Err(e) = self
                .store
                .prune_expired(self.config.retention, time::OffsetDateTime::now_utc())
                .await
        {
            tracing::warn!(code = e.code().as_str(), "batch retention pass failed");
        }
        for entry in self.entries() {
            let mut r = entry.gate.runner.lock().await;
            if let Err(e) = r.drive().await {
                tracing::warn!(batch = %entry.id, code = e.code().as_str(), "batch drive failed");
            }
            entry.refresh(&r, false);
            let done = r.is_finished();
            if done {
                // Retired under the lock: a call that waits on it looks the batch up again.
                // The order (retire while the lock is held, then forget) is by construction:
                // the service tests cannot pin it without timing, and `lock_live`'s unit
                // tests cover the reaction to a retired entry.
                entry.gate.retired.store(true, Ordering::Release);
            }
            drop(r);
            if done {
                self.forget(&entry);
            }
        }
    }

    /// Stop the loop and leave every running batch paused for the next start. Call it before
    /// the engine stops. Idempotent. Chunks already in the engine are not touched here. After
    /// it, calls that would start or advance a batch are refused.
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.stop.send(true);
        let handle = lock(&self.driver).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        for entry in self.entries() {
            let mut r = entry.gate.runner.lock().await;
            if let Err(e) = r.pause_for_shutdown().await {
                tracing::warn!(batch = %entry.id, code = e.code().as_str(), "batch shutdown pause failed");
            }
            // One last round records what the engine reports; nothing is submitted while
            // the batch is paused.
            let _ = r.drive().await;
            entry.refresh(&r, false);
        }
        self.hub.close();
    }

    /// Remove `entry` from the map if it is still the one held for its batch.
    fn forget(&self, entry: &Arc<Entry>) {
        let mut map = lock(&self.runners);
        if map
            .get(entry.id.as_str())
            .is_some_and(|held| Arc::ptr_eq(held, entry))
        {
            map.remove(entry.id.as_str());
        }
    }

    /// The runner of a batch, locked, loaded from the journal when it is not held, and never
    /// an entry the service has retired.
    async fn lock_runner(
        &self,
        id: &BatchId,
    ) -> Result<(Arc<Entry>, tokio::sync::OwnedMutexGuard<Rn>), BatchError> {
        lock_live(|| self.runner_for(id), |e| &e.gate, |e| self.forget(e)).await
    }

    /// The runner of a batch, loaded from the journal when it is not held. A batch loaded
    /// here is never a person's start.
    async fn runner_for(&self, id: &BatchId) -> Result<Arc<Entry>, BatchError> {
        if let Some(e) = lock(&self.runners).get(id.as_str()) {
            return Ok(Arc::clone(e));
        }
        let _gate = self.load_gate.lock().await;
        if let Some(e) = lock(&self.runners).get(id.as_str()) {
            return Ok(Arc::clone(e));
        }
        let stored = self.store.load_batch(id, &self.config).await?;
        let runner = Runner::recover(
            self.store.clone(),
            CoreRunnerHost::new(&self.manager),
            stored.setup,
            stored.recovered,
        )
        .await?;
        let entry = Entry::new(id.clone(), runner, Arc::clone(&self.hub));
        lock(&self.runners).insert(id.to_string(), Arc::clone(&entry));
        Ok(entry)
    }

    /// Plan a batch as an unattended start: values are untrusted, only drivers that passed
    /// the hostile-value tests may print, and the batch layer's caps apply. Nothing is
    /// stored or sent; check [`BatchPlan::preview`] before starting.
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub async fn plan(&self, spec: BatchSpec) -> Result<BatchPlan, BatchError> {
        self.plan_with_origin(spec, PlanOrigin::unattended(), &Budget::default())
            .await
    }

    /// Plan a batch with an explicit origin and budget. A person's start passes the origin
    /// of its `LocalUser` (`LocalUser::plan_origin`); that origin is `Copy`, so one person
    /// can preview and re-plan as often as they like. The start is what uses the person up
    /// (see [`start_plan_with`](Self::start_plan_with)).
    ///
    /// # Errors
    /// The batch layer's planning errors.
    pub async fn plan_with_origin(
        &self,
        spec: BatchSpec,
        origin: PlanOrigin,
        budget: &Budget,
    ) -> Result<BatchPlan, BatchError> {
        plan_batch(
            &CorePlanHost::new(&self.manager),
            &crate::templates::Engine::new(),
            spec,
            &self.config,
            origin,
            budget,
        )
        .await
    }

    /// Start an unattended batch from a plan; see [`start_plan_with`](Self::start_plan_with).
    ///
    /// # Errors
    /// `BatchError::Busy` over the cap of active batches, `IdempotencyConflict` for a key
    /// that names another plan, a blocking finding of the plan, or journal errors.
    pub async fn start_plan(
        &self,
        plan: BatchPlan,
        key: &str,
        mode: StartMode,
    ) -> Result<StartedBatch, BatchError> {
        self.start_plan_with(plan, key, mode, |host| host).await
    }

    /// Start a batch from a plan. The key is the batch's own idempotency key: a second start
    /// with the same key and plan returns the same batch and prints nothing twice; the same
    /// key with another plan is `IdempotencyConflict`. Whether the batch is new is decided by
    /// the journal's single create-or-find call, never by a lookup before it.
    ///
    /// `host` shapes the runner host of the batch this call starts. A person's start
    /// passes `move |h| h.with_local_user(&user)`: the closure must be `'static`, so it
    /// cannot merely borrow the person's start, and a closure that moves the person's token
    /// in consumes it (the token is not `Clone`). **One person-start authorizes one batch
    /// start.** The hook is called once per call that passes the cap check, including when
    /// the key already names a batch (the start is spent and nothing new starts); it is not
    /// called when the cap refuses first. The host must plan and start with the same person:
    /// a plan read from a local file needs a person's host, and any other plan (an editor-typed
    /// plan included) needs an unattended one. A start where the two disagree is refused with `InvalidSpec` (field
    /// `origin`) **before** the journal is touched, so nothing is created or sent.
    ///
    /// A batch the service reloads from the journal (after a restart, or after it finished
    /// and left the service's memory) runs unattended, and so does every retry: `retry`
    /// always runs on a host rebuilt unattended. `resolve_interrupted`, `pause` and `resume`
    /// of a batch that is still held keep the person host. Calls are serialized per batch;
    /// `pause` and `cancel` wait for the round the loop is in (one `drive`), so their
    /// latency is one round, not zero.
    ///
    /// A borrowing closure is refused at compile time:
    ///
    /// ```compile_fail,E0373
    /// # use reyin::batch::{BatchError, BatchPlan, BatchService, StartMode};
    /// # async fn demo(svc: &BatchService, p1: BatchPlan, p2: BatchPlan) -> Result<(), BatchError> {
    /// let start = String::from("a person's start");
    /// // Borrows `start`, so the same one could be used for a second batch.
    /// svc.start_plan_with(p1, "k1", StartMode::Immediate, |h| { let _ = &start; h }).await?;
    /// svc.start_plan_with(p2, "k2", StartMode::Immediate, |h| { let _ = &start; h }).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// If the runner cannot be built after the journal accepted the batch (an invalid plan
    /// the planner should have refused), the call fails, the batch stays in the journal and
    /// comes back paused when it is next looked up; nothing prints.
    ///
    /// # Errors
    /// `BatchError::Busy` over the cap of active batches, `IdempotencyConflict` for a key
    /// that names another plan, a blocking finding of the plan (for example a driver that
    /// has not passed the hostile-value tests), `InvalidSpec` with field `origin` when the
    /// plan's origin and the host disagree, or journal errors.
    pub async fn start_plan_with<F>(
        &self,
        mut plan: BatchPlan,
        key: &str,
        mode: StartMode,
        host: F,
    ) -> Result<StartedBatch, BatchError>
    where
        F: FnOnce(CoreRunnerHost) -> CoreRunnerHost + Send + 'static,
    {
        self.open()?;
        // One start at a time: the cap check and the insert must not interleave.
        let _start = self.start_gate.lock().await;
        // The cap is checked unless the key already names a batch (a retry must still find
        // it). The lookup decides only the cap, never whether the batch is new.
        if self.unfinished() >= usize::from(self.config.max_active_batches)
            && self.by_key(key).await?.is_none()
        {
            return Err(BatchError::Busy);
        }
        plan.set_idempotency_key(Some(key.to_owned()));
        let initial = match mode {
            StartMode::Pending => BatchState::Pending,
            _ => BatchState::Running,
        };
        // The hook runs before the journal is touched, so the origin can be checked first.
        // The journal call below stays one create-or-find call with no lookup before it.
        let host = host(CoreRunnerHost::new(&self.manager));
        if !origin_agrees(plan.preview().origin.is_local_file(), host.is_local_user()) {
            return Err(BatchError::InvalidSpec { field: "origin" });
        }
        let started = self.store.start_batch(&plan, initial).await?;
        let id = started.id.clone();
        if !started.created {
            let entry = self.runner_for(&id).await?;
            let v = *lock(&entry.view);
            return Ok(StartedBatch {
                id,
                created: false,
                state: v.state,
                seq: v.seq,
            });
        }
        host.prime(&id, &plan);
        let setup = RunnerSetup::from_plan(id.clone(), &plan, &self.config);
        let runner = Runner::new(
            self.store.clone(),
            host,
            setup,
            plan.chunks().to_vec(),
            initial,
        )?;
        let entry = Entry::new(id.clone(), runner, Arc::clone(&self.hub));
        let v = *lock(&entry.view);
        lock(&self.runners).insert(id.to_string(), entry);
        Ok(StartedBatch {
            id,
            created: true,
            state: v.state,
            seq: v.seq,
        })
    }

    /// The batch a key names, if any.
    async fn by_key(&self, key: &str) -> Result<Option<BatchId>, BatchError> {
        self.key_lookups
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match self
            .store
            .log()
            .find_by_key(key)
            .await
            .map_err(BatchError::Core)?
        {
            Some(rec) => Ok(Some(rec.id.parse()?)),
            None => Ok(None),
        }
    }

    /// How many times a key was looked up in the journal (a test seam, no behaviour).
    #[doc(hidden)]
    #[must_use]
    pub fn key_lookups(&self) -> u64 {
        self.key_lookups.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// One batch as the journal holds it, with the service's change counter.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND` and journal errors.
    pub async fn status(&self, id: &BatchId) -> Result<BatchStatus, BatchError> {
        let record = self
            .store
            .log()
            .info(id.as_str())
            .await
            .map_err(BatchError::Core)?;
        let seq = lock(&self.runners).get(id.as_str()).map_or(1, |e| e.seq());
        Ok(BatchStatus {
            state: state_of(record.state),
            record,
            seq,
        })
    }

    /// Unfinished batches, oldest first.
    ///
    /// # Errors
    /// Journal errors.
    pub async fn list(&self) -> Result<Vec<BatchRecord>, BatchError> {
        self.store
            .log()
            .load_unfinished()
            .await
            .map_err(BatchError::Core)
    }

    /// One page of a batch's rows. `filter.limit` is 1 to [`MAX_ROW_PAGE`]; page on with
    /// `from_row` set to the last row number plus one.
    ///
    /// # Errors
    /// `InvalidSpec` for a limit outside the range, and journal errors.
    pub async fn rows(
        &self,
        id: &BatchId,
        filter: RowFilter,
    ) -> Result<Vec<BatchRowRecord>, BatchError> {
        if filter.limit == 0 || filter.limit > MAX_ROW_PAGE {
            return Err(BatchError::InvalidSpec { field: "limit" });
        }
        self.store
            .log()
            .rows(id.as_str(), filter)
            .await
            .map_err(BatchError::Core)
    }

    /// Pause a batch (a person's pause: it stays paused until resumed).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn pause(&self, id: &BatchId) -> Result<BatchSnapshot, BatchError> {
        let (e, mut r) = self.lock_runner(id).await?;
        r.pause().await?;
        Ok(snapshot(&e, &r))
    }

    /// Resume a paused batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resume(&self, id: &BatchId) -> Result<BatchSnapshot, BatchError> {
        self.open()?;
        let (e, mut r) = self.lock_runner(id).await?;
        r.resume().await?;
        drive_quiet(&mut r).await;
        Ok(snapshot(&e, &r))
    }

    /// Release a pending batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn release(&self, id: &BatchId) -> Result<BatchSnapshot, BatchError> {
        self.open()?;
        let (e, mut r) = self.lock_runner(id).await?;
        r.release().await?;
        drive_quiet(&mut r).await;
        Ok(snapshot(&e, &r))
    }

    /// Cancel a batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn cancel(&self, id: &BatchId) -> Result<BatchSnapshot, BatchError> {
        let (e, mut r) = self.lock_runner(id).await?;
        r.cancel().await?;
        Ok(snapshot(&e, &r))
    }

    /// Put failed rows (and, when asked, rows with an unknown outcome) into new chunks.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn retry(
        &self,
        id: &BatchId,
        options: RetryOptions,
    ) -> Result<(RetryReport, BatchSnapshot), BatchError> {
        self.open()?;
        let (e, r) = self.lock_runner(id).await?;
        let (e, mut r) = if r.is_finished() {
            // Whatever host a finished batch still holds (it may be a person's), a retry runs
            // on a host rebuilt from the journal: unattended. Not pinned by a test: the host's
            // value source cannot be observed from outside the batch layer, and a person's
            // start cannot be minted here.
            e.gate.retired.store(true, Ordering::Release);
            drop(r);
            self.forget(&e);
            self.lock_runner(id).await?
        } else {
            (e, r)
        };
        let report = r.retry_failed(options).await?;
        drive_quiet(&mut r).await;
        let snap = snapshot(&e, &r);
        Ok((report, snap))
    }

    /// A person's explicit choice for a batch that waits on a doubtful label. **A label can
    /// print twice** (see [`ResumeFrom`]).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resolve_interrupted(
        &self,
        id: &BatchId,
        from: ResumeFrom,
    ) -> Result<BatchSnapshot, BatchError> {
        self.open()?;
        let (e, mut r) = self.lock_runner(id).await?;
        r.resolve_interrupted(from).await?;
        drive_quiet(&mut r).await;
        Ok(snapshot(&e, &r))
    }

    /// Delete a finished batch with its rows (never a batch that is not finished).
    ///
    /// # Errors
    /// `E_BATCH_STATE` for a batch that is not finished, or journal errors.
    pub async fn delete(&self, id: &BatchId) -> Result<(), BatchError> {
        self.store.delete(id).await?;
        lock(&self.runners).remove(id.as_str());
        Ok(())
    }
}

/// One round after a transition that already committed: an error here must not turn the
/// call into a refusal, so it is logged and the loop tries again at the next tick.
async fn drive_quiet(r: &mut Rn) {
    if let Err(e) = r.drive().await {
        tracing::warn!(
            code = e.code().as_str(),
            "batch drive after a control call failed"
        );
    }
}

fn snapshot(e: &Entry, r: &Rn) -> BatchSnapshot {
    let v = e.refresh(r, true);
    BatchSnapshot {
        state: v.state,
        seq: v.seq,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn origin_agrees_table() {
        assert!(origin_agrees(false, false), "unattended plan, default host");
        assert!(origin_agrees(true, true), "person plan, person host");
        assert!(!origin_agrees(true, false), "person plan, default host");
        assert!(!origin_agrees(false, true), "unattended plan, person host");
    }

    fn identity(g: &Gate<u32>) -> &Gate<u32> {
        g
    }

    /// An entry retired between the lookup and the lock is never used: the call looks the
    /// batch up again and lands on the reloaded entry. No timing is involved.
    #[tokio::test]
    async fn a_retired_entry_is_looked_up_again() {
        let old = Arc::new(Gate::new(1_u32));
        let fresh = Arc::new(Gate::new(2_u32));
        // The loop retires a finished entry under its lock, then lets go of it.
        drop(old.runner.lock().await);
        old.retired.store(true, Ordering::Release);
        let finds = AtomicUsize::new(0);
        let dropped = AtomicUsize::new(0);
        let (entry, guard) = lock_live(
            || {
                let pick = if finds.fetch_add(1, Ordering::SeqCst) == 0 {
                    Arc::clone(&old)
                } else {
                    Arc::clone(&fresh)
                };
                async move { Ok(pick) }
            },
            identity,
            |e| {
                assert!(Arc::ptr_eq(e, &old), "only the retired entry is dropped");
                dropped.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .unwrap();
        assert_eq!(*guard, 2, "the call runs on the reloaded entry");
        assert!(Arc::ptr_eq(&entry, &fresh));
        assert_eq!(finds.load(Ordering::SeqCst), 2);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    /// A live entry is used as it is, with one lookup.
    #[tokio::test]
    async fn a_live_entry_is_used() {
        let live = Arc::new(Gate::new(7_u32));
        let finds = AtomicUsize::new(0);
        let (_, guard) = lock_live(
            || {
                finds.fetch_add(1, Ordering::SeqCst);
                let live = Arc::clone(&live);
                async move { Ok(live) }
            },
            identity,
            |_| panic!("nothing to drop"),
        )
        .await
        .unwrap();
        assert_eq!(*guard, 7);
        assert_eq!(finds.load(Ordering::SeqCst), 1);
    }

    /// An entry that is retired every time ends in a typed error, not a spin.
    #[tokio::test]
    async fn a_batch_that_keeps_retiring_is_an_error() {
        let gone = Arc::new(Gate::new(0_u32));
        gone.retired.store(true, Ordering::Release);
        let r = lock_live(
            || {
                let gone = Arc::clone(&gone);
                async move { Ok(gone) }
            },
            identity,
            |_| {},
        )
        .await;
        assert!(r.is_err());
    }
}
