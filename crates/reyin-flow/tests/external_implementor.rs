//! An implementor outside the crate, written against the smallest set of methods,
//! keeps compiling when a trait gains a method with a default body. This file is that
//! implementor: it defines only the methods without a default body, for every extension
//! trait. If a later change adds a method without a default body, this file stops
//! compiling and the change is a breaking one. It also checks that every default body
//! fails closed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin_flow::testing::block_on;
use reyin_flow::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, Actor, AuditEvent,
    AuditFilter, BatchKey, BatchRef, BoxFuture, ClaimOutcome, Clock, Delivery, EventVersion,
    FlowDef, FlowError, FlowId, FlowStore, LedgerWindow, NewRun, ParamIssue, PrintError, PrintPlan,
    PrintPort, PrintReceipt, PrintRequest, PrintStatus, PruneCutoffs, Rng, RunContext, RunFailure,
    RunFilter, RunId, RunInfo, RunState, RunStore, SecretError, SecretRef, SecretStore,
    SecretValue, StepContext, StepInfo, StoreError, StoredFlow, Subscription, Timestamp,
    TriggerEvent, TriggerKind, TriggerSink, TriggerSource, TriggerSpec,
};
use serde_json::Value;

struct MyClock;
impl Clock for MyClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(0)
    }
    fn sleep(&self, _d: Duration) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
}

struct MyRng;
impl Rng for MyRng {
    fn next_u64(&self) -> u64 {
        4
    }
}

struct MySecrets;
impl SecretStore for MySecrets {
    fn get<'a>(&'a self, _r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async { Err(SecretError::NotFound) })
    }
}

struct MyPrint;
impl PrintPort for MyPrint {
    fn plan<'a>(&'a self, _req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>> {
        Box::pin(async { Err(PrintError::NotFound) })
    }
    fn start<'a>(
        &'a self,
        _req: PrintRequest,
        _key: &'a BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>> {
        Box::pin(async { Err(PrintError::NotFound) })
    }
    fn status<'a>(
        &'a self,
        _r: &'a PrintReceipt,
    ) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async { Err(PrintError::NotFound) })
    }
}

struct MyAction;
impl ActionExecutor for MyAction {
    fn kind(&self) -> &'static str {
        "my_action"
    }
    fn validate(&self, _params: &Value) -> Vec<ParamIssue> {
        Vec::new()
    }
    fn execute<'a>(
        &'a self,
        _cx: &'a StepContext,
        _params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(async { Ok(ActionOutput::new(Value::Null)) })
    }
}

struct MySink;
impl TriggerSink for MySink {
    fn deliver<'a>(
        &'a self,
        _event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct MySource;
impl TriggerSource for MySource {
    fn kind(&self) -> TriggerKind {
        TriggerKind::Poll
    }
    fn subscribe<'a>(
        &'a self,
        _spec: &'a TriggerSpec,
        _sink: Arc<dyn TriggerSink>,
    ) -> BoxFuture<'a, Result<Subscription, FlowError>> {
        Box::pin(async { Ok(Subscription::new(())) })
    }
}

struct MyFlows;
impl FlowStore for MyFlows {
    fn put_revision<'a>(
        &'a self,
        _def: FlowDef,
        _actor: &'a Actor,
    ) -> BoxFuture<'a, Result<StoredFlow, StoreError>> {
        Box::pin(async { Err(StoreError::Unsupported) })
    }
    fn get<'a>(
        &'a self,
        _id: &'a FlowId,
        _revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<StoredFlow>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<StoredFlow>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn set_enabled<'a>(
        &'a self,
        _id: &'a FlowId,
        _enabled: bool,
        _actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Err(StoreError::NotFound) })
    }
    fn delete<'a>(
        &'a self,
        _id: &'a FlowId,
        _actor: &'a Actor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Err(StoreError::NotFound) })
    }
}

struct MyRuns;
impl RunStore for MyRuns {
    fn begin_run_claiming<'a>(
        &'a self,
        _flow_id: &'a FlowId,
        _dedupe_key: Option<&'a str>,
        _business_key: Option<&'a str>,
        _version: Option<EventVersion>,
        new_run: NewRun,
    ) -> BoxFuture<'a, Result<ClaimOutcome, StoreError>> {
        Box::pin(async move { Ok(ClaimOutcome::Created(new_run.id)) })
    }
    fn update_step<'a>(
        &'a self,
        _run: &'a RunId,
        _step: StepInfo,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn finish_run<'a>(
        &'a self,
        _run: &'a RunId,
        _state: RunState,
        _failure: Option<RunFailure>,
        _prints: u32,
        _batches: Vec<BatchRef>,
        _at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_run<'a>(
        &'a self,
        _run: &'a RunId,
    ) -> BoxFuture<'a, Result<Option<RunInfo>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
    fn save_context<'a>(
        &'a self,
        _run: &'a RunId,
        _ctx: RunContext,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn load_context<'a>(
        &'a self,
        _run: &'a RunId,
    ) -> BoxFuture<'a, Result<Option<RunContext>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
    fn ledger_add<'a>(
        &'a self,
        _flow: &'a FlowId,
        _at: Timestamp,
        _delta: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn ledger_sum<'a>(
        &'a self,
        _flow: Option<&'a FlowId>,
        _window: LedgerWindow,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async { Ok(0) })
    }
    fn append_audit<'a>(&'a self, _event: AuditEvent) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }
    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Result<Vec<RunId>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

type All = (
    Arc<dyn Clock>,
    Arc<dyn Rng>,
    Arc<dyn SecretStore>,
    Arc<dyn PrintPort>,
    Arc<dyn ActionExecutor>,
    Arc<dyn TriggerSink>,
    Arc<dyn TriggerSource>,
    Arc<dyn FlowStore>,
    Arc<dyn RunStore>,
);

fn as_dyn() -> All {
    (
        Arc::new(MyClock),
        Arc::new(MyRng),
        Arc::new(MySecrets),
        Arc::new(MyPrint),
        Arc::new(MyAction),
        Arc::new(MySink),
        Arc::new(MySource),
        Arc::new(MyFlows),
        Arc::new(MyRuns),
    )
}

#[test]
fn external_implementor_compiles() {
    // Every minimal implementor is usable as a trait object.
    let (_, _, _, _, a, _, _, _, runs) = as_dyn();
    assert_eq!(a.kind(), "my_action");
    assert!(block_on(runs.unfinished()).unwrap().is_empty());
}

#[test]
fn default_bodies_fail_closed() {
    let (_, _, _, print, action, _, _, _, runs) = as_dyn();
    // A run store that does not implement a maintenance call says so instead of
    // pretending.
    let r = RunId::parse("run-1").unwrap();
    assert_eq!(
        block_on(runs.set_run_state(&r, RunState::Running, Timestamp::from_millis(0))).unwrap_err(),
        StoreError::Unsupported
    );
    assert_eq!(
        block_on(runs.list_runs(&RunFilter::new())).unwrap_err(),
        StoreError::Unsupported
    );
    assert_eq!(
        block_on(runs.list_audit(&AuditFilter::new())).unwrap_err(),
        StoreError::Unsupported
    );
    assert_eq!(
        block_on(runs.prune(PruneCutoffs::new())).unwrap_err(),
        StoreError::Unsupported
    );
    // `Unsupported` is not transient: it is never retried.
    assert!(!StoreError::Unsupported.is_transient());
    assert_eq!(
        block_on(print.release(&PrintReceipt::new("b", true, 1))).unwrap_err(),
        PrintError::Unsupported
    );
    // An executor with no dry run never executes in one, and never retries by default.
    let secrets: Arc<dyn SecretStore> = Arc::new(MySecrets);
    let (_src, tok) = reyin_flow::CancelSource::new();
    let cx = StepContext::new(
        r,
        FlowId::parse("f").unwrap(),
        reyin_flow::StepId::parse("s").unwrap(),
        1,
        reyin_flow::IdemKey::parse("rf1-aaaa").unwrap(),
        BatchKey::parse("flow:run-1:s").unwrap(),
        Timestamp::from_millis(0),
        tok,
        secrets,
        reyin_flow::RunMode::Dry,
    );
    let e = block_on(action.dry_run(&cx, Value::Null)).unwrap_err();
    assert_eq!((e.code, e.retryable), (ActionErrorCode::Policy, false));
    let d: ActionDefaults = action.defaults();
    assert_eq!((d.max_attempts, d.idempotent), (1, false));
}
