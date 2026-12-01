//! The schedule trigger: ticks on a fixed grid, catch-up once (FL-43, RR-28), plus the
//! revision and output-size rules the same package owns.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use reyin_flow::engine::EngineConfig;
use reyin_flow::testing::{FakeAction, FakeOutcome, ManualClock, RecordingSink};
use reyin_flow::*;
use serde_json::json;

const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

fn grid(ms: i64, every: i64) -> i64 {
    ms.div_euclid(every) * every
}

fn source(clock: &ManualClock, every: u32, since: Option<i64>) -> ScheduleSource {
    ScheduleSource::new(
        Arc::new(clock.clone()),
        FlowId::parse("tick").unwrap(),
        every,
        since.map(Timestamp::from_millis),
    )
    .unwrap()
}

#[test]
fn schedule_ticks() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let s = source(&clock, 60, None);
    let sim = Sim::new(&clock);
    let sink = RecordingSink::new();
    assert_eq!(sim.run(s.tick(&sink)), TickResult::NotDue);
    let mut seen = Vec::new();
    for _ in 0..3 {
        clock.advance(s.next_delay());
        match sim.run(s.tick(&sink)) {
            TickResult::Delivered(t) => seen.push(t),
            other => panic!("{other:?}"),
        }
        assert_eq!(sim.run(s.tick(&sink)), TickResult::NotDue, "never twice");
    }
    // On the grid, one minute apart, none missed.
    let first = grid(T0, MIN) + MIN;
    assert_eq!(
        seen.iter()
            .map(|t| t.instant.as_millis())
            .collect::<Vec<_>>(),
        vec![first, first + MIN, first + 2 * MIN]
    );
    assert!(seen.iter().all(|t| t.missed == 0));
    let ev = sink.events();
    assert_eq!(
        ev[0].dedupe_key.as_deref(),
        Some(&*format!("schedule:{first}"))
    );
    assert_eq!(ev[0].topic.as_deref(), Some("tick"));
    assert_eq!(ev[0].kind, TriggerKind::Schedule);
    assert!(!ev[0].untrusted_values);
}

#[test]
fn schedule_after_outage_runs_once() {
    // Down for 5,000 ticks: one tick for the latest, saying how many it stands for.
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let sim = Sim::new(&clock);
    let sink = RecordingSink::new();
    let s = source(&clock, 60, Some(T0));
    clock.advance(Duration::from_secs(60 * 5000));
    let TickResult::Delivered(t) = sim.run(s.tick(&sink)) else {
        panic!("a tick is due");
    };
    assert_eq!(t.instant.as_millis(), grid(T0 + 5000 * MIN, MIN));
    assert_eq!(t.missed, 4999);
    assert_eq!(sim.run(s.tick(&sink)), TickResult::NotDue);
    assert_eq!(sink.events().len(), 1);
}

#[test]
fn schedule_without_history_does_not_catch_up() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let s = source(&clock, 3600, None);
    assert!(s.due().is_none());
}

#[test]
fn schedule_never_repeats_across_a_restart_or_a_clock_step_back() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let sim = Sim::new(&clock);
    let sink = RecordingSink::new();
    let s = source(&clock, 60, None);
    clock.advance(s.next_delay());
    let TickResult::Delivered(t) = sim.run(s.tick(&sink)) else {
        panic!()
    };
    // A restarted source that is told the last tick it saw offers nothing.
    let s2 = source(&clock, 60, Some(t.instant.as_millis()));
    assert_eq!(sim.run(s2.tick(&sink)), TickResult::NotDue);
    // The wall clock steps back an hour: nothing is offered, nothing repeats.
    clock.set_wall(Timestamp::from_millis(T0 - 3_600_000));
    assert_eq!(sim.run(s.tick(&sink)), TickResult::NotDue);
    assert_eq!(sink.events().len(), 1);
}

#[test]
fn a_tick_the_engine_could_not_take_is_offered_again_not_lost() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let sim = Sim::new(&clock);
    let sink = RecordingSink::new();
    let s = source(&clock, 60, None);
    clock.advance(s.next_delay());
    let busy = |o| {
        vec![Delivery::new(
            FlowId::parse("tick").unwrap(),
            1,
            o,
            Timestamp::from_millis(T0),
        )]
    };
    sink.push_result(Ok(busy(DeliveryOutcome::Busy)));
    sink.push_result(Ok(busy(DeliveryOutcome::Paused)));
    sink.push_result(Err(FlowError::Busy { retry_after: None }));
    for _ in 0..3 {
        assert!(matches!(sim.run(s.tick(&sink)), TickResult::Retry(_)));
    }
    assert!(matches!(sim.run(s.tick(&sink)), TickResult::Delivered(_)));
    let keys: Vec<_> = sink.events().iter().map(|e| e.dedupe_key.clone()).collect();
    assert_eq!(keys.len(), 4);
    assert!(
        keys.iter().all(|k| *k == keys[0]),
        "the same tick every time"
    );
}

#[test]
fn the_interval_is_checked() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    for bad in [0, 59, 604_801] {
        assert!(
            ScheduleSource::new(
                Arc::new(clock.clone()),
                FlowId::parse("tick").unwrap(),
                bad,
                None
            )
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn the_run_loop_fires_on_the_virtual_clock_and_stops() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let sim = Sim::new(&clock);
    let sink = RecordingSink::new();
    let s = source(&clock, 60, None);
    let (cancel, token) = CancelSource::new();
    sim.run_both(s.run(&sink, &token), async {
        until(|| sink.events().len() >= 3).await;
        cancel.cancel();
    });
    let ev = sink.events();
    assert_eq!(ev.len(), 3);
    assert_ne!(ev[0].dedupe_key, ev[1].dedupe_key);
}

#[test]
fn a_source_refuses_a_trigger_it_was_not_made_for() {
    let clock = ManualClock::new(Timestamp::from_millis(T0));
    let sim = Sim::new(&clock);
    let s = source(&clock, 60, None);
    let sink: Arc<dyn TriggerSink> = Arc::new(RecordingSink::new());
    let other = TriggerSpec::Schedule { every_secs: 120 };
    assert!(sim.run(s.subscribe(&other, Arc::clone(&sink))).is_err());
    let own = TriggerSpec::Schedule { every_secs: 60 };
    assert!(sim.run(s.subscribe(&own, sink)).is_ok());
}

fn schedule_flow() -> serde_json::Value {
    json!({"format": "reyin-flow", "format_version": 1, "id": "tick", "name": "Tick",
        "revision": 1, "trigger": {"kind": "schedule", "every_secs": 60},
        "steps": [{"id": "s", "kind": "set_variable", "params": {"name": "x", "value": "1"}}]})
}

#[test]
fn a_scheduled_flow_runs_once_per_tick_and_a_replayed_tick_is_a_duplicate() {
    let r = rig();
    r.put(&schedule_flow());
    let s = source(&r.clock, 60, Some(T0));
    r.clock.advance(Duration::from_secs(600));
    let TickResult::Delivered(t) = r.sim.run(s.tick(&r.engine)) else {
        panic!()
    };
    r.work();
    let runs = r.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Succeeded);
    // The same tick again (a restart that forgot it) claims nothing new.
    let again = r.submit(
        TriggerEvent::new(
            EventSource::Schedule,
            TriggerKind::Schedule,
            json!({}),
            Timestamp::from_millis(T0),
        )
        .with_topic("tick")
        .with_dedupe_key(&format!("schedule:{}", t.instant.as_millis())),
    );
    assert_eq!(again[0].outcome, DeliveryOutcome::Duplicate);
    assert_eq!(r.runs().len(), 1);
}

// ---------------------------------------------------------------------------------------
// Revisions: the current one and the previous one only.

#[test]
fn a_run_keeps_its_revision_and_only_the_previous_one_stays() {
    let r = rig();
    let mut f = webhook_flow(json!([print_step("p")]));
    r.put(&f);
    let first = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(first.revision, 1);
    for rev in [2, 3] {
        f["revision"] = json!(rev);
        let d = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap();
        r.sim.run(r.flows.put_revision(d, &Actor::System)).unwrap();
    }
    // Revision 1 is gone, 2 and 3 stay; the record of the old run still says 1.
    assert!(r.sim.run(r.flows.get(&fid(), Some(1))).unwrap().is_none());
    assert!(r.sim.run(r.flows.get(&fid(), Some(2))).unwrap().is_some());
    assert_eq!(r.run_info(&first.id).revision, 1);
    // A new revision starts disabled: nothing runs until it is enabled again.
    assert_eq!(
        r.submit(event(2, 1, "id:2"))[0].outcome,
        DeliveryOutcome::Disabled
    );
}

#[test]
fn a_running_run_is_not_changed_by_a_new_revision() {
    let mut r = rig_with(
        EngineConfig::default(),
        FakeAction::new("http_request").idempotent(true).attempts(3),
        true,
    );
    let mut f = webhook_flow(json!([http_step("call"), print_step("p")]));
    r.put(&f);
    r.http.push(FakeOutcome::Stall);
    r.submit(event(1, 1, "id:1"));
    let _ = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    // Revision 2 changes the print template; the crashed run still resumes as revision 1.
    f["revision"] = json!(2);
    f["steps"][1]["params"]["data"] = json!({"sku": "CHANGED"});
    let d = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap();
    r.sim.run(r.flows.put_revision(d, &Actor::System)).unwrap();
    r.restart();
    assert_eq!(r.sim.run(r.engine.recover()).unwrap().resumed, 1);
    r.work();
    assert_eq!(
        r.fake_print.transcript()[0]["rows"][0]["sku"],
        json!("SKU-1")
    );
}

#[test]
fn recover_fails_a_run_whose_revision_was_dropped() {
    let mut r = rig();
    let mut f = webhook_flow(json!([http_step("call")]));
    r.put(&f);
    r.http.push(FakeOutcome::Stall);
    r.submit(event(1, 1, "id:1"));
    let _ = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || !r.http.calls().is_empty());
    for rev in [2, 3] {
        f["revision"] = json!(rev);
        let d = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap();
        r.sim.run(r.flows.put_revision(d, &Actor::System)).unwrap();
    }
    r.restart();
    let rep = r.sim.run(r.engine.recover()).unwrap();
    assert_eq!(rep.failed, 1);
    assert_eq!(
        r.runs()[0].failure.as_ref().unwrap().code,
        FailureCode::Internal
    );
}

// ---------------------------------------------------------------------------------------
// `OutputTooLarge`.

#[test]
fn output_too_large() {
    let r = rig();
    r.put(&manual_flow(json!([http_step("big"), print_step("p")])));
    // 300 KiB of text from a step: over the 256 KiB kept-output limit.
    r.http
        .push(FakeOutcome::Ok(json!({"body": "x".repeat(300 * 1024)})));
    let h = r
        .sim
        .run(
            r.engine
                .run_manual(&fid(), json!({"sku": "A"}), RunMode::Live, Actor::System),
        )
        .unwrap();
    r.work();
    let info = r.sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.failure.unwrap().code, FailureCode::OutputTooLarge);
    assert_eq!(r.fake_print.batches(), 0, "the next step never ran");
    // Nothing large reached the record or the (now deleted) context.
    assert!(format!("{:?}", info.steps).len() < 4096);
    assert!(r.sim.run(r.mem.load_context(&info.id)).unwrap().is_none());
}
