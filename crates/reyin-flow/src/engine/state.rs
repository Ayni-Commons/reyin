//! The engine's shared state: configuration, dependencies, the queue and the per-run
//! progress that outlives a dropped worker future.
//!
//! Every lock here is a `std::sync::Mutex` held only for short, synchronous work. No
//! `await` happens while one is held.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Notify, watch};

use super::caps::Bucket;
use super::scrub::{Scrubber, ScrubbingSecrets};
use crate::host::{Egress, HostAliases};
use crate::ids::FlowId;
use crate::lang::EvalContext;
use crate::model::{ActionKind, FlowDef};
use crate::ports::{
    ActionExecutor, Actor, BatchRef, CancelSource, Clock, FlowStore, Rng, RunId, RunMode, RunStore,
    SecretStore, StepInfo, Timestamp,
};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The settings of the engine. Values above their ceiling are lowered when the engine is
/// built; a flow file can only lower the print cap further.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EngineConfig {
    /// Runs executing at once, 1 to 16 (default 4).
    pub max_runs_in_flight: u8,
    /// Runs of one flow executing at once when the flow does not say, 1 to 4 (default 1).
    pub per_flow_in_flight: u8,
    /// Runs waiting or parked in memory, at most 1024 (default 1024). A full queue makes
    /// `submit` answer `Busy`; nothing is claimed then.
    pub queue_capacity: u16,
    /// Labels one run may print (default 100, the host value; the flow file may lower it).
    pub max_prints_per_run: u32,
    /// Physical labels one event (one delivery, so one run) may print, 1 to 100 (default
    /// 4). Over it nothing more prints and the run waits for confirmation (FL-63).
    pub max_labels_per_event: u32,
    /// Labels one flow may print in a sliding 24 hours (default 300; the flow file may
    /// lower it). Above 100000 it is lowered when the engine is built.
    pub max_labels_per_flow_per_day: u32,
    /// Labels all flows together may print in a sliding 24 hours (default 500).
    pub max_labels_per_day_global: u32,
    /// Labels a source may print in a burst before its bucket is empty, 1 to 1000
    /// (default 20, FL-64).
    pub source_bucket_burst: u32,
    /// Labels per hour a source bucket gets back, 1 to 100000 (default 60).
    pub source_bucket_refill_per_hour: u32,
    /// Flows whose print batches start by themselves when every cap allows it. Every
    /// other flow creates its batches pending (FL-51). Caps bind both kinds alike.
    pub auto_start_flows: std::collections::BTreeSet<String>,
    /// Start with the global pause on. A host that keeps the kill switch on disk sets this
    /// from its own record, so a restart never opens what a person closed.
    pub start_paused: bool,
    /// Connections that start quarantined (the host restores them from its own record).
    pub quarantined_connections: std::collections::BTreeSet<String>,
    /// The run timeout when the flow does not say (default 15 minutes, at most 60).
    pub default_run_timeout: Duration,
    /// Bytes of trigger payloads held for queued and parked runs (default 64 MiB). Over it
    /// `submit` answers `Busy`.
    pub max_queued_bytes: usize,
    /// How long history, claims, audit rows and the ledger are kept (section 7.3).
    pub retention: Retention,
}

/// Retention of what `prune` removes (spec section 7.3). Values outside their range are
/// moved into it when the engine is built.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Retention {
    /// Live runs are kept this many days, 1 to 365 (default 30).
    pub run_days: u32,
    /// And at most this many newest live runs per flow, 50 to 10000 (default 500).
    pub runs_per_flow: u32,
    /// Dry runs are kept this many hours, 1 to 168 (default 24).
    pub dry_run_hours: u32,
    /// Audit rows are kept this many days, 30 to 730 (default 180); the newest 100 of a
    /// flow always stay.
    pub audit_days: u32,
    /// Dedupe claims are kept this many days, 2 to 30 (default 7). Keep it at least as long
    /// as the longest schedule interval you use (7 days), and always longer than the 24
    /// hours an interrupted run waits for a decision.
    pub claim_days: u32,
    /// Applied business-key versions are kept 30 days (fixed).
    pub applied_days: u32,
    /// Ledger rows are kept 48 hours (fixed).
    pub ledger_hours: u32,
    /// A run that waits for a confirmation is cancelled after this many hours (fixed 24).
    pub confirm_hours: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            run_days: 30,
            runs_per_flow: 500,
            dry_run_hours: 24,
            audit_days: 180,
            claim_days: 7,
            applied_days: 30,
            ledger_hours: 48,
            confirm_hours: 24,
        }
    }
}

impl Retention {
    fn clamped(mut self) -> Self {
        self.run_days = self.run_days.clamp(1, 365);
        self.runs_per_flow = self.runs_per_flow.clamp(50, 10_000);
        self.dry_run_hours = self.dry_run_hours.clamp(1, 168);
        self.audit_days = self.audit_days.clamp(30, 730);
        self.claim_days = self.claim_days.clamp(2, 30);
        self.applied_days = 30;
        self.ledger_hours = 48;
        self.confirm_hours = 24;
        self
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_runs_in_flight: 4,
            per_flow_in_flight: 1,
            queue_capacity: 1024,
            max_prints_per_run: 100,
            max_labels_per_event: 4,
            max_labels_per_flow_per_day: 300,
            max_labels_per_day_global: 500,
            source_bucket_burst: 20,
            source_bucket_refill_per_hour: 60,
            auto_start_flows: std::collections::BTreeSet::new(),
            start_paused: false,
            quarantined_connections: std::collections::BTreeSet::new(),
            default_run_timeout: Duration::from_secs(15 * 60),
            max_queued_bytes: 64 * 1024 * 1024,
            retention: Retention::default(),
        }
    }
}

impl EngineConfig {
    pub(crate) fn clamped(mut self) -> Self {
        self.max_runs_in_flight = self.max_runs_in_flight.clamp(1, 16);
        self.per_flow_in_flight = self.per_flow_in_flight.clamp(1, 4);
        self.queue_capacity = self.queue_capacity.clamp(1, 1024);
        self.max_prints_per_run = self.max_prints_per_run.clamp(1, 100);
        self.max_labels_per_event = self.max_labels_per_event.clamp(1, 100);
        self.max_labels_per_flow_per_day = self.max_labels_per_flow_per_day.clamp(1, 100_000);
        self.max_labels_per_day_global = self.max_labels_per_day_global.clamp(1, 100_000);
        self.source_bucket_burst = self.source_bucket_burst.clamp(1, 1000);
        self.source_bucket_refill_per_hour = self.source_bucket_refill_per_hour.clamp(1, 100_000);
        self.default_run_timeout = self
            .default_run_timeout
            .clamp(Duration::from_secs(10), Duration::from_secs(3600));
        self.max_queued_bytes = self.max_queued_bytes.min(256 * 1024 * 1024);
        self.retention = self.retention.clamped();
        self
    }
}

/// The executors of the engine, one per action kind.
#[derive(Default)]
pub struct ActionRegistry {
    map: BTreeMap<ActionKind, Arc<dyn ActionExecutor>>,
}

impl std::fmt::Debug for ActionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionRegistry")
            .field(
                "kinds",
                &self.map.keys().map(|k| k.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ActionRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The built-in kinds over `port`: `set_variable`, `print_label` and `run_batch`.
    #[must_use]
    pub fn with_builtins(port: &Arc<dyn crate::ports::PrintPort>) -> Self {
        let mut r = Self::new();
        for e in [
            Arc::new(super::SetVariableAction) as Arc<dyn ActionExecutor>,
            Arc::new(super::PrintLabelAction::new(Arc::clone(port))),
            Arc::new(super::RunBatchAction::new(Arc::clone(port))),
        ] {
            r.register(e);
        }
        r
    }

    /// Registers an executor under its kind. Returns `false`, changing nothing, when the
    /// kind is unknown to the flow language or already registered (no replacement: a
    /// second executor can never silently take over a kind).
    pub fn register(&mut self, e: Arc<dyn ActionExecutor>) -> bool {
        let Some(kind) = ActionKind::parse(e.kind()) else {
            return false;
        };
        if self.map.contains_key(&kind) {
            return false;
        }
        self.map.insert(kind, e);
        true
    }

    pub(crate) fn get(&self, kind: ActionKind) -> Option<&Arc<dyn ActionExecutor>> {
        self.map.get(&kind)
    }
}

/// A host callback told the name of a connection the engine is about to quarantine.
pub type QuarantineHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Everything the engine needs from its host.
#[non_exhaustive]
pub struct EngineDeps {
    /// Time and sleeping. All waits of the engine use this clock.
    pub clock: Arc<dyn Clock>,
    /// Randomness for run ids and jitter.
    pub rng: Arc<dyn Rng>,
    /// Secrets, handed to executors through a scrubbing wrapper.
    pub secrets: Arc<dyn SecretStore>,
    /// The executors.
    pub actions: ActionRegistry,
    /// Flow definitions.
    pub flows: Arc<dyn FlowStore>,
    /// Runs, claims and the ledger.
    pub runs: Arc<dyn RunStore>,
    /// Settings.
    pub config: EngineConfig,
    /// What the host knows (exportable fields, raw elements), asked again at run time.
    /// Without it a step that sends any payload or response value out is refused.
    pub host: Option<Arc<dyn HostAliases + Send + Sync>>,
    /// Called with a connection name just before the engine quarantines that connection by
    /// itself (a cap hit, an empty bucket three times): the host records the quarantine
    /// durably here, so a crash right after the switch closes cannot reopen it. It runs on
    /// the engine's task and must be quick; it cannot refuse (the switch closes regardless).
    pub on_quarantine: Option<QuarantineHook>,
}

impl EngineDeps {
    /// Dependencies with the default configuration.
    #[must_use]
    pub fn new(
        clock: Arc<dyn Clock>,
        rng: Arc<dyn Rng>,
        secrets: Arc<dyn SecretStore>,
        actions: ActionRegistry,
        flows: Arc<dyn FlowStore>,
        runs: Arc<dyn RunStore>,
    ) -> Self {
        Self {
            clock,
            rng,
            secrets,
            actions,
            flows,
            runs,
            config: EngineConfig::default(),
            host: None,
            on_quarantine: None,
        }
    }

    /// Sets the hook called before the engine quarantines a connection by itself.
    #[must_use]
    pub fn with_quarantine_hook(mut self, hook: QuarantineHook) -> Self {
        self.on_quarantine = Some(hook);
        self
    }

    /// Sets the host the engine asks at run time.
    #[must_use]
    pub fn with_host(mut self, host: Arc<dyn HostAliases + Send + Sync>) -> Self {
        self.host = Some(host);
        self
    }
}

/// Where a run is, in memory. It belongs to the run's slot, not to the future that drives
/// it, so a dropped future loses nothing: the next worker continues from here.
pub(crate) struct Progress {
    pub(crate) cx: EvalContext,
    pub(crate) vars: BTreeMap<String, Value>,
    /// Step outputs as stored (scrubbed).
    pub(crate) outputs: BTreeMap<String, Value>,
    pub(crate) steps: Vec<StepInfo>,
    /// Step ids (and `var:<name>` for variables) whose stored copy the scrubber changed.
    pub(crate) scrubbed: BTreeSet<String>,
    pub(crate) cursor: usize,
    /// The attempt whose executor was started and whose answer is not recorded yet.
    pub(crate) in_flight: Option<u8>,
    pub(crate) prints: u32,
    pub(crate) batches: Vec<BatchRef>,
    pub(crate) dirty_steps: BTreeSet<usize>,
    pub(crate) dirty_ctx: bool,
    /// The store knows the run is `Running`.
    pub(crate) started: bool,
    /// Monotonic instant of the run deadline, set when the run first starts.
    pub(crate) deadline: Option<Duration>,
    /// The run's end, decided but maybe not yet stored.
    pub(crate) ending: Option<Ending>,
    /// The terminal row is stored.
    pub(crate) finished: bool,
    /// A non-idempotent call was cut off mid-flight: audit `needs_decision` at the end.
    pub(crate) needs_decision: bool,
    /// Labels reserved in the ledger for the step being run.
    pub(crate) reserved: Option<Reservation>,
    /// A ledger adjustment decided but not yet stored: when, and by how much.
    pub(crate) pending_adj: Option<(Timestamp, i64)>,
    /// Labels of steps that ended without a success but may have printed: they count
    /// against the per-run cap and the event ceiling like printed ones.
    pub(crate) committed: u32,
    /// The step whose empty bucket was already counted toward quarantine.
    pub(crate) bucket_noted: Option<usize>,
    /// A person's retry of an `Interrupted` step: the step and the number of attempt rows
    /// it already held. Those rows stay as history (an unknown outcome counts as failed,
    /// never as done) and do not use up the new attempts of the step.
    pub(crate) attempt_base: Option<(usize, usize)>,
}

/// Attempt rows one step may hold in the store.
pub(crate) const MAX_ATTEMPT_ROWS: usize = 5;

/// The labels one print step holds in the ledger.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reservation {
    pub(crate) step: usize,
    pub(crate) labels: u32,
    pub(crate) at: Timestamp,
    /// The ledger row is stored.
    pub(crate) stored: bool,
    /// The executor may have printed (the outcome of a call is unknown or known good).
    pub(crate) maybe_effect: bool,
}

/// Why a run waits for a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// A cap, the per-event ceiling or the bucket burst: only `confirm_run` moves it.
    Cap,
    /// The global pause: `resume_all` moves it.
    Paused,
    /// The source connection is quarantined: releasing it moves the run.
    Quarantined,
}

#[derive(Clone, Debug)]
pub(crate) struct Ending {
    pub(crate) state: crate::ports::RunState,
    pub(crate) failure: Option<crate::ports::RunFailure>,
}

/// One run known to the engine.
pub(crate) struct RunSlot {
    pub(crate) id: RunId,
    pub(crate) flow: FlowId,
    pub(crate) def: Arc<FlowDef>,
    pub(crate) mode: RunMode,
    pub(crate) actor: Actor,
    /// The root of the idempotency keys: the event's dedupe key or the run id.
    pub(crate) root: String,
    pub(crate) per_flow_limit: usize,
    pub(crate) print_cap: u32,
    pub(crate) event_cap: u32,
    pub(crate) flow_day_cap: u32,
    /// The bucket key and quarantine unit: a connection alias or `schedule`; `None` for a
    /// manual run.
    pub(crate) source: Option<String>,
    pub(crate) source_is_connection: bool,
    pub(crate) auto_start: bool,
    /// Every value that leaves the machine, traced at build time (live runs only).
    pub(crate) egress: Vec<Egress>,
    /// What a person confirmed: the step that hit a cap and the planned label count of
    /// that step. Nothing else is covered, and the pause, the quarantine and the global
    /// daily cap always apply.
    pub(crate) confirmed: Mutex<Option<(usize, u32)>>,
    /// The step and planned count that put the run on hold for a cap.
    pub(crate) awaiting: Mutex<Option<(usize, u32)>>,
    /// A run that found the bucket empty for longer than its run clock is queued again
    /// and not taken before this (monotonic) instant.
    pub(crate) not_before: Mutex<Option<Duration>>,
    /// Which audit rows of the current hold are already written (`cap_hit`,
    /// `run_awaiting_confirmation`), so a retry after a failed write adds no duplicate.
    pub(crate) logged: Mutex<(bool, bool)>,
    pub(crate) hold: Mutex<Option<Hold>>,
    pub(crate) run_timeout: Duration,
    /// What the trigger said about itself (readable by the flow, kept for a resume).
    pub(crate) trigger_source: String,
    pub(crate) topic: String,
    pub(crate) received_at: Timestamp,
    /// When the run began to wait for a confirmation (a cap hold); cleared on confirm.
    pub(crate) parked_at: Mutex<Option<Timestamp>>,
    pub(crate) cancel: CancelSource,
    pub(crate) scrub: Arc<Scrubber>,
    pub(crate) secrets: Arc<ScrubbingSecrets>,
    pub(crate) settled: watch::Sender<bool>,
    pub(crate) prog: Mutex<Progress>,
    pub(crate) cancel_actor: Mutex<Option<Actor>>,
    pub(crate) _bytes: ByteGuard,
}

/// Gives the payload bytes back when the slot goes away.
pub(crate) struct ByteGuard {
    pub(crate) total: Arc<AtomicUsize>,
    pub(crate) n: usize,
}

impl Drop for ByteGuard {
    fn drop(&mut self) {
        self.total.fetch_sub(self.n, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) queue: VecDeque<Arc<RunSlot>>,
    /// Queue places promised to `submit` calls that are still claiming.
    pub(crate) reserved: usize,
    pub(crate) running: HashSet<RunId>,
    pub(crate) in_flight: usize,
    pub(crate) per_flow: HashMap<FlowId, usize>,
    pub(crate) live: HashMap<RunId, Arc<RunSlot>>,
    /// Runs waiting for a person (confirmation); not queued, not running.
    pub(crate) parked: HashSet<RunId>,
    /// Runs an intake call or `recover` is working on right now, between the store claim
    /// and the moment the engine holds the run. Nobody else may touch them.
    pub(crate) claiming: HashSet<RunId>,
    /// Runs the engine let go of because the store refused for good. The store still holds
    /// them unfinished; only a new engine's `recover` takes them up (a later call of this
    /// engine skips them).
    pub(crate) dead: HashSet<RunId>,
    pub(crate) closed: bool,
    pub(crate) paused: bool,
    pub(crate) quarantined: BTreeSet<String>,
    pub(crate) buckets: HashMap<String, Bucket>,
    /// When a source's bucket was found empty (monotonic), newest last.
    pub(crate) empties: HashMap<String, VecDeque<Duration>>,
}

pub(crate) struct Shared {
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) rng: Arc<dyn Rng>,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) actions: ActionRegistry,
    pub(crate) flows: Arc<dyn FlowStore>,
    pub(crate) runs: Arc<dyn RunStore>,
    pub(crate) cfg: EngineConfig,
    pub(crate) host: Option<Arc<dyn HostAliases + Send + Sync>>,
    pub(crate) on_quarantine: Option<QuarantineHook>,
    /// Held while a print step checks the ledger and adds its reservation, so two runs
    /// cannot both pass a cap that only one fits under.
    pub(crate) caps_lock: tokio::sync::Mutex<()>,
    pub(crate) state: Mutex<State>,
    pub(crate) wake: Notify,
    pub(crate) bytes: Arc<AtomicUsize>,
    /// The latest wall-clock reading seen: ledger rows are never written earlier than it,
    /// so a clock stepped back cannot make the daily window forget labels.
    pub(crate) wall_high: std::sync::atomic::AtomicI64,
}

impl Shared {
    pub(crate) fn ledger_now(&self) -> Timestamp {
        let n = self.clock.now().as_millis();
        let prev = self.wall_high.fetch_max(n, Ordering::SeqCst);
        Timestamp::from_millis(n.max(prev))
    }

    pub(crate) fn notify(&self) {
        self.wake.notify_one();
    }

    /// Takes the first run that may start: cancelled runs always (they only finish), the
    /// others while the global and per-flow limits allow.
    pub(crate) fn take_next(self: &Arc<Self>) -> Option<Lease> {
        let mut st = lock(&self.state);
        let global_ok = st.in_flight < usize::from(self.cfg.max_runs_in_flight);
        let mono = self.clock.monotonic();
        let idx = st.queue.iter().position(|s| {
            s.cancel.token().is_cancelled()
                || (global_ok
                    && st.per_flow.get(&s.flow).copied().unwrap_or(0) < s.per_flow_limit
                    && lock(&s.not_before).is_none_or(|t| t <= mono))
        })?;
        let slot = st.queue.remove(idx)?;
        st.in_flight += 1;
        *st.per_flow.entry(slot.flow.clone()).or_default() += 1;
        st.running.insert(slot.id.clone());
        drop(st);
        Some(Lease {
            sh: Arc::clone(self),
            slot,
            armed: true,
        })
    }

    /// How long until the earliest deferred run may start; `None` when none is deferred.
    pub(crate) fn next_due(&self) -> Option<Duration> {
        let mono = self.clock.monotonic();
        let st = lock(&self.state);
        let global_ok = st.in_flight < usize::from(self.cfg.max_runs_in_flight);
        st.queue
            .iter()
            .filter_map(|s| {
                let t = (*lock(&s.not_before))?;
                if t > mono {
                    return Some(t - mono);
                }
                // Already due. With no room it waits for capacity, not for the clock (a
                // zero sleep would spin; freed capacity notifies). With room, `take_next`
                // must have read the clock just before it came due: run again at once, or
                // the run stays queued with no timer.
                (global_ok && st.per_flow.get(&s.flow).copied().unwrap_or(0) < s.per_flow_limit)
                    .then_some(Duration::ZERO)
            })
            .min()
    }

    pub(crate) fn retire(&self, slot: &RunSlot) {
        {
            let mut st = lock(&self.state);
            st.live.remove(&slot.id);
            st.parked.remove(&slot.id);
        }
        slot.settled.send_replace(true);
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }
}

/// Exclusive hold on one run id while it is claimed, adopted or recovered. Dropping it
/// lets go.
pub(crate) struct ClaimGuard {
    sh: Arc<Shared>,
    id: RunId,
}

impl ClaimGuard {
    /// `None` when someone else holds the id.
    pub(crate) fn try_new(sh: &Arc<Shared>, id: &RunId) -> Option<Self> {
        lock(&sh.state).claiming.insert(id.clone()).then(|| Self {
            sh: Arc::clone(sh),
            id: id.clone(),
        })
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        lock(&self.sh.state).claiming.remove(&self.id);
    }
}

/// The right to run one slot. Dropping it without calling [`Lease::release`] (a dropped
/// future, a panic) puts the run back at the front of the queue, so a claimed run is never
/// lost; the next worker continues from the slot's [`Progress`].
pub(crate) struct Lease {
    pub(crate) sh: Arc<Shared>,
    pub(crate) slot: Arc<RunSlot>,
    armed: bool,
}

impl Lease {
    fn give_back(&mut self, requeue: bool, park: bool) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let mut st = lock(&self.sh.state);
        st.in_flight = st.in_flight.saturating_sub(1);
        if let Some(n) = st.per_flow.get_mut(&self.slot.flow) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.per_flow.remove(&self.slot.flow);
            }
        }
        st.running.remove(&self.slot.id);
        if requeue {
            st.queue.push_front(Arc::clone(&self.slot));
        } else if park {
            st.parked.insert(self.slot.id.clone());
        }
        drop(st);
        self.sh.notify();
    }

    /// Ends the lease: the run is finished (`park` false) or waits for a person.
    pub(crate) fn release(mut self, park: bool) {
        self.give_back(false, park);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.give_back(true, false);
    }
}
