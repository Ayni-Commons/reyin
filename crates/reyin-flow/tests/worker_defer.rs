//! A deferred run that is due but blocked by the in-flight limit must not make an idle
//! worker spin, and must go on when capacity frees.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Waker};
use std::time::Duration;

use common::*;
use reyin_flow::engine::{ActionRegistry, EngineConfig, EngineDeps, FlowEngine};
use reyin_flow::testing::{
    FakeAction, FakeOutcome, FakePrintPort, FakeSecrets, ManualClock, MemoryFlowStore,
    MemoryRunStore, SeededRng,
};
use reyin_flow::*;
use serde_json::json;

/// A clock that counts sleeps and panics when a worker spins.
struct Counting {
    inner: ManualClock,
    sleeps: Arc<AtomicUsize>,
}

impl Clock for Counting {
    fn now(&self) -> Timestamp {
        self.inner.now()
    }
    fn sleep(&self, d: Duration) -> BoxFuture<'_, ()> {
        let n = self.sleeps.fetch_add(1, Ordering::SeqCst);
        assert!(n < 2000, "a worker is spinning on sleep({d:?})");
        self.inner.sleep(d)
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }
}

#[test]
fn due_deferred_run_blocked_by_capacity_does_not_spin() {
    let mc = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let sleeps = Arc::new(AtomicUsize::new(0));
    let clock: Arc<dyn Clock> = Arc::new(Counting {
        inner: mc.clone(),
        sleeps: Arc::clone(&sleeps),
    });
    let runs = Arc::new(MemoryRunStore::new());
    let flows = Arc::new(MemoryFlowStore::new(Arc::clone(&clock)));
    let port = Arc::new(FakePrintPort::new());
    let http = Arc::new(FakeAction::new("http_request"));
    http.push(FakeOutcome::Stall);
    let dyn_port: Arc<dyn PrintPort> = Arc::clone(&port) as Arc<dyn PrintPort>;
    let mut reg = ActionRegistry::with_builtins(&dyn_port);
    assert!(reg.register(Arc::clone(&http) as Arc<dyn ActionExecutor>));
    let mut deps = EngineDeps::new(
        Arc::clone(&clock),
        Arc::new(SeededRng::new(1)),
        Arc::new(FakeSecrets::new()),
        reg,
        Arc::clone(&flows) as Arc<dyn FlowStore>,
        Arc::clone(&runs) as Arc<dyn RunStore>,
    );
    let mut cfg = EngineConfig::default();
    cfg.max_runs_in_flight = 1;
    cfg.max_labels_per_event = 100;
    cfg.source_bucket_burst = 2;
    cfg.source_bucket_refill_per_hour = 60;
    deps.config = cfg;
    let engine = FlowEngine::new(deps);
    let sim = Sim::new(&mc);

    let put = |v: serde_json::Value| {
        let def = parse_flow(&serde_json::to_vec(&v).unwrap()).unwrap();
        let id = def.id.clone();
        sim.run(flows.put_revision(def, &Actor::System)).unwrap();
        sim.run(flows.set_enabled(&id, true, &Actor::System))
            .unwrap();
        id
    };
    // B: three labels from one source with a burst of two and a run clock of ten seconds:
    // its third label has to wait a minute, so it is deferred.
    let mut b = webhook_flow(json!([print_step("a"), print_step("b"), print_step("c")]));
    b["limits"] = json!({"run_timeout_secs": 10});
    put(b);
    // A: another flow whose single call stalls for two minutes and holds the one slot.
    let mut a = manual_flow(
        json!([{"id": "call", "kind": "http_request", "timeout_ms": 120_000,
        "params": {"connection": "shop", "method": "POST", "path": "/x"}}]),
    );
    a["id"] = json!("other-flow");
    let a_id = put(a);

    let d = sim.run(engine.submit(event(1, 1, "id:1"))).unwrap();
    sim.run(engine.run_until_idle());
    let b_run = d[0].run.clone().unwrap();
    assert_eq!(runinfo(&sim, &runs, &b_run).state, RunState::Queued);
    assert_eq!(port.batches(), 2);

    // A starts and holds the slot; B becomes due while A is in flight.
    let ha = sim
        .run(engine.run_manual(&a_id, json!({}), RunMode::Live, Actor::System))
        .unwrap();
    let mut w1 = pin!(engine.run_worker());
    let mut w2 = pin!(engine.run_worker());
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..50 {
        let _ = w1.as_mut().poll(&mut cx);
        if !http.calls().is_empty() {
            break;
        }
    }
    assert_eq!(http.calls().len(), 1, "A is in flight");
    mc.advance(Duration::from_secs(61));
    let before = sleeps.load(Ordering::SeqCst);
    // The idle worker finds B due but blocked: it must wait for capacity, not for time.
    for _ in 0..20 {
        assert!(w2.as_mut().poll(&mut cx).is_pending());
    }
    assert!(
        sleeps.load(Ordering::SeqCst) - before < 10,
        "bounded sleeps while blocked"
    );
    assert_eq!(runinfo(&sim, &runs, &b_run).state, RunState::Queued);
    // Capacity frees when A's call times out; the blocked run then proceeds.
    mc.advance(Duration::from_secs(60));
    for _ in 0..500 {
        let _ = w1.as_mut().poll(&mut cx);
        let _ = w2.as_mut().poll(&mut cx);
        if runinfo(&sim, &runs, &b_run).state == RunState::Succeeded {
            break;
        }
        mc.advance_to_next();
    }
    assert_eq!(runinfo(&sim, &runs, &b_run).state, RunState::Succeeded);
    assert_eq!(port.batches(), 3);
    drop(ha);
    engine.close();
}

fn runinfo(sim: &Sim, runs: &Arc<MemoryRunStore>, id: &RunId) -> RunInfo {
    sim.run(runs.get_run(id)).unwrap().unwrap()
}

/// A clock whose monotonic reading jumps right after one reading is taken, as a
/// preempted worker would see it between `take_next` and `next_due`.
struct Jumpy {
    inner: ManualClock,
    jump: Arc<std::sync::atomic::AtomicUsize>,
}

impl Clock for Jumpy {
    fn now(&self) -> Timestamp {
        self.inner.now()
    }
    fn sleep(&self, d: Duration) -> BoxFuture<'_, ()> {
        self.inner.sleep(d)
    }
    fn monotonic(&self) -> Duration {
        let v = self.inner.monotonic();
        let left = self.jump.load(Ordering::SeqCst);
        if left > 0 {
            self.jump.store(left - 1, Ordering::SeqCst);
            if left == 1 {
                self.inner.advance(Duration::from_secs(61));
            }
        }
        v
    }
}

/// The jump lands just after the third reading, the one `take_next` refuses the
/// run on; `next_due` reads next and sees the run due.
const JUMP_AT: usize = 3;

#[test]
fn run_that_comes_due_between_take_and_next_due_is_not_stranded() {
    let mc = ManualClock::new(Timestamp::from_millis(1_700_000_000_000));
    let jump = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clock: Arc<dyn Clock> = Arc::new(Jumpy {
        inner: mc.clone(),
        jump: Arc::clone(&jump),
    });
    let runs = Arc::new(MemoryRunStore::new());
    let flows = Arc::new(MemoryFlowStore::new(Arc::clone(&clock)));
    let port = Arc::new(FakePrintPort::new());
    let dyn_port: Arc<dyn PrintPort> = Arc::clone(&port) as Arc<dyn PrintPort>;
    let reg = ActionRegistry::with_builtins(&dyn_port);
    let mut deps = EngineDeps::new(
        Arc::clone(&clock),
        Arc::new(SeededRng::new(1)),
        Arc::new(FakeSecrets::new()),
        reg,
        Arc::clone(&flows) as Arc<dyn FlowStore>,
        Arc::clone(&runs) as Arc<dyn RunStore>,
    );
    let mut cfg = EngineConfig::default();
    cfg.max_labels_per_event = 100;
    cfg.source_bucket_burst = 2;
    cfg.source_bucket_refill_per_hour = 60;
    deps.config = cfg;
    let engine = FlowEngine::new(deps);
    let sim = Sim::new(&mc);

    let mut b = webhook_flow(json!([print_step("a"), print_step("b"), print_step("c")]));
    b["limits"] = json!({"run_timeout_secs": 10});
    let def = parse_flow(&serde_json::to_vec(&b).unwrap()).unwrap();
    let id = def.id.clone();
    sim.run(flows.put_revision(def, &Actor::System)).unwrap();
    sim.run(flows.set_enabled(&id, true, &Actor::System))
        .unwrap();

    let d = sim.run(engine.submit(event(1, 1, "id:1"))).unwrap();
    sim.run(engine.run_until_idle());
    let b_run = d[0].run.clone().unwrap();
    assert_eq!(runinfo(&sim, &runs, &b_run).state, RunState::Queued);

    // The next clock reading (the worker's `take_next`) is the last one before the run
    // comes due; the following one (`next_due`) sees it due. Nothing notifies the worker.
    jump.store(JUMP_AT, Ordering::SeqCst);
    let mut w = pin!(engine.run_worker());
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..500 {
        let _ = w.as_mut().poll(&mut cx);
        if runinfo(&sim, &runs, &b_run).state == RunState::Succeeded {
            break;
        }
    }
    assert_eq!(jump.load(Ordering::SeqCst), 0, "the clock jumped");
    assert_eq!(runinfo(&sim, &runs, &b_run).state, RunState::Succeeded);
    engine.close();
}
