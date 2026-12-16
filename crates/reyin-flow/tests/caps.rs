//! Host-owned print caps, the per-event ceiling, the source bucket, the pause and the
//! quarantine, confirmation, auto-start and dry runs (FL-29, FL-51, FL-53, FL-63 to FL-65,
//! FL-72, DRV-9).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::*;
use reyin_flow::engine::EngineConfig;
use reyin_flow::testing::FakeAction;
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

fn copies_step(id: &str, n: u64) -> Value {
    let mut s = print_step(id);
    s["params"]["copies"] = json!(n);
    s
}

fn batch_step(id: &str) -> Value {
    json!({"id": id, "kind": "run_batch", "params": {
        "template": "lab", "printer": "lp", "rows": "trigger.payload.lines",
        "mapping": {"sku": "{{ item.sku }}"}}})
}

fn lines(n: usize) -> Value {
    Value::Array((0..n).map(|i| json!({"sku": format!("S{i}")})).collect())
}

fn cfg() -> EngineConfig {
    EngineConfig::default()
}

fn rig_cfg(c: EngineConfig) -> Rig {
    rig_with(c, FakeAction::new("http_request"), true)
}

/// A webhook event with `n` order lines.
fn ev_lines(order: u64, n: usize) -> TriggerEvent {
    let mut e = event(order, 1, &format!("id:{order}"));
    e.payload = json!({"id": order, "v": 1, "sku": "S", "lines": lines(n)});
    e
}

fn manual(r: &Rig, mode: RunMode) -> RunInfo {
    let h = r
        .sim
        .run(
            r.engine
                .run_manual(&fid(), json!({"sku": "A"}), mode, Actor::System),
        )
        .unwrap();
    r.work();
    r.sim.run(h.wait()).unwrap()
}

fn details(r: &Rig, kind: AuditKind) -> Vec<&'static str> {
    r.audit()
        .iter()
        .filter(|a| a.kind == kind)
        .filter_map(|a| a.detail)
        .collect()
}

// ---- FL-72: defaults ---------------------------------------------------------------------

#[test]
fn defaults_match_host_config_table() {
    let c = EngineConfig::default();
    assert_eq!(c.max_prints_per_run, 100);
    assert_eq!(c.max_labels_per_event, 4);
    assert_eq!(c.max_labels_per_flow_per_day, 300);
    assert_eq!(c.max_labels_per_day_global, 500);
    assert_eq!(c.source_bucket_burst, 20);
    assert_eq!(c.source_bucket_refill_per_hour, 60);
    assert!(c.auto_start_flows.is_empty());
    assert!(!c.start_paused);
}

#[test]
fn host_values_are_clamped_to_their_ranges() {
    // A flow whose single step prints 101 labels can never pass a per-event ceiling that
    // was configured above 100.
    let mut c = cfg();
    c.max_labels_per_event = 5000;
    c.max_prints_per_run = 5000;
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([batch_step("b")])));
    let info = r.deliver_and_run(ev_lines(1, 101));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
}

// ---- FL-63: the per-event ceiling, counted after encoding --------------------------------

#[test]
fn per_event_ceiling_counts_quantity() {
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("p", 5)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_event_ceiling"]);
    // Four labels are fine.
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("p", 4)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 4);
}

#[test]
fn ceiling_counts_rows_of_a_batch_and_steps_of_a_run_together() {
    let r = rig();
    r.put(&webhook_flow(json!([batch_step("b")])));
    let info = r.deliver_and_run(ev_lines(1, 5));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_event_ceiling"]);

    // Two steps of one event add up: 3 + 2 labels is over 4, and the second does not print.
    let r = rig();
    r.put(&webhook_flow(json!([
        copies_step("a", 3),
        copies_step("b", 2)
    ])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(info.steps[0].state, StepState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn in_command_copies_counted() {
    let r = rig();
    // A copy count carried inside the printer command: each requested label is 3 on paper.
    r.fake_print.copies_in_command_for("lab", 3);
    r.put(&webhook_flow(json!([copies_step("p", 2)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(
        info.state,
        RunState::AwaitingConfirmation,
        "6 physical labels"
    );
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(r.ledger(), 0);

    let r = rig();
    r.fake_print.copies_in_command_for("lab", 3);
    r.put(&webhook_flow(json!([copies_step("p", 1)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 3, "the run counts what the driver reported");
    assert_eq!(r.ledger(), 3);
}

#[test]
fn over_ceiling_prints_nothing() {
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("p", 9)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.start_calls(), 0, "not even a start call");
    assert_eq!(r.ledger(), 0, "no reservation was made");
    assert!(details(&r, AuditKind::RunAwaitingConfirmation).contains(&"over_event_ceiling"));
}

#[test]
fn unknown_physical_count_fails_closed() {
    let r = rig();
    r.fake_print.hide_counts_on("lp");
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.failure.unwrap().code, FailureCode::PrintCountUnknown);
    assert_eq!(r.fake_print.start_calls(), 0);
    assert_eq!(r.ledger(), 0);
}

// ---- FL-29: per run, per flow per day, global per day ------------------------------------

fn wide() -> EngineConfig {
    let mut c = cfg();
    c.max_labels_per_event = 100;
    c
}

#[test]
fn print_cap_run() {
    let mut c = wide();
    c.max_prints_per_run = 3;
    let r = rig_cfg(c);
    r.put(&manual_flow(json!([
        copies_step("a", 2),
        copies_step("b", 2)
    ])));
    let info = manual(&r, RunMode::Live);
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_run_cap"]);
}

#[test]
fn print_cap_no_partial() {
    let mut c = wide();
    c.max_prints_per_run = 2;
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([batch_step("b")])));
    let info = r.deliver_and_run(ev_lines(1, 3));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0, "nothing is partly printed");
    assert_eq!(r.fake_print.start_calls(), 0);
}

#[test]
fn print_cap_day_window() {
    let mut c = wide();
    c.max_labels_per_flow_per_day = 3;
    let r = rig_cfg(c);
    r.put(&manual_flow(json!([copies_step("a", 2)])));
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
    // 2 + 2 > 3: the second run waits for a person.
    let second = manual(&r, RunMode::Live);
    assert_eq!(second.state, RunState::AwaitingConfirmation);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_flow_day_cap"]);
    assert_eq!(r.fake_print.batches(), 1);
    // The window slides on the virtual clock: 23 hours later the first run still counts.
    r.clock.advance(Duration::from_secs(23 * 3600));
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
    // After 24 hours it does not.
    r.clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
}

#[test]
fn print_cap_global_day() {
    let mut c = wide();
    c.max_labels_per_day_global = 3;
    let r = rig_cfg(c);
    r.put(&manual_flow(json!([copies_step("a", 2)])));
    let mut other = manual_flow(json!([copies_step("a", 2)]));
    other["id"] = json!("other-flow");
    r.put(&other);
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
    let h = r
        .sim
        .run(r.engine.run_manual(
            &FlowId::parse("other-flow").unwrap(),
            json!({"sku": "A"}),
            RunMode::Live,
            Actor::System,
        ))
        .unwrap();
    r.work();
    let info = r.sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_day_cap"]);
}

/// FF-14: a file cap lowers the host cap and never raises it; a file value above the host value
/// is clamped (the host value binds) and is not an error; a value outside the file's own range
/// stays `out_of_range`.
#[test]
fn file_caps_clamped_to_host() {
    // The file asks for less per day than the host: it is honoured.
    let r = rig_cfg(wide());
    let mut f = manual_flow(json!([copies_step("a", 2)]));
    f["limits"] = json!({"max_prints_per_day": 3});
    r.put(&f);
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
    assert_eq!(details(&r, AuditKind::CapHit), ["over_flow_day_cap"]);

    // The file asks for less per run than the host: honoured (the host allows 100).
    let r = rig_cfg(wide());
    let mut f = manual_flow(json!([copies_step("a", 2), copies_step("b", 2)]));
    f["limits"] = json!({"max_prints_per_run": 3});
    r.put(&f);
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
    assert_eq!(details(&r, AuditKind::CapHit), ["over_run_cap"]);

    // The file asks for more per day than the host: clamped to the host value. The file value
    // is valid (it parses and is stored as written); the host's value binds.
    let mut c = wide();
    c.max_labels_per_flow_per_day = 1;
    let r = rig_cfg(c);
    let mut f = manual_flow(json!([copies_step("a", 2)]));
    f["limits"] = json!({"max_prints_per_day": 300});
    assert!(parse_flow(&serde_json::to_vec(&f).unwrap()).is_ok());
    let id = r.put(&f);
    use FlowStore as _;
    let stored = r.sim.run(r.flows.get(&id, None)).unwrap().unwrap();
    assert_eq!(stored.def.limits.unwrap().max_prints_per_day, Some(300));
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
    assert_eq!(details(&r, AuditKind::CapHit), ["over_flow_day_cap"]);

    // The same for the per-run cap: the file says 100, the host 3.
    let mut c = wide();
    c.max_prints_per_run = 3;
    let r = rig_cfg(c);
    let mut f = manual_flow(json!([copies_step("a", 2), copies_step("b", 2)]));
    f["limits"] = json!({"max_prints_per_run": 100});
    r.put(&f);
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
    assert_eq!(details(&r, AuditKind::CapHit), ["over_run_cap"]);
    // A file value equal to the host value is the same cap.
    let mut c = wide();
    c.max_prints_per_run = 4;
    let r = rig_cfg(c);
    let mut f = manual_flow(json!([copies_step("a", 2), copies_step("b", 2)]));
    f["limits"] = json!({"max_prints_per_run": 4});
    r.put(&f);
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);

    // Outside the file's own ranges is an error, never a clamp: R50 (the withdrawn hourly cap)
    // is an unknown field; zero and values above the file ranges are `out_of_range`.
    let issue = |limits: Value| {
        let mut f = manual_flow(json!([copies_step("a", 1)]));
        f["limits"] = limits;
        let issues = parse_flow(&serde_json::to_vec(&f).unwrap()).unwrap_err();
        (issues[0].code.as_str(), issues[0].pointer.clone())
    };
    assert_eq!(
        issue(json!({"max_prints_per_hour": 5})),
        ("unknown_field", "/limits/max_prints_per_hour".to_owned())
    );
    assert_eq!(
        issue(json!({"max_prints_per_day": 301})),
        ("out_of_range", "/limits/max_prints_per_day".to_owned())
    );
    assert_eq!(
        issue(json!({"max_prints_per_run": 101})),
        ("out_of_range", "/limits/max_prints_per_run".to_owned())
    );
    assert_eq!(
        issue(json!({"max_prints_per_run": 0})),
        ("out_of_range", "/limits/max_prints_per_run".to_owned())
    );
}

// ---- confirmation ------------------------------------------------------------------------

/// A flow whose first step breaks the ceiling (5 labels) and whose second is small.
fn awaiting(r: &Rig) -> RunId {
    r.put(&webhook_flow(json!([
        copies_step("a", 5),
        copies_step("b", 1)
    ])));
    let d = r.submit(event(1, 1, "id:1"));
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    id
}

/// What a person does: release the connection the cap hit quarantined, then confirm.
fn release_and_confirm(r: &Rig, id: &RunId) {
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.sim.run(r.engine.confirm_run(id, owner())).unwrap();
    r.work();
}

#[test]
fn confirm_covers_only_the_breaching_step() {
    let r = rig();
    let id = awaiting(&r);
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, Actor::System)),
        Err(FlowError::Forbidden)
    ));
    release_and_confirm(&r, &id);
    // Step a printed its 5 labels. Step b would make 6 in one event: checked again, held again.
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(info.steps[0].state, StepState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(r.ledger(), 5, "a confirmed step is still counted");
    assert_eq!(
        details(&r, AuditKind::CapHit),
        ["over_event_ceiling", "over_event_ceiling"]
    );
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::RunConfirmed));
    // A second confirmation (after the release it needs) covers step b and finishes.
    release_and_confirm(&r, &id);
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 6);
    assert_eq!(r.fake_print.batches(), 2);
    assert_eq!(r.ledger(), 6);
}

#[test]
fn a_confirmation_does_not_cover_a_bigger_later_step() {
    // The person saw 5 labels. A second step of 5,000 rows is a new decision.
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("a", 5), batch_step("b")])));
    let mut ev = ev_lines(1, 100);
    ev.payload["lines"] = lines(100);
    let d = r.submit(ev);
    r.work();
    let id = d[0].run.clone().unwrap();
    release_and_confirm(&r, &id);
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(info.steps[0].state, StepState::Succeeded);
    assert!(
        info.steps
            .get(1)
            .is_none_or(|s| s.state != StepState::Succeeded)
    );
    assert_eq!(r.fake_print.batches(), 1, "the big step printed nothing");
}

#[test]
fn confirmed_run_still_bound_by_global_day() {
    let mut c = cfg();
    c.max_labels_per_day_global = 4;
    let r = rig_cfg(c);
    let id = awaiting(&r);
    release_and_confirm(&r, &id);
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
    assert!(details(&r, AuditKind::CapHit).contains(&"over_day_cap"));
}

#[test]
fn confirm_refused_while_connection_quarantined() {
    let r = rig();
    let id = awaiting(&r);
    assert_eq!(r.engine.quarantined(), ["shop"]);
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, owner())),
        Err(FlowError::Quarantined)
    ));
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
}

#[test]
fn quarantine_after_confirm_stops_remaining_prints() {
    let r = rig();
    let id = awaiting(&r);
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
    r.sim.run(r.engine.quarantine(&shop(), owner())).unwrap();
    r.work();
    assert_eq!(
        r.fake_print.batches(),
        0,
        "the switch a person closed holds"
    );
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
}

#[test]
fn a_confirmed_step_of_an_auto_start_flow_stays_pending() {
    let mut c = cfg();
    c.auto_start_flows.insert("order-labels".to_owned());
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([copies_step("a", 5)])));
    let d = r.submit(event(1, 1, "id:1"));
    r.work();
    let id = d[0].run.clone().unwrap();
    release_and_confirm(&r, &id);
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.fake_print.last_flags(), Some((true, true)));
}

#[test]
fn confirmation_is_for_that_run_only() {
    let r = rig();
    let id = awaiting(&r);
    release_and_confirm(&r, &id);
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    let d = r.submit(event(2, 1, "id:2"));
    r.work();
    assert_eq!(
        r.run_info(&d[0].run.clone().unwrap()).state,
        RunState::AwaitingConfirmation
    );
}

#[test]
fn confirm_run_refused_while_paused() {
    let r = rig();
    let id = awaiting(&r);
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, owner())),
        Err(FlowError::Paused)
    ));
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    r.sim.run(r.engine.resume_all(owner())).unwrap();
    r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
    r.work();
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn confirm_unknown_run_is_refused() {
    let r = rig();
    let id = RunId::parse("run-nope").unwrap();
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, owner())),
        Err(FlowError::UnknownRun)
    ));
}

#[test]
fn a_cap_hit_does_not_stop_a_manual_run() {
    // The hit quarantines the connection that caused it; a manual run is another source.
    let r = rig();
    r.put(&manual_flow(json!([copies_step("a", 1)])));
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
}

// ---- FL-51 / FL-72: auto start -----------------------------------------------------------

#[test]
fn automation_batch_starts_pending() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    assert_eq!(
        r.deliver_and_run(event(1, 1, "id:1")).state,
        RunState::Succeeded
    );
    assert_eq!(r.fake_print.last_flags(), Some((true, true)));
}

#[test]
fn auto_start_within_cap() {
    let mut c = cfg();
    c.auto_start_flows.insert("order-labels".to_owned());
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([print_step("p")])));
    assert_eq!(
        r.deliver_and_run(event(1, 1, "id:1")).state,
        RunState::Succeeded
    );
    // untrusted stays true; the batch is started, not pending.
    assert_eq!(r.fake_print.last_flags(), Some((true, false)));
}

#[test]
fn auto_start_daily_cap_applies() {
    let mut c = wide();
    c.auto_start_flows.insert("order-labels".to_owned());
    c.max_labels_per_flow_per_day = 1;
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([print_step("p")])));
    assert_eq!(
        r.deliver_and_run(event(1, 1, "id:1")).state,
        RunState::Succeeded
    );
    let second = r.deliver_and_run(event(2, 1, "id:2"));
    assert_eq!(second.state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 1, "the capped run created no batch");
}

#[test]
fn auto_start_flow_bound_by_all_caps() {
    // Per event, per run, per flow day and global day all stop an auto-start flow too.
    type Set = fn(&mut EngineConfig);
    let cases: [(&str, Set); 4] = [
        ("over_event_ceiling", |c| c.max_labels_per_event = 1),
        ("over_run_cap", |c| {
            c.max_labels_per_event = 100;
            c.max_prints_per_run = 1;
        }),
        ("over_flow_day_cap", |c| {
            c.max_labels_per_event = 100;
            c.max_labels_per_flow_per_day = 1;
        }),
        ("over_day_cap", |c| {
            c.max_labels_per_event = 100;
            c.max_labels_per_day_global = 1;
        }),
    ];
    for (why, set) in cases {
        let mut c = cfg();
        c.auto_start_flows.insert("order-labels".to_owned());
        set(&mut c);
        let r = rig_cfg(c);
        r.put(&webhook_flow(json!([copies_step("p", 2)])));
        let info = r.deliver_and_run(event(1, 1, "id:1"));
        assert_eq!(info.state, RunState::AwaitingConfirmation, "{why}");
        assert_eq!(details(&r, AuditKind::CapHit), [why]);
        assert_eq!(r.fake_print.batches(), 0, "{why}");
    }
}

// ---- FL-64: the source bucket ------------------------------------------------------------

fn bucket_cfg(burst: u32, per_hour: u32) -> EngineConfig {
    let mut c = wide();
    c.source_bucket_burst = burst;
    c.source_bucket_refill_per_hour = per_hour;
    c
}

#[test]
fn source_bucket_defers_event() {
    // Burst 2, one label per minute: the third label waits a minute on the virtual clock.
    let r = rig_cfg(bucket_cfg(2, 60));
    r.put(&webhook_flow(json!([
        print_step("a"),
        print_step("b"),
        print_step("c")
    ])));
    let start = r.clock.now();
    let d = r.submit(event(1, 1, "id:1"));
    // Stop the worker as soon as the second label printed: the third has not.
    let cut = r
        .sim
        .run_until_crash(r.engine.run_until_idle(), || r.fake_print.batches() == 2);
    assert!(cut.is_none());
    assert_eq!(r.clock.now(), start, "no time has passed for the first two");
    r.work();
    let info = r.run_info(&d[0].run.clone().unwrap());
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 3);
    let waited = r.clock.now().as_millis() - start.as_millis();
    assert!(
        waited >= 60_000,
        "not printed ahead of the refill: {waited} ms"
    );
}

#[test]
fn bucket_refills_on_virtual_clock() {
    let r = rig_cfg(bucket_cfg(1, 60));
    r.put(&webhook_flow(json!([print_step("a")])));
    assert_eq!(
        r.deliver_and_run(event(1, 1, "id:1")).state,
        RunState::Succeeded
    );
    let t0 = r.clock.now();
    // The bucket is empty: the next event's label comes a minute later, not before.
    assert_eq!(
        r.deliver_and_run(event(2, 1, "id:2")).state,
        RunState::Succeeded
    );
    assert!(r.clock.now().as_millis() - t0.as_millis() >= 60_000);
    // After an hour of quiet the bucket is full again (burst 1): no wait at all.
    r.clock.advance(Duration::from_secs(3600));
    let t1 = r.clock.now();
    assert_eq!(
        r.deliver_and_run(event(3, 1, "id:3")).state,
        RunState::Succeeded
    );
    assert_eq!(r.clock.now(), t1);
}

#[test]
fn a_label_count_above_the_burst_waits_for_a_person() {
    let mut c = bucket_cfg(2, 60);
    c.max_labels_per_event = 4;
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([copies_step("a", 3)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_bucket_burst"]);
    assert_eq!(r.fake_print.batches(), 0);
}

// ---- FL-65: pause and quarantine ---------------------------------------------------------

#[test]
fn auto_quarantine_after_three_empty_buckets() {
    // Burst 1, one label per second: steps 2, 3 and 4 each find the bucket empty.
    let r = rig_cfg(bucket_cfg(1, 3600));
    r.put(&webhook_flow(json!([
        print_step("a"),
        print_step("b"),
        print_step("c"),
        print_step("d")
    ])));
    let d = r.submit(event(1, 1, "id:1"));
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 3);
    assert_eq!(r.engine.quarantined(), ["shop"]);
    assert_eq!(
        details(&r, AuditKind::ConnectionQuarantined),
        ["bucket_empty_3x"]
    );
    // The connection still records deliveries, as quarantined, and prints nothing.
    let again = r.submit(event(2, 1, "id:2"));
    assert_eq!(again[0].outcome, DeliveryOutcome::Quarantined);
    assert!(again[0].run.is_none());
    r.work();
    assert_eq!(r.fake_print.batches(), 3);
    // Releasing is local; the held run goes on where it stopped, with the same keys.
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.work();
    let info = r.run_info(&id);
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 4);
}

#[test]
fn quarantined_records_but_does_not_print() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    r.sim
        .run(r.engine.quarantine(&shop(), Actor::System))
        .unwrap();
    let d = r.submit(event(1, 1, "id:1"));
    assert_eq!(d[0].outcome, DeliveryOutcome::Quarantined);
    r.work();
    assert_eq!(r.runs().len(), 0, "nothing was claimed");
    assert_eq!(r.fake_print.batches(), 0);
    // The host offers the same event after the release and it runs.
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    assert_eq!(
        r.deliver_and_run(event(1, 1, "id:1")).state,
        RunState::Succeeded
    );
}

#[test]
fn a_cap_hit_quarantines_the_connection() {
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("p", 9)])));
    r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(r.engine.quarantined(), ["shop"]);
    assert_eq!(details(&r, AuditKind::ConnectionQuarantined), ["cap_hit"]);
    let d = r.submit(event(2, 1, "id:2"));
    assert_eq!(d[0].outcome, DeliveryOutcome::Quarantined);
}

#[test]
fn resume_refused_from_flow_step() {
    let r = rig();
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    r.sim.run(r.engine.quarantine(&shop(), owner())).unwrap();
    // A flow run and the engine act as `Actor::System`: neither can reopen anything.
    assert!(matches!(
        r.sim.run(r.engine.resume_all(Actor::System)),
        Err(FlowError::Forbidden)
    ));
    assert!(matches!(
        r.sim
            .run(r.engine.release_quarantine(&shop(), Actor::System)),
        Err(FlowError::Forbidden)
    ));
    assert!(r.engine.is_paused());
    assert_eq!(r.engine.quarantined(), ["shop"]);
    // A deliveries cannot either: the delivery path has no such call.
    r.sim.run(r.engine.resume_all(owner())).unwrap();
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    assert!(!r.engine.is_paused());
}

#[test]
fn pause_all_stops_intake_and_holds_running_runs() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    // A run accepted before the pause waits when a worker reaches it.
    let d = r.submit(event(1, 1, "id:1"));
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0);
    // New deliveries are not claimed.
    assert_eq!(
        r.submit(event(2, 1, "id:2"))[0].outcome,
        DeliveryOutcome::Paused
    );
    // After the resume the held run goes on by itself (it needs no cap confirmation).
    r.sim.run(r.engine.resume_all(owner())).unwrap();
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(
        r.submit(event(2, 1, "id:2"))[0].outcome,
        DeliveryOutcome::Accepted
    );
}

#[test]
fn start_paused_and_start_quarantined_come_from_the_host_record() {
    let mut c = cfg();
    c.start_paused = true;
    c.quarantined_connections.insert("shop".to_owned());
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([print_step("p")])));
    assert!(r.engine.is_paused());
    assert_eq!(
        r.submit(event(1, 1, "id:1"))[0].outcome,
        DeliveryOutcome::Paused
    );
}

// ---- dry runs ----------------------------------------------------------------------------

#[test]
fn dry_run_reserves_nothing_and_ignores_the_caps() {
    let r = rig();
    // 9 labels is over the per-event ceiling, which only a live run is held to.
    r.put(&manual_flow(json!([copies_step("p", 9)])));
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    let info = manual(&r, RunMode::Dry);
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.prints, 0);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(r.ledger(), 0);
    assert!(r.audit().iter().all(|a| a.kind != AuditKind::CapHit));
}

#[test]
fn dry_run_of_a_batch_over_the_cap_still_plans() {
    let r = rig();
    r.put(&manual_flow(json!([batch_step("b")])));
    let h = r
        .sim
        .run(r.engine.run_manual(
            &fid(),
            json!({"lines": lines(3)}),
            RunMode::Dry,
            Actor::System,
        ))
        .unwrap();
    r.work();
    let info = r.sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 0);
}

// ---- the ledger is exact, and a crash never makes it lie low -----------------------------

#[test]
fn ledger_counts_what_was_submitted() {
    let r = rig();
    r.put(&webhook_flow(json!([
        copies_step("a", 2),
        copies_step("b", 1)
    ])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(r.ledger(), 3);
    assert_eq!(info.prints, 3);
}

#[test]
fn a_plan_error_reserves_nothing() {
    let r = rig();
    r.fake_print.fail_next(PrintError::Invalid);
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(r.ledger(), 0);
}

#[test]
fn a_definite_refusal_gives_the_reservation_back() {
    let r = rig();
    r.fake_print.fail_next_start(PrintError::Invalid);
    r.put(&webhook_flow(json!([copies_step("p", 3)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(r.ledger(), 0, "nothing was printed, so nothing is counted");
}

#[test]
fn a_host_without_batches_fails_the_run_with_the_setting_named() {
    let r = rig();
    r.fake_print.fail_next(PrintError::Disabled);
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    let failure = info.failure.unwrap();
    assert_eq!(failure.code, FailureCode::PrintDisabled);
    assert!(failure.code.message().contains("[batch] enabled = true"));
    assert_eq!(
        info.steps[0].attempts.len(),
        1,
        "a permanent refusal is not retried"
    );
}

#[test]
fn an_unknown_outcome_keeps_the_reservation() {
    // `Unavailable` at start may have been after the batch was made: the labels stay
    // counted, and a retry with the same key does not count them twice.
    let r = rig();
    r.fake_print.fail_next_start(PrintError::Unavailable);
    r.put(&webhook_flow(json!([copies_step("p", 3)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded, "the retry went through");
    assert_eq!(r.fake_print.batches(), 1);
    assert_eq!(r.ledger(), 3, "reserved once, not once per attempt");

    // Without a retry the run fails and the labels stay counted.
    let r = rig();
    for _ in 0..3 {
        r.fake_print.fail_next_start(PrintError::Unavailable);
    }
    r.put(&webhook_flow(json!([copies_step("p", 3)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(r.ledger(), 3, "possibly in flight: never given back");
}

// ---- FL-53: what the run knows of its batches --------------------------------------------

#[test]
fn run_info_lists_batch_outcomes() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("a"), print_step("b")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.batches.len(), 2);
    for b in &info.batches {
        assert_eq!(b.final_state, Some(BatchState::Pending), "created pending");
    }
    assert_ne!(info.batches[0].batch, info.batches[1].batch);

    let mut c = cfg();
    c.auto_start_flows.insert("order-labels".to_owned());
    let r = rig_cfg(c);
    r.put(&webhook_flow(json!([print_step("a")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.batches[0].final_state, Some(BatchState::Running));
}

#[test]
fn printer_failure_after_accept_run_succeeds() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("a")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    // The printer fails after the batch was accepted: the run, already done, stays
    // `Succeeded` (v1: documented), and the batch stays listed.
    r.fake_print
        .set_state(&info.batches[0].batch, BatchState::Failed);
    let again = r.run_info(&info.id);
    assert_eq!(again.state, RunState::Succeeded);
    assert_eq!(again.batches, info.batches);
}

// ---- unknown outcomes count; the bucket parks; the clock; dry; audit ---------------------

#[test]
fn an_unknown_outcome_with_skip_still_counts_toward_the_ceiling() {
    let r = rig();
    for _ in 0..3 {
        r.fake_print.fail_next_start(PrintError::Unavailable);
    }
    let mut a = copies_step("a", 4);
    a["on_error"] = json!("skip");
    r.put(&webhook_flow(json!([a, copies_step("b", 1)])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    // Step a may have printed 4 labels: step b would be the fifth of one event.
    assert_eq!(info.state, RunState::AwaitingConfirmation);
    assert_eq!(details(&r, AuditKind::CapHit), ["over_event_ceiling"]);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(r.ledger(), 4, "and the ledger kept the possible labels");
}

#[test]
fn a_bucket_wait_longer_than_the_run_clock_parks_pending() {
    let r = rig_cfg(bucket_cfg(2, 60));
    let mut f = webhook_flow(json!([print_step("a"), print_step("b"), print_step("c")]));
    f["limits"] = json!({"run_timeout_secs": 10});
    r.put(&f);
    let d = r.submit(event(1, 1, "id:1"));
    r.work();
    let id = d[0].run.clone().unwrap();
    // The third label needs a minute; the run has ten seconds. It waits queued: not
    // timed out, not lost, not quarantined, and nothing printed ahead of the refill.
    assert_eq!(r.run_info(&id).state, RunState::Queued);
    assert_eq!(r.fake_print.batches(), 2);
    assert!(r.engine.quarantined().is_empty());
    r.work();
    assert_eq!(r.fake_print.batches(), 2, "still not due");
    r.clock.advance(Duration::from_secs(61));
    r.work();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
    assert_eq!(r.fake_print.batches(), 3);
    assert!(details(&r, AuditKind::CapHit).is_empty());
}

#[test]
fn ledger_counts_rows_after_clock_step_back() {
    let mut c = wide();
    c.max_labels_per_flow_per_day = 3;
    let r = rig_cfg(c);
    r.put(&manual_flow(json!([copies_step("a", 2)])));
    assert_eq!(manual(&r, RunMode::Live).state, RunState::Succeeded);
    // The wall clock is corrected backwards by two hours: the first run still counts.
    r.clock.set_wall(Timestamp::from_millis(
        r.clock.now().as_millis() - 2 * 3600 * 1000,
    ));
    assert_eq!(
        manual(&r, RunMode::Live).state,
        RunState::AwaitingConfirmation
    );
}

#[test]
fn dry_run_over_the_row_cap_neither_parks_nor_audits() {
    let r = rig();
    r.put(&manual_flow(json!([batch_step("b")])));
    let h = r
        .sim
        .run(r.engine.run_manual(
            &fid(),
            json!({"lines": lines(150)}),
            RunMode::Dry,
            Actor::System,
        ))
        .unwrap();
    r.work();
    let info = r.sim.run(h.wait()).unwrap();
    assert_eq!(info.state, RunState::Succeeded);
    assert!(
        r.audit().iter().all(|a| {
            a.kind != AuditKind::CapHit && a.kind != AuditKind::RunAwaitingConfirmation
        })
    );
    assert_eq!(r.engine.quarantined().len(), 0);
}

#[test]
fn audit_rows_survive_a_transient_store_error() {
    let r = rig();
    r.store.gate.arm(0, FaultMode::ErrBefore);
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    assert!(r.audit().iter().any(|a| a.kind == AuditKind::EnginePaused));
}

// ---- races -------------------------------------------------------------------------------

#[test]
fn a_resume_between_hold_and_parking_does_not_leave_the_run_held() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    // The run is accepted before the pause; the pause is on when a worker reaches it.
    let d = r.submit(event(1, 1, "id:1"));
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    r.store
        .yield_on_awaiting
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // The resume lands after the hold was decided and its audit row written, and before the
    // run is stored as waiting and parked.
    let resume = async {
        until(|| {
            r.audit()
                .iter()
                .any(|a| a.kind == AuditKind::RunAwaitingConfirmation)
        })
        .await;
        r.engine.resume_all(owner()).await.unwrap();
    };
    r.sim.run_with(r.engine.run_until_idle(), resume);
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(
        r.run_info(&id).state,
        RunState::Succeeded,
        "not held for ever"
    );
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn a_release_between_hold_and_parking_does_not_leave_the_run_held() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    let d = r.submit(event(1, 1, "id:1"));
    r.sim.run(r.engine.quarantine(&shop(), owner())).unwrap();
    r.store
        .yield_on_awaiting
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let release = async {
        until(|| {
            r.audit()
                .iter()
                .any(|a| a.kind == AuditKind::RunAwaitingConfirmation)
        })
        .await;
        r.engine.release_quarantine(&shop(), owner()).await.unwrap();
    };
    r.sim.run_with(r.engine.run_until_idle(), release);
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::Succeeded);
}

#[test]
fn caps_hold_when_two_runs_race_between_check_and_reservation() {
    // The store yields between a run's ledger check and its reservation, so without the
    // lock both runs would see room for their labels.
    let mut c = wide();
    c.max_labels_per_flow_per_day = 3;
    c.per_flow_in_flight = 2;
    let r = rig_cfg(c);
    r.store
        .yield_in_sum
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut f = manual_flow(json!([copies_step("a", 2)]));
    f["limits"] = json!({"max_runs_in_flight": 2});
    r.put(&f);
    let go = |sku: &str| {
        r.sim
            .run(
                r.engine
                    .run_manual(&fid(), json!({"sku": sku}), RunMode::Live, Actor::System),
            )
            .unwrap()
    };
    let (a, b) = (go("A"), go("B"));
    let ((), ()) = r
        .sim
        .run_both(r.engine.run_until_idle(), r.engine.run_until_idle());
    let states = [
        r.sim.run(a.wait()).unwrap().state,
        r.sim.run(b.wait()).unwrap().state,
    ];
    assert_eq!(
        states.iter().filter(|s| **s == RunState::Succeeded).count(),
        1,
        "{states:?}"
    );
    assert_eq!(r.ledger(), 2);
}

// ---- sweeps ------------------------------------------------------------------------------

#[test]
fn future_drop_sweep_never_under_counts_or_prints_twice() {
    // The worker future is dropped at every poll and the same engine carries on: the run's
    // in-memory state survives (a restart sweep follows).
    for k in 1..120 {
        let r = rig();
        r.put(&webhook_flow(json!([
            copies_step("a", 2),
            copies_step("b", 1)
        ])));
        r.submit(event(1, 1, "id:1"));
        let polls = std::cell::Cell::new(0);
        let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            polls.set(polls.get() + 1);
            polls.get() >= k
        });
        r.work();
        let run = &r.runs()[0];
        assert_eq!(run.state, RunState::Succeeded, "cut after {k}");
        assert_eq!(r.fake_print.batches(), 2, "cut after {k}");
        let l = r.ledger();
        assert!(
            l >= r.fake_print.labels_submitted(),
            "cut after {k}: ledger {l}"
        );
        assert_eq!(r.engine.live(), 0);
    }
}

#[test]
fn restart_sweep_ledger_never_under_counts() {
    // Process death at every poll: a new engine over the same stores and print port. The
    // slot (reservation, adjustment, hold) is gone; what the stores hold must never say
    // less than what was submitted, and nothing prints twice.
    for k in 1..120 {
        let mut r = rig();
        r.put(&webhook_flow(json!([
            copies_step("a", 2),
            copies_step("b", 1)
        ])));
        r.submit(event(1, 1, "id:1"));
        let polls = std::cell::Cell::new(0);
        let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            polls.set(polls.get() + 1);
            polls.get() >= k
        });
        r.restart();
        assert!(
            r.ledger() >= r.fake_print.labels_submitted(),
            "cut after {k}: ledger {} < submitted {}",
            r.ledger(),
            r.fake_print.labels_submitted()
        );
        // The host offers the delivery again, and the new engine works.
        r.submit(event(1, 1, "id:1"));
        r.work();
        r.work();
        assert!(r.fake_print.batches() <= 2, "cut after {k}");
        assert!(
            r.ledger() >= r.fake_print.labels_submitted(),
            "cut after {k}"
        );
    }
}

#[test]
fn restart_sweep_a_parked_run_never_prints_without_confirmation() {
    for k in 1..80 {
        let mut r = rig();
        r.put(&webhook_flow(json!([
            copies_step("a", 5),
            copies_step("b", 1)
        ])));
        let d = r.submit(event(1, 1, "id:1"));
        let polls = std::cell::Cell::new(0);
        let _ = r.sim.run_until_crash(r.engine.run_until_idle(), || {
            polls.set(polls.get() + 1);
            polls.get() >= k
        });
        r.restart();
        r.submit(event(1, 1, "id:1"));
        r.work();
        let id = d[0].run.clone().unwrap();
        assert_eq!(
            r.fake_print.batches(),
            0,
            "cut after {k}: nothing before a person says so"
        );
        assert_ne!(r.run_info(&id).state, RunState::Succeeded, "cut after {k}");
        // The new engine does not hold the run: a confirmation finds nothing to resume.
        assert!(
            r.sim.run(r.engine.confirm_run(&id, owner())).is_err(),
            "cut after {k}"
        );
        assert_eq!(r.fake_print.batches(), 0);
    }
}

#[test]
fn restart_sweep_with_store_faults() {
    for at in 1..40 {
        for mode in MODES {
            let mut r = rig();
            r.put(&webhook_flow(json!([
                copies_step("a", 2),
                copies_step("b", 1)
            ])));
            r.store.gate.arm(at, mode);
            let hung = || r.store.gate.is_hung();
            let _ = r.sim.run_until_crash(
                async {
                    let _ = r.engine.submit(event(1, 1, "id:1")).await;
                    r.engine.run_until_idle().await;
                },
                hung,
            );
            r.store.gate.disarm();
            r.restart();
            let label = format!("store call {at} {mode:?}");
            assert!(r.ledger() >= r.fake_print.labels_submitted(), "{label}");
            r.submit(event(1, 1, "id:1"));
            r.work();
            r.work();
            assert!(r.fake_print.batches() <= 2, "{label}");
            assert!(r.ledger() >= r.fake_print.labels_submitted(), "{label}");
        }
    }
}

// ---- confirmed count, double confirm, audit order -------------------------------

#[test]
fn confirmation_covers_only_the_planned_count() {
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("a", 5)])));
    let d = r.submit(event(1, 1, "id:1"));
    r.work();
    let id = d[0].run.clone().unwrap();
    // The person confirmed 5 labels. By the time the step runs, the driver says 10.
    r.fake_print.copies_in_command_for("lab", 2);
    release_and_confirm(&r, &id);
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert_eq!(r.fake_print.batches(), 0, "a bigger plan is a new decision");
    assert_eq!(details(&r, AuditKind::CapHit).len(), 2);
}

#[test]
fn a_second_confirmation_is_refused() {
    let r = rig();
    let id = awaiting(&r);
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, owner())),
        Err(FlowError::NotAwaitingConfirmation)
    ));
    r.work();
    assert_eq!(r.fake_print.batches(), 1, "printed once");
}

#[test]
fn a_failed_audit_stops_the_confirmation() {
    let r = rig();
    let id = awaiting(&r);
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    r.store
        .audit_fail
        .store(8, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        r.sim.run(r.engine.confirm_run(&id, owner())),
        Err(FlowError::Store(_))
    ));
    r.work();
    assert_eq!(r.fake_print.batches(), 0, "no record, no print");
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    // Again, with a working store.
    r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
    r.work();
    assert_eq!(r.fake_print.batches(), 1);
}

#[test]
fn a_failed_release_row_keeps_the_connection_quarantined() {
    let r = rig();
    r.sim.run(r.engine.quarantine(&shop(), owner())).unwrap();
    r.store
        .audit_fail
        .store(8, std::sync::atomic::Ordering::SeqCst);
    assert!(
        r.sim
            .run(r.engine.release_quarantine(&shop(), owner()))
            .is_err()
    );
    assert_eq!(r.engine.quarantined(), ["shop"], "still closed");
    r.sim
        .run(r.engine.release_quarantine(&shop(), owner()))
        .unwrap();
    assert!(r.engine.quarantined().is_empty());
}

#[test]
fn a_failed_resume_row_keeps_the_engine_paused() {
    let r = rig();
    r.sim.run(r.engine.pause_all(owner())).unwrap();
    r.store
        .audit_fail
        .store(8, std::sync::atomic::Ordering::SeqCst);
    assert!(r.sim.run(r.engine.resume_all(owner())).is_err());
    assert!(r.engine.is_paused());
    r.sim.run(r.engine.resume_all(owner())).unwrap();
    assert!(!r.engine.is_paused());
}

#[test]
fn a_retry_after_a_failed_audit_writes_each_hold_row_once() {
    let r = rig();
    r.put(&webhook_flow(json!([copies_step("a", 5)])));
    let d = r.submit(event(1, 1, "id:1"));
    // `cap_hit` goes through; `run_awaiting_confirmation` fails for good: the run is handed
    // back and tried again.
    r.store
        .audit_skip
        .store(1, std::sync::atomic::Ordering::SeqCst);
    r.store
        .audit_fail
        .store(8, std::sync::atomic::Ordering::SeqCst);
    r.work();
    let id = d[0].run.clone().unwrap();
    assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    assert_eq!(
        details(&r, AuditKind::CapHit).len(),
        1,
        "no duplicate cap_hit"
    );
    assert_eq!(details(&r, AuditKind::RunAwaitingConfirmation).len(), 1);
    assert_eq!(r.fake_print.batches(), 0);
}
