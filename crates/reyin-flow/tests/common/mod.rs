//! Shared harness for the engine tests: a deterministic single-thread driver, a rig of
//! fakes, and fault-injecting wrappers for the run store and the print port.
//!
//! Nothing here waits on real time or threads. `Sim` polls futures itself; when every
//! future is waiting it moves the manual clock to the next sleeper, and if nothing sleeps
//! it fails the test as stuck instead of hanging.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use reyin_flow::engine::{ActionRegistry, EngineConfig, EngineDeps, FlowEngine};
use reyin_flow::testing::{
    FakeAction, FakePrintPort, FakeSecrets, ManualClock, MemoryFlowStore, MemoryRunStore, SeededRng,
};
use reyin_flow::*;
use serde_json::{Value, json};

/// A future that is pending once, then ready: a cooperative yield.
pub struct Yield(bool);

pub fn yield_now() -> Yield {
    Yield(false)
}

impl Future for Yield {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            Poll::Pending
        }
    }
}

/// Waits (cooperatively) until `cond` holds.
pub async fn until(cond: impl Fn() -> bool) {
    while !cond() {
        yield_now().await;
    }
}

const MAX_POLLS: usize = 200_000;
/// Polls in a row before time is allowed to move: a woken task gets to run first.
const SETTLE: usize = 8;

#[derive(Clone)]
pub struct Sim {
    pub clock: ManualClock,
}

impl Sim {
    pub fn new(clock: &ManualClock) -> Self {
        Self {
            clock: clock.clone(),
        }
    }

    /// Polls `f` to the end, moving the clock to the next sleeper whenever it waits.
    pub fn run<F: Future>(&self, f: F) -> F::Output {
        let mut f = pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..MAX_POLLS {
            for _ in 0..SETTLE {
                if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                    return v;
                }
            }
            self.clock.advance_to_next();
        }
        panic!("stuck: the future never finished");
    }

    /// Polls `main` and `script` together until `main` is done; `script` may keep waiting.
    pub fn run_with<F: Future, G: Future>(&self, main: F, script: G) -> F::Output {
        let (mut main, mut script) = (pin!(main), pin!(script));
        let mut script_done = false;
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..MAX_POLLS {
            for _ in 0..SETTLE {
                if !script_done && script.as_mut().poll(&mut cx).is_ready() {
                    script_done = true;
                }
                if let Poll::Ready(v) = main.as_mut().poll(&mut cx) {
                    return v;
                }
            }
            // Time moves only when the script has nothing more to do.
            if script_done {
                self.clock.advance_to_next();
            }
        }
        panic!("stuck: main never finished");
    }

    /// Polls two futures one poll at a time, alternating, until both are done: a real
    /// interleaving of two callers.
    pub fn run_both<A: Future, B: Future>(&self, a: A, b: B) -> (A::Output, B::Output) {
        let (mut a, mut b) = (pin!(a), pin!(b));
        let (mut ra, mut rb) = (None, None);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..MAX_POLLS {
            if ra.is_none()
                && let Poll::Ready(v) = a.as_mut().poll(&mut cx)
            {
                ra = Some(v);
            }
            if rb.is_none()
                && let Poll::Ready(v) = b.as_mut().poll(&mut cx)
            {
                rb = Some(v);
            }
            match (ra.take(), rb.take()) {
                (Some(x), Some(y)) => return (x, y),
                (x, y) => (ra, rb) = (x, y),
            }
            self.clock.advance_to_next();
        }
        panic!("stuck: the two futures never finished");
    }

    /// Polls `f` until it ends or `crashed()` turns true (then drops it, as a crash would).
    /// `None` means it was dropped.
    pub fn run_until_crash<F: Future>(
        &self,
        f: F,
        crashed: impl Fn() -> bool,
    ) -> Option<F::Output> {
        let mut f = pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..MAX_POLLS {
            for _ in 0..SETTLE {
                if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                    return Some(v);
                }
                if crashed() {
                    return None;
                }
            }
            self.clock.advance_to_next();
        }
        panic!("stuck: the future never finished");
    }
}

// ---------------------------------------------------------------------------------------
// Fault injection.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultMode {
    /// Fail with a transient error before the call has any effect.
    ErrBefore,
    /// Do the call, then fail with a transient error (the effect happened).
    ErrAfter,
    /// Never answer, before any effect (a crash before the call).
    HangBefore,
    /// Do the call, then never answer (a crash right after the effect).
    HangAfter,
}

pub const MODES: [FaultMode; 4] = [
    FaultMode::ErrBefore,
    FaultMode::ErrAfter,
    FaultMode::HangBefore,
    FaultMode::HangAfter,
];

#[derive(Default)]
pub struct Gate {
    calls: AtomicUsize,
    plan: Mutex<Option<(usize, FaultMode)>>,
    pub hung: AtomicBool,
}

impl Gate {
    pub fn arm(&self, at: usize, mode: FaultMode) {
        self.calls.store(0, Ordering::SeqCst);
        self.hung.store(false, Ordering::SeqCst);
        *self.plan.lock().unwrap() = Some((at, mode));
    }

    pub fn disarm(&self) {
        *self.plan.lock().unwrap() = None;
        self.hung.store(false, Ordering::SeqCst);
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn reset_count(&self) {
        self.calls.store(0, Ordering::SeqCst);
    }

    pub fn is_hung(&self) -> bool {
        self.hung.load(Ordering::SeqCst)
    }

    /// Runs `call` under the armed fault (if this is the chosen call). `err` is the
    /// transient error to return.
    pub async fn pass<T, E>(
        &self,
        err: E,
        call: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let mode = {
            let p = self.plan.lock().unwrap();
            p.filter(|(at, _)| *at == n).map(|(_, m)| m)
        };
        match mode {
            None => call.await,
            Some(FaultMode::ErrBefore) => Err(err),
            Some(FaultMode::ErrAfter) => {
                let _ = call.await;
                Err(err)
            }
            Some(FaultMode::HangBefore) => {
                self.hung.store(true, Ordering::SeqCst);
                std::future::pending().await
            }
            Some(FaultMode::HangAfter) => {
                let _ = call.await;
                self.hung.store(true, Ordering::SeqCst);
                std::future::pending().await
            }
        }
    }
}

/// A run store that forwards to a [`MemoryRunStore`] through a [`Gate`].
pub struct FaultStore {
    pub inner: Arc<MemoryRunStore>,
    pub gate: Gate,
    /// A stale reader: `begin_run_claiming` answers `Existing(run)` and `get_run` shows the
    /// run as it was (`Queued`, no steps) although it has since finished.
    pub stale: Mutex<Option<RunInfo>>,
    /// Set when a run was marked `Running` while no resume context was stored for it.
    pub ordering_violation: AtomicBool,
    /// Yield once after a claim that created a run, so a second caller can read the run
    /// before the first has enqueued it.
    pub yield_after_claim: AtomicBool,
    /// Yield once after `AwaitingConfirmation` is requested and before it is stored, so a
    /// resume can land between the hold and the parking.
    pub yield_on_awaiting: AtomicBool,
    /// Yield once after each ledger sum, so two runs can interleave between their check
    /// and their reservation.
    pub yield_in_sum: AtomicBool,
    /// Let this many audit appends through, then fail the next `audit_fail` of them.
    pub audit_skip: AtomicUsize,
    pub audit_fail: AtomicUsize,
    /// Make `save_context` refuse for good (a damaged store): the engine lets go of the run.
    pub context_corrupt: AtomicBool,
}

macro_rules! fwd {
    ($name:ident ( $($arg:ident : $ty:ty),* $(,)? ) -> $ret:ty) => {
        fn $name<'a>(&'a self $(, $arg: $ty)*) -> BoxFuture<'a, Result<$ret, StoreError>> {
            Box::pin(async move {
                self.gate.pass(StoreError::Unavailable, self.inner.$name($($arg),*)).await
            })
        }
    };
}

impl RunStore for FaultStore {
    fn begin_run_claiming<'a>(
        &'a self,
        flow_id: &'a FlowId,
        dedupe_key: Option<&'a str>,
        business_key: Option<&'a str>,
        version: Option<EventVersion>,
        new_run: NewRun,
    ) -> BoxFuture<'a, Result<ClaimOutcome, StoreError>> {
        Box::pin(async move {
            if let Some(info) = self.stale.lock().unwrap().as_ref() {
                return Ok(ClaimOutcome::Existing(info.id.clone()));
            }
            let out = self
                .gate
                .pass(
                    StoreError::Unavailable,
                    self.inner.begin_run_claiming(
                        flow_id,
                        dedupe_key,
                        business_key,
                        version,
                        new_run,
                    ),
                )
                .await;
            if self.yield_after_claim.load(Ordering::SeqCst)
                && matches!(out, Ok(ClaimOutcome::Created(_)))
            {
                yield_now().await;
            }
            out
        })
    }
    fn set_run_state<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            // Store-write ordering: the resume context is stored before `Running`.
            if state == RunState::Running
                && self.inner.load_context(run).await.ok().flatten().is_none()
            {
                self.ordering_violation.store(true, Ordering::SeqCst);
            }
            if state == RunState::AwaitingConfirmation
                && self.yield_on_awaiting.load(Ordering::SeqCst)
            {
                yield_now().await;
            }
            self.gate
                .pass(
                    StoreError::Unavailable,
                    self.inner.set_run_state(run, state, at),
                )
                .await
        })
    }
    fwd!(update_step(run: &'a RunId, step: StepInfo) -> ());
    fwd!(
        finish_run(
            run: &'a RunId,
            state: RunState,
            failure: Option<RunFailure>,
            prints: u32,
            batches: Vec<BatchRef>,
            at: Timestamp,
        ) -> ()
    );
    fn get_run<'a>(&'a self, run: &'a RunId) -> BoxFuture<'a, Result<Option<RunInfo>, StoreError>> {
        Box::pin(async move {
            if let Some(info) = self.stale.lock().unwrap().as_ref()
                && info.id == *run
            {
                return Ok(Some(info.clone()));
            }
            self.gate
                .pass(StoreError::Unavailable, self.inner.get_run(run))
                .await
        })
    }
    fwd!(list_runs(filter: &'a RunFilter) -> Vec<RunInfo>);
    fn save_context<'a>(
        &'a self,
        run: &'a RunId,
        ctx: RunContext,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            if self.context_corrupt.load(Ordering::SeqCst) {
                return Err(StoreError::Corrupt);
            }
            self.gate
                .pass(StoreError::Unavailable, self.inner.save_context(run, ctx))
                .await
        })
    }
    fwd!(load_context(run: &'a RunId) -> Option<RunContext>);
    fwd!(ledger_add(flow: &'a FlowId, at: Timestamp, delta: i64) -> ());
    fn ledger_sum<'a>(
        &'a self,
        flow: Option<&'a FlowId>,
        window: LedgerWindow,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let out = self
                .gate
                .pass(StoreError::Unavailable, self.inner.ledger_sum(flow, window))
                .await;
            if self.yield_in_sum.load(Ordering::SeqCst) {
                yield_now().await;
            }
            out
        })
    }
    fn append_audit<'a>(&'a self, event: AuditEvent) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let skip = self.audit_skip.load(Ordering::SeqCst);
            if skip > 0 {
                self.audit_skip.store(skip - 1, Ordering::SeqCst);
            } else {
                let fail = self.audit_fail.load(Ordering::SeqCst);
                if fail > 0 {
                    self.audit_fail.store(fail - 1, Ordering::SeqCst);
                    return Err(StoreError::Unavailable);
                }
            }
            self.gate
                .pass(StoreError::Unavailable, self.inner.append_audit(event))
                .await
        })
    }
    fwd!(list_audit(filter: &'a AuditFilter) -> Vec<AuditEvent>);
    fwd!(prune(cutoffs: PruneCutoffs) -> PruneReport);

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Result<Vec<RunId>, StoreError>> {
        Box::pin(async move {
            self.gate
                .pass(StoreError::Unavailable, self.inner.unfinished())
                .await
        })
    }
}

/// A print port that forwards to a [`FakePrintPort`] through a [`Gate`].
pub struct FaultPrint {
    pub inner: Arc<FakePrintPort>,
    pub gate: Gate,
}

impl PrintPort for FaultPrint {
    fn plan<'a>(&'a self, req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>> {
        Box::pin(async move {
            self.gate
                .pass(PrintError::Unavailable, self.inner.plan(req))
                .await
        })
    }

    fn start<'a>(
        &'a self,
        req: PrintRequest,
        key: &'a BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>> {
        Box::pin(async move {
            self.gate
                .pass(PrintError::Unavailable, self.inner.start(req, key))
                .await
        })
    }

    fn status<'a>(&'a self, r: &'a PrintReceipt) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async move {
            self.gate
                .pass(PrintError::Unavailable, self.inner.status(r))
                .await
        })
    }
}

/// An executor that forwards to a [`FakeAction`] through a [`Gate`], so a fault can hit the
/// call itself (before or after its effect).
pub struct GatedAction {
    pub inner: Arc<FakeAction>,
    pub gate: Gate,
}

impl ActionExecutor for GatedAction {
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn validate(&self, p: &Value) -> Vec<ParamIssue> {
        self.inner.validate(p)
    }
    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async move {
            let err = ActionError::transient(ActionErrorCode::Upstream, "injected failure");
            self.gate.pass(err, self.inner.execute(cx, params)).await
        })
    }
    fn dry_run<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        self.inner.dry_run(cx, params)
    }
    fn defaults(&self) -> ActionDefaults {
        self.inner.defaults()
    }
}

// ---------------------------------------------------------------------------------------
// The rig.

pub struct Rig {
    pub clock: ManualClock,
    pub sim: Sim,
    pub mem: Arc<MemoryRunStore>,
    pub store: Arc<FaultStore>,
    pub flows: Arc<MemoryFlowStore>,
    pub fake_print: Arc<FakePrintPort>,
    pub print: Arc<FaultPrint>,
    pub secrets: Arc<FakeSecrets>,
    pub http: Arc<FakeAction>,
    pub gated_http: Arc<GatedAction>,
    pub engine: FlowEngine,
    config: EngineConfig,
    host: Option<Arc<dyn HostAliases + Send + Sync>>,
    with_print: bool,
    seed: std::cell::Cell<u64>,
}

pub fn rig() -> Rig {
    rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request"),
        true,
    )
}

pub fn rig_with(config: EngineConfig, http: FakeAction, with_print: bool) -> Rig {
    let clock = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let mem = Arc::new(MemoryRunStore::new());
    let store = Arc::new(FaultStore {
        inner: Arc::clone(&mem),
        gate: Gate::default(),
        stale: Mutex::new(None),
        ordering_violation: AtomicBool::new(false),
        yield_after_claim: AtomicBool::new(false),
        yield_on_awaiting: AtomicBool::new(false),
        yield_in_sum: AtomicBool::new(false),
        audit_skip: AtomicUsize::new(0),
        audit_fail: AtomicUsize::new(0),
        context_corrupt: AtomicBool::new(false),
    });
    let flows = Arc::new(MemoryFlowStore::new(Arc::new(clock.clone())));
    let fake_print = Arc::new(FakePrintPort::new());
    let print = Arc::new(FaultPrint {
        inner: Arc::clone(&fake_print),
        gate: Gate::default(),
    });
    let secrets = Arc::new(FakeSecrets::new());
    let http = Arc::new(http);
    let mut r = Rig {
        sim: Sim::new(&clock),
        clock,
        mem,
        store,
        flows,
        fake_print,
        print,
        secrets,
        gated_http: Arc::new(GatedAction {
            inner: Arc::clone(&http),
            gate: Gate::default(),
        }),
        http,
        engine: placeholder_engine(),
        config,
        host: None,
        with_print,
        seed: std::cell::Cell::new(7),
    };
    r.engine = r.build_engine();
    r
}

fn placeholder_engine() -> FlowEngine {
    let clock = ManualClock::new(Timestamp::from_millis(0));
    FlowEngine::new(EngineDeps::new(
        Arc::new(clock.clone()),
        Arc::new(SeededRng::new(0)),
        Arc::new(FakeSecrets::new()),
        ActionRegistry::new(),
        Arc::new(MemoryFlowStore::new(Arc::new(clock))),
        Arc::new(MemoryRunStore::new()),
    ))
}

impl Rig {
    fn build_engine(&self) -> FlowEngine {
        let port: Arc<dyn PrintPort> = Arc::clone(&self.print) as Arc<dyn PrintPort>;
        let mut reg = if self.with_print {
            ActionRegistry::with_builtins(&port)
        } else {
            ActionRegistry::new()
        };
        assert!(reg.register(Arc::clone(&self.gated_http) as Arc<dyn ActionExecutor>));
        let mut deps = EngineDeps::new(
            Arc::new(self.clock.clone()),
            Arc::new(SeededRng::new(self.seed.get())),
            Arc::clone(&self.secrets) as Arc<dyn SecretStore>,
            reg,
            Arc::clone(&self.flows) as Arc<dyn FlowStore>,
            Arc::clone(&self.store) as Arc<dyn RunStore>,
        );
        deps.config = self.config.clone();
        if let Some(h) = &self.host {
            deps = deps.with_host(Arc::clone(h));
        }
        FlowEngine::new(deps)
    }

    /// Process death and restart: the old engine (and with it every in-memory run slot) is
    /// dropped, and a new engine is built over the same stores, print port and executors.
    pub fn restart(&mut self) {
        self.seed.set(self.seed.get() + 1);
        let fresh = self.build_engine();
        drop(std::mem::replace(&mut self.engine, fresh));
    }

    /// Rebuilds the engine with a host it asks at run time.
    pub fn set_host(&mut self, host: Arc<dyn HostAliases + Send + Sync>) {
        self.host = Some(host);
        let fresh = self.build_engine();
        drop(std::mem::replace(&mut self.engine, fresh));
    }

    /// Labels in the ledger, all flows, whatever the time.
    pub fn ledger(&self) -> u64 {
        self.sim
            .run(self.mem.ledger_sum(
                None,
                LedgerWindow {
                    since: Timestamp::from_millis(0),
                    until: Timestamp::from_millis(i64::MAX),
                },
            ))
            .unwrap()
    }

    pub fn put(&self, def: &Value) -> FlowId {
        let parsed = parse_flow(&serde_json::to_vec(def).unwrap())
            .unwrap_or_else(|e| panic!("flow rejected: {e:?}"));
        self.put_def(parsed)
    }

    pub fn put_def(&self, def: FlowDef) -> FlowId {
        let id = def.id.clone();
        self.sim
            .run(self.flows.put_revision(def, &Actor::System))
            .expect("put");
        // Imported and saved flows start disabled; enabling is a separate step.
        self.sim
            .run(self.flows.set_enabled(&id, true, &Actor::System))
            .expect("enable");
        id
    }

    pub fn submit(&self, ev: TriggerEvent) -> Vec<Delivery> {
        self.sim.run(self.engine.submit(ev)).expect("submit")
    }

    pub fn work(&self) {
        self.sim.run(self.engine.run_until_idle());
    }

    pub fn run_info(&self, id: &RunId) -> RunInfo {
        self.sim
            .run(self.mem.get_run(id))
            .unwrap()
            .expect("run stored")
    }

    pub fn runs(&self) -> Vec<RunInfo> {
        self.sim.run(self.mem.list_runs(&RunFilter::new())).unwrap()
    }

    /// Submits one event and runs it to the end; returns its run.
    pub fn deliver_and_run(&self, ev: TriggerEvent) -> RunInfo {
        let d = self.submit(ev);
        self.work();
        let id = d[0].run.clone().expect("a run");
        self.run_info(&id)
    }

    pub fn audit(&self) -> Vec<AuditEvent> {
        self.mem.audit().list(&AuditFilter::new())
    }
}

// ---------------------------------------------------------------------------------------
// Flows and events.

pub fn print_step(id: &str) -> Value {
    json!({"id": id, "kind": "print_label", "params": {
        "template": "lab", "printer": "lp", "data": {"sku": "{{ trigger.payload.sku }}"}, "copies": 1}})
}

pub fn http_step(id: &str) -> Value {
    json!({"id": id, "kind": "http_request", "params": {
        "connection": "shop", "method": "POST", "path": "/orders/1/note"}})
}

pub fn webhook_flow(steps: Value) -> Value {
    json!({"format": "reyin-flow", "format_version": 1, "id": "order-labels", "name": "Order labels",
        "revision": 1,
        "requires": {"connections": [{"alias": "shop", "kind": "shopify"}],
                     "printers": [{"alias": "lp"}], "templates": [{"alias": "lab"}]},
        "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/create",
                    "business_key": "trigger.payload.id", "version_key": "trigger.payload.v"},
        "steps": steps})
}

pub fn manual_flow(steps: Value) -> Value {
    let mut f = webhook_flow(steps);
    f["trigger"] = json!({"kind": "manual"});
    f
}

pub fn event(order: u64, version: u64, dedupe: &str) -> TriggerEvent {
    TriggerEvent::new(
        EventSource::Connection(Alias::parse("shop").unwrap()),
        TriggerKind::Webhook,
        json!({"id": order, "v": version, "sku": "SKU-1"}),
        Timestamp::from_millis(1_700_000_000_000),
    )
    .with_topic("orders/create")
    .with_dedupe_key(dedupe)
}

pub fn fid() -> FlowId {
    FlowId::parse("order-labels").unwrap()
}

pub fn states(info: &RunInfo) -> Vec<StepState> {
    info.steps.iter().map(|s| s.state).collect()
}
