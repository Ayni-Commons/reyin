//! Getting runs in: matching events to flows, dedupe by business key and version,
//! atomic claiming, the queue, workers, cancellation.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::keys::new_run_id;
use super::runner::{pending_steps, run_lease};
use super::scrub::{Scrubber, ScrubbingSecrets};
use super::state::{
    ActionRegistry, ByteGuard, ClaimGuard, EngineConfig, EngineDeps, Progress, RunSlot, Shared,
    State, lock,
};
use crate::error::{FlowError, IssueCode};
use crate::ids::FlowId;
use crate::lang::{EvalContext, RunFacts, TriggerFacts, navigate};
use crate::limits;
use crate::model::{FlowDef, Scalar, TriggerSpec};
use crate::path::Path;
use crate::ports::RunContext;
use crate::ports::{
    Actor, AuditEvent, AuditKind, BoxFuture, ClaimOutcome, Delivery, DeliveryOutcome, EventSource,
    EventVersion, NewRun, RunId, RunInfo, RunMode, RunState, StoreError, StoredFlow, Timestamp,
    TriggerEvent, TriggerKind, TriggerSink, payload_cost,
};
use crate::rfc3339::{MAX_FUTURE_VERSION_SECS, parse_rfc3339_secs};

/// The flow engine: it accepts events, claims runs atomically, and executes them on
/// workers the host drives.
///
/// The engine spawns nothing (it needs no runtime beyond `tokio::sync` and the injected
/// clock): the host runs [`FlowEngine::run_worker`] on as many tasks as it wants running
/// runs; the engine's own limits decide how many actually run at once.
pub struct FlowEngine {
    pub(super) sh: Arc<Shared>,
}

impl std::fmt::Debug for FlowEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = lock(&self.sh.state);
        f.debug_struct("FlowEngine")
            .field("queued", &st.queue.len())
            .field("running", &st.in_flight)
            .finish()
    }
}

/// A handle on one run. Dropping it does not cancel the run.
pub struct RunHandle {
    sh: Arc<Shared>,
    id: RunId,
    rx: watch::Receiver<bool>,
}

impl std::fmt::Debug for RunHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunHandle").field("id", &self.id).finish()
    }
}

impl RunHandle {
    /// The run's id.
    #[must_use]
    pub fn id(&self) -> &RunId {
        &self.id
    }

    /// Waits until the run is settled (finished, or parked for a person) and returns its
    /// stored record.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`] when the store fails; [`FlowError::UnknownRun`] when the run
    /// is not stored.
    pub async fn wait(&self) -> Result<RunInfo, FlowError> {
        let mut rx = self.rx.clone();
        // A closed channel means the engine let go of the run: read what the store has.
        let _ = rx.wait_for(|settled| *settled).await;
        self.sh
            .runs
            .get_run(&self.id)
            .await?
            .ok_or(FlowError::UnknownRun)
    }
}

fn iso(t: Timestamp) -> String {
    let ms = t.as_millis();
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Civil date from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

fn scalar(s: &Scalar) -> Value {
    match s {
        Scalar::Bool(b) => Value::Bool(*b),
        Scalar::Int(i) => Value::from(*i),
        Scalar::Str(t) => Value::String(t.clone()),
        _ => Value::Null,
    }
}

/// The variables a run starts with: the declared defaults, and for a dry or manual run the
/// values the caller gave. Shared by the slot and by the context stored in the claim, so the
/// two cannot drift.
fn initial_vars(
    def: &FlowDef,
    mode: RunMode,
    payload: &Value,
) -> std::collections::BTreeMap<String, Value> {
    let mut vars = std::collections::BTreeMap::new();
    let inputs = match &def.trigger {
        TriggerSpec::Manual { inputs } => inputs.as_deref().unwrap_or(&[]),
        _ => &[],
    };
    for decl in def.vars.iter().flatten().chain(inputs) {
        let given = (mode != RunMode::Live || matches!(def.trigger, TriggerSpec::Manual { .. }))
            .then(|| payload.get(decl.name.as_str()).cloned())
            .flatten();
        let value = given.or_else(|| decl.default.as_ref().map(scalar));
        if let Some(v) = value {
            vars.insert(decl.name.as_str().to_owned(), v);
        }
    }
    vars
}

/// The resume context of a run that has just been claimed and has not started: the payload,
/// the starting variables and the origin, in the shape `context_of` writes. The claim stores
/// it in its own transaction, so a restart can resume a run that was still `Queued` after the
/// delivery's body is gone (HK-I10).
fn claim_context(
    def: &FlowDef,
    ev: &TriggerEvent,
    root: &str,
    bucket: Option<String>,
) -> RunContext {
    let vars = initial_vars(def, RunMode::Live, &ev.payload);
    RunContext::new(
        ev.payload.clone(),
        json!({
            "vars": vars,
            "idem_root": root,
            "scrubbed": Vec::<String>::new(),
            "prints": 0,
            "committed": 0,
            "batches": Vec::<String>::new(),
            "origin": {
                "source": match &ev.source {
                    EventSource::Connection(a) => a.as_str().to_owned(),
                    EventSource::Schedule => "schedule".to_owned(),
                    _ => "manual".to_owned(),
                },
                "topic": ev.topic.clone().unwrap_or_default(),
                "received_ms": ev.received_at.as_millis(),
                "bucket": bucket,
                "connection": matches!(ev.source, EventSource::Connection(_)),
            },
        }),
        json!({}),
    )
}

/// What one slot is built from.
pub(super) struct SlotArgs {
    pub(super) id: RunId,
    pub(super) def: Arc<FlowDef>,
    pub(super) mode: RunMode,
    pub(super) actor: Actor,
    pub(super) root: String,
    pub(super) payload: Value,
    pub(super) source: String,
    /// The bucket key: a connection alias or `schedule`; `None` for a manual run.
    pub(super) bucket_source: Option<String>,
    pub(super) is_connection: bool,
    pub(super) topic: String,
    pub(super) received_at: Timestamp,
    pub(super) created_at: Timestamp,
    pub(super) bytes: ByteGuard,
}

pub(super) fn build_slot(sh: &Shared, a: SlotArgs) -> Result<Arc<RunSlot>, crate::lang::EvalError> {
    let def = a.def;
    let cx_source = a.source.clone();
    let cx_topic = a.topic.clone();
    let mut cx = EvalContext::new(
        TriggerFacts {
            source: a.source,
            topic: a.topic,
            received_at: iso(a.received_at),
        },
        a.payload.clone(),
        RunFacts {
            id: a.id.as_str().to_owned(),
            flow: def.id.as_str().to_owned(),
            started_at: iso(a.created_at),
            mode: if a.mode == RunMode::Dry {
                "dry"
            } else {
                "live"
            }
            .to_owned(),
        },
        limits::MAX_EVENT_PAYLOAD_BYTES,
    )?;
    let vars = initial_vars(&def, a.mode, &a.payload);
    for (name, v) in &vars {
        cx.set_var(name, v.clone())?;
    }
    let lim = def.limits.clone().unwrap_or_default();
    let (trigger_source, topic, received_at) = (cx_source.clone(), cx_topic.clone(), a.received_at);
    let cfg = &sh.cfg;
    let print_cap = lim
        .max_prints_per_run
        .map_or(cfg.max_prints_per_run, |c| c.min(cfg.max_prints_per_run));
    let event_cap = cfg.max_labels_per_event;
    let flow_day_cap = lim
        .max_prints_per_day
        .map_or(cfg.max_labels_per_flow_per_day, |c| {
            c.min(cfg.max_labels_per_flow_per_day)
        });
    let auto_start = cfg.auto_start_flows.contains(def.id.as_str());
    let egress = if a.mode == RunMode::Live {
        crate::host::egress(&def)
    } else {
        Vec::new()
    };
    let per_flow_limit = lim
        .max_runs_in_flight
        .map_or(cfg.per_flow_in_flight, |n| n.clamp(1, 4));
    let run_timeout = lim.run_timeout_secs.map_or(cfg.default_run_timeout, |s| {
        std::time::Duration::from_secs(u64::from(s).clamp(10, 3600))
    });
    let scrub = Arc::new(Scrubber::default());
    let secrets = Arc::new(ScrubbingSecrets {
        inner: Arc::clone(&sh.secrets),
        scrub: Arc::clone(&scrub),
    });
    let (settled, _) = watch::channel(false);
    Ok(Arc::new(RunSlot {
        id: a.id,
        flow: def.id.clone(),
        mode: a.mode,
        actor: a.actor,
        root: a.root,
        per_flow_limit: usize::from(per_flow_limit),
        print_cap,
        event_cap,
        flow_day_cap,
        source: a.bucket_source,
        source_is_connection: a.is_connection,
        auto_start,
        egress,
        confirmed: std::sync::Mutex::new(None),
        awaiting: std::sync::Mutex::new(None),
        not_before: std::sync::Mutex::new(None),
        logged: std::sync::Mutex::new((false, false)),
        hold: std::sync::Mutex::new(None),
        run_timeout,
        trigger_source,
        topic,
        received_at,
        parked_at: std::sync::Mutex::new(None),
        cancel: crate::ports::CancelSource::new().0,
        scrub,
        secrets,
        settled,
        prog: std::sync::Mutex::new(Progress {
            cx,
            vars,
            outputs: std::collections::BTreeMap::new(),
            steps: pending_steps(&def),
            scrubbed: std::collections::BTreeSet::new(),
            cursor: 0,
            in_flight: None,
            prints: 0,
            batches: Vec::new(),
            dirty_steps: std::collections::BTreeSet::new(),
            dirty_ctx: true,
            started: false,
            deadline: None,
            ending: None,
            finished: false,
            needs_decision: false,
            reserved: None,
            pending_adj: None,
            committed: 0,
            bucket_noted: None,
            attempt_base: None,
        }),
        def,
        cancel_actor: std::sync::Mutex::new(None),
        _bytes: a.bytes,
    }))
}

/// A promise of one queue place and of the payload's bytes, held while a call claims.
pub(super) struct Reservation {
    sh: Arc<Shared>,
    bytes: Option<ByteGuard>,
}

impl Reservation {
    pub(super) fn take_bytes(&mut self) -> ByteGuard {
        self.bytes.take().unwrap_or(ByteGuard {
            total: Arc::clone(&self.sh.bytes),
            n: 0,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut st = lock(&self.sh.state);
        st.reserved = st.reserved.saturating_sub(1);
    }
}

pub(super) fn reserve(sh: &Arc<Shared>, payload_bytes: usize) -> Option<Reservation> {
    let mut st = lock(&sh.state);
    let used = st.queue.len() + st.parked.len() + st.reserved;
    let held = sh.bytes.load(Ordering::SeqCst);
    if st.closed
        || used >= usize::from(sh.cfg.queue_capacity)
        || held.saturating_add(payload_bytes) > sh.cfg.max_queued_bytes
    {
        return None;
    }
    st.reserved += 1;
    sh.bytes.fetch_add(payload_bytes, Ordering::SeqCst);
    drop(st);
    Some(Reservation {
        sh: Arc::clone(sh),
        bytes: Some(ByteGuard {
            total: Arc::clone(&sh.bytes),
            n: payload_bytes,
        }),
    })
}

/// Puts a slot in the queue unless the engine already holds that run. One lock covers the
/// check and the insert, so two callers cannot both adopt the same run.
pub(super) fn enqueue(sh: &Shared, slot: &Arc<RunSlot>) -> bool {
    let mut st = lock(&sh.state);
    if st.live.contains_key(&slot.id) {
        return false;
    }
    st.live.insert(slot.id.clone(), Arc::clone(slot));
    st.queue.push_back(Arc::clone(slot));
    drop(st);
    sh.notify();
    true
}

fn matches(spec: &TriggerSpec, ev: &TriggerEvent, flow: &FlowId) -> bool {
    match (spec, &ev.source) {
        (
            TriggerSpec::Webhook {
                connection, topic, ..
            },
            EventSource::Connection(c),
        ) => {
            ev.kind == TriggerKind::Webhook
                && c == connection
                && ev.topic.as_deref() == Some(topic.as_str())
        }
        (
            TriggerSpec::Poll {
                connection,
                resource,
                ..
            },
            EventSource::Connection(c),
        ) => {
            ev.kind == TriggerKind::Poll
                && c == connection
                && ev.topic.as_deref() == Some(resource.as_str())
        }
        // A schedule event names the flow it ticks for; one tick never starts every
        // scheduled flow.
        (TriggerSpec::Schedule { .. }, EventSource::Schedule) => {
            ev.kind == TriggerKind::Schedule && ev.topic.as_deref() == Some(flow.as_str())
        }
        _ => false,
    }
}

fn payload_value<'a>(payload: &'a Value, path: &Path) -> Option<&'a Value> {
    let (first, rest) = path.segments().split_first()?;
    (path.root() == crate::path::Root::Trigger && first == "payload")
        .then(|| navigate(payload, rest))
        .flatten()
}

/// The version of an event read from a payload string was not a strict RFC 3339 time, or
/// lies too far in the future.
struct BadVersion;

/// The business key and version of an event for a flow: the host's values when it set
/// them, otherwise the flow's own paths into the payload. A key must be a non-empty
/// string or an integer. A version is a non-negative integer, or a strict RFC 3339 string
/// read as UTC epoch seconds (fraction cut off, offset applied; a `*_gmt` field may come
/// without an offset). A string that is not such a time is an error, so the caller refuses
/// the event before anything is claimed. A version never travels without a key.
fn keys_of(
    spec: &TriggerSpec,
    ev: &TriggerEvent,
    now_secs: i64,
) -> Result<(Option<String>, Option<EventVersion>), BadVersion> {
    let (bk, vk) = match spec {
        TriggerSpec::Webhook {
            business_key,
            version_key,
            ..
        }
        | TriggerSpec::Poll {
            business_key,
            version_key,
            ..
        } => (business_key, version_key),
        _ => return Ok((None, None)),
    };
    let key = ev.business_key.clone().or_else(|| {
        let v = payload_value(&ev.payload, bk.as_ref()?)?;
        match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
            _ => None,
        }
    });
    let version = match ev.version {
        Some(v) => Some(v),
        None => match vk.as_ref() {
            Some(path) => payload_version(&ev.payload, path, now_secs)?,
            None => None,
        },
    };
    let version = key.as_ref().and(version);
    Ok((key, version))
}

/// The version a payload holds at `path`: an integer in the safe range, or a strict RFC 3339
/// string in UTC seconds. Any other JSON type, a missing field and an integer out of range
/// mean no version; a string that is not a strict RFC 3339 time is an error.
fn payload_version(
    payload: &Value,
    path: &Path,
    now_secs: i64,
) -> Result<Option<EventVersion>, BadVersion> {
    let Some(v) = payload_value(payload, path) else {
        return Ok(None);
    };
    if let Value::String(s) = v {
        // A `*_gmt` field is UTC by its name and may come without an offset.
        let gmt = path.segments().last().is_some_and(|l| l.ends_with("_gmt"));
        let secs = parse_rfc3339_secs(s)
            .or_else(|| {
                (gmt && s.len() < MAX_VERSION_STRING)
                    .then(|| parse_rfc3339_secs(&format!("{s}Z")))
                    .flatten()
            })
            // A signed far-future time would make every later genuine update of the order
            // Stale until the row is pruned: only a string is held to the engine clock, as
            // the poll source holds its items (an integer version is the host's own counter).
            .filter(|n| *n <= now_secs.saturating_add(MAX_FUTURE_VERSION_SECS))
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| i64::try_from(*n).is_ok_and(|x| x <= limits::MAX_SAFE_INT))
            .ok_or(BadVersion)?;
        return Ok(Some(EventVersion(secs)));
    }
    Ok(v.as_u64()
        .filter(|n| i64::try_from(*n).is_ok_and(|x| x <= limits::MAX_SAFE_INT))
        .map(EventVersion))
}

/// The longest string read as a version (a time with a nine-digit fraction and an offset).
const MAX_VERSION_STRING: usize = 40;

pub(super) fn digest(v: &Value) -> [u8; 32] {
    let bytes = serde_json::to_vec(v).unwrap_or_default();
    Sha256::digest(bytes).into()
}

impl FlowEngine {
    fn source_key(s: &EventSource) -> Option<String> {
        match s {
            EventSource::Connection(a) => Some(a.as_str().to_owned()),
            EventSource::Schedule => Some("schedule".to_owned()),
            _ => None,
        }
    }

    /// Builds the engine. The configuration is clamped to its ceilings.
    #[must_use]
    pub fn new(deps: EngineDeps) -> Self {
        let EngineDeps {
            clock,
            rng,
            secrets,
            actions,
            flows,
            runs,
            config,
            host,
            on_quarantine,
        } = deps;
        let cfg: EngineConfig = config.clamped();
        let actions: ActionRegistry = actions;
        Self {
            sh: Arc::new(Shared {
                clock,
                rng,
                secrets,
                actions,
                flows,
                runs,
                state: std::sync::Mutex::new(State {
                    paused: cfg.start_paused,
                    quarantined: cfg.quarantined_connections.clone(),
                    ..State::default()
                }),
                cfg,
                host,
                on_quarantine,
                caps_lock: tokio::sync::Mutex::new(()),
                wake: tokio::sync::Notify::new(),
                bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                wall_high: std::sync::atomic::AtomicI64::new(i64::MIN),
            }),
        }
    }

    /// Accepts one event: for every enabled flow whose trigger matches, claims the event
    /// and creates a run in one store transaction, and returns one [`Delivery`] per
    /// matching flow. It returns before any step runs.
    ///
    /// A full queue (or too many queued payload bytes) is `DeliveryOutcome::Busy` and
    /// claims nothing; so is a transient store failure. The host keeps such a delivery
    /// pending and offers it again: a flow that was already claimed answers `Duplicate`,
    /// the others are created then. If this future is dropped half way, the same offer
    /// repairs it. A run that the store holds `Queued` and that no worker holds (a claim
    /// whose answer was lost) is adopted by the offer, not duplicated and not forgotten.
    ///
    /// # Errors
    ///
    /// [`FlowError::Draining`] after [`FlowEngine::close`]; [`FlowError::Store`] for a
    /// store failure that is not transient.
    pub async fn submit(&self, event: TriggerEvent) -> Result<Vec<Delivery>, FlowError> {
        if lock(&self.sh.state).closed {
            return Err(FlowError::Draining);
        }
        let bad = event.check().err();
        let flows = self.sh.flows.list().await?;
        let mut out = Vec::new();
        for sf in &flows {
            if !matches(&sf.def.trigger, &event, &sf.def.id) {
                continue;
            }
            let now = self.sh.now();
            if let Some(e) = bad {
                let code = match e {
                    crate::ports::EventError::PayloadTooLarge => IssueCode::TooLarge,
                    _ => IssueCode::BadValue,
                };
                out.push(Delivery::new(
                    sf.def.id.clone(),
                    sf.def.revision,
                    DeliveryOutcome::Rejected(code),
                    now,
                ));
                continue;
            }
            out.push(self.deliver_one(sf, &event).await?);
        }
        Ok(out)
    }

    async fn deliver_one(&self, sf: &StoredFlow, ev: &TriggerEvent) -> Result<Delivery, FlowError> {
        let sh = &self.sh;
        let def = &sf.def;
        let mut d = Delivery::new(
            def.id.clone(),
            def.revision,
            DeliveryOutcome::Accepted,
            sh.now(),
        );
        d.dedupe_key.clone_from(&ev.dedupe_key);
        if !sf.enabled {
            d.outcome = DeliveryOutcome::Disabled;
            return Ok(d);
        }
        if let Some(block) = self.sh.block_for(
            Self::source_key(&ev.source).as_deref(),
            matches!(ev.source, EventSource::Connection(_)),
        ) {
            // Nothing is claimed, so nothing is lost: the host decides what to keep.
            d.outcome = match block {
                super::caps::Block::Paused => DeliveryOutcome::Paused,
                super::caps::Block::Quarantined => DeliveryOutcome::Quarantined,
            };
            return Ok(d);
        }
        // A version string that is not a strict RFC 3339 time, or lies more than a day ahead
        // of the engine clock, is refused before any claim: dropping it would claim the order
        // unversioned and leave every later versioned update Stale. The reject is a defined
        // outcome (the host records the delivery), not a trace of its own.
        let now_secs = sh.now().as_millis() / 1000;
        let Ok((bkey, version)) = keys_of(&def.trigger, ev, now_secs) else {
            d.outcome = DeliveryOutcome::Rejected(IssueCode::BadValue);
            return Ok(d);
        };
        if crate::ports::run::check_keys(ev.dedupe_key.as_deref(), bkey.as_deref()).is_err() {
            d.outcome = DeliveryOutcome::Rejected(IssueCode::BadValue);
            return Ok(d);
        }
        let needs_key = matches!(
            def.trigger,
            TriggerSpec::Webhook { .. } | TriggerSpec::Poll { .. }
        );
        if needs_key && bkey.is_none() {
            // Without a business key the loop and replay defence cannot work: nothing runs.
            d.outcome = DeliveryOutcome::Rejected(IssueCode::MissingBusinessKey);
            return Ok(d);
        }
        let cost = payload_cost(&ev.payload, limits::MAX_EVENT_PAYLOAD_BYTES).unwrap_or(0);
        let Some(mut resv) = reserve(sh, cost) else {
            d.outcome = DeliveryOutcome::Busy;
            return Ok(d);
        };
        let mut claim = None;
        for _ in 0..3 {
            let Some(id) = new_run_id(&*sh.rng) else {
                break;
            };
            let mut nr = NewRun::new(
                id,
                def.id.clone(),
                def.revision,
                RunMode::Live,
                Actor::System,
                sh.now(),
            );
            nr.definition_hash = sf.definition_hash;
            nr.payload_digest = digest(&ev.payload);
            nr.payload_excerpt = crate::history::payload_excerpt(&ev.payload, def.history.as_ref());
            let id = nr.id.clone();
            // The context goes into the claim transaction. One that does not fit the context
            // limits is left out, and the run's first flush ends it as it always did.
            let root = ev
                .dedupe_key
                .clone()
                .unwrap_or_else(|| id.as_str().to_owned());
            let ctx = claim_context(def, ev, &root, Self::source_key(&ev.source));
            if ctx.check().is_ok() {
                nr = nr.with_context(ctx);
            }
            if nr.check().is_err() {
                d.outcome = DeliveryOutcome::Rejected(IssueCode::TooLarge);
                return Ok(d);
            }
            // From the claim until the engine holds the run, nobody else (a `recover`
            // call, another adopter) may treat the stored `Queued` run as abandoned.
            let Some(guard) = ClaimGuard::try_new(sh, &id) else {
                continue;
            };
            match sh
                .runs
                .begin_run_claiming(
                    &def.id,
                    ev.dedupe_key.as_deref(),
                    bkey.as_deref(),
                    version,
                    nr,
                )
                .await
            {
                Err(StoreError::Conflict) => {}
                other => {
                    claim = Some((id, other, guard));
                    break;
                }
            }
        }
        let Some((id, result, claim_guard)) = claim else {
            d.outcome = DeliveryOutcome::Busy;
            return Ok(d);
        };
        let mut adopt_guard: Option<ClaimGuard> = None;
        let adopt_info = match result {
            Err(e) if e.is_transient() => {
                d.outcome = DeliveryOutcome::Busy;
                return Ok(d);
            }
            Err(e) => return Err(e.into()),
            Ok(ClaimOutcome::Stale) => {
                d.outcome = DeliveryOutcome::Stale;
                return Ok(d);
            }
            Ok(ClaimOutcome::Created(_)) => None,
            Ok(ClaimOutcome::Existing(existing)) => {
                d.run = Some(existing.clone());
                // Someone else (an intake that is still enqueueing it, or `recover`)
                // holds the run: it is theirs, this offer is a duplicate.
                let Some(g) = ClaimGuard::try_new(sh, &existing) else {
                    d.outcome = DeliveryOutcome::Duplicate;
                    return Ok(d);
                };
                adopt_guard = Some(g);
                let seen = lock(&sh.state).live.contains_key(&existing);
                let info = if seen {
                    None
                } else {
                    adoptable_run(sh, &existing).await?
                };
                match info {
                    Some(info) => Some(info),
                    None => {
                        d.outcome = DeliveryOutcome::Duplicate;
                        return Ok(d);
                    }
                }
            }
        };
        let (run_id, def_arc, mode, actor, created_at) = if let Some(info) = &adopt_info {
            // A claim whose answer was lost: continue the stored run with the revision it
            // was created under.
            let def_arc = if info.revision == def.revision {
                Arc::new(def.clone())
            } else {
                match sh.flows.get(&def.id, Some(info.revision)).await? {
                    Some(old) => Arc::new(old.def),
                    None => {
                        d.outcome = DeliveryOutcome::Duplicate;
                        return Ok(d);
                    }
                }
            };
            (
                info.id.clone(),
                def_arc,
                info.mode,
                info.actor.clone(),
                info.created_at,
            )
        } else {
            (
                id,
                Arc::new(def.clone()),
                RunMode::Live,
                Actor::System,
                sh.now(),
            )
        };
        d.run = Some(run_id.clone());
        let root = ev
            .dedupe_key
            .clone()
            .unwrap_or_else(|| run_id.as_str().to_owned());
        let slot = match build_slot(
            sh,
            SlotArgs {
                id: run_id.clone(),
                def: def_arc,
                mode,
                actor,
                root,
                payload: ev.payload.clone(),
                source: match &ev.source {
                    EventSource::Connection(a) => a.as_str().to_owned(),
                    EventSource::Schedule => "schedule".to_owned(),
                    _ => "manual".to_owned(),
                },
                bucket_source: Self::source_key(&ev.source),
                is_connection: matches!(ev.source, EventSource::Connection(_)),
                topic: ev.topic.clone().unwrap_or_default(),
                received_at: ev.received_at,
                created_at,
                bytes: resv.take_bytes(),
            },
        ) {
            Ok(s) => s,
            Err(_) => {
                // The payload does not fit the evaluator's limits: the run is recorded as
                // failed and never executes.
                let end =
                    crate::ports::RunFailure::new(None, crate::ports::FailureCode::OutputTooLarge);
                let _ = sh
                    .runs
                    .finish_run(
                        &run_id,
                        RunState::Failed,
                        Some(end),
                        0,
                        Vec::new(),
                        sh.now(),
                    )
                    .await;
                d.outcome = DeliveryOutcome::Rejected(IssueCode::TooLarge);
                return Ok(d);
            }
        };
        if adopt_info.is_none() {
            let _ = sh.runs.append_audit(created_audit(sh, &slot)).await;
        }
        if !enqueue(sh, &slot) {
            d.outcome = DeliveryOutcome::Duplicate;
            return Ok(d);
        }
        drop((claim_guard, adopt_guard));
        Ok(d)
    }

    /// Starts a run by hand. A live run of a disabled flow is refused; a dry run is not.
    /// `inputs` must be an object; its members named by the trigger's `inputs` set those
    /// variables.
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownFlow`], [`FlowError::Disabled`], [`FlowError::Unsupported`] for
    /// a flow whose trigger is not manual or inputs that are not an object,
    /// [`FlowError::Busy`] for a full queue, [`FlowError::Draining`], [`FlowError::Store`].
    pub async fn run_manual(
        &self,
        flow: &FlowId,
        inputs: Value,
        mode: RunMode,
        actor: Actor,
    ) -> Result<RunHandle, FlowError> {
        let sh = &self.sh;
        if lock(&sh.state).closed {
            return Err(FlowError::Draining);
        }
        let sf = sh
            .flows
            .get(flow, None)
            .await?
            .ok_or(FlowError::UnknownFlow)?;
        if !matches!(sf.def.trigger, TriggerSpec::Manual { .. }) {
            return Err(FlowError::Unsupported {
                what: "manual run of a flow with another trigger",
            });
        }
        if !sf.enabled && mode == RunMode::Live {
            return Err(FlowError::Disabled);
        }
        if !inputs.is_object() {
            return Err(FlowError::Unsupported {
                what: "inputs must be an object",
            });
        }
        let cost = payload_cost(&inputs, limits::MAX_EVENT_PAYLOAD_BYTES).ok_or(
            FlowError::Unsupported {
                what: "inputs are too large",
            },
        )?;
        let mut resv = reserve(sh, cost).ok_or(FlowError::Busy { retry_after: None })?;
        let id = new_run_id(&*sh.rng).ok_or(FlowError::Busy { retry_after: None })?;
        let Some(_guard) = ClaimGuard::try_new(sh, &id) else {
            return Err(FlowError::Busy { retry_after: None });
        };
        let mut nr = NewRun::new(
            id.clone(),
            flow.clone(),
            sf.def.revision,
            mode,
            actor.clone(),
            sh.now(),
        );
        nr.definition_hash = sf.definition_hash;
        nr.payload_digest = digest(&inputs);
        nr.payload_excerpt = crate::history::payload_excerpt(&inputs, sf.def.history.as_ref());
        match sh
            .runs
            .begin_run_claiming(flow, None, None, None, nr)
            .await?
        {
            ClaimOutcome::Created(_) => {}
            _ => return Err(FlowError::Store(StoreError::Conflict)),
        }
        let slot = build_slot(
            sh,
            SlotArgs {
                id: id.clone(),
                def: Arc::new(sf.def),
                mode,
                actor,
                root: id.as_str().to_owned(),
                payload: inputs,
                source: "manual".to_owned(),
                bucket_source: None,
                is_connection: false,
                topic: String::new(),
                received_at: sh.now(),
                created_at: sh.now(),
                bytes: resv.take_bytes(),
            },
        )
        .map_err(|_| FlowError::Unsupported {
            what: "inputs are too complex",
        })?;
        let _ = sh.runs.append_audit(created_audit(sh, &slot)).await;
        let rx = slot.settled.subscribe();
        enqueue(sh, &slot);
        Ok(RunHandle {
            sh: Arc::clone(sh),
            id,
            rx,
        })
    }

    /// A handle on a run: the live one while the engine holds it, otherwise one that is
    /// already settled and reads the store.
    #[must_use]
    pub fn handle(&self, id: &RunId) -> RunHandle {
        let rx = lock(&self.sh.state)
            .live
            .get(id)
            .map_or_else(|| watch::channel(true).1, |s| s.settled.subscribe());
        RunHandle {
            sh: Arc::clone(&self.sh),
            id: id.clone(),
            rx,
        }
    }

    /// Asks a run to stop. It returns at once; the run ends `Cancelled` when a worker
    /// next looks at it (a running attempt is told to stop and abandoned after 5 s of the
    /// engine's clock). A run that waits for a person is moved back to the queue so a
    /// worker can end it. Cancelling a run the engine does not hold is
    /// [`FlowError::UnknownRun`].
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownRun`].
    pub async fn cancel(&self, run: &RunId, actor: Actor) -> Result<(), FlowError> {
        let slot = lock(&self.sh.state)
            .live
            .get(run)
            .cloned()
            .ok_or(FlowError::UnknownRun)?;
        *lock(&slot.cancel_actor) = Some(actor);
        slot.cancel.cancel();
        let mut st = lock(&self.sh.state);
        if st.parked.remove(run) {
            st.queue.push_back(slot);
        }
        drop(st);
        self.sh.notify();
        Ok(())
    }

    /// Runs one waiting run to the end of this turn (finished, parked or handed back);
    /// `false` when no run may start now.
    pub async fn run_next(&self) -> bool {
        let Some(lease) = self.sh.take_next() else {
            return false;
        };
        run_lease(lease).await;
        true
    }

    /// Runs waiting runs one after another until none may start.
    pub async fn run_until_idle(&self) {
        while self.run_next().await {}
    }

    /// A worker loop: runs queued runs as they come and waits for more. It returns after
    /// [`FlowEngine::close`] once the queue is empty. Run it on as many tasks as you like.
    pub async fn run_worker(&self) {
        loop {
            if self.run_next().await {
                continue;
            }
            if lock(&self.sh.state).closed && self.queued() == 0 {
                return;
            }
            match self.sh.next_due() {
                None => self.sh.wake.notified().await,
                Some(d) => {
                    // A run that waits for its bucket: wake for it, or for new work.
                    let mut sleep = self.sh.clock.sleep(d);
                    let mut woke = Box::pin(self.sh.wake.notified());
                    std::future::poll_fn(|cx| {
                        use std::future::Future;
                        if woke.as_mut().poll(cx).is_ready() || sleep.as_mut().poll(cx).is_ready() {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    })
                    .await;
                }
            }
        }
    }

    /// Stops accepting: `submit` and `run_manual` answer [`FlowError::Draining`], and
    /// workers return when the queue is empty. Runs already queued still run.
    pub fn close(&self) {
        lock(&self.sh.state).closed = true;
        self.sh.wake.notify_waiters();
        self.sh.notify();
    }

    /// Whether the global pause is on.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        lock(&self.sh.state).paused
    }

    /// The quarantined connections, sorted.
    #[must_use]
    pub fn quarantined(&self) -> Vec<String> {
        lock(&self.sh.state).quarantined.iter().cloned().collect()
    }

    /// The kill switch (`automation.pause`): from now on `submit` answers
    /// [`DeliveryOutcome::Paused`] without claiming anything and every live step of a
    /// running run waits (the run is parked) before it does anything. Any actor may close
    /// the switch; only a local one may open it.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`] when the audit row could not be written; the engine is paused
    /// regardless.
    pub async fn pause_all(&self, actor: Actor) -> Result<(), FlowError> {
        let changed = !std::mem::replace(&mut lock(&self.sh.state).paused, true);
        if changed {
            self.sh
                .audit_durable(self.sh.row(AuditKind::EnginePaused, actor))
                .await?;
        }
        Ok(())
    }

    /// Opens the kill switch again and hands the runs it held back to the queue. The
    /// runs that wait for a cap confirmation stay waiting. The audit row is written first;
    /// if it cannot be, the engine stays paused.
    ///
    /// # Errors
    ///
    /// [`FlowError::Forbidden`] for `Actor::System` (a flow or the engine itself);
    /// [`FlowError::Store`] when the audit row or a held run could not be written (the
    /// switch is open; a held run stays held and the call can be repeated).
    pub async fn resume_all(&self, actor: Actor) -> Result<(), FlowError> {
        super::caps::require_local(&actor)?;
        // The row comes first: if it cannot be written the switch stays closed.
        if lock(&self.sh.state).paused {
            self.sh
                .audit_durable(self.sh.row(AuditKind::EngineResumed, actor))
                .await?;
        }
        lock(&self.sh.state).paused = false;
        self.requeue_held(super::state::Hold::Paused, None).await
    }

    /// Quarantines a connection (`connection.quarantine`): its deliveries are answered
    /// [`DeliveryOutcome::Quarantined`] and its runs print nothing.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`] when the audit row could not be written; the connection is
    /// quarantined regardless.
    pub async fn quarantine(
        &self,
        connection: &crate::ids::Alias,
        actor: Actor,
    ) -> Result<(), FlowError> {
        self.sh
            .quarantine_now(connection.as_str(), actor, "manual")
            .await?;
        Ok(())
    }

    /// Releases a connection from quarantine and hands its held runs back to the queue.
    /// The connection's token bucket starts full again.
    ///
    /// # Errors
    ///
    /// [`FlowError::Forbidden`] for `Actor::System`; [`FlowError::Store`] when the audit
    /// row or a held run could not be written.
    pub async fn release_quarantine(
        &self,
        connection: &crate::ids::Alias,
        actor: Actor,
    ) -> Result<(), FlowError> {
        super::caps::require_local(&actor)?;
        // The row comes first: if it cannot be written the connection stays quarantined.
        if lock(&self.sh.state)
            .quarantined
            .contains(connection.as_str())
        {
            let mut e = self.sh.row(AuditKind::ConnectionReleased, actor);
            e.connection = Some(connection.as_str().to_owned());
            self.sh.audit_durable(e).await?;
        }
        {
            let mut st = lock(&self.sh.state);
            st.empties.remove(connection.as_str());
            st.buckets.remove(connection.as_str());
            st.quarantined.remove(connection.as_str());
        }
        self.requeue_held(super::state::Hold::Quarantined, Some(connection.as_str()))
            .await
    }

    /// Moves the parked runs held for `hold` (and, for a quarantine, for `source`) back
    /// to the queue. A run is moved only after the store says it is `Running` again.
    async fn requeue_held(
        &self,
        hold: super::state::Hold,
        source: Option<&str>,
    ) -> Result<(), FlowError> {
        let slots: Vec<Arc<RunSlot>> = {
            let st = lock(&self.sh.state);
            st.parked
                .iter()
                .filter_map(|id| st.live.get(id).cloned())
                .filter(|s| {
                    *lock(&s.hold) == Some(hold)
                        && source.is_none_or(|c| s.source.as_deref() == Some(c))
                })
                .collect()
        };
        for s in slots {
            self.sh
                .runs
                .set_run_state(&s.id, RunState::Running, self.sh.now())
                .await?;
            *lock(&s.hold) = None;
            *lock(&s.logged) = (false, false);
            let mut st = lock(&self.sh.state);
            if st.parked.remove(&s.id) {
                st.queue.push_back(s);
            }
        }
        self.sh.notify();
        Ok(())
    }

    /// Confirms a run that waits for a person (`flow.confirm_run`). The confirmation covers
    /// only the step that hit the cap and the label count that step planned: every later
    /// step is checked against all the caps and the bucket again, and the global daily cap,
    /// the pause and the quarantine always apply. A confirmed step is still counted in the
    /// ledger and its batch starts pending. It writes the audit row `run_confirmed`.
    ///
    /// # Errors
    ///
    /// [`FlowError::Forbidden`] for `Actor::System`; [`FlowError::UnknownRun`] when the
    /// engine does not hold the run; [`FlowError::NotAwaitingConfirmation`];
    /// [`FlowError::Paused`] while the pause is on or the run waits because of it;
    /// [`FlowError::Quarantined`] while the run's connection is quarantined (release it
    /// first; that is audited on its own); [`FlowError::Store`].
    pub async fn confirm_run(&self, run: &RunId, actor: Actor) -> Result<(), FlowError> {
        super::caps::require_local(&actor)?;
        let (slot, what) = {
            let mut st = lock(&self.sh.state);
            let slot = st.live.get(run).cloned().ok_or(FlowError::UnknownRun)?;
            if !st.parked.contains(run) {
                return Err(FlowError::NotAwaitingConfirmation);
            }
            let hold = *lock(&slot.hold);
            if st.paused || hold == Some(super::state::Hold::Paused) {
                return Err(FlowError::Paused);
            }
            let quarantined = slot.source_is_connection
                && slot
                    .source
                    .as_ref()
                    .is_some_and(|s| st.quarantined.contains(s));
            if quarantined || hold == Some(super::state::Hold::Quarantined) {
                return Err(FlowError::Quarantined);
            }
            let Some(what) = *lock(&slot.awaiting) else {
                return Err(FlowError::NotAwaitingConfirmation);
            };
            st.parked.remove(run);
            (slot, what)
        };
        let put_back = |sh: &Shared, s: &Arc<RunSlot>| {
            lock(&sh.state).parked.insert(s.id.clone());
        };
        if let Err(e) = self
            .sh
            .runs
            .set_run_state(&slot.id, RunState::Running, self.sh.now())
            .await
        {
            put_back(&self.sh, &slot);
            return Err(e.into());
        }
        *lock(&slot.confirmed) = Some(what);
        *lock(&slot.awaiting) = None;
        *lock(&slot.hold) = None;
        *lock(&slot.logged) = (false, false);
        let mut e = self.sh.row(AuditKind::RunConfirmed, actor);
        e.flow = Some(slot.flow.clone());
        e.run = Some(slot.id.clone());
        e.revision = Some(slot.def.revision);
        // The confirmation is a safety record: without its row the run does not go on.
        if let Err(err) = self.sh.audit_durable(e).await {
            *lock(&slot.confirmed) = None;
            *lock(&slot.awaiting) = Some(what);
            *lock(&slot.hold) = Some(super::state::Hold::Cap);
            let _ = self
                .sh
                .runs
                .set_run_state(&slot.id, RunState::AwaitingConfirmation, self.sh.now())
                .await;
            put_back(&self.sh, &slot);
            return Err(err.into());
        }
        lock(&self.sh.state).queue.push_back(slot);
        self.sh.notify();
        Ok(())
    }

    /// Why a parked run waits and, for a cap hold, which step and how many labels a
    /// confirmation would cover (read only: nothing is changed or audited). `None` unless
    /// the engine holds the run and it is parked. The count is the planned label count of the
    /// step that hit the cap, not a total for the run: a later step is checked again and may
    /// park the run again. It lives in engine memory only, so a restart never shows a stale
    /// one.
    #[must_use]
    pub fn awaiting(&self, run: &RunId) -> Option<AwaitingInfo> {
        let slot = {
            let st = lock(&self.sh.state);
            // Answered from the live run and its hold, not from `parked`: a run is put in
            // `parked` only after its stored state changed, and a reader must not see the
            // state without the hold in that gap. A hold is cleared on confirm, release and
            // resume, and the run leaves `live` when it ends.
            st.live.get(run).cloned()?
        };
        // The engine lock is dropped: the slot's own locks are taken one at a time.
        // A cancelled run is queued to end: it no longer waits for anything.
        if slot.cancel.token().is_cancelled() {
            return None;
        }
        let hold = (*lock(&slot.hold))?;
        let what = *lock(&slot.awaiting);
        let (hold, step, labels) = match (hold, what) {
            (super::state::Hold::Cap, Some((i, n))) => {
                let step = slot.def.steps.get(i);
                // Only a `print_label` step is parked with its planned physical label count.
                // A `run_batch` step over the row room is parked before it is mapped, with a
                // row count (each row may be several labels), so its count is unknown.
                let planned =
                    step.is_some_and(|s| s.action.kind == crate::model::ActionKind::PrintLabel);
                (
                    AwaitHold::Cap,
                    step.map(|s| s.id.clone()),
                    planned.then_some(n),
                )
            }
            (super::state::Hold::Cap, None) => return None,
            (super::state::Hold::Paused, _) => (AwaitHold::Paused, None, None),
            (super::state::Hold::Quarantined, _) => (AwaitHold::Quarantined, None, None),
        };
        Some(AwaitingInfo { hold, step, labels })
    }

    /// Runs waiting for a worker.
    #[must_use]
    pub fn queued(&self) -> usize {
        lock(&self.sh.state).queue.len()
    }

    /// Runs the engine holds in memory (queued, running or parked).
    #[must_use]
    pub fn live(&self) -> usize {
        lock(&self.sh.state).live.len()
    }
}

/// Why a parked run waits (see [`FlowEngine::awaiting`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwaitHold {
    /// A cap, the per-event ceiling or the bucket burst: `confirm_run` moves it, but it also
    /// needs the global pause off and the source connection released (a cap hit quarantines
    /// its source connection, and the pause can be on at the same time).
    Cap,
    /// The global pause is on: `resume_all` moves it.
    Paused,
    /// The source connection is quarantined: releasing it moves the run.
    Quarantined,
}

/// What a parked run waits for, as read by [`FlowEngine::awaiting`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwaitingInfo {
    /// Why the run waits.
    pub hold: AwaitHold,
    /// The print step that hit the cap; `None` for a pause or a quarantine hold, which parks
    /// before any count is planned.
    pub step: Option<crate::ids::StepId>,
    /// The planned physical label count of that step: a cap hold of a `print_label` step
    /// only. `None` for a pause or quarantine hold and for a `run_batch` step, which is
    /// parked before it is planned (its rows may be several labels each). Never a total for
    /// the run.
    pub labels: Option<u32>,
}

/// A stored run this engine may take over when its delivery is offered again: it never
/// executed a step, and either it is still `Queued` or it is `Running` with no stored
/// context (the payload is gone from the store but the delivery carries it again). A
/// `Running` run with a context, or one with steps, belongs to recovery, not to intake.
async fn adoptable_run(sh: &Shared, id: &RunId) -> Result<Option<RunInfo>, FlowError> {
    let Some(info) = sh.runs.get_run(id).await? else {
        return Ok(None);
    };
    if !info.steps.is_empty() {
        return Ok(None);
    }
    let ok = match info.state {
        RunState::Queued => true,
        RunState::Running => sh.runs.load_context(id).await?.is_none(),
        _ => false,
    };
    Ok(ok.then_some(info))
}

fn created_audit(sh: &Shared, slot: &RunSlot) -> AuditEvent {
    let mut e = AuditEvent::new(sh.now(), AuditKind::RunCreated, slot.actor.clone());
    e.flow = Some(slot.flow.clone());
    e.run = Some(slot.id.clone());
    e.revision = Some(slot.def.revision);
    e
}

impl TriggerSink for FlowEngine {
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>> {
        Box::pin(self.submit(event))
    }
}

#[allow(dead_code)]
fn _unused(_: Map<String, Value>) {}
