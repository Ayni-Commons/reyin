//! Restart recovery from the persisted run context (spec section 6.6, RR-15, FL-39, FL-59)
//! and retention (section 7.3).
//!
//! Every test that is mutation-checked says so.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use reyin_flow::engine::EngineConfig;
use reyin_flow::testing::{FakeAction, FakeOutcome};
use reyin_flow::*;
use serde_json::{Value, json};

fn two_step_flow() -> Value {
    webhook_flow(json!([
        {"id": "s1", "kind": "set_variable",
         "params": {"name": "x", "value": "{{ trigger.payload.sku }}-v"}},
        http_step("call"),
        {"id": "p1", "kind": "print_label", "params": {
            "template": "lab", "printer": "lp", "copies": 1,
            "data": {"sku": "{{ vars.x }}", "id": "{{ trigger.payload.id }}"}}},
    ]))
}

fn idem_rig() -> Rig {
    rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true).attempts(3),
        true,
    )
}

/// Runs until the first http call stalls, then drops the engine as a crash would.
fn crash_in_http(r: &mut Rig) {
    r.http.push(FakeOutcome::Stall);
    r.submit(event(7, 1, "id:7"));
    let crashed = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    assert!(crashed.is_none());
    r.restart();
    assert_eq!(r.engine.live(), 0, "a new engine holds no run");
}

fn recover(r: &Rig) -> engine::RecoveryReport {
    r.sim.run(r.engine.recover()).unwrap()
}

fn only_run(r: &Rig) -> RunInfo {
    let runs = r.runs();
    assert_eq!(runs.len(), 1);
    runs[0].clone()
}

fn detail(r: &Rig, kind: AuditKind) -> Vec<&'static str> {
    r.audit()
        .iter()
        .filter(|a| a.kind == kind)
        .filter_map(|a| a.detail)
        .collect()
}

#[test]
fn recover_uses_persisted_context() {
    // Step 3 reads what step 1 stored; the process dies in step 2; recovery resumes at
    // step 2 with the stored variable and the same keys and the label equals the golden one.
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    let rep = recover(&r);
    assert_eq!((rep.resumed, rep.interrupted), (1, 0));
    r.work();
    let run = only_run(&r);
    assert_eq!(run.state, RunState::Succeeded);
    assert_eq!(
        r.fake_print.transcript(),
        vec![json!({
            "batch_key": format!("flow:{}:p1", run.id),
            "template": "lab", "printer": "lp",
            "rows": [{"sku": "SKU-1-v", "id": 7}],
            "copies": 1, "labels": 1,
        })]
    );
    let calls = r.http.calls();
    assert_eq!(calls.len(), 2, "the stalled call is done again, once");
    assert_eq!(calls[0].key, calls[1].key, "with the same idempotency key");
    assert_eq!(calls[0].batch_key, calls[1].batch_key);
    // The context goes away with the run.
    assert!(r.sim.run(r.mem.load_context(&run.id)).unwrap().is_none());
}

#[test]
fn recover_no_context_is_interrupted_never_run_blind() {
    // A manual run that was only queued has no stored context: nothing offers it again,
    // and it must neither print with a null payload nor start over.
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
    let rep = recover(&r);
    assert_eq!((rep.resumed, rep.interrupted), (0, 1));
    r.work();
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(only_run(&r).state, RunState::Interrupted);
    assert_eq!(detail(&r, AuditKind::NeedsDecision), vec!["no_context"]);
    // Asking again leaves it alone.
    let again = recover(&r);
    assert_eq!((again.waiting, again.interrupted, again.resumed), (1, 0, 0));
    assert_eq!(detail(&r, AuditKind::NeedsDecision).len(), 1);
}

#[test]
fn recover_resumes_a_queued_webhook_run_from_its_claim_context() {
    // The claim stores the resume context in its own transaction (HK-I10), so a webhook run
    // that was still queued when the process stopped is resumed, not interrupted. The delivery
    // offered again is a duplicate and does not start it over: it prints once.
    let mut r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    r.submit(event(1, 1, "id:1"));
    r.restart();
    let rep = recover(&r);
    assert_eq!((rep.resumed, rep.interrupted), (1, 0));
    assert_eq!(
        r.submit(event(1, 1, "id:1"))[0].outcome,
        DeliveryOutcome::Duplicate
    );
    r.work();
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(only_run(&r).state, RunState::Succeeded);
}

#[test]
fn recover_non_idempotent_waits() {
    let mut r = rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    let rep = recover(&r);
    assert_eq!((rep.resumed, rep.interrupted), (0, 1));
    r.work();
    assert_eq!(only_run(&r).state, RunState::Interrupted);
    assert_eq!(r.http.calls().len(), 1, "never resent blindly");
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(
        detail(&r, AuditKind::NeedsDecision),
        vec!["unknown_outcome"]
    );
}

#[test]
fn recover_idempotent_resumes() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    assert_eq!(recover(&r).resumed, 1);
    assert_eq!(detail(&r, AuditKind::RunRecovered), vec!["resumed"]);
    r.work();
    assert_eq!(only_run(&r).state, RunState::Succeeded);
}

#[test]
fn recover_is_idempotent_and_skips_runs_the_engine_holds() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    assert_eq!(recover(&r).resumed, 1);
    let second = recover(&r);
    assert_eq!(
        (second.resumed, second.interrupted, second.deferred),
        (0, 0, 0)
    );
    r.work();
    assert_eq!(r.http.calls().len(), 2);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn recover_never_resumes_a_step_that_never_started_blindly_twice() {
    // Crash before the first step: the run has a context and nothing started. Resuming it
    // twice (two recover calls) still prints once.
    let mut r = rig();
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    let polls = std::cell::Cell::new(0);
    // Cut the worker after the run is stored as Running (the context is stored before).
    let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
        polls.set(polls.get() + 1);
        r.runs()
            .first()
            .is_some_and(|x| x.state == RunState::Running)
    });
    r.restart();
    recover(&r);
    recover(&r);
    r.work();
    let run = only_run(&r);
    assert_eq!(run.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 2);
    for step in ["p1", "p2"] {
        let key = BatchKey::parse(&format!("flow:{}:{step}", run.id)).unwrap();
        assert_eq!(r.fake_print.created_for(&key), 1);
    }
}

/// Crash at every store call of a whole run, restart, recover, finish. After every one of
/// them: no label printed twice, no run left running with no owner, and every label
/// carries the right values (never the values of a null payload).
#[test]
fn recover_sweep_every_store_call_no_double_print() {
    let probe = idem_rig();
    probe.put(&two_step_flow());
    probe.store.gate.reset_count();
    probe.submit(event(7, 1, "id:7"));
    probe.work();
    let calls = probe.store.gate.calls();
    assert!(calls > 10);
    for at in 0..calls {
        for mode in [FaultMode::HangBefore, FaultMode::HangAfter] {
            let mut r = idem_rig();
            r.put(&two_step_flow());
            r.store.gate.arm(at, mode);
            let _ = r.sim.run_until_crash(
                async {
                    let _ = r.engine.submit(event(7, 1, "id:7")).await;
                    r.engine.run_until_idle().await;
                },
                || r.store.gate.is_hung(),
            );
            r.store.gate.disarm();
            r.restart();
            let label = format!("crash at store call {at} {mode:?}");
            recover(&r);
            // The host offers the delivery again, as it would for a pending row.
            let again = r.submit(event(7, 1, "id:7"));
            assert!(
                !matches!(again[0].outcome, DeliveryOutcome::Rejected(_)),
                "{label}"
            );
            r.work();
            recover(&r);
            r.work();
            let runs = r.runs();
            assert!(runs.len() <= 1, "{label}: one run at most");
            for run in &runs {
                assert_ne!(run.state, RunState::Running, "{label}");
                assert_ne!(run.state, RunState::Queued, "{label}");
                let key = BatchKey::parse(&format!("flow:{}:p1", run.id)).unwrap();
                assert!(
                    r.fake_print.created_for(&key) <= 1,
                    "{label}: printed twice"
                );
            }
            for t in r.fake_print.transcript() {
                assert_eq!(t["rows"], json!([{"sku": "SKU-1-v", "id": 7}]), "{label}");
            }
            r.mem
                .check_invariants()
                .unwrap_or_else(|e| panic!("{label}: {e}"));
        }
    }
}

/// Edits the stored context of the one run, as a damaged or older store would hold it.
fn tamper(r: &Rig, f: impl FnOnce(&mut Value, &mut Value, &mut Value)) -> RunId {
    let id = only_run(r).id;
    let ctx = r.sim.run(r.mem.load_context(&id)).unwrap().unwrap();
    let (mut p, mut v, mut o) = (ctx.payload.clone(), ctx.vars.clone(), ctx.outputs.clone());
    f(&mut p, &mut v, &mut o);
    r.sim
        .run(r.mem.save_context(&id, RunContext::new(p, v, o)))
        .unwrap();
    id
}

#[test]
fn recover_scrubbed_output_is_interrupted() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    tamper(&r, |_, v, _| v["scrubbed"] = json!(["s1"]));
    assert_eq!(recover(&r).interrupted, 1);
    r.work();
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(
        detail(&r, AuditKind::NeedsDecision),
        vec!["scrubbed_output"]
    );
}

#[test]
fn recover_context_behind_the_step_rows_is_interrupted() {
    // The step row says s1 succeeded but the context has no output for it (the write
    // order is rows first, context second): a later step would read a value that is gone.
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    tamper(&r, |_, _, o| {
        o.as_object_mut().unwrap().remove("s1");
    });
    assert_eq!(recover(&r).interrupted, 1);
    assert_eq!(detail(&r, AuditKind::NeedsDecision), vec!["context_behind"]);
}

#[test]
fn recover_damaged_context_is_interrupted() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    tamper(&r, |_, v, _| *v = json!({"vars": 5}));
    assert_eq!(recover(&r).interrupted, 1);
    assert_eq!(detail(&r, AuditKind::NeedsDecision), vec!["bad_context"]);
    r.work();
    assert_eq!(r.fake_print.batches(), 0);
}

#[test]
fn recover_deleted_flow_fails_the_run_internal() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    r.sim.run(r.flows.delete(&fid(), &Actor::System)).unwrap();
    let rep = recover(&r);
    assert_eq!((rep.failed, rep.resumed), (1, 0));
    let run = only_run(&r);
    assert_eq!(run.state, RunState::Failed);
    assert_eq!(run.failure.unwrap().code, FailureCode::Internal);
    assert_eq!(detail(&r, AuditKind::RunRecovered), vec!["revision_gone"]);
}

#[test]
fn recover_changed_definition_is_interrupted() {
    // The same revision number with different content is not the flow the run began with.
    let mut r = idem_rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    let id = only_run(&r).id;
    let _ = id;
    // Build a store whose current revision hash differs: replace the stored flow.
    let flows = std::sync::Arc::new(reyin_flow::testing::MemoryFlowStore::new(
        std::sync::Arc::new(r.clock.clone()),
    ));
    let mut other = two_step_flow();
    other["name"] = json!("Changed");
    let def = parse_flow(&serde_json::to_vec(&other).unwrap()).unwrap();
    r.sim.run(flows.put_revision(def, &Actor::System)).unwrap();
    r.sim
        .run(flows.set_enabled(&fid(), true, &Actor::System))
        .unwrap();
    let eng = {
        use reyin_flow::engine::{ActionRegistry, EngineDeps, FlowEngine};
        let port: std::sync::Arc<dyn PrintPort> = r.print.clone();
        let mut reg = ActionRegistry::with_builtins(&port);
        assert!(reg.register(r.gated_http.clone()));
        FlowEngine::new(EngineDeps::new(
            std::sync::Arc::new(r.clock.clone()),
            std::sync::Arc::new(reyin_flow::testing::SeededRng::new(3)),
            r.secrets.clone(),
            reg,
            flows,
            r.store.clone(),
        ))
    };
    let rep = r.sim.run(eng.recover()).unwrap();
    assert_eq!((rep.interrupted, rep.resumed), (1, 0));
    assert_eq!(detail(&r, AuditKind::NeedsDecision), vec!["flow_changed"]);
}

#[test]
fn recover_unconfirmed_run_does_not_keep_a_confirmation() {
    // A run parked for a cap is `AwaitingConfirmation` in the store; after a restart the
    // cap, the planned count and the quarantine are gone from memory: a person decides.
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let mut r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    r.work();
    assert_eq!(only_run(&r).state, RunState::AwaitingConfirmation);
    r.restart();
    assert_eq!(recover(&r).interrupted, 1);
    assert_eq!(
        detail(&r, AuditKind::NeedsDecision),
        vec!["confirmation_lost"]
    );
    r.work();
    assert_eq!(r.fake_print.batches(), 1, "p2 never prints");
}

#[test]
fn recover_keeps_the_print_count_of_the_run() {
    // Labels printed before the crash still count against the run's cap afterwards.
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 2;
    let mut r = rig_with(
        cfg,
        FakeAction::new("http_request").idempotent(true).attempts(3),
        true,
    );
    r.put(&webhook_flow(json!([
        print_step("p1"),
        http_step("call"),
        print_step("p2"),
        print_step("p3"),
    ])));
    crash_in_http(&mut r);
    assert_eq!(recover(&r).resumed, 1);
    r.work();
    // p1 (before the crash) and p2 are two labels; p3 would be the third: it waits.
    let run = only_run(&r);
    assert_eq!(run.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 2);
}

#[test]
fn recover_after_close_is_refused() {
    let r = rig();
    r.engine.close();
    assert!(matches!(
        r.sim.run(r.engine.recover()),
        Err(FlowError::Draining)
    ));
}

// ---------------------------------------------------------------------------------------
// Retention.

#[test]
fn prune_applies_retention_and_keeps_unfinished_runs() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let done = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(done.state, RunState::Succeeded);
    // Nothing is old yet.
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert_eq!(out.store.runs, 0);
    // 8 days: the dedupe claim (7 days) goes, the run (30 days) stays.
    r.clock.set_wall(Timestamp::from_millis(
        1_700_000_000_000 + 8 * 24 * 3600 * 1000,
    ));
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert!(out.store.claims >= 1);
    assert_eq!(out.store.runs, 0);
    // A run that is still queued is never removed, however old.
    r.submit(event(2, 1, "id:2"));
    // 100 days: the finished run goes (its claim is gone, so nothing holds it).
    r.clock.set_wall(Timestamp::from_millis(
        1_700_000_000_000 + 100 * 24 * 3600 * 1000,
    ));
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert_eq!(out.store.runs, 1);
    let left = r.runs();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].state, RunState::Queued);
    assert!(
        r.audit().iter().any(|a| a.kind == AuditKind::HistoryPurged),
        "a purge is audited"
    );
    // Idempotent.
    assert_eq!(r.sim.run(r.engine.prune()).unwrap().store.runs, 0);
}

#[test]
fn prune_dry_runs_keep_their_own_short_period() {
    let r = rig();
    r.put(&manual_flow(json!([print_step("p")])));
    let h = r
        .sim
        .run(
            r.engine
                .run_manual(&fid(), json!({"sku": "A"}), RunMode::Dry, Actor::System),
        )
        .unwrap();
    r.work();
    assert_eq!(r.sim.run(h.wait()).unwrap().state, RunState::Succeeded);
    r.clock
        .set_wall(Timestamp::from_millis(1_700_000_000_000 + 25 * 3600 * 1000));
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert_eq!(out.store.dry_runs, 1);
    assert!(r.runs().is_empty());
}

#[test]
fn prune_keeps_only_the_newest_runs_per_flow() {
    let mut cfg = EngineConfig::default();
    cfg.retention.runs_per_flow = 50;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&manual_flow(json!([{"id": "s", "kind": "set_variable",
        "params": {"name": "x", "value": "1"}}])));
    for _ in 0..53 {
        r.sim
            .run(
                r.engine
                    .run_manual(&fid(), json!({}), RunMode::Live, Actor::System),
            )
            .unwrap();
        r.work();
    }
    assert_eq!(r.runs().len(), 53);
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert_eq!(out.store.runs, 3);
    assert_eq!(r.runs().len(), 50);
}

#[test]
fn prune_cancels_a_run_nobody_confirmed_for_24_hours() {
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    r.work();
    assert_eq!(only_run(&r).state, RunState::AwaitingConfirmation);
    // 23 hours: still waiting.
    r.clock.advance(Duration::from_secs(23 * 3600));
    assert_eq!(
        r.sim.run(r.engine.prune()).unwrap().cancelled_unconfirmed,
        0
    );
    r.clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(
        r.sim.run(r.engine.prune()).unwrap().cancelled_unconfirmed,
        1
    );
    r.work();
    assert_eq!(only_run(&r).state, RunState::Cancelled);
    assert_eq!(r.fake_print.batches(), 1, "p2 never prints");
}

#[test]
fn prune_never_cuts_audit_below_the_newest_100_of_a_flow() {
    let r = rig();
    r.put(&manual_flow(json!([{"id": "s", "kind": "set_variable",
        "params": {"name": "x", "value": "1"}}])));
    for _ in 0..120 {
        r.sim
            .run(
                r.engine
                    .run_manual(&fid(), json!({}), RunMode::Live, Actor::System),
            )
            .unwrap();
        r.work();
    }
    r.clock.set_wall(Timestamp::from_millis(
        1_700_000_000_000 + 400 * 24 * 3600 * 1000,
    ));
    r.sim.run(r.engine.prune()).unwrap();
    let flow_rows = r
        .audit()
        .iter()
        .filter(|a| a.flow.as_ref() == Some(&fid()))
        .count();
    assert!(flow_rows >= 100, "{flow_rows}");
}

#[test]
fn history_views_hold_no_context_and_no_full_payload() {
    // A canary in the payload, in a kept field's neighbour and in a credential-named key
    // must be absent from everything a history view returns.
    let r = rig();
    let mut f = webhook_flow(json!([print_step("p")]));
    f["history"] = json!({"keep": ["trigger.payload.id"]});
    r.put(&f);
    let mut ev = event(1, 1, "id:1");
    ev.payload = json!({"id": 1, "v": 1, "sku": "CANARY-SKU-91",
        "buyer": {"name": "CANARY-NAME-17", "email": "canary@example.test"},
        "api_key": "CANARY-KEY-55", "note": ["CANARY-NOTE-3"]});
    let info = r.deliver_and_run(ev);
    assert_eq!(info.state, RunState::Succeeded);
    let rows = r.sim.run(r.engine.history(&RunFilter::new())).unwrap();
    let dump = format!("{:?} {:?}", rows[0].payload_excerpt, rows[0].steps);
    for canary in ["CANARY", "canary@"] {
        assert!(!dump.contains(canary), "{canary} in {dump}");
    }
    assert_eq!(
        rows[0].payload_excerpt["id"],
        json!(1),
        "a kept field shows"
    );
    assert_eq!(
        rows[0].payload_excerpt["buyer"]["name"],
        json!("<redacted>")
    );
    // `context_deleted_at_terminal`
    assert!(r.sim.run(r.mem.load_context(&info.id)).unwrap().is_none());
}

// ---------------------------------------------------------------------------------------
// An `Interrupted` run does not keep buyer data for ever, and its claim outlives it.

const DAY_MS: i64 = 24 * 3600 * 1000;
const T0: i64 = 1_700_000_000_000;

#[test]
fn prune_fails_a_run_interrupted_for_24_hours_and_deletes_its_context() {
    let mut r = rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    assert_eq!(recover(&r).interrupted, 1);
    let id = only_run(&r).id;
    assert!(r.sim.run(r.mem.load_context(&id)).unwrap().is_some());
    // 23 hours: still waiting for a person.
    r.clock
        .set_wall(Timestamp::from_millis(T0 + 23 * 3600 * 1000));
    assert_eq!(r.sim.run(r.engine.prune()).unwrap().failed_unresolved, 0);
    assert_eq!(only_run(&r).state, RunState::Interrupted);
    // 25 hours: ended, context gone, a row says why.
    r.clock
        .set_wall(Timestamp::from_millis(T0 + 25 * 3600 * 1000));
    let out = r.sim.run(r.engine.prune()).unwrap();
    assert_eq!(out.failed_unresolved, 1);
    let run = only_run(&r);
    assert_eq!(run.state, RunState::Failed);
    assert_eq!(run.failure.unwrap().code, FailureCode::DecisionExpired);
    assert!(r.sim.run(r.mem.load_context(&id)).unwrap().is_none());
    assert_eq!(
        detail(&r, AuditKind::DecisionExpired),
        vec!["interrupted_24h"]
    );
    // Idempotent.
    assert_eq!(r.sim.run(r.engine.prune()).unwrap().failed_unresolved, 0);
}

#[test]
fn a_run_parked_for_confirmation_before_a_restart_is_ended_after_24_hours() {
    let mut cfg = EngineConfig::default();
    cfg.max_prints_per_run = 1;
    let mut r = rig_with(cfg, FakeAction::new("http_request"), true);
    r.put(&webhook_flow(json!([print_step("p1"), print_step("p2")])));
    r.submit(event(1, 1, "id:1"));
    r.work();
    r.restart();
    assert_eq!(recover(&r).interrupted, 1);
    let id = only_run(&r).id;
    r.clock
        .set_wall(Timestamp::from_millis(T0 + 25 * 3600 * 1000));
    assert_eq!(r.sim.run(r.engine.prune()).unwrap().failed_unresolved, 1);
    assert!(r.sim.run(r.mem.load_context(&id)).unwrap().is_none());
}

#[test]
fn the_claim_outlives_an_interrupted_run_so_a_late_redelivery_starts_nothing() {
    let mut r = rig();
    r.put(&two_step_flow());
    crash_in_http(&mut r);
    assert_eq!(recover(&r).interrupted, 1);
    // A prune that would remove every claim (a cutoff far in the future) must keep the
    // claim of a run that is not finished.
    let far = Timestamp::from_millis(T0 + 400 * DAY_MS);
    let rep = r
        .sim
        .run(
            r.mem
                .prune(PruneCutoffs::new().claims_before(far).applied_before(far)),
        )
        .unwrap();
    assert_eq!((rep.claims, rep.applied), (0, 0));
    r.restart();
    let again = r.submit(event(7, 1, "id:7"));
    assert_eq!(again[0].outcome, DeliveryOutcome::Duplicate);
    r.work();
    assert_eq!(r.runs().len(), 1);
    assert_eq!(r.http.calls().len(), 1);
    assert_eq!(r.fake_print.batches(), 0);
    // After the 24-hour end the claim is still there (7 days), so the order still starts
    // no second run.
    r.clock
        .set_wall(Timestamp::from_millis(T0 + 25 * 3600 * 1000));
    assert_eq!(r.sim.run(r.engine.prune()).unwrap().failed_unresolved, 1);
    let late = r.submit(event(7, 1, "id:7"));
    assert_eq!(late[0].outcome, DeliveryOutcome::Duplicate);
    assert_eq!(r.runs().len(), 1);
}

#[test]
fn recover_does_not_touch_a_run_an_intake_call_is_still_enqueueing() {
    // The intake call has claimed the run (stored `Queued`, no context yet) and is paused
    // before it enqueues it; `recover` runs in that window.
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    r.store
        .yield_after_claim
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (d, rep) = r.sim.run_both(
        async { r.engine.submit(event(1, 1, "id:1")).await.unwrap() },
        r.engine.recover(),
    );
    let rep = rep.unwrap();
    assert_eq!(
        (rep.interrupted, rep.resumed, rep.failed),
        (0, 0, 0),
        "{rep:?}"
    );
    assert_eq!(d[0].outcome, DeliveryOutcome::Accepted);
    r.work();
    let run = only_run(&r);
    assert_eq!(run.state, RunState::Succeeded);
    assert!(detail(&r, AuditKind::NeedsDecision).is_empty());
    assert_eq!(r.fake_print.batches(), 1);
}

/// A store fault during `recover` defers the run (nothing about it changes); a later call
/// resumes it, once, and the extra calls start nothing over. The daemon relies on this to ask
/// again until no run is deferred.
#[test]
fn a_run_deferred_by_recover_is_resumed_once_by_a_later_call() {
    let probe = rig();
    probe.put(&webhook_flow(json!([print_step("p")])));
    probe.submit(event(1, 1, "id:1"));
    let mut probe = probe;
    probe.restart();
    probe.store.gate.reset_count();
    recover(&probe);
    let calls = probe.store.gate.calls();
    assert!(calls > 2, "recovery makes store calls");

    let mut deferred_cases = 0;
    for at in 0..calls {
        for mode in [FaultMode::ErrBefore, FaultMode::ErrAfter] {
            let mut r = rig();
            r.put(&webhook_flow(json!([print_step("p")])));
            r.submit(event(1, 1, "id:1"));
            r.restart();
            r.store.gate.arm(at, mode);
            let first = r.sim.run(r.engine.recover());
            r.store.gate.disarm();
            let Ok(first) = first else {
                continue; // a failure that is not deferred: start-up stops, not this test
            };
            if first.deferred == 0 {
                continue;
            }
            deferred_cases += 1;
            let label = format!("fault at store call {at} {mode:?}");
            let second = recover(&r);
            let third = recover(&r);
            assert_eq!(
                (second.deferred, third.deferred, third.resumed),
                (0, 0, 0),
                "{label}"
            );
            let resumed = first.resumed + second.resumed + third.resumed;
            if mode == FaultMode::ErrBefore {
                assert_eq!(resumed, 1, "{label}: resumed once in all");
            } else {
                assert!(resumed <= 1, "{label}: never resumed twice");
            }
            r.work();
            assert_eq!(only_run(&r).state, RunState::Succeeded, "{label}");
            assert_eq!(r.fake_print.batches(), 1, "{label}: printed once");
        }
    }
    assert!(deferred_cases > 0, "no store fault deferred the run");
}

/// A run the engine let go of because the store refused for good stays unfinished in the
/// store. A later `recover` call of the same engine (the daemon asks again while runs are
/// deferred) must not take it up; a new engine does, as before.
#[test]
fn recover_again_skips_a_run_the_engine_let_go_of() {
    let mut r = idem_rig();
    r.put(&two_step_flow());
    r.store
        .context_corrupt
        .store(true, std::sync::atomic::Ordering::SeqCst);
    r.submit(event(1, 1, "id:1"));
    r.work();
    r.store
        .context_corrupt
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(r.engine.live(), 0, "the engine let go of the run");
    let held = only_run(&r).state;
    assert!(
        matches!(held, RunState::Queued | RunState::Running),
        "{held:?}"
    );
    let calls = r.http.calls().len();
    let rep = recover(&r);
    assert_eq!(
        (rep.resumed, rep.interrupted, rep.failed, rep.deferred),
        (0, 0, 0, 0),
        "{rep:?}"
    );
    r.work();
    assert_eq!(r.http.calls().len(), calls, "nothing ran again");
    assert_eq!(only_run(&r).state, held);
    // A new engine takes the run up, as at any restart.
    r.restart();
    let rep = recover(&r);
    assert_eq!(rep.resumed + rep.interrupted, 1, "{rep:?}");
}
