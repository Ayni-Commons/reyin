//! The batch service of the daemon (DMN-2, DMN-5, DMN-6).
//!
//! The daemon starts one [`BatchService`] after the print engine is built. At start it
//! recovers the batches the journal still holds (the engine's recovery path: stored files
//! are checked, a batch that cannot be trusted is failed, nothing is sent again) and keeps
//! one [`Runner`] per unfinished batch. A single background loop drives them. The rules:
//!
//! * A restart never resumes printing by itself: a batch that was running comes back paused
//!   (`restart`) unless `[batch] auto_resume` is set, and `auto_resume` is false by default.
//! * Shutdown pauses running batches (`shutdown`) before the engine stops. Chunks already
//!   in the engine stay the engine's; after the next start they are reconciled and a chunk
//!   with an unknown outcome stays `interrupted` for a person. Nothing is ever resent blindly.
//! * A control-API call is never a person starting a batch: every plan made here is
//!   unattended (untrusted values, drivers that passed the hostile-value tests only, the
//!   caps of the batch layer). This module builds no local-user origin, and the crate has a
//!   source-scan test that keeps it that way.
//! * Every mutating call that carries an idempotency key is deduplicated by the [`Ledger`]
//!   (a file in the data directory) *before* the effect runs: a retry after a crash finds
//!   the intent, never runs the effect a second time, and learns the outcome is unknown if
//!   it was not recorded. `batch.start` is deduplicated by the journal itself (the key is
//!   the batch's own idempotency key, written in the same step as the batch).
//!
//! The ledger and the audit rows hold identifiers only: method names, keys, batch ids.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reyin::Manager;
use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchState, CoreRunnerHost, CoreStore, ResumeFrom,
    RetryOptions, RetryReport, RowCounts, Runner, RunnerSetup, StartMode,
};
use reyin_core::batch_log::{BatchRecord, BatchRowRecord, RowFilter};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

type Rn = Runner<CoreStore, CoreRunnerHost>;

/// How often the background loop drives the runners.
pub const DEFAULT_TICK: Duration = Duration::from_millis(200);
/// How often finished batches past their retention are deleted while the daemon runs.
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);
/// Most keys the effect ledger keeps.
const LEDGER_MAX: usize = 4096;
/// How long the ledger keeps a key (the idempotency window of the dispatcher).
const LEDGER_TTL_SECS: i64 = 24 * 60 * 60;
/// The ledger file in the data directory.
pub const LEDGER_FILE: &str = "batch-effects.json";

/// What the service needs from the configuration.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The batch layer's settings (window, `auto_resume`, caps, retention).
    pub config: BatchConfig,
    /// The data directory (the ledger and the mapping presets live under it).
    pub data_dir: PathBuf,
    /// How often the loop drives the runners ([`DEFAULT_TICK`] in the daemon).
    pub tick: Duration,
}

/// An error of the service: the batch layer's, or a limit of the service.
#[derive(Debug)]
pub enum ServiceError {
    /// A batch layer error.
    Batch(BatchError),
    /// Too many batches are active.
    TooManyActive,
}

impl From<BatchError> for ServiceError {
    fn from(e: BatchError) -> Self {
        Self::Batch(e)
    }
}

/// What a recovery at start found (identifiers and counts only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoverySummary {
    /// Batches loaded and waiting under a runner.
    pub loaded: usize,
    /// Batches set to failed because their stored files cannot be trusted.
    pub failed: usize,
    /// Batches left alone for the next start (a read failed for a reason that proves nothing).
    pub deferred: usize,
}

#[derive(Clone, Copy)]
struct View {
    state: BatchState,
    counts: RowCounts,
    seq: u64,
}

struct Entry {
    runner: tokio::sync::Mutex<Rn>,
    view: Mutex<View>,
}

impl Entry {
    fn refresh(&self, r: &Rn, force: bool) -> View {
        let mut v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
        let (state, counts) = (r.state(), r.counts());
        if force || v.state != state || v.counts != counts {
            v.seq += 1;
        }
        v.state = state;
        v.counts = counts;
        *v
    }
}

/// A started batch.
#[derive(Clone, Copy, Debug)]
pub struct StartedBatch {
    /// The batch.
    pub id_created: bool,
    /// State after the start.
    pub state: BatchState,
    /// Change counter.
    pub seq: u64,
}

/// The state a control call left a batch in.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    /// State.
    pub state: BatchState,
    /// Change counter.
    pub seq: u64,
}

/// The batch service.
pub struct BatchService {
    manager: Manager,
    store: CoreStore,
    config: BatchConfig,
    data_dir: PathBuf,
    runners: Mutex<HashMap<String, Arc<Entry>>>,
    load_gate: tokio::sync::Mutex<()>,
    stop: watch::Sender<bool>,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
    ledger: Arc<Ledger>,
    recovery: RecoverySummary,
    last_prune: Mutex<std::time::Instant>,
    /// Journal lookups by key (`by_key`), counted so a test can prove that a start does not
    /// look the key up before it creates.
    key_lookups: std::sync::atomic::AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl BatchService {
    /// Start the service over a built engine: recover the journal's unfinished batches and
    /// start the background loop. Call it after `Manager::build`, once.
    ///
    /// # Errors
    /// The journal cannot be read.
    pub async fn start(manager: Manager, settings: Settings) -> Result<Arc<Self>, BatchError> {
        let Settings {
            config,
            data_dir,
            tick,
        } = settings;
        config.validate()?;
        let store = CoreStore::new(&manager);
        let found = store.recover(&config).await?;
        let mut summary = RecoverySummary {
            loaded: 0,
            failed: found.failed.len(),
            deferred: found.deferred.len(),
        };
        let mut runners = HashMap::new();
        for stored in found.loaded {
            let id = stored.id.to_string();
            let host = CoreRunnerHost::new(&manager);
            match Runner::recover(store.clone(), host, stored.setup, stored.recovered).await {
                Ok(runner) => {
                    let view = View {
                        state: runner.state(),
                        counts: runner.counts(),
                        seq: 1,
                    };
                    runners.insert(
                        id,
                        Arc::new(Entry {
                            runner: tokio::sync::Mutex::new(runner),
                            view: Mutex::new(view),
                        }),
                    );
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
        let ledger = Arc::new(Ledger::new(data_dir.join(LEDGER_FILE)));
        let service = Arc::new(Self {
            manager,
            store,
            config,
            data_dir,
            runners: Mutex::new(runners),
            load_gate: tokio::sync::Mutex::new(()),
            stop,
            driver: Mutex::new(None),
            ledger,
            recovery: summary,
            last_prune: Mutex::new(std::time::Instant::now()),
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

    /// The data directory.
    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The service's engine handle (for planning).
    #[must_use]
    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    /// The effect ledger.
    #[must_use]
    pub fn ledger(&self) -> &Arc<Ledger> {
        &self.ledger
    }

    /// The batch layer's configuration.
    #[must_use]
    pub fn config(&self) -> &BatchConfig {
        &self.config
    }

    /// The journal.
    #[must_use]
    pub fn store(&self) -> &CoreStore {
        &self.store
    }

    /// Batches that run (or wait to start) and batches that are paused, for `status`
    /// (DMN-6). Read without waiting for any batch.
    #[must_use]
    pub fn summary(&self) -> (usize, usize) {
        let map = lock(&self.runners);
        let (mut active, mut paused) = (0, 0);
        for e in map.values() {
            match lock(&e.view).state {
                BatchState::Paused => paused += 1,
                BatchState::Pending | BatchState::Running | BatchState::Canceling => active += 1,
                _ => {}
            }
        }
        (active, paused)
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
                *last = std::time::Instant::now();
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
        let entries: Vec<(String, Arc<Entry>)> = lock(&self.runners)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        for (id, entry) in entries {
            let mut r = entry.runner.lock().await;
            if let Err(e) = r.drive().await {
                tracing::warn!(batch = %id, code = e.code().as_str(), "batch drive failed");
            }
            entry.refresh(&r, false);
            let done = r.is_finished();
            drop(r);
            if done {
                lock(&self.runners).remove(&id);
            }
        }
    }

    /// Stop the loop and leave every running batch paused for the next start (DMN-5). Call
    /// it before the engine stops. Chunks already in the engine are not touched here.
    pub async fn shutdown(&self) {
        let _ = self.stop.send(true);
        let handle = lock(&self.driver).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        let entries: Vec<(String, Arc<Entry>)> = lock(&self.runners)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        for (id, entry) in entries {
            let mut r = entry.runner.lock().await;
            if let Err(e) = r.pause_for_shutdown().await {
                tracing::warn!(batch = %id, code = e.code().as_str(), "batch shutdown pause failed");
            }
            // One last round records what the engine reports; nothing is submitted while
            // the batch is paused.
            let _ = r.drive().await;
            entry.refresh(&r, false);
        }
    }

    /// The runner of a batch, loaded from the journal when it is not held.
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
        let view = View {
            state: runner.state(),
            counts: runner.counts(),
            seq: 1,
        };
        let entry = Arc::new(Entry {
            runner: tokio::sync::Mutex::new(runner),
            view: Mutex::new(view),
        });
        lock(&self.runners).insert(id.to_string(), Arc::clone(&entry));
        Ok(entry)
    }

    /// Start a batch from a plan. The key is the batch's own idempotency key, so a second
    /// start with the same key and plan returns the same batch and prints nothing twice; the
    /// same key with another plan is [`BatchError::IdempotencyConflict`].
    ///
    /// The plan must have been made unattended; the batch layer refuses a plan with a
    /// blocking finding (a driver that has not passed the hostile-value tests).
    ///
    /// # Errors
    /// [`ServiceError::TooManyActive`], or the batch layer's errors.
    pub async fn start_plan(
        &self,
        plan: &mut BatchPlan,
        key: &str,
        mode: StartMode,
    ) -> Result<(BatchId, StartedBatch), ServiceError> {
        // The cap is checked unless the key already names a batch (a retry must still find
        // it). The lookup only decides the cap: whether the batch is new is decided by the
        // journal's single create-or-find call below, never by this lookup, so
        // a batch deleted or created in between cannot cause a second batch.
        if self.unfinished() >= usize::from(self.config.max_active_batches)
            && self.by_key(key).await?.is_none()
        {
            return Err(ServiceError::TooManyActive);
        }
        plan.set_idempotency_key(Some(key.to_owned()));
        let initial = match mode {
            StartMode::Pending => BatchState::Pending,
            _ => BatchState::Running,
        };
        let started = self.store.start_batch(plan, initial).await?;
        let id = started.id.clone();
        if !started.created {
            let entry = self.runner_for(&id).await?;
            let v = lock(&entry.view);
            return Ok((
                id,
                StartedBatch {
                    id_created: false,
                    state: v.state,
                    seq: v.seq,
                },
            ));
        }
        let host = CoreRunnerHost::new(&self.manager);
        host.prime(&id, plan);
        let setup = RunnerSetup::from_plan(id.clone(), plan, &self.config);
        let runner = Runner::new(
            self.store.clone(),
            host,
            setup,
            plan.chunks().to_vec(),
            initial,
        )?;
        let view = View {
            state: runner.state(),
            counts: runner.counts(),
            seq: 1,
        };
        lock(&self.runners).insert(
            id.to_string(),
            Arc::new(Entry {
                runner: tokio::sync::Mutex::new(runner),
                view: Mutex::new(view),
            }),
        );
        Ok((
            id,
            StartedBatch {
                id_created: true,
                state: view.state,
                seq: view.seq,
            },
        ))
    }

    /// The state and row counts of a batch as the runner holds them.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND` and journal errors.
    pub async fn progress(
        &self,
        id: &BatchId,
    ) -> Result<(BatchState, reyin_batch::RowCounts), BatchError> {
        let e = self.runner_for(id).await?;
        let r = e.runner.lock().await;
        let v = e.refresh(&r, false);
        Ok((v.state, v.counts))
    }

    /// How many times a key was looked up in the journal. A start under the batch cap makes
    /// none: the journal's single create-or-find call decides (a test seam, no behaviour).
    #[doc(hidden)]
    #[must_use]
    pub fn key_lookups(&self) -> u64 {
        self.key_lookups.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The batch a key names, if any (the plan itself may be gone after a restart).
    ///
    /// # Errors
    /// Journal errors.
    pub async fn by_key(&self, key: &str) -> Result<Option<BatchId>, BatchError> {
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

    /// Pause a batch (a person's pause: it stays paused until resumed).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn pause(&self, id: &BatchId) -> Result<Snapshot, BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
        r.pause().await?;
        Ok(snapshot(&e, &r))
    }

    /// Resume a paused batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resume(&self, id: &BatchId) -> Result<Snapshot, BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
        r.resume().await?;
        drive_quiet(&mut r).await;
        Ok(snapshot(&e, &r))
    }

    /// Release a pending batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn release(&self, id: &BatchId) -> Result<Snapshot, BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
        r.release().await?;
        drive_quiet(&mut r).await;
        Ok(snapshot(&e, &r))
    }

    /// Cancel a batch.
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn cancel(&self, id: &BatchId) -> Result<Snapshot, BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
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
    ) -> Result<(RetryReport, Snapshot), BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
        let report = r.retry_failed(options).await?;
        drive_quiet(&mut r).await;
        let snap = snapshot(&e, &r);
        Ok((report, snap))
    }

    /// A person's explicit choice for a job that waits on a doubtful label. **A label can
    /// print twice** (see [`ResumeFrom`]).
    ///
    /// # Errors
    /// The batch layer's errors.
    pub async fn resolve(&self, id: &BatchId, from: ResumeFrom) -> Result<Snapshot, BatchError> {
        let e = self.runner_for(id).await?;
        let mut r = e.runner.lock().await;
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

    /// One batch as the journal holds it, with the service's change counter.
    ///
    /// # Errors
    /// `E_BATCH_NOT_FOUND` and journal errors.
    pub async fn record(&self, id: &BatchId) -> Result<(BatchRecord, u64), BatchError> {
        let rec = self
            .store
            .log()
            .info(id.as_str())
            .await
            .map_err(BatchError::Core)?;
        let seq = lock(&self.runners)
            .get(id.as_str())
            .map_or(1, |e| lock(&e.view).seq);
        Ok((rec, seq))
    }

    /// The change counter of a held batch.
    #[must_use]
    pub fn seq(&self, id: &BatchId) -> Option<u64> {
        lock(&self.runners)
            .get(id.as_str())
            .map(|e| lock(&e.view).seq)
    }

    /// Unfinished batches, oldest first.
    ///
    /// # Errors
    /// Journal errors.
    pub async fn unfinished_records(&self) -> Result<Vec<BatchRecord>, BatchError> {
        self.store
            .log()
            .load_unfinished()
            .await
            .map_err(BatchError::Core)
    }

    /// Rows of a batch from `from_row` on.
    ///
    /// # Errors
    /// Journal errors.
    pub async fn rows(
        &self,
        id: &BatchId,
        filter: RowFilter,
    ) -> Result<Vec<BatchRowRecord>, BatchError> {
        self.store
            .log()
            .rows(id.as_str(), filter)
            .await
            .map_err(BatchError::Core)
    }
}

/// One round after a transition that already committed: an error here must not turn the
/// call into a refusal (the key would then look unused), so it is logged and the loop
/// tries again at the next tick.
async fn drive_quiet(r: &mut Rn) {
    if let Err(e) = r.drive().await {
        tracing::warn!(
            code = e.code().as_str(),
            "batch drive after a control call failed"
        );
    }
}

fn snapshot(e: &Entry, r: &Rn) -> Snapshot {
    let v = e.refresh(r, true);
    Snapshot {
        state: v.state,
        seq: v.seq,
    }
}

// ---- the effect ledger -------------------------------------------------------------------

/// What a claim of a key found.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// The key was not seen: the intent is written, run the effect.
    Fresh,
    /// The effect ran before and its result was recorded: return it, run nothing.
    Done(Value),
    /// An intent without a recorded result: the effect may or may not have happened. Run
    /// nothing; the outcome is unknown.
    Unknown,
    /// The key was used with other parameters: run nothing and do not replay.
    Mismatch,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LedgerEntry {
    at: i64,
    result: Option<Value>,
    /// Fingerprint of the call's parameters. `None` only for an entry written without one
    /// (an older file, or a caller that has no parameters): it matches any call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fp: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct LedgerData {
    v: u32,
    entries: HashMap<String, LedgerEntry>,
}

/// Remembers, on disk and before the effect runs, which idempotency keys have started an
/// effect: the dedupe the dispatcher cannot do for an effect outside its own store (a crash
/// after the effect releases the dispatcher's key at the next start, and a retry would run
/// the effect again). Holds method names, keys and result objects of identifiers only.
pub struct Ledger {
    path: PathBuf,
    max: usize,
    data: Mutex<Option<LedgerData>>,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

impl Ledger {
    /// A ledger in `path` (created on the first claim).
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self::with_capacity(path, LEDGER_MAX)
    }

    /// A ledger that holds at most `max` keys (tests use a small one).
    #[must_use]
    pub fn with_capacity(path: PathBuf, max: usize) -> Self {
        Self {
            path,
            max,
            data: Mutex::new(None),
        }
    }

    fn load(&self) -> std::io::Result<LedgerData> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| std::io::Error::other("the effect ledger is unreadable")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LedgerData {
                v: 1,
                entries: HashMap::new(),
            }),
            Err(e) => Err(e),
        }
    }

    fn save(&self, data: &LedgerData) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let tmp = self.path.with_extension("tmp");
        let bytes = serde_json::to_vec(data).map_err(std::io::Error::other)?;
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        if let Some(dir) = self.path.parent() {
            std::fs::File::open(dir).and_then(|d| d.sync_all())?;
        }
        Ok(())
    }

    fn with<R>(&self, f: impl FnOnce(&mut LedgerData) -> std::io::Result<R>) -> std::io::Result<R> {
        let mut guard = lock(&self.data);
        if guard.is_none() {
            *guard = Some(self.load()?);
        }
        let Some(data) = guard.as_mut() else {
            return Err(std::io::Error::other("the effect ledger is not loaded"));
        };
        f(data)
    }

    fn slot(method: &str, key: &str) -> String {
        format!("{method}\u{1}{key}")
    }

    /// Write the intent of `(method, key)` durably, or report what an earlier call left. The
    /// entry has no fingerprint and matches any call: for tests only (every handler uses
    /// [`Ledger::claim_bound`]).
    ///
    /// # Errors
    /// The ledger cannot be read or written; nothing may run then.
    #[doc(hidden)]
    pub fn claim(&self, method: &str, key: &str) -> std::io::Result<Claim> {
        self.claim_with(method, key, None)
    }

    /// Like [`Ledger::claim`], and bound to the fingerprint of the call's parameters: a key
    /// found with another fingerprint is [`Claim::Mismatch`], whatever its state.
    ///
    /// # Errors
    /// The ledger cannot be read or written; nothing may run then.
    pub fn claim_bound(
        &self,
        method: &str,
        key: &str,
        fingerprint: &str,
    ) -> std::io::Result<Claim> {
        self.claim_with(method, key, Some(fingerprint))
    }

    fn claim_with(&self, method: &str, key: &str, fp: Option<&str>) -> std::io::Result<Claim> {
        self.with(|data| {
            let now = now_secs();
            data.entries.retain(|_, e| now - e.at < LEDGER_TTL_SECS);
            let slot = Self::slot(method, key);
            if let Some(e) = data.entries.get(&slot) {
                if let (Some(stored), Some(given)) = (e.fp.as_deref(), fp)
                    && stored != given
                {
                    return Ok(Claim::Mismatch);
                }
                return Ok(match &e.result {
                    Some(v) => Claim::Done(v.clone()),
                    None => Claim::Unknown,
                });
            }
            if data.entries.len() >= self.max {
                // Make room from the oldest calls whose result is recorded; an intent
                // without a result is never dropped (it blocks a retry on purpose).
                let mut finished: Vec<(i64, String)> = data
                    .entries
                    .iter()
                    .filter(|(_, e)| e.result.is_some())
                    .map(|(k, e)| (e.at, k.clone()))
                    .collect();
                finished.sort();
                for (_, k) in finished {
                    if data.entries.len() < self.max {
                        break;
                    }
                    data.entries.remove(&k);
                }
                if data.entries.len() >= self.max {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::StorageFull,
                        "the effect ledger is full of calls with an unknown outcome",
                    ));
                }
            }
            data.entries.insert(
                slot,
                LedgerEntry {
                    at: now,
                    result: None,
                    fp: fp.map(str::to_owned),
                },
            );
            data.v = 1;
            self.save(data)?;
            Ok(Claim::Fresh)
        })
    }

    /// Record the result of the effect of a claimed key.
    ///
    /// # Errors
    /// The ledger cannot be written.
    pub fn finish(&self, method: &str, key: &str, result: &Value) -> std::io::Result<()> {
        self.with(|data| {
            if let Some(e) = data.entries.get_mut(&Self::slot(method, key)) {
                e.result = Some(result.clone());
            }
            self.save(data)
        })
    }

    /// Forget an intent whose effect is known not to have happened.
    ///
    /// # Errors
    /// The ledger cannot be written.
    pub fn release(&self, method: &str, key: &str) -> std::io::Result<()> {
        self.with(|data| {
            data.entries.remove(&Self::slot(method, key));
            self.save(data)
        })
    }
}

/// True for an error after which the state is known to be unchanged (a refused transition,
/// an unknown batch, a bad argument): the intent may be forgotten and the key reused.
#[must_use]
pub fn definitely_no_effect(e: &BatchError) -> bool {
    matches!(
        e,
        BatchError::InvalidState { .. }
            | BatchError::InvalidRowState { .. }
            | BatchError::Unknown
            | BatchError::NotResumable
            | BatchError::InvalidSpec { .. }
    )
}
