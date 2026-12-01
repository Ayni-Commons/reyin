//! The Run history adapter against the fake daemon of `tests.rs` (a socket in a temporary
//! directory, a canary token that must never print). Every reply carries hostile text, and the
//! sample of a dry run carries a canary that must never reach a log, a `Debug` output or a kept key.
//! The one call that changes state, `flow.run`, is checked for its mode on every path.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local, new_api};
use super::*;
use reyin_editor_core::screens::automation::history::{
    CODE_FLOW_OFF, HistoryApi, Hold, RunFilter, RunId, RunWatch, SamplePayload, StepProblem,
    StepState,
};
use reyin_editor_core::screens::automation::hub::{FlowId, RunProblem, RunState};
use reyin_editor_core::screens::{ApiErrorKind, Cursor, PageRequest};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex as StdMutex};

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";
/// A made-up value of a person's sample that nothing may ever keep.
const SAMPLE_CANARY: &str = "customer_CANARY_sample_value_0123456789";

type Seen = Arc<StdMutex<Vec<Value>>>;

fn recording(
    answer: impl Fn(&Value, usize) -> Reply + Send + Sync + 'static,
) -> (super::tests::Fake, Seen) {
    let seen: Seen = Arc::new(StdMutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let daemon = fake(move |request, n| {
        log.lock().unwrap().push(request.clone());
        answer(request, n)
    });
    (daemon, seen)
}

fn calls(seen: &Seen, method: &str) -> Vec<Value> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == method)
        .cloned()
        .collect()
}

fn flow(id: &str) -> FlowId {
    FlowId::new(id.to_owned())
}

fn run(n: u64, state: &str) -> Value {
    json!({
        "run_id": format!("run-{n}"), "state": state, "trigger_kind": "event",
        "started_at": 1_700_000_000 + n, "ended_at": 1_700_000_002 + n,
    })
}

#[test]
fn history_rows_carry_the_run_mode() {
    use reyin_editor_core::screens::automation::history::RunMode;
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.history" => Reply::Result(json!({
                "runs": [
                    {"run_id": "r1", "state": "succeeded", "trigger_kind": "manual", "mode": "dry"},
                    {"run_id": "r2", "state": "succeeded", "trigger_kind": "event", "mode": "live"},
                    // A service without `mode`, a word this version does not know, a wrong type.
                    {"run_id": "r3", "state": "succeeded", "trigger_kind": "event"},
                    {"run_id": "r4", "state": "succeeded", "mode": HOSTILE},
                    {"run_id": "r5", "state": "succeeded", "mode": 7},
                ],
                "next_cursor": null
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .flow_history(
                &flow("shop"),
                RunFilter::default(),
                PageRequest::control(25),
                None,
            )
            .await
            .expect("page");
        let modes: Vec<RunMode> = page.items().iter().map(|r| r.mode).collect();
        assert_eq!(
            modes,
            [
                RunMode::Dry,
                RunMode::Live,
                RunMode::Unknown,
                RunMode::Unknown,
                RunMode::Unknown
            ]
        );
    });
}

#[test]
fn history_maps_rows_and_clean_text() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.history" => Reply::Result(json!({
                "runs": [
                    {"run_id": HOSTILE, "state": "failed", "trigger_kind": "manual",
                     "started_at": 10, "ended_at": 12, "error_code": "step_failed",
                     "excerpt": HOSTILE},
                    // Members the daemon never sends are never copied.
                    {"run_id": "run-2", "state": "succeeded", "trigger_kind": "event",
                     "started_at": 5, "ended_at": 6, "payload": SAMPLE_CANARY, "body": SAMPLE_CANARY},
                    // A code and a state this version does not know.
                    {"run_id": "run-3", "state": "exploded", "trigger_kind": "teleport",
                     "error_code": HOSTILE},
                    // The excerpt as an object is text, never a structure.
                    {"run_id": "run-4", "state": "succeeded", "excerpt": {"k": "v"}},
                    // No id: skipped. Wrong types are read as nothing.
                    {"state": "failed"},
                    {"run_id": "run-5", "state": 3, "started_at": "soon", "ended_at": -1, "error_code": 7},
                ],
                "next_cursor": "run-5"
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .flow_history(
                &flow("shop"),
                RunFilter::default(),
                PageRequest::control(25),
                None,
            )
            .await
            .expect("page");
        let rows = page.items();
        assert_eq!(rows.len(), 5, "the run without an id is skipped");
        assert_eq!(page.next.as_ref().map(Cursor::as_str), Some("run-5"));
        assert_eq!(rows[0].state, RunState::Failed);
        assert_eq!(rows[0].problem, Some(RunProblem::StepFailed));
        assert_eq!(rows[0].took_secs(), Some(2));
        let excerpt = rows[0].excerpt.as_ref().expect("excerpt");
        assert!(
            !excerpt.as_str().contains('\u{202E}') && !excerpt.as_str().contains('\n'),
            "{excerpt:?}"
        );
        assert_eq!(excerpt.as_str(), "<img src=x onerror=alert(1)> ");
        assert!(rows[1].excerpt.is_none());
        assert_eq!(rows[2].state, RunState::Unknown);
        assert_eq!(rows[2].problem, Some(RunProblem::Other));
        assert_eq!(rows[3].excerpt.as_ref().unwrap().as_str(), "{\"k\":\"v\"}");
        assert_eq!(rows[4].state, RunState::Unknown);
        assert_eq!(rows[4].started_at, None);
        assert!(rows[4].problem.is_none());
        // Nothing of a body, and not the token.
        let debug = format!("{page:?} {api:?}");
        assert!(
            !debug.contains(SAMPLE_CANARY) && !debug.contains(CANARY),
            "{debug}"
        );
    });
}

#[test]
fn history_pages_within_100() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            if request["method"] == "flow.history" {
                // A daemon that ignores the limit and sends 150 rows.
                let rows: Vec<Value> = (0..150).map(|i| run(i, "succeeded")).collect();
                Reply::Result(json!({"runs": rows, "next_cursor": "run-149"}))
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .flow_history(
                &flow("shop"),
                RunFilter::default(),
                PageRequest::control(u32::MAX),
                Some(Cursor::new("run-77".into())),
            )
            .await
            .expect("page");
        assert_eq!(page.items().len(), 100);
        let page = api
            .flow_history(
                &flow("shop"),
                RunFilter::default(),
                PageRequest::control(25),
                None,
            )
            .await
            .expect("page");
        assert_eq!(page.items().len(), 25);
        let _ = api
            .flow_history(
                &flow("shop"),
                RunFilter {
                    states: vec![
                        RunState::AwaitingConfirmation,
                        RunState::Failed,
                        RunState::Unknown,
                    ],
                },
                PageRequest::control(5),
                None,
            )
            .await
            .expect("page");
        let _ = api
            .flow_history(
                &flow("shop"),
                RunFilter::default(),
                PageRequest::control(5),
                None,
            )
            .await
            .expect("page");
        let lists = calls(&seen, "flow.history");
        assert_eq!(lists[0]["params"]["limit"], 100);
        assert_eq!(lists[0]["params"]["cursor"], "run-77");
        assert_eq!(lists[0]["params"]["flow_id"], "shop");
        assert_eq!(lists[1]["params"]["limit"], 25);
        // The words of the daemon; a state with no word is not sent.
        assert_eq!(
            lists[2]["params"]["states"],
            json!(["awaiting_confirmation", "failed"])
        );
        assert!(lists[3]["params"].get("states").is_none());
    });
}

#[test]
fn run_status_maps_steps_batches_and_the_wait() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(json!({
                "state": "awaiting_confirmation", "seq": 7,
                "steps": [
                    {"step": HOSTILE, "state": "failed", "attempts": 3, "error_code": "network"},
                    {"step": "b", "state": "teleported", "attempts": 0, "error_code": HOSTILE},
                    {"step": "c", "state": "pending", "attempts": 0,
                     "value": SAMPLE_CANARY, "output": SAMPLE_CANARY},
                ],
                "batches": [{"batch_id": HOSTILE, "state": "completed_with_failures"}, {"batch_id": "b2", "state": "lost"}],
                "awaiting": {"hold": "cap", "step": HOSTILE, "labels": 240},
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api
            .run_detail(&RunId::new("run-1".into()))
            .await
            .expect("detail");
        assert_eq!(
            calls(&seen, "flow.run_status")[0]["params"],
            json!({"run_id": "run-1"})
        );
        assert_eq!(
            (detail.state, detail.seq),
            (RunState::AwaitingConfirmation, 7)
        );
        assert_eq!(detail.steps.len(), 3);
        assert_eq!(detail.steps[0].state, StepState::Failed);
        assert_eq!(detail.steps[0].problem, Some(StepProblem::Network));
        assert_eq!(detail.steps[0].attempts, 3);
        assert_eq!(detail.steps[0].id.as_str(), "<img src=x onerror=alert(1)> ");
        assert_eq!(detail.steps[1].state, StepState::Other);
        assert_eq!(detail.steps[1].problem, Some(StepProblem::Other));
        assert_eq!(detail.batches.len(), 2);
        let awaiting = detail.awaiting.as_ref().expect("awaiting");
        assert_eq!((awaiting.hold, awaiting.labels), (Hold::Cap, Some(240)));
        assert!(!awaiting.step.as_ref().unwrap().as_str().contains('\n'));
        let debug = format!("{detail:?}");
        assert!(
            !debug.contains(SAMPLE_CANARY) && !debug.contains(CANARY),
            "{debug}"
        );
        // A reply with no awaiting member and an awaiting member that is not an object.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => {
                Reply::Result(json!({"state": "running", "seq": 1, "awaiting": 5}))
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.run_detail(&RunId::new("r".into())).await.unwrap();
        assert!(detail.awaiting.is_none() && detail.steps.is_empty());
        // A cap hold with no count and a pause hold with no step.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(json!({
                "state": "awaiting_confirmation", "seq": 1,
                "awaiting": {"hold": "paused", "step": null, "labels": null}
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.run_detail(&RunId::new("r".into())).await.unwrap();
        let awaiting = detail.awaiting.unwrap();
        assert_eq!(
            (awaiting.hold, awaiting.step, awaiting.labels),
            (Hold::Paused, None, None)
        );
    });
}

#[test]
fn steps_and_batches_are_cut_to_their_bounds() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => {
                let steps: Vec<Value> = (0..300)
                    .map(|i| json!({"step": format!("s{i}"), "state": "pending", "attempts": 0}))
                    .collect();
                let batches: Vec<Value> = (0..300)
                    .map(|i| json!({"batch_id": format!("b{i}"), "state": "pending"}))
                    .collect();
                Reply::Result(
                    json!({"state": "running", "seq": 1, "steps": steps, "batches": batches}),
                )
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let detail = api.run_detail(&RunId::new("r".into())).await.unwrap();
        assert_eq!(detail.steps.len(), 100);
        assert_eq!(detail.batches.len(), 100);
    });
}

#[test]
fn dry_run_sends_mode_dry_and_polls_by_seq() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Result(json!({"run_id": "run-d1", "state": "queued", "seq": 1})),
            "flow.run_status" => {
                if request["params"]["since_seq"] == 3 {
                    Reply::Result(json!({"changed": false, "seq": 3}))
                } else {
                    Reply::Result(json!({"state": "succeeded", "seq": 3,
                        "steps": [{"step": "a", "state": "succeeded", "attempts": 1}], "batches": []}))
                }
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let sample = SamplePayload::check(&format!("{{\"name\":\"{SAMPLE_CANARY}\"}}"))
            .unwrap()
            .unwrap();
        let start = api
            .dry_run(&flow("shop"), Some(sample))
            .await
            .expect("start");
        assert_eq!(
            (start.run.as_str(), start.state, start.seq),
            ("run-d1", RunState::Queued, 1)
        );
        let sent = calls(&seen, "flow.run");
        assert_eq!(sent.len(), 1);
        let params = &sent[0]["params"];
        assert_eq!(params["mode"], "dry");
        assert_eq!(params["flow_id"], "shop");
        // The sample is the trigger, as an object; the facade added the key.
        assert_eq!(params["trigger"]["name"], SAMPLE_CANARY);
        assert!(
            params["idempotency_key"]
                .as_str()
                .is_some_and(|k| !k.is_empty())
        );
        // No sample: no trigger member at all, and still a dry run.
        let _ = api.dry_run(&flow("shop"), None).await.expect("start");
        let sent = calls(&seen, "flow.run");
        assert_eq!(sent[1]["params"]["mode"], "dry");
        assert!(sent[1]["params"].get("trigger").is_none());
        // Polling carries the change counter: a changed run answers in full, an unchanged one briefly.
        let id = RunId::new("run-d1".into());
        match api.watch_run(&id, 1).await.expect("watch") {
            RunWatch::Changed(detail) => {
                assert_eq!((detail.state, detail.seq), (RunState::Succeeded, 3))
            }
            RunWatch::Unchanged => panic!("a changed run"),
        }
        assert_eq!(
            api.watch_run(&id, 3).await.expect("watch"),
            RunWatch::Unchanged
        );
        let watches = calls(&seen, "flow.run_status");
        assert_eq!(watches[0]["params"]["since_seq"], 1);
        assert_eq!(watches[1]["params"]["since_seq"], 3);
        // The mutating methods the adapter used: flow.run only.
        let mutating: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r["method"].as_str().unwrap().to_owned())
            .filter(|m| !m.ends_with("history") && !m.ends_with("status") && m != "flow.run")
            .collect();
        assert!(mutating.is_empty(), "{mutating:?}");
    });
}

#[test]
fn a_dry_run_of_a_flow_that_is_off_is_explained_by_asking_again() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Err(-32052, "flow is disabled <script>alert(1)</script>"),
            "flow.list" => Reply::Result(json!({"flows": [
                {"flow_id": "other", "name": "O", "enabled": true},
                {"flow_id": "shop", "name": "S", "enabled": false}
            ]})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.dry_run(&flow("shop"), None).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Refused);
        assert_eq!(error.code, Some(CODE_FLOW_OFF));
        assert!(!format!("{error:?}").contains("script"), "{error:?}");
        assert_eq!(calls(&seen, "flow.list").len(), 1);
        // A refusal for a flow that is on is the plain refusal (no invented reason).
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Err(-32050, "invalid"),
            "flow.list" => {
                Reply::Result(json!({"flows": [{"flow_id": "shop", "name": "S", "enabled": true}]}))
            }
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.dry_run(&flow("shop"), None).await.unwrap_err();
        assert_eq!(
            (error.kind, error.code),
            (ApiErrorKind::Refused, Some("refused"))
        );
        // A daemon at its run limit answers in the busy class, which the session treats as an unknown
        // outcome (the run may exist); no second call is made to explain it.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Err(-32051, "caps reached"),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.dry_run(&flow("shop"), None).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::UnknownOutcome);
        assert!(calls(&seen, "flow.list").is_empty());
    });
}

#[test]
fn a_start_without_a_run_id_is_an_unknown_outcome() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Result(json!({"state": "queued", "seq": 1})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.dry_run(&flow("shop"), None).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::UnknownOutcome);
    });
}

#[test]
fn canary_never_printed() {
    local(async {
        // A daemon that fails a dry run in the transport: the sample is in the request only.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run" => Reply::Close,
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let sample = SamplePayload::check(&format!("{{\"name\":\"{SAMPLE_CANARY}\"}}"))
            .unwrap()
            .unwrap();
        let shown = format!("{sample:?}");
        let error = api.dry_run(&flow("shop"), Some(sample)).await.unwrap_err();
        // An answer that did not come back may have been applied: said so, with no text of the call.
        assert_eq!(error.kind, ApiErrorKind::UnknownOutcome);
        let debug = format!("{shown} {error:?} {api:?}");
        assert!(
            !debug.contains(SAMPLE_CANARY) && !debug.contains(CANARY),
            "{debug}"
        );
        // The key kept for the retry does not hold the sample's text.
        assert_eq!(api.session.kept_keys(), 1);
        let id = super::session::action_id(
            "flow.run",
            &json!({"flow_id": "shop", "mode": "dry", "trigger": {"name": SAMPLE_CANARY}}),
        );
        assert!(!id.contains(SAMPLE_CANARY) && !id.contains("shop"), "{id}");
        // The same call is the same action; another sample is another one.
        let other = super::session::action_id(
            "flow.run",
            &json!({"flow_id": "shop", "mode": "dry", "trigger": {"name": "x"}}),
        );
        assert_ne!(id, other);
        assert_eq!(
            id,
            super::session::action_id(
                "flow.run",
                &json!({"flow_id": "shop", "mode": "dry", "trigger": {"name": SAMPLE_CANARY}}),
            )
        );
    });
}

#[test]
fn a_dry_run_retry_after_an_unknown_outcome_reuses_its_key() {
    local(async {
        // The first answer never comes back (the call may or may not have made a run); the same call
        // again carries the same idempotency key, so the daemon replays instead of making a second run.
        let (daemon, seen) = recording(|request, n| match request["method"].as_str().unwrap() {
            "flow.run" if n == 1 => Reply::Close,
            "flow.run" => Reply::Result(json!({"run_id": "run-d1", "state": "queued", "seq": 0})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let sample = || SamplePayload::check("{\"a\":1}").unwrap();
        let first = api.dry_run(&flow("shop"), sample()).await.unwrap_err();
        assert_eq!(first.kind, ApiErrorKind::UnknownOutcome);
        let second = api.dry_run(&flow("shop"), sample()).await.expect("retry");
        assert_eq!(second.run.as_str(), "run-d1");
        let sent = calls(&seen, "flow.run");
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0]["params"]["idempotency_key"],
            sent[1]["params"]["idempotency_key"]
        );
        // Another sample is another action: a new key.
        let other = SamplePayload::check("{\"a\":2}").unwrap();
        let _ = api.dry_run(&flow("shop"), other).await.expect("another");
        let sent = calls(&seen, "flow.run");
        assert_ne!(
            sent[1]["params"]["idempotency_key"],
            sent[2]["params"]["idempotency_key"]
        );
    });
}

#[test]
fn no_live_run_is_reachable() {
    // The adapter's production code names the run mode once, and it is the dry one. The daemon's own
    // default is a live run, so a call that left the mode out would print.
    let source = include_str!("history.rs");
    let code: String = source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        code.matches("\"mode\"").count(),
        1,
        "one place names the mode"
    );
    assert!(code.contains("\"mode\": \"dry\""));
    assert!(!code.to_ascii_lowercase().contains("live"));
    // The one mutating call of the file is flow.run, and no other mutating method is named.
    assert_eq!(code.matches(".mutate(").count(), 1);
    assert!(code.contains(".mutate(\"flow.run\""));
    for banned in [
        "flow.confirm_run",
        "flow.cancel_run",
        "flow.resolve_run",
        "mutate_confirmed",
    ] {
        assert!(!code.contains(banned), "{banned}");
    }
}

#[test]
fn a_missing_service_is_unavailable_without_a_call() {
    local(async {
        let api = new_api(None);
        let id = RunId::new("r".into());
        let error = api.run_detail(&id).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Unavailable);
        assert_eq!(error.code, Some(ApiError::CODE_NOT_ON_THIS_PLATFORM));
        assert!(api.watch_run(&id, 1).await.is_err());
        assert!(api.dry_run(&flow("shop"), None).await.is_err());
        // A flow the daemon does not know: a fixed sentence of the kind, never its text.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.history" => Reply::Err(-32010, "unknown flow <script>alert(1)</script>"),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api
            .flow_history(
                &flow("gone"),
                RunFilter::default(),
                PageRequest::control(25),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert!(!format!("{error:?}").contains("script"), "{error:?}");
        assert_eq!(error.message.as_str(), error.kind.sentence());
    });
}

// ---- the whole screen, against the daemon -------------------------------------------------------

use crate::corpus_harness::assert_raw_corpus_inert;
use crate::screens::automation::history::{
    ChosenView, HistoryView, Sig, handle, history_element, read_all,
};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::AutomationApi;
use reyin_editor_core::screens::automation::history_model::{HistoryAction, HistoryModel};
use reyin_editor_core::screens::automation::hub::HubApi;
use std::rc::Rc;

#[derive(Props, Clone)]
struct Drive {
    api: Rc<dyn AutomationApi>,
    actions: Vec<HistoryAction>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api) && self.actions == other.actions
    }
}

fn drive(p: Drive) -> Element {
    let sig = Sig::new();
    use_hook(move || {
        let api = p.api.clone();
        let actions = p.actions.clone();
        spawn(async move {
            read_all(api.clone(), sig).await;
            for action in actions {
                handle(api.clone(), sig, action).await;
            }
        });
    });
    history_element(sig, EventHandler::new(|_| {}))
}

fn daemon_flows() -> Value {
    json!({"flows": [
        {"flow_id": "orders", "name": "Orders", "revision": 1, "enabled": true, "approved": true, "state": "active_revision"},
        {"flow_id": "pick", "name": "Pick list", "revision": 1, "enabled": false, "approved": true, "state": "active_revision"},
        {"flow_id": "held", "name": "Held import", "revision": 1, "enabled": false, "approved": false, "state": "imported_inactive"}
    ]})
}

#[test]
fn the_screen_makes_no_mutating_call_but_the_dry_run() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => Reply::Result(daemon_flows()),
            "flow.history" => Reply::Result(json!({
                "runs": (0..30).map(|i| run(i, "succeeded")).collect::<Vec<_>>(),
                "next_cursor": "run-29"
            })),
            "flow.run" => Reply::Result(json!({"run_id": "run-d1", "state": "queued", "seq": 1})),
            "flow.run_status" => Reply::Result(json!({
                "state": "succeeded", "seq": 3,
                "steps": [{"step": "a", "state": "succeeded", "attempts": 1}], "batches": []
            })),
            _ => Reply::Result(good_info()),
        });
        let api: Rc<dyn AutomationApi> = Rc::new(new_api(Some(daemon.path.clone())));
        // Every action the screen can make, in an order that exercises each.
        let actions = vec![
            HistoryAction::Choose(flow("orders")),
            HistoryAction::MoreRuns,
            HistoryAction::ReloadRuns,
            HistoryAction::OpenRun(RunId::new("run-1".into())),
            HistoryAction::CloseRun,
            HistoryAction::OpenDry,
            HistoryAction::EditSample(format!("{{\"customer\":\"{SAMPLE_CANARY}\"}}")),
            HistoryAction::RunDry,
            HistoryAction::CloseDry,
            HistoryAction::Choose(flow("pick")),
            HistoryAction::OpenDry,
            HistoryAction::RunDry,
            HistoryAction::Reload,
        ];
        let mut dom = VirtualDom::new_with_props(drive, Drive { api, actions });
        dom.rebuild_in_place();
        // The dry run is read after a second; the last action (Reload) lists the flows again.
        for _ in 0..600 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(10), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
            if calls(&seen, "flow.list").len() >= 2 {
                break;
            }
        }
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Orders") && html.contains("Pick list"),
            "{html}"
        );
        assert!(
            !html.contains("Held import"),
            "a flow held as an import has no history: {html}"
        );
        assert!(!html.contains(SAMPLE_CANARY), "{html}");
        let called: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r["method"].as_str().unwrap().to_owned())
            .collect();
        for method in &called {
            assert!(
                [
                    "auth",
                    "api.info",
                    "flow.list",
                    "flow.history",
                    "flow.run_status",
                    "flow.run"
                ]
                .contains(&method.as_str()),
                "the screen called {method}: {called:?}"
            );
        }
        // The dry run ran once: the flow that is off made no call. And it was a dry run.
        let runs = calls(&seen, "flow.run");
        assert_eq!(runs.len(), 1, "{called:?}");
        assert_eq!(runs[0]["params"]["mode"], "dry");
        assert_eq!(runs[0]["params"]["flow_id"], "orders");
        assert_eq!(runs[0]["params"]["trigger"]["customer"], SAMPLE_CANARY);
        // No call that answers, retries or cancels a run, and none of the unconfirmed ones but flow.run.
        for method in [
            "flow.confirm_run",
            "flow.cancel_run",
            "flow.resolve_run",
            "flow.approve_import",
            "flow.import",
            "flow.set_enabled",
            "flow.delete",
            "flow.put",
            "automation.pause",
            "automation.resume",
            "connection.release",
        ] {
            assert!(!called.iter().any(|m| m == method), "{method}");
        }
        // Every history page was asked for in 25 (within the cap of 100).
        for request in calls(&seen, "flow.history") {
            assert_eq!(request["params"]["limit"], 25);
        }
        assert!(!format!("{called:?}").contains(CANARY));
        drop(daemon);
    });
}

#[derive(Props, Clone, PartialEq)]
struct Shown {
    state: reyin_editor_core::screens::automation::history_model::HistoryState,
    flows: Vec<reyin_editor_core::screens::automation::history_model::FlowChoice>,
    chosen: Option<ChosenView>,
}

fn shown(p: Shown) -> Element {
    rsx! {
        HistoryView {
            state: p.state,
            flows: p.flows,
            more_flows: false,
            chosen: p.chosen,
            on_event: |_: HistoryAction| {},
        }
    }
}

#[test]
fn hostile_history_through_the_real_adapter_is_inert() {
    // Every text field of the three replies carries the raw corpus string (control characters and
    // all); the real adapter parses it and the real screen draws what the adapter gave. The
    // per-field labels (`Type.field`) that `tests/corpus_fields.rs` requires are in
    // `screens/automation/history/tests.rs`.
    assert_raw_corpus_inert(
        "the history screen through the real adapter: every text field of the replies",
        |raw| {
            let raw = raw.to_owned();
            local(async move {
                let hostile = raw.clone();
                let (daemon, _) = recording(move |request, _| {
                    match request["method"].as_str().unwrap() {
                        "flow.list" => Reply::Result(json!({"flows": [
                            {"flow_id": "hostile", "name": hostile, "revision": 1, "enabled": true,
                             "approved": true, "state": "active_revision"}
                        ]})),
                        "flow.history" => Reply::Result(json!({"runs": [
                        {"run_id": "run-h", "state": "awaiting_confirmation", "trigger_kind": hostile,
                         "started_at": 1_700_000_000, "error_code": hostile, "excerpt": hostile},
                        {"run_id": "run-i", "state": hostile, "trigger_kind": "event", "error_code": hostile}
                    ], "next_cursor": null})),
                        "flow.run_status" => Reply::Result(json!({
                            "state": "awaiting_confirmation", "seq": 2,
                            "steps": [{"step": hostile, "state": hostile, "attempts": 2, "error_code": hostile}],
                            "batches": [{"batch_id": hostile, "state": hostile}],
                            "awaiting": {"hold": hostile, "step": hostile, "labels": 4}
                        })),
                        _ => Reply::Result(good_info()),
                    }
                });
                let api = new_api(Some(daemon.path.clone()));
                let flows = api
                    .list_flows(PageRequest::control(25), None)
                    .await
                    .unwrap();
                let flow_id = flows.items()[0].id.clone();
                let runs = api
                    .flow_history(
                        &flow_id,
                        RunFilter::default(),
                        PageRequest::control(25),
                        None,
                    )
                    .await
                    .unwrap();
                let first = runs.items()[0].id.clone();
                let detail = api.run_detail(&first).await.unwrap();
                let mut model = HistoryModel::new();
                model.begin_read(true);
                let g = model.list_generation();
                model.apply_flows(g, &flows);
                model.choose(&flow_id);
                let g = model.runs_generation();
                model.apply_runs_first(&flow_id, g, Ok(runs));
                assert!(model.open_run(&first));
                let g = model.open_generation();
                model.apply_detail(&first, g, Ok(detail));
                VirtualDom::new_with_props(
                    shown,
                    Shown {
                        state: model.state(),
                        flows: model.flows().to_vec(),
                        chosen: model.chosen().map(|flow| ChosenView {
                            flow: flow.clone(),
                            runs: model.runs().cloned(),
                            open: model.open().cloned(),
                            dry: model.dry().clone(),
                        }),
                    },
                )
            })
        },
    );
}
