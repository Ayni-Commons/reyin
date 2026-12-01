//! `FlowEngine::drain` (FL-40): intake stops, runs finish or are cancelled at the
//! deadline, and the report names them. Time is the manual clock only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use common::*;
use reyin_flow::engine::EngineConfig;
use reyin_flow::testing::{FakeAction, FakeOutcome};
use reyin_flow::*;
use serde_json::json;

const DEADLINE: Duration = Duration::from_secs(10);

/// Polls `drain` and a worker together, letting both settle before the manual clock moves
/// to its next sleeper, until both are done.
fn drain_with_worker<A: Future, B: Future>(r: &Rig, a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut ra, mut rb) = (None, None);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..100_000 {
        for _ in 0..16 {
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
        }
        match (ra.take(), rb.take()) {
            (Some(x), Some(y)) => return (x, y),
            (x, y) => (ra, rb) = (x, y),
        }
        r.clock.advance_to_next();
    }
    panic!("stuck");
}

fn one_at_a_time() -> Rig {
    let mut cfg = EngineConfig::default();
    cfg.max_runs_in_flight = 1;
    rig_with(cfg, FakeAction::new("http_request"), true)
}

#[test]
fn drain_behaviour() {
    let r = one_at_a_time();
    // The first run hangs past the deadline; the second waits in the queue behind it.
    r.http.push(FakeOutcome::Hang);
    r.put(&webhook_flow(json!([http_step("call")])));
    let a = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    let b = r.submit(event(2, 1, "id:2"))[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    let (report, ()) = drain_with_worker(&r, r.engine.drain(DEADLINE), r.engine.run_worker());
    assert!(report.deadline_reached);
    let mut both = vec![a.clone(), b.clone()];
    both.sort();
    assert_eq!(report.cancelled, both);
    assert!(report.finished.is_empty() && report.needs_decision.is_empty());
    assert!(report.waiting.is_empty() && report.unsettled.is_empty());
    // The hanging executor honours its token at once: the drain took the deadline.
    assert_eq!(r.clock.monotonic_for_test() - t0, DEADLINE);
    // Journaled: both runs are stored ended `Cancelled`, by the system, with no decision.
    for id in [&a, &b] {
        let info = r.run_info(id);
        assert_eq!(info.state, RunState::Cancelled);
        assert_eq!(info.failure.unwrap().code, FailureCode::Cancelled);
    }
    assert_eq!(r.http.calls().len(), 1, "the queued run never started");
    let cancels = r
        .audit()
        .into_iter()
        .filter(|e| e.kind == AuditKind::RunCancelled)
        .count();
    assert_eq!(cancels, 2);
    assert!(!r.audit().iter().any(|e| e.kind == AuditKind::NeedsDecision));
    // Intake stays shut.
    assert!(matches!(
        r.sim.run(r.engine.submit(event(3, 1, "id:3"))),
        Err(FlowError::Draining)
    ));
    // A restart finds nothing to resume or decide: the cancelled runs stay ended.
    let mut r = r;
    r.restart();
    let rep = r.sim.run(r.engine.recover()).unwrap();
    assert_eq!((rep.resumed, rep.interrupted, rep.deferred), (0, 0, 0));
    r.work();
    assert_eq!(r.http.calls().len(), 1);
}

#[test]
fn drain_lets_a_run_finish_before_the_deadline() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true),
        true,
    );
    // One retry 100 ms later, well inside the deadline.
    r.http.push(FakeOutcome::Err(ActionError::transient(
        ActionErrorCode::Upstream,
        "upstream failed",
    )));
    let mut f = webhook_flow(json!([http_step("call")]));
    f["steps"][0]["retry"] = json!({"max_attempts": 2, "initial_ms": 100, "factor_percent": 100,
        "max_ms": 100, "jitter": "none"});
    r.put(&f);
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    let (report, ()) = drain_with_worker(&r, r.engine.drain(DEADLINE), r.engine.run_worker());
    assert!(!report.deadline_reached);
    assert_eq!(report.finished, vec![id.clone()]);
    assert!(report.cancelled.is_empty());
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert!(r.clock.monotonic_for_test() - t0 < DEADLINE);
}

#[test]
fn drain_refuses_intake_while_draining() {
    let r = rig();
    r.http.push(FakeOutcome::Hang);
    r.put(&webhook_flow(json!([http_step("call")])));
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    let (report, refused) = drain_with_worker(&r, r.engine.drain(DEADLINE), async {
        let refused = r.engine.submit(event(2, 1, "id:2")).await;
        r.engine.run_worker().await;
        refused
    });
    assert!(matches!(refused, Err(FlowError::Draining)));
    assert_eq!(report.cancelled, vec![id]);
    assert_eq!(r.runs().len(), 1);
}

#[test]
fn drain_cut_off_non_idempotent_call_needs_a_decision() {
    let r = rig();
    // Ignores cancellation: abandoned after the 5 s grace with its outcome unknown.
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    let (report, ()) = drain_with_worker(&r, r.engine.drain(DEADLINE), r.engine.run_worker());
    assert_eq!(report.needs_decision, vec![id.clone()]);
    assert!(report.cancelled.is_empty() && report.unsettled.is_empty());
    assert_eq!(
        r.clock.monotonic_for_test() - t0,
        DEADLINE + Duration::from_secs(5)
    );
    let info = r.run_info(&id);
    assert!(info.state.is_terminal());
    assert_eq!(info.steps[0].state, StepState::Interrupted);
    assert!(r.audit().iter().any(|e| e.kind == AuditKind::NeedsDecision));
    assert_eq!(r.http.calls().len(), 1);
    // The call that may have had an effect is never made again by a restart.
    let mut r = r;
    r.restart();
    let rep = r.sim.run(r.engine.recover()).unwrap();
    assert_eq!(rep.resumed, 0);
    r.work();
    assert_eq!(r.http.calls().len(), 1);
}

#[test]
fn drain_of_an_idle_engine_returns_at_once() {
    let r = rig();
    let t0 = r.clock.monotonic_for_test();
    let report = r.sim.run(r.engine.drain(DEADLINE));
    assert_eq!(report, reyin_flow::engine::DrainReport::default());
    assert_eq!(r.clock.monotonic_for_test(), t0);
}

#[test]
fn drain_without_a_worker_leaves_a_cancelled_run_unsettled() {
    let r = rig();
    r.put(&webhook_flow(json!([http_step("call")])));
    let id = r.submit(event(1, 1, "id:1"))[0].run.clone().unwrap();
    let t0 = r.clock.monotonic_for_test();
    // No worker ever takes the run: it is cancelled at the deadline but nobody ends it.
    let report = r.sim.run(r.engine.drain(DEADLINE));
    assert!(report.deadline_reached);
    assert_eq!(report.unsettled, vec![id.clone()]);
    assert!(report.cancelled.is_empty() && report.finished.is_empty());
    assert_eq!(
        r.clock.monotonic_for_test() - t0,
        DEADLINE + reyin_flow::engine::DRAIN_MAX_EXTRA
    );
    // The store still holds it unfinished for the next start's `recover`.
    assert!(!r.run_info(&id).state.is_terminal());
    assert!(r.http.calls().is_empty());
}
