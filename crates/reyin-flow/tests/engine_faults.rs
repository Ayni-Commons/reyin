//! Cancellation safety, process death and fault injection.
//!
//! Two kinds of sweep, named for what they prove:
//!
//! * `future_drop_*`: the worker future is dropped (or a host call fails) but the engine
//!   lives on, so the run's in-memory progress survives and the same engine continues it.
//! * `process_death_*`: the engine itself is dropped and a NEW engine is built over the
//!   same stores, so every in-memory run slot is gone. Nothing resumes a half-run run
//!   here (`recover` is a later package); the checks are the safety ones: no double print,
//!   no lost claim, no second run, no blind resend.
//!
//! Every call the engine makes to its host (the
//! run store and the print port) is failed or cut off in turn, in every way a host call can
//! go wrong, and the invariants are checked each time:
//!
//! * no label is printed twice (one batch per batch key, never more);
//! * no claim loses its run, and the run is never silently dropped;
//! * a step whose outcome is unknown is never repeated unless it is idempotent;
//! * a redelivery after the fault creates no second run.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use reyin_flow::engine::EngineConfig;
use reyin_flow::testing::{FakeAction, FakeOutcome};
use reyin_flow::*;
use serde_json::json;

fn flow() -> serde_json::Value {
    webhook_flow(json!([
        {"id": "s1", "kind": "set_variable", "params": {"name": "x", "value": "{{ trigger.payload.sku }}"}},
        print_step("p1"),
        retrying_http("call"),
        print_step("p2"),
    ]))
}

/// The non-idempotent call, with room to retry so a wrongful retry shows up.
fn retrying_http(id: &str) -> serde_json::Value {
    let mut s = http_step(id);
    s["retry"] = json!({"max_attempts": 3, "initial_ms": 100, "factor_percent": 200, "max_ms": 1000, "jitter": "none"});
    s
}

fn fresh() -> Rig {
    let r = rig();
    r.put(&flow());
    r
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Store,
    Print,
    Http,
}

fn check(r: &Rig, label: &str) {
    assert!(
        !r.store
            .ordering_violation
            .load(std::sync::atomic::Ordering::SeqCst),
        "{label}: a run was marked Running before its context was stored"
    );
    r.mem
        .check_invariants()
        .unwrap_or_else(|e| panic!("{label}: {e}"));
    let runs = r.runs();
    assert_eq!(runs.len(), 1, "{label}: exactly one run");
    let run = &runs[0];
    for step in ["p1", "p2"] {
        let key = BatchKey::parse(&format!("flow:{}:{step}", run.id)).unwrap();
        assert!(
            r.fake_print.created_for(&key) <= 1,
            "{label}: {step} printed twice"
        );
    }
    assert!(
        r.http.calls().len() <= 1,
        "{label}: the non-idempotent call was repeated"
    );
    assert!(
        matches!(run.state, RunState::Succeeded | RunState::Interrupted),
        "{label}: run ended {:?}",
        run.state
    );
    if run.state == RunState::Succeeded {
        assert_eq!(r.fake_print.batches(), 2, "{label}");
        assert_eq!(r.http.calls().len(), 1, "{label}");
    } else {
        assert!(
            r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision),
            "{label}"
        );
    }
}

/// Runs the scenario with one fault, then recovers by offering the event again.
fn scenario(target: Target, at: usize, mode: FaultMode) {
    let label = format!("{target:?} call {at} {mode:?}");
    let r = fresh();
    match target {
        Target::Store => r.store.gate.arm(at, mode),
        Target::Print => r.print.gate.arm(at, mode),
        Target::Http => r.gated_http.gate.arm(at, mode),
    }
    let hung = || r.store.gate.is_hung() || r.print.gate.is_hung() || r.gated_http.gate.is_hung();
    let first = r.sim.run_until_crash(
        async {
            let _ = r.engine.submit(event(1, 1, "id:1")).await;
            r.engine.run_until_idle().await;
        },
        hung,
    );
    let _crashed = first.is_none();
    r.store.gate.disarm();
    r.print.gate.disarm();
    r.gated_http.gate.disarm();
    // The host offers the same delivery again, as it does for any delivery it has not seen
    // handed off, and the workers carry on.
    let again = r.submit(event(1, 1, "id:1"));
    assert!(
        matches!(
            again[0].outcome,
            DeliveryOutcome::Accepted | DeliveryOutcome::Duplicate | DeliveryOutcome::Stale
        ),
        "{label}: {:?}",
        again[0].outcome
    );
    r.work();
    r.work();
    check(&r, &label);
}

fn baseline_calls() -> (usize, usize, usize) {
    let r = fresh();
    r.store.gate.arm(usize::MAX, FaultMode::ErrBefore);
    r.print.gate.arm(usize::MAX, FaultMode::ErrBefore);
    r.gated_http.gate.arm(usize::MAX, FaultMode::ErrBefore);
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    (
        r.store.gate.calls(),
        r.print.gate.calls(),
        r.gated_http.gate.calls(),
    )
}

#[test]
fn future_drop_sweep_every_store_call() {
    let (store_calls, _, _) = baseline_calls();
    assert!(store_calls > 10);
    for at in 0..store_calls {
        for mode in MODES {
            scenario(Target::Store, at, mode);
        }
    }
}

#[test]
fn future_drop_sweep_every_print_call() {
    let (_, print_calls, _) = baseline_calls();
    assert!(print_calls >= 4);
    for at in 0..print_calls {
        for mode in MODES {
            scenario(Target::Print, at, mode);
        }
    }
}

#[test]
fn future_drop_sweep_at_every_poll_loses_nothing() {
    // Cut the worker off after k polls, whatever it was doing, then carry on.
    for k in 1..60 {
        let r = fresh();
        r.submit(event(1, 1, "id:1"));
        let polls = std::cell::Cell::new(0);
        let cut = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            polls.set(polls.get() + 1);
            polls.get() >= k
        });
        r.work();
        check(&r, &format!("cut after {k} polls ({})", cut.is_some()));
        assert_eq!(r.engine.live(), 0);
    }
}

#[test]
fn crash_while_a_non_idempotent_call_is_in_flight_is_never_repeated() {
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    r.submit(event(1, 1, "id:1"));
    let crashed = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    assert!(crashed.is_none());
    r.work();
    let run = &r.runs()[0];
    assert_eq!(run.state, RunState::Interrupted);
    assert_eq!(r.http.calls().len(), 1, "never resent blindly");
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::NeedsDecision));
    assert_eq!(r.engine.live(), 0);
}

#[test]
fn crash_while_an_idempotent_call_is_in_flight_resumes_with_the_same_key() {
    let r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true).attempts(3),
        true,
    );
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    r.submit(event(1, 1, "id:1"));
    let crashed = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    assert!(crashed.is_none());
    r.work();
    assert_eq!(r.runs()[0].state, RunState::Succeeded);
    let calls = r.http.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].key, calls[1].key);
}

#[test]
fn an_executor_that_panics_does_not_loop_forever() {
    // A panic unwinds through the worker: the lease puts the run back, and the unknown
    // attempt is then handled by the idempotency rule instead of being replayed forever.
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let r = rig();
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    r.submit(event(1, 1, "id:1"));
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            if !r.http.calls().is_empty() {
                panic!("injected crash");
            }
            false
        });
    }));
    assert!(res.is_err());
    r.work();
    assert_eq!(r.runs()[0].state, RunState::Interrupted);
    assert_eq!(r.http.calls().len(), 1);
}

#[test]
fn a_transient_store_outage_is_never_a_terminal_failure() {
    // Fail every store call for a while: the run must not become Failed.
    let r = fresh();
    r.submit(event(1, 1, "id:1"));
    for at in 0..6 {
        r.store.gate.arm(at, FaultMode::ErrBefore);
        r.work();
    }
    r.store.gate.disarm();
    r.work();
    let run = &r.runs()[0];
    assert_ne!(run.state, RunState::Failed);
}

fn process_death_scenario(target: Target, at: usize, mode: FaultMode) {
    let label = format!("process death: {target:?} call {at} {mode:?}");
    let mut r = fresh();
    match target {
        Target::Store => r.store.gate.arm(at, mode),
        Target::Print => r.print.gate.arm(at, mode),
        Target::Http => r.gated_http.gate.arm(at, mode),
    }
    let hung = || r.store.gate.is_hung() || r.print.gate.is_hung() || r.gated_http.gate.is_hung();
    let _ = r.sim.run_until_crash(
        async {
            let _ = r.engine.submit(event(1, 1, "id:1")).await;
            r.engine.run_until_idle().await;
        },
        hung,
    );
    r.store.gate.disarm();
    r.print.gate.disarm();
    r.gated_http.gate.disarm();
    r.restart();
    assert_eq!(r.engine.live(), 0, "{label}: a new engine holds no run");
    // The host offers the delivery again to the new engine.
    let again = r.submit(event(1, 1, "id:1"));
    assert!(
        matches!(
            again[0].outcome,
            DeliveryOutcome::Accepted | DeliveryOutcome::Duplicate | DeliveryOutcome::Stale
        ),
        "{label}: {:?}",
        again[0].outcome
    );
    r.work();
    assert!(
        !r.store
            .ordering_violation
            .load(std::sync::atomic::Ordering::SeqCst),
        "{label}: a run was marked Running before its context was stored"
    );
    r.mem
        .check_invariants()
        .unwrap_or_else(|e| panic!("{label}: {e}"));
    let runs = r.runs();
    assert_eq!(
        runs.len(),
        1,
        "{label}: exactly one run (no lost claim, no second run)"
    );
    let run = &runs[0];
    for step in ["p1", "p2"] {
        let key = BatchKey::parse(&format!("flow:{}:{step}", run.id)).unwrap();
        assert!(
            r.fake_print.created_for(&key) <= 1,
            "{label}: {step} printed twice"
        );
    }
    assert!(r.fake_print.batches() <= 2, "{label}");
    assert!(r.http.calls().len() <= 1, "{label}: blind resend");
    // The run is either done, or still visible to recovery: never dropped.
    let unfinished = r.sim.run(r.mem.unfinished()).unwrap();
    assert!(
        run.state.is_terminal() || unfinished.contains(&run.id),
        "{label}: a non-terminal run is missing from unfinished()"
    );
    assert_ne!(run.state, RunState::Failed, "{label}");
    // The claim stays: the same order again is never run twice.
    let third = r.submit(event(1, 1, "id:other"));
    assert_eq!(third[0].outcome, DeliveryOutcome::Stale, "{label}");
}

#[test]
fn process_death_sweep_every_store_call() {
    let (store_calls, _, _) = baseline_calls();
    for at in 0..store_calls {
        for mode in MODES {
            process_death_scenario(Target::Store, at, mode);
        }
    }
}

#[test]
fn future_drop_sweep_every_http_call() {
    let (_, _, http_calls) = baseline_calls();
    assert_eq!(http_calls, 1);
    for at in 0..http_calls {
        for mode in MODES {
            scenario(Target::Http, at, mode);
        }
    }
}

#[test]
fn process_death_sweep_every_http_call() {
    let (_, _, http_calls) = baseline_calls();
    for at in 0..http_calls {
        for mode in MODES {
            process_death_scenario(Target::Http, at, mode);
        }
    }
}

#[test]
fn process_death_sweep_every_print_call() {
    let (_, print_calls, _) = baseline_calls();
    for at in 0..print_calls {
        for mode in MODES {
            process_death_scenario(Target::Print, at, mode);
        }
    }
}

#[test]
fn process_death_while_a_call_is_in_flight_is_not_resent() {
    let mut r = rig();
    r.http.push(FakeOutcome::Stall);
    r.put(&webhook_flow(json!([http_step("call")])));
    r.submit(event(1, 1, "id:1"));
    let _ = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    r.restart();
    assert_eq!(
        r.submit(event(1, 1, "id:1"))[0].outcome,
        DeliveryOutcome::Duplicate
    );
    r.work();
    assert_eq!(r.http.calls().len(), 1);
    assert_eq!(
        r.runs()[0].state,
        RunState::Running,
        "left for recovery, not resent"
    );
}

// ---- a run whose engine died before it ran a step ------------------------------------------

fn claim_only(r: &Rig, mark_running: bool, with_context: bool) -> RunId {
    // What the store holds after the engine died right after (or during) the claim.
    let def = parse_flow(&serde_json::to_vec(&flow()).unwrap()).unwrap();
    let id = RunId::parse("run-dead").unwrap();
    let mut nr = NewRun::new(
        id.clone(),
        fid(),
        def.revision,
        RunMode::Live,
        Actor::System,
        Timestamp::from_millis(1),
    );
    nr.payload_digest = [1; 32];
    let out = r
        .sim
        .run(
            r.mem
                .begin_run_claiming(&fid(), Some("id:1"), Some("1"), Some(EventVersion(1)), nr),
        )
        .unwrap();
    assert_eq!(out, ClaimOutcome::Created(id.clone()));
    if with_context {
        let ctx = RunContext::new(
            json!({"id": 1, "v": 1, "sku": "SKU-1"}),
            json!({}),
            json!({}),
        );
        r.sim.run(r.mem.save_context(&id, ctx)).unwrap();
    }
    if mark_running {
        r.sim
            .run(
                r.mem
                    .set_run_state(&id, RunState::Running, Timestamp::from_millis(2)),
            )
            .unwrap();
    }
    id
}

#[test]
fn queued_run_of_a_dead_engine_is_adopted_by_redelivery() {
    let r = fresh();
    let id = claim_only(&r, false, false);
    let d = r.submit(event(1, 1, "id:1"));
    assert_eq!(
        (d[0].outcome, d[0].run.clone()),
        (DeliveryOutcome::Accepted, Some(id.clone()))
    );
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.runs().len(), 1);
}

#[test]
fn running_run_without_context_is_adopted_not_duplicate_forever() {
    let r = fresh();
    let id = claim_only(&r, true, false);
    let d = r.submit(event(1, 1, "id:1"));
    assert_eq!(d[0].outcome, DeliveryOutcome::Accepted);
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
}

#[test]
fn running_run_with_context_is_left_to_recovery() {
    let r = fresh();
    let id = claim_only(&r, true, true);
    let d = r.submit(event(1, 1, "id:1"));
    assert_eq!(d[0].outcome, DeliveryOutcome::Duplicate);
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Running);
    assert_eq!(r.fake_print.batches(), 0);
}

#[test]
fn store_write_order_context_before_running() {
    // The recording store flags any `Running` write that finds no stored context.
    let r = fresh();
    r.deliver_and_run(event(1, 1, "id:1"));
    assert!(
        !r.store
            .ordering_violation
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    // Adoption of a run with no context stores it first too.
    let r = fresh();
    claim_only(&r, true, false);
    r.submit(event(1, 1, "id:1"));
    r.work();
    assert!(
        !r.store
            .ordering_violation
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[test]
fn two_redeliveries_race_and_one_run_executes() {
    let r = fresh();
    r.store
        .yield_after_claim
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (a, b) = r.sim.run_both(
        r.engine.submit(event(1, 1, "id:1")),
        r.engine.submit(event(1, 1, "id:1")),
    );
    let mut outcomes = [a.unwrap()[0].outcome, b.unwrap()[0].outcome].map(|o| format!("{o:?}"));
    outcomes.sort();
    assert_eq!(outcomes, ["Accepted", "Duplicate"]);
    r.work();
    assert_eq!(r.runs().len(), 1);
    assert_eq!(r.fake_print.batches(), 2); // the flow has two print steps, each once
    assert_eq!(r.http.calls().len(), 1);
    assert_eq!(r.engine.live(), 0);
    assert_eq!(r.runs()[0].state, RunState::Succeeded);
}

#[test]
fn context_is_stored_before_the_run_is_marked_running() {
    let r = fresh();
    r.submit(event(1, 1, "id:1"));
    // Cut the worker off at the very first store write after the claim's own writes: the
    // set_run_state(Running) call. Whenever the run is Running its context is stored.
    for k in 1..40 {
        let r = fresh();
        r.submit(event(1, 1, "id:1"));
        let polls = std::cell::Cell::new(0);
        let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            polls.set(polls.get() + 1);
            let runs = r.runs();
            if let Some(run) = runs.first()
                && run.state == RunState::Running
            {
                assert!(
                    r.sim.run(r.mem.load_context(&run.id)).unwrap().is_some(),
                    "Running run without a stored context"
                );
            }
            polls.get() >= k
        });
    }
}

#[test]
fn manual_run_of_a_dead_engine_stays_unfinished_until_recovery() {
    // Documented gap: nothing offers a manual run again, so a new engine cannot adopt it;
    // it stays visible in unfinished() for the recovery that marks it Interrupted.
    let mut r = rig();
    r.put(&manual_flow(json!([print_step("p")])));
    let _h = r
        .sim
        .run(
            r.engine
                .run_manual(&fid(), json!({"sku": "A"}), RunMode::Live, Actor::System),
        )
        .unwrap();
    r.restart();
    r.work();
    let unfinished = r.sim.run(r.mem.unfinished()).unwrap();
    assert_eq!(unfinished.len(), 1);
    assert_eq!(r.fake_print.batches(), 0, "never run with a null payload");
}

#[test]
fn adoption_race_a_finished_run_is_not_run_again() {
    // A stale reader still sees the run Queued although it finished: the store refuses the
    // first write and the engine lets go.
    let r = fresh();
    let done = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(done.state, RunState::Succeeded);
    let calls_before = (r.http.calls().len(), r.fake_print.batches());
    let mut stale = done.clone();
    stale.state = RunState::Queued;
    stale.steps.clear();
    *r.store.stale.lock().unwrap() = Some(stale);
    let d = r.submit(event(1, 1, "id:other"));
    assert_eq!(d[0].outcome, DeliveryOutcome::Accepted); // adopted on stale data
    r.work();
    *r.store.stale.lock().unwrap() = None;
    assert_eq!((r.http.calls().len(), r.fake_print.batches()), calls_before);
    assert_eq!(r.run_info(&done.id).state, RunState::Succeeded);
    assert_eq!(r.engine.live(), 0);
}

#[test]
fn worker_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let r = fresh();
    assert_send(&r.engine.run_until_idle());
    assert_send(&r.engine.run_worker());
    assert_send(&r.engine.submit(event(1, 1, "id:1")));
}
