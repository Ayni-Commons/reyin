//! Raw-element refusal, unknown counts, untrusted flags and the run-time egress re-check
//! (FL-52, FL-62, FL-66).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use reyin_flow::*;
use serde_json::{Value, json};

struct TestHost {
    exportable: Vec<(&'static str, &'static str)>,
    raw: Vec<&'static str>,
}

impl HostAliases for TestHost {
    fn has_connection(&self, _: &str, _: &str) -> bool {
        true
    }
    fn has_printer(&self, _: &str) -> bool {
        true
    }
    fn has_template(&self, _: &str) -> bool {
        true
    }
    fn is_field_exportable(&self, c: &str, f: &str) -> bool {
        self.exportable.contains(&(c, f))
    }
    fn template_has_raw_element(&self, a: &str) -> bool {
        self.raw.contains(&a)
    }
}

fn host(exportable: Vec<(&'static str, &'static str)>, raw: Vec<&'static str>) -> Arc<TestHost> {
    Arc::new(TestHost { exportable, raw })
}

fn crm_flow(steps: Value) -> Value {
    let mut f = webhook_flow(steps);
    f["requires"]["connections"] = json!([
        {"alias": "shop", "kind": "shopify"}, {"alias": "crm", "kind": "http"}]);
    f
}

fn crm_step(field: &str) -> Value {
    json!({"id": "tell", "kind": "http_request", "params": {
        "connection": "crm", "method": "POST", "path": "/notes",
        "body": {"who": format!("{{{{ trigger.payload.{field} }}}}")}}})
}

fn ev_with(name: &str) -> TriggerEvent {
    let mut e = event(1, 1, "id:1");
    e.payload = json!({"id": 1, "v": 1, "sku": "S", "name": name});
    e
}

// ---- FL-62 -------------------------------------------------------------------------------

#[test]
fn raw_element_template_rejected_at_bind() {
    let def =
        parse_flow(&serde_json::to_vec(&webhook_flow(json!([print_step("p")]))).unwrap()).unwrap();
    let h = host(vec![], vec!["lab"]);
    let issues = validate_against_host(&def, h.as_ref());
    assert!(
        issues
            .iter()
            .any(|i| i.code == IssueCode::RawElementInAutomation)
    );
    let clean = host(vec![], vec![]);
    assert!(
        validate_against_host(&def, clean.as_ref())
            .iter()
            .all(|i| i.code != IssueCode::RawElementInAutomation)
    );
}

#[test]
fn raw_job_step_refused() {
    // The driver says the template holds a raw element (a store that changed after bind).
    let r = rig();
    r.fake_print.refuse_raw_on("lab");
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.failure.unwrap().code, FailureCode::RawElementRefused);
    assert_eq!(r.fake_print.batches(), 0);
    assert_eq!(r.fake_print.start_calls(), 0);
    assert_eq!(r.ledger(), 0);
}

#[test]
fn raw_template_refused_by_the_host_at_run_time_before_the_port_is_asked() {
    let mut r = rig();
    r.set_host(host(vec![], vec!["lab"]));
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.failure.unwrap().code, FailureCode::RawElementRefused);
    assert_eq!(r.fake_print.start_calls(), 0);
}

#[test]
fn no_automation_print_path_takes_a_raw_job() {
    // A print request is rows of text values for a template alias; there is no field that
    // could carry printer-language bytes as a job, and a key that is not a variable name is
    // refused.
    let rows = vec![serde_json::Map::from_iter([("^XA".to_owned(), json!("x"))])];
    let req = PrintRequest::new(
        Alias::parse("lab").unwrap(),
        Alias::parse("lp").unwrap(),
        rows,
        1,
    );
    assert_eq!(req.unwrap_err(), PrintError::Invalid);
}

// ---- FL-52 -------------------------------------------------------------------------------

#[test]
fn untrusted_values_flag_set() {
    let r = rig();
    r.put(&webhook_flow(json!([print_step("p")])));
    r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(r.fake_print.last_flags().map(|f| f.0), Some(true));
}

#[test]
fn unsafe_driver_refused() {
    let r = rig();
    r.fake_print.refuse_untrusted_on("lp");
    r.put(&webhook_flow(json!([print_step("p")])));
    let info = r.deliver_and_run(event(1, 1, "id:1"));
    assert_eq!(info.failure.unwrap().code, FailureCode::UnsafeDriver);
    assert_eq!(r.ledger(), 0);
}

// ---- FL-66: the executor re-check --------------------------------------------------------

/// The egress allow list, by the path the threat model names: `egress_fields::<test>`.
mod egress_fields {
    use super::*;

    #[test]
    fn personal_field_refused_by_default() {
        // No host to ask: anything but literals is refused, and nothing is sent.
        let r = rig();
        r.put(&crm_flow(json!([crm_step("name")])));
        let info = r.deliver_and_run(ev_with("Ada"));
        assert_eq!(info.state, RunState::Failed);
        assert_eq!(info.failure.unwrap().code, FailureCode::FieldNotExportable);
        assert!(r.http.calls().is_empty());
    }

    #[test]
    fn exportable_field_allowed() {
        let mut r = rig();
        r.set_host(host(vec![("crm", "trigger.payload.id")], vec![]));
        r.put(&crm_flow(json!([crm_step("id")])));
        let info = r.deliver_and_run(ev_with("Ada"));
        assert_eq!(info.state, RunState::Succeeded);
        assert_eq!(r.http.calls().len(), 1);
    }

    #[test]
    fn derived_path_refused() {
        // A name moved through a variable is still the name.
        let mut r = rig();
        r.set_host(host(vec![("crm", "trigger.payload.id")], vec![]));
        let copy = json!({"id": "copy", "kind": "set_variable",
            "params": {"name": "who", "value": "{{ trigger.payload.name }}"}});
        let send = json!({"id": "tell", "kind": "http_request", "params": {
            "connection": "crm", "method": "POST", "path": "/notes", "body": {"w": "{{ vars.who }}"}}});
        r.put(&crm_flow(json!([copy, send])));
        let info = r.deliver_and_run(ev_with("Ada"));
        assert_eq!(info.state, RunState::Failed);
        assert_eq!(info.failure.unwrap().code, FailureCode::FieldNotExportable);
        assert!(r.http.calls().is_empty());
    }

    #[test]
    fn executor_recheck_blocks_rendered_field() {
        // The host allowed the field when the flow was bound and withdrew it since: the same
        // flow is stopped at the step, before any call.
        let mut r = rig();
        r.set_host(host(vec![("crm", "trigger.payload.name")], vec![]));
        let def =
            parse_flow(&serde_json::to_vec(&crm_flow(json!([crm_step("name")]))).unwrap()).unwrap();
        assert!(
            validate_against_host(
                &def,
                host(vec![("crm", "trigger.payload.name")], vec![]).as_ref()
            )
            .is_empty()
        );
        r.put_def(def);
        r.set_host(host(vec![], vec![]));
        let info = r.deliver_and_run(ev_with("Ada"));
        assert_eq!(info.state, RunState::Failed);
        assert_eq!(info.failure.unwrap().code, FailureCode::FieldNotExportable);
        assert!(r.http.calls().is_empty());
    }
}

// ---- what a waiting run asks for (`FlowEngine::awaiting`) ---------------------------

mod awaiting_reads {
    use super::*;

    fn owner() -> Actor {
        Actor::Local {
            label: Label::parse("owner").unwrap(),
        }
    }

    fn copies(id: &str, n: u64) -> Value {
        let mut s = print_step(id);
        s["params"]["copies"] = json!(n);
        s
    }

    /// A run whose first step (5 labels) breaks the per-event ceiling; a second step is small.
    fn cap_hold(r: &Rig) -> RunId {
        cap_hold_of(r, json!([copies("a", 5), copies("b", 1)]))
    }

    fn cap_hold_of(r: &Rig, steps: Value) -> RunId {
        r.put(&webhook_flow(steps));
        let d = r.submit(event(1, 1, "id:1"));
        r.work();
        let id = d[0].run.clone().unwrap();
        assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
        id
    }

    #[test]
    fn awaiting_reports_step_and_planned_labels_for_a_cap_hold() {
        let r = rig();
        let id = cap_hold(&r);
        let got = r.engine.awaiting(&id).expect("the run is parked");
        assert_eq!(got.hold, AwaitHold::Cap);
        assert_eq!(got.step.as_ref().map(StepId::as_str), Some("a"));
        // The step that hit the cap, not the 6 labels of the whole run.
        assert_eq!(got.labels, Some(5));
        // A read: asking again changes nothing.
        assert_eq!(r.engine.awaiting(&id), Some(got));
        assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
    }

    #[test]
    fn awaiting_has_no_count_for_a_pause_hold() {
        let r = rig();
        r.put(&webhook_flow(json!([print_step("p")])));
        let d = r.submit(event(1, 1, "id:1"));
        r.sim.run(r.engine.pause_all(owner())).unwrap();
        r.work();
        let id = d[0].run.clone().unwrap();
        assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
        let got = r.engine.awaiting(&id).expect("the run is parked");
        assert_eq!(got.hold, AwaitHold::Paused);
        assert_eq!(got.labels, None);
    }

    #[test]
    fn awaiting_has_no_count_for_a_quarantine_hold() {
        let r = rig();
        r.put(&webhook_flow(json!([print_step("p")])));
        let d = r.submit(event(1, 1, "id:1"));
        let shop = Alias::parse("shop").unwrap();
        r.sim.run(r.engine.quarantine(&shop, owner())).unwrap();
        r.work();
        let id = d[0].run.clone().unwrap();
        assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
        let got = r.engine.awaiting(&id).expect("the run is parked");
        assert_eq!(got.hold, AwaitHold::Quarantined);
        assert_eq!(got.labels, None);
    }

    #[test]
    fn awaiting_is_none_after_confirm_cancel_or_unknown_run() {
        let r = rig();
        let shop = Alias::parse("shop").unwrap();
        // Confirmed: the run is no longer parked (it ends: its only step is covered).
        let id = cap_hold_of(&r, json!([copies("a", 5)]));
        r.sim
            .run(r.engine.release_quarantine(&shop, owner()))
            .unwrap();
        r.sim.run(r.engine.confirm_run(&id, owner())).unwrap();
        assert_eq!(r.engine.awaiting(&id), None);
        r.work();
        assert_eq!(r.run_info(&id).state, RunState::Succeeded);
        assert_eq!(r.engine.awaiting(&id), None);
        // Cancelled while parked.
        let r2 = rig();
        let id2 = cap_hold(&r2);
        assert!(r2.engine.awaiting(&id2).is_some());
        r2.sim.run(r2.engine.cancel(&id2, owner())).unwrap();
        // Cancelled but not yet ended: it no longer asks for anything.
        assert_eq!(r2.engine.awaiting(&id2), None);
        r2.work();
        assert_eq!(r2.engine.awaiting(&id2), None);
        // Unknown.
        assert_eq!(r.engine.awaiting(&RunId::parse("run-nope").unwrap()), None);
    }
    /// A `run_batch` step over more rows than the room is parked before it is planned, with a
    /// row count: each row may be several physical labels, so no count is reported, while the
    /// step is.
    #[test]
    fn awaiting_has_no_count_for_a_run_batch_over_the_row_room() {
        let mut c = reyin_flow::engine::EngineConfig::default();
        c.max_labels_per_event = 100;
        c.max_prints_per_run = 2;
        let r = rig_with(
            c,
            reyin_flow::testing::FakeAction::new("http_request"),
            true,
        );
        // Every label of the template is two physical labels.
        r.fake_print.copies_in_command_for("lab", 2);
        r.put(&webhook_flow(json!([{
            "id": "b", "kind": "run_batch", "params": {
                "template": "lab", "printer": "lp", "rows": "trigger.payload.lines",
                "mapping": {"sku": "{{ item.sku }}"}}}])));
        let mut ev = event(1, 1, "id:1");
        ev.payload = json!({"id": 1, "v": 1, "sku": "S",
            "lines": [{"sku": "A"}, {"sku": "B"}, {"sku": "C"}]});
        let d = r.submit(ev);
        r.work();
        let id = d[0].run.clone().unwrap();
        assert_eq!(r.run_info(&id).state, RunState::AwaitingConfirmation);
        let got = r.engine.awaiting(&id).expect("the run is parked");
        assert_eq!(got.hold, AwaitHold::Cap);
        assert_eq!(got.step.as_ref().map(StepId::as_str), Some("b"));
        // 3 rows is a row count, not the 6 physical labels the step plans later.
        assert_eq!(got.labels, None);
    }
}
