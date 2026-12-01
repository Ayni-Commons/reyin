// SPDX-License-Identifier: MIT OR Apache-2.0
//! A person's decision for an `Interrupted` run (`FlowEngine::resolve_run`):
//! retry with the same keys, or skip the step. Each test names the mutant it kills; the
//! operator records the revert-run in the pull request.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::Ordering;

use common::FaultMode;
use common::*;
use reyin_flow::engine::{Decision, EngineConfig};
use reyin_flow::testing::{FakeAction, FakeOutcome};
use reyin_flow::*;
use serde_json::{Value, json};

fn owner() -> Actor {
    Actor::Local {
        label: Label::parse("owner").unwrap(),
    }
}

fn shop() -> Alias {
    Alias::parse("shop").unwrap()
}

/// `s1` sets a variable, `call` is a non-idempotent http step, `p1` prints.
fn flow() -> Value {
    webhook_flow(json!([
        {"id": "s1", "kind": "set_variable",
         "params": {"name": "x", "value": "{{ trigger.payload.sku }}-v"}},
        http_step("call"),
        {"id": "p1", "kind": "print_label", "params": {
            "template": "lab", "printer": "lp", "copies": 1,
            "data": {"sku": "{{ vars.x }}", "id": "{{ trigger.payload.id }}"}}},
    ]))
}

/// A rig whose http step is not idempotent and has a budget of one attempt (the most
/// demanding case for the retry budget), crashed in its first call and recovered: the run
/// is `Interrupted` with `unknown_outcome`.
fn interrupted() -> (Rig, RunId) {
    let mut r = rig();
    r.put(&flow());
    r.http.push(FakeOutcome::Stall);
    r.submit(event(7, 1, "id:7"));
    let crashed = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    assert!(crashed.is_none());
    r.restart();
    let rep = r.sim.run(r.engine.recover()).unwrap();
    assert_eq!((rep.interrupted, rep.resumed), (1, 0));
    r.work();
    let id = only_run(&r).id;
    assert_eq!(r.run_info(&id).state, RunState::Interrupted);
    (r, id)
}

fn only_run(r: &Rig) -> RunInfo {
    let runs = r.runs();
    assert_eq!(runs.len(), 1);
    runs[0].clone()
}

fn resolve(r: &Rig, id: &RunId, d: Decision) -> Result<(), FlowError> {
    r.sim.run(r.engine.resolve_run(id, d, owner()))
}

fn decisions(r: &Rig) -> Vec<(&'static str, Actor)> {
    r.audit()
        .iter()
        .filter(|a| a.kind == AuditKind::DecisionRecorded)
        .map(|a| (a.detail.unwrap(), a.actor.clone()))
        .collect()
}

#[test]
fn resolve_retry_reuses_step_key_and_prints_once() {
    // Mutant: derive a new key for the retry (for example from the attempt number): the two
    // calls then differ and this test fails.
    let (r, id) = interrupted();
    assert_eq!(r.http.calls().len(), 1);
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    let calls = r.http.calls();
    assert_eq!(calls.len(), 2, "the retry made one more call");
    assert_eq!(calls[0].key, calls[1].key, "the idempotency key is reused");
    assert_eq!(calls[0].batch_key, calls[1].batch_key);
    assert_eq!((calls[0].attempt, calls[1].attempt), (1, 2));
    let run = r.run_info(&id);
    assert_eq!(run.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1, "the label prints once");
    assert_eq!(decisions(&r), vec![("retry", owner())]);
}

#[test]
fn resolve_retry_has_its_own_attempt_budget_and_keeps_the_interrupted_row() {
    // The step allows one attempt and one was made (outcome unknown). A person's retry is a
    // new decision: it runs, and the first attempt stays as history, ended, never "succeeded".
    // Mutant: count the old rows against the new budget: the step fails without a call.
    let (r, id) = interrupted();
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    let run = r.run_info(&id);
    let call = run.steps.iter().find(|s| s.id.as_str() == "call").unwrap();
    assert_eq!(call.state, StepState::Succeeded);
    assert_eq!(call.attempts.len(), 2);
    assert_eq!(call.attempts[0].outcome, AttemptOutcome::Interrupted);
    assert!(
        call.attempts[0].ended_at.is_some(),
        "the open row is closed"
    );
    assert_eq!(call.attempts[1].outcome, AttemptOutcome::Succeeded);
}

#[test]
fn resolve_retry_after_possible_effect_never_counts_the_old_attempt_as_done() {
    // The retried call fails again with an unknown outcome: the run stops `Interrupted`
    // again, the person decides again, and no attempt is ever recorded as a success.
    // Mutant: treat an interrupted row as printed or succeeded.
    let (r, id) = interrupted();
    r.http.push(FakeOutcome::Err(ActionError::transient(
        ActionErrorCode::Timeout,
        "again",
    )));
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    let run = r.run_info(&id);
    assert_eq!(run.state, RunState::Interrupted);
    let call = run.steps.iter().find(|s| s.id.as_str() == "call").unwrap();
    assert_eq!(call.state, StepState::Interrupted);
    assert!(
        call.attempts
            .iter()
            .all(|a| a.outcome != AttemptOutcome::Succeeded)
    );
    assert_eq!(r.fake_print.batches(), 0);
    // And once more: the budget is renewed by each decision.
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.http.calls().len(), 3);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn resolve_skip_marks_step_skipped_and_run_continues() {
    // Mutant: skip without moving the cursor (the step runs again) or without storing the
    // row (the step reads as interrupted).
    let (r, id) = interrupted();
    resolve(&r, &id, Decision::Skip).unwrap();
    r.work();
    let run = r.run_info(&id);
    assert_eq!(run.state, RunState::Succeeded);
    assert_eq!(
        states(&run),
        vec![
            StepState::Succeeded,
            StepState::Skipped,
            StepState::Succeeded
        ]
    );
    assert_eq!(r.http.calls().len(), 1, "the skipped step never ran again");
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(decisions(&r), vec![("skip", owner())]);
}

#[test]
fn resolve_on_non_interrupted_is_rejected() {
    // Mutant: drop the state check: a finished run would be put back to work.
    let r = rig();
    r.put(&flow());
    let run = r.deliver_and_run(event(1, 1, "id:1"));
    assert_ne!(run.state, RunState::Interrupted);
    assert!(matches!(
        resolve(&r, &run.id, Decision::Retry),
        Err(FlowError::NotInterrupted)
    ));
    let missing = RunId::parse("run-missing").unwrap();
    assert!(matches!(
        resolve(&r, &missing, Decision::Skip),
        Err(FlowError::UnknownRun)
    ));
    assert!(decisions(&r).is_empty(), "nothing was recorded");
    // A run the engine holds (here: parked for a confirmation) is not interrupted either.
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    let d = r.submit(event(2, 1, "id:2"));
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert!(matches!(
        resolve(&r, &id, Decision::Skip),
        Err(FlowError::NotInterrupted)
    ));
}

#[test]
fn resolve_refused_for_engine_actor_and_while_paused_or_quarantined() {
    // Mutants: remove the local-actor check, the pause check or the quarantine check.
    let (r, id) = interrupted();
    assert!(matches!(
        r.sim
            .run(r.engine.resolve_run(&id, Decision::Retry, Actor::System)),
        Err(FlowError::Forbidden)
    ));
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    assert!(matches!(
        resolve(&r, &id, Decision::Retry),
        Err(FlowError::Paused)
    ));
    r.sim.run(r.engine.resume_all(owner())).unwrap();
    r.sim.run(r.engine.quarantine(&shop(), owner())).unwrap();
    assert!(matches!(
        resolve(&r, &id, Decision::Skip),
        Err(FlowError::Quarantined)
    ));
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Interrupted, "untouched");
    assert_eq!(r.http.calls().len(), 1);
    assert!(decisions(&r).is_empty());
    // The positive control: released, the same call goes through.
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    resolve(&r, &id, Decision::Skip).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
}

#[test]
fn resolve_after_close_is_refused() {
    let (r, id) = interrupted();
    r.engine.close();
    assert!(matches!(
        resolve(&r, &id, Decision::Retry),
        Err(FlowError::Draining)
    ));
}

#[test]
fn resolve_is_crash_safe_the_audit_row_comes_first() {
    // The audit row is a safety record: when it cannot be written nothing happens, and the
    // same call can be made again. Mutant: change the state before the row is written.
    let (r, id) = interrupted();
    r.store.audit_fail.store(1_000, Ordering::SeqCst);
    assert!(resolve(&r, &id, Decision::Retry).is_err());
    r.store.audit_fail.store(0, Ordering::SeqCst);
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Interrupted);
    assert_eq!(r.http.calls().len(), 1, "nothing ran");
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
}

#[test]
fn resolve_twice_runs_the_decision_once() {
    // The second call finds a run that is no longer interrupted. Mutant: skip the live check
    // and the state check (the retry would run twice).
    let (r, id) = interrupted();
    resolve(&r, &id, Decision::Retry).unwrap();
    assert!(matches!(
        resolve(&r, &id, Decision::Retry),
        Err(FlowError::NotInterrupted)
    ));
    r.work();
    assert_eq!(r.http.calls().len(), 2);
    assert_eq!(decisions(&r).len(), 1);
}

#[test]
fn a_crash_after_the_state_change_interrupts_the_run_again_never_repeats_blindly() {
    // The process dies after `resolve_run` queued the run and before it made the call. The
    // step is not idempotent and had an attempt: recovery stops it again for a person.
    let (mut r, id) = interrupted();
    resolve(&r, &id, Decision::Retry).unwrap();
    r.restart();
    let rep = r.sim.run(r.engine.recover()).unwrap();
    assert_eq!((rep.interrupted, rep.resumed), (1, 0));
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Interrupted);
    assert_eq!(r.http.calls().len(), 1, "no blind repeat");
}

#[test]
fn resolve_with_a_damaged_context_is_not_resumable() {
    // Nothing is guessed: a run whose context cannot be read can only be abandoned.
    // Mutant: resume with an empty context.
    let (r, id) = interrupted();
    let ctx = r.sim.run(r.mem.load_context(&id)).unwrap().unwrap();
    r.sim
        .run(r.mem.save_context(
            &id,
            RunContext::new(ctx.payload.clone(), json!("damaged"), ctx.outputs.clone()),
        ))
        .unwrap();
    assert!(matches!(
        resolve(&r, &id, Decision::Retry),
        Err(FlowError::NotResumable)
    ));
    assert!(matches!(
        resolve(&r, &id, Decision::Skip),
        Err(FlowError::NotResumable)
    ));
    assert_eq!(r.run_info(&id).state, RunState::Interrupted);
    assert!(decisions(&r).is_empty());
}

#[test]
fn resolve_retry_of_a_print_step_reuses_the_batch_key() {
    // A cap parked p2; a restart interrupted the run (`confirmation_lost`); the person
    // retries p2, confirms the cap, and the journal sees one batch for the step key.
    // Mutant: a new batch key per retry, or retry without the same step key.
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let mut r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    r.work();
    r.restart();
    assert_eq!(r.sim.run(r.engine.recover()).unwrap().interrupted, 1);
    let id = only_run(&r).id;
    resolve(&r, &id, Decision::Retry).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    // The cap quarantined the connection again: release it, then confirm.
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 2, "p1 and p2, once each");
    let key = BatchKey::new(&id, &StepId::parse("p2").unwrap());
    assert_eq!(r.fake_print.created_for(&key), 1);
}

#[test]
fn resolve_skip_of_a_print_step_prints_nothing_for_it() {
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let mut r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    r.work();
    r.restart();
    assert_eq!(r.sim.run(r.engine.recover()).unwrap().interrupted, 1);
    let id = only_run(&r).id;
    resolve(&r, &id, Decision::Skip).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1, "only p1");
}

#[test]
fn resolve_accepts_the_api_actor_the_daemon_uses() {
    // Pins `require_local` against a change that accepts only `Actor::Local`.
    let (r, id) = interrupted();
    let api = Actor::Api {
        token_name: Label::parse("control").unwrap(),
    };
    r.sim
        .run(r.engine.resolve_run(&id, Decision::Retry, api.clone()))
        .unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(decisions(&r), vec![("retry", api)]);
}

#[test]
fn a_store_error_during_a_decision_is_a_store_error_and_leaves_the_run_interrupted() {
    // Whatever write fails, the run is never resumed on a step the person meant to skip, and
    // the host (`resolve_failure`) keeps the idempotency key blocked for a store error, so the
    // same key cannot skip the next step as well. Sweeps the store calls of a skip.
    let mut failed = 0;
    for at in 0..12 {
        let (r, id) = interrupted();
        r.store.gate.arm(at, FaultMode::ErrBefore);
        let res = resolve(&r, &id, Decision::Skip);
        r.store.gate.disarm();
        if let Err(e) = res {
            failed += 1;
            assert!(matches!(e, FlowError::Store(_)), "call {at}: {e:?}");
            r.work();
            assert_eq!(r.run_info(&id).state, RunState::Interrupted, "call {at}");
            assert_eq!(r.http.calls().len(), 1, "call {at}: nothing ran");
        }
    }
    assert!(failed >= 3, "the sweep reached the writes: {failed}");
}

#[test]
fn abandon_run_ends_an_interrupted_run_and_deletes_its_context() {
    let (r, id) = interrupted();
    r.sim.run(r.engine.abandon_run(&id, owner())).unwrap();
    let run = r.run_info(&id);
    assert_eq!(run.state, RunState::Cancelled);
    assert!(r.sim.run(r.mem.load_context(&id)).unwrap().is_none());
    assert_eq!(r.http.calls().len(), 1);
    let rows: Vec<_> = r
        .audit()
        .into_iter()
        .filter(|a| a.kind == AuditKind::RunCancelled)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].detail, Some("abandoned"));
    // Decided already: a decision after the abandon is refused.
    assert!(matches!(
        resolve(&r, &id, Decision::Retry),
        Err(FlowError::NotInterrupted)
    ));
}

#[test]
fn abandon_run_refuses_a_run_a_decision_took() {
    // Mutant: end the run without the state and live checks (a decided run would be cancelled
    // while the engine holds it).
    let (r, id) = interrupted();
    resolve(&r, &id, Decision::Retry).unwrap();
    assert!(matches!(
        r.sim.run(r.engine.abandon_run(&id, owner())),
        Err(FlowError::NotInterrupted)
    ));
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    // And a finished run, and an unknown one.
    assert!(matches!(
        r.sim.run(r.engine.abandon_run(&id, owner())),
        Err(FlowError::NotInterrupted)
    ));
    let missing = RunId::parse("run-missing").unwrap();
    assert!(matches!(
        r.sim.run(r.engine.abandon_run(&missing, owner())),
        Err(FlowError::UnknownRun)
    ));
}

#[test]
fn no_engine_path_reads_the_print_status() {
    // The print port folds a paused or canceling batch into `running`, so nothing in the
    // engine may wait on `PrintPort::status` (a wait would need a deadline first). The run ends
    // when the print step is accepted. Mutant: a `.status(` call in an engine source file.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/engine");
    let mut seen = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let text = std::fs::read_to_string(&p).unwrap();
        seen += 1;
        assert!(
            !text.contains(".status("),
            "{} reads the print status",
            p.display()
        );
    }
    assert!(seen >= 8, "the scan found the engine sources");
}
