//! The hub adapter against the fake daemon of `tests.rs` (a socket in a temporary directory, a
//! canary token that must never print). Every reply carries hostile text; every call that
//! changes state is checked for the parameters it sends and the key it uses.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local, new_api};
use super::*;
use crate::host::confirm::{ConfirmKind, MislabelledPort, SpyPort, TestPort};
use reyin_editor_core::screens::automation::hub::{
    CODE_NEEDS_APPROVAL, ConnectionName, FlowId, FlowState, HubApi, LastRun, ListenerState,
    NotRunningReason, Outcome, PollerState, RunProblem, RunState, TriggerKind,
};
use reyin_editor_core::screens::{ApiErrorKind, Cursor, PageRequest, corpus::XSS_CORPUS};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";

/// The requests a fake daemon saw after `auth`, in order.
type Seen = Arc<StdMutex<Vec<Value>>>;

/// A fake daemon that records every request after `auth` and answers with `answer`.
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

fn methods(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|r| r["method"].as_str().unwrap().to_owned())
        .collect()
}

fn flow_json(id: &str, name: &str) -> Value {
    json!({
        "flow_id": id, "name": name, "revision": 3, "enabled": true, "updated_at": 1_700_000_000u64,
        "triggers": [{"kind": "webhook", "connection": HOSTILE, "topic": HOSTILE, "reconcile_secs": 300}],
        "held": true, "approved": true, "state": "active_revision"
    })
}

#[test]
fn list_flows_maps_fields_and_cleans_text() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => Reply::Result(json!({
                "flows": [
                    flow_json("shipping-label", HOSTILE),
                    {"flow_id": "", "name": "no id"},
                    {"flow_id": "held-one", "name": "H", "enabled": false, "approved": false,
                     "state": "imported_inactive", "triggers": [{"kind": "<script>"}]},
                ],
                "next_cursor": "50"
            })),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .list_flows(PageRequest::control(25), None)
            .await
            .expect("page");
        // A row with no id is skipped; the others are mapped.
        assert_eq!(page.items().len(), 2);
        let first = &page.items()[0];
        assert_eq!(
            first.id.as_str(),
            "shipping-label",
            "the id goes back unchanged"
        );
        assert_eq!(first.name.as_str(), "<img src=x onerror=alert(1)> ");
        assert_eq!(
            (first.revision, first.enabled, first.approved, first.held),
            (3, true, true, true)
        );
        assert_eq!(first.state, FlowState::ActiveRevision);
        assert_eq!(first.last, LastRun::NotRead);
        let trigger = &first.triggers[0];
        assert_eq!(trigger.kind, TriggerKind::Webhook);
        for part in [&trigger.connection, &trigger.topic] {
            let part = part.as_ref().unwrap();
            assert!(!part.as_str().contains('\u{202E}') && !part.as_str().contains('\n'));
        }
        assert_eq!(trigger.reconcile_secs, Some(300));
        let held = &page.items()[1];
        assert_eq!(held.state, FlowState::ImportedInactive);
        assert_eq!(held.triggers[0].kind, TriggerKind::Other);
        assert_eq!(page.next, Some(Cursor::new("50".into())));
        // Neither the rows nor the adapter show the token or the raw id in Debug output.
        let debug = format!("{page:?} {api:?}");
        assert!(!debug.contains(CANARY) && !debug.contains("shipping-label"));
    });
}

#[test]
fn list_flows_pages_by_cursor_within_100() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            // A daemon that ignores the limit and sends 150 rows.
            if request["method"] == "flow.list" {
                let rows: Vec<Value> = (0..150).map(|i| flow_json(&format!("f{i}"), "n")).collect();
                Reply::Result(json!({"flows": rows, "next_cursor": null}))
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        // The limit sent never passes 100, and the page never holds more than was asked for.
        let page = api
            .list_flows(
                PageRequest::control(u32::MAX),
                Some(Cursor::new("77".into())),
            )
            .await
            .expect("page");
        assert_eq!(page.items().len(), 100);
        assert!(page.next.is_none());
        let page = api
            .list_flows(PageRequest::control(25), None)
            .await
            .expect("page");
        assert_eq!(page.items().len(), 25);
        let seen = seen.lock().unwrap();
        let lists: Vec<&Value> = seen.iter().filter(|r| r["method"] == "flow.list").collect();
        assert_eq!(lists[0]["params"]["limit"], 100);
        assert_eq!(
            lists[0]["params"]["cursor"], "77",
            "the cursor goes back as it came"
        );
        assert_eq!(lists[1]["params"]["limit"], 25);
        assert!(lists[1]["params"].get("cursor").is_none());
    });
}

#[test]
fn set_enabled_reuses_its_key_once_after_an_unknown_outcome() {
    local(async {
        // The first two attempts lose the connection; every later one answers.
        let (daemon, seen) = recording(|request, n| {
            if request["method"] == "flow.set_enabled" && n <= 2 {
                Reply::Close
            } else {
                Reply::Result(json!({"flow_id": "f", "enabled": true, "revision": 1}))
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let flow = FlowId::new("f".into());
        let keys = |seen: &Seen| -> Vec<String> {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|r| r["method"] == "flow.set_enabled")
                .map(|r| r["params"]["idempotency_key"].as_str().unwrap().to_owned())
                .collect()
        };
        // First attempt: unknown outcome (the connection closed). Its key is kept.
        let error = api.set_flow_enabled(&flow, true).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::UnknownOutcome);
        assert_eq!(
            error.message.as_str(),
            ApiErrorKind::UnknownOutcome.sentence()
        );
        assert_eq!(api.session.kept_keys(), 1);
        // The same action again reuses it, and fails unknown again: the key is not kept twice.
        api.set_flow_enabled(&flow, true).await.unwrap_err();
        assert_eq!(api.session.kept_keys(), 0, "exactly one retry");
        let sent = keys(&seen);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1], "the retry carries the first key");
        // The third attempt is a new action with a new key; success keeps nothing.
        api.set_flow_enabled(&flow, true).await.expect("answered");
        let sent = keys(&seen);
        assert_ne!(sent[2], sent[0]);
        assert_eq!(api.session.kept_keys(), 0);
        // A different action (turning it off) never takes the kept key of another, and its success
        // ends the first action's wait for a retry.
        let (daemon, seen) = recording(|request, n| {
            if request["method"] == "flow.set_enabled" && n == 1 {
                Reply::Close
            } else {
                Reply::Result(json!({"flow_id": "f", "enabled": false, "revision": 1}))
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        api.set_flow_enabled(&flow, true).await.unwrap_err();
        api.set_flow_enabled(&flow, false)
            .await
            .expect("another action");
        let sent = keys(&seen);
        assert_ne!(sent[0], sent[1]);
        assert_eq!(
            api.session.kept_keys(),
            0,
            "a later success forgets the first action's key (see a_kept_key_does_not_outlive_a_later_action)"
        );
        assert!(!format!("{api:?}").contains(&sent[0]));
        // A definite refusal drops the key at once.
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "flow.delete" {
                Reply::Err(-32010, "unknown flow <script>")
            } else {
                Reply::Result(good_info())
            }
        });
        let api = new_api(Some(daemon.path.clone()));
        let error = api.delete_flow(&flow).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert_eq!(api.session.kept_keys(), 0);
        assert!(!format!("{error:?}").contains("script"));
    });
}

#[test]
fn refused_enable_reads_the_list_again_for_the_reason() {
    local(async {
        let approved = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&approved);
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.set_enabled" => {
                        Reply::Err(-32011, "approval_required: <b>never approved</b>")
                    }
                    "flow.list" => Reply::Result(json!({"flows": [
                {"flow_id": "other", "approved": false},
                {"flow_id": "f", "name": "F", "approved": *flag.lock().unwrap()},
            ], "next_cursor": null})),
                    _ => Reply::Result(good_info()),
                },
            );
        let api = new_api(Some(daemon.path.clone()));
        let flow = FlowId::new("f".into());
        // Not approved: the screen gets the approval code and the fixed sentence of a refusal.
        let error = api.set_flow_enabled(&flow, true).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Refused);
        assert_eq!(error.code, Some(CODE_NEEDS_APPROVAL));
        assert_eq!(error.message.as_str(), ApiErrorKind::Refused.sentence());
        assert!(!format!("{error:?}").contains("never approved"));
        assert_eq!(
            methods(&seen).iter().filter(|m| *m == "flow.list").count(),
            1
        );
        // Approved, so the reason is something else: a plain refusal, no code.
        *approved.lock().unwrap() = true;
        let error = api.set_flow_enabled(&flow, true).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Refused);
        assert_eq!(error.code, Some("refused"));
        // Turning a flow off is never explained by approval, and asks nothing again.
        let before = methods(&seen).len();
        api.set_flow_enabled(&flow, false).await.unwrap_err();
        assert_eq!(methods(&seen).len(), before + 1);
    });
}

#[test]
fn resume_asks_the_port_before_any_call() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "automation.resume" => Reply::Result(json!({"paused": false})),
            _ => Reply::Result(good_info()),
        });
        // At the moment the dialog is asked, the daemon has seen nothing: not even a connection.
        let seen_at_ask = Rc::new(RefCell::new(None::<usize>));
        // `methods` counts every line the daemon read, the authentication included.
        let (probe, store) = (Arc::clone(&daemon.methods), Rc::clone(&seen_at_ask));
        let port = Rc::new(SpyPort::new(true, move || {
            *store.borrow_mut() = Some(probe.lock().unwrap().len());
        }));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(api.resume_automation().await, Ok(Outcome::Done));
        assert_eq!(port.asked(), 1);
        assert_eq!(*seen_at_ask.borrow(), Some(0));
        assert!(
            daemon
                .methods
                .lock()
                .unwrap()
                .first()
                .is_some_and(|m| m == "auth")
        );
        // The confirmed call carries the daemon's confirm member and a key.
        let resume = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "automation.resume")
            .cloned()
            .unwrap();
        assert_eq!(resume["params"]["confirm"], true);
        assert!(
            resume["params"]["idempotency_key"]
                .as_str()
                .is_some_and(|k| k.len() >= 16)
        );
    });
}

#[test]
fn declined_resume_sends_nothing() {
    local(async {
        let (daemon, seen) = recording(|_, _| Reply::Result(good_info()));
        let port = Rc::new(TestPort::person(false));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(api.resume_automation().await, Ok(Outcome::Declined));
        assert_eq!(port.asked.get(), 1);
        // No connection was even made, and a build with no dialog declines the same way.
        assert!(daemon.methods.lock().unwrap().is_empty());
        assert!(seen.lock().unwrap().is_empty());
        let api = new_api(Some(daemon.path.clone()));
        assert_eq!(api.resume_automation().await, Ok(Outcome::Declined));
        assert!(daemon.methods.lock().unwrap().is_empty());
        let conn = ConnectionName::new("harbor".into());
        // Release declined: the list is read for the dialog's name, the release is never sent.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(
                json!({"connections": [{"connection": "harbor", "preset": "shop"}], "next_cursor": null}),
            ),
            _ => Reply::Result(good_info()),
        });
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(false)));
        assert_eq!(api.release_connection(&conn).await, Ok(Outcome::Declined));
        assert!(!methods(&seen).iter().any(|m| m == "connection.release"));
    });
}

#[test]
fn release_answer_cannot_be_spent_on_resume() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(
                json!({"connections": [{"connection": "harbor", "preset": "shop"}], "next_cursor": null}),
            ),
            _ => Reply::Result(
                json!({"paused": false, "connection": "harbor", "quarantined": false}),
            ),
        });
        // A person confirmed the release dialog; that answer is for a release only.
        let release_only = Rc::new(MislabelledPort {
            answers_for: ConfirmKind::ReleaseConnection,
        });
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), release_only);
        assert_eq!(api.resume_automation().await, Ok(Outcome::Declined));
        assert!(!methods(&seen).iter().any(|m| m == "automation.resume"));
        // And the other way round.
        let resume_only = Rc::new(MislabelledPort {
            answers_for: ConfirmKind::ResumeAutomation,
        });
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), resume_only);
        let conn = ConnectionName::new("harbor".into());
        assert_eq!(api.release_connection(&conn).await, Ok(Outcome::Declined));
        assert!(!methods(&seen).iter().any(|m| m == "connection.release"));
    });
}

#[test]
fn release_names_the_connection_from_the_daemons_list() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({"connections": [
                {"connection": "other", "preset": "x"}, {"connection": "harbor", "preset": "shop"}
            ], "next_cursor": null})),
            "connection.release" => {
                Reply::Result(json!({"connection": "harbor", "quarantined": false}))
            }
            _ => Reply::Result(good_info()),
        });
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        let harbor = ConnectionName::new("harbor".into());
        assert_eq!(api.release_connection(&harbor).await, Ok(Outcome::Done));
        let sent = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "connection.release")
            .cloned()
            .unwrap();
        assert_eq!(sent["params"]["connection"], "harbor");
        assert_eq!(sent["params"]["confirm"], true);
        // A name the daemon does not list is not found, and the person is never asked.
        let ghost = ConnectionName::new("ghost".into());
        let error = api.release_connection(&ghost).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert_eq!(port.asked.get(), 1);
    });
}

#[test]
fn a_retried_confirmed_call_asks_a_new_dialog() {
    local(async {
        let (daemon, seen) = recording(|request, n| {
            if request["method"] == "automation.resume" && n == 1 {
                Reply::Close
            } else {
                Reply::Result(json!({"paused": false}))
            }
        });
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(
            api.resume_automation().await.unwrap_err().kind,
            ApiErrorKind::UnknownOutcome
        );
        assert_eq!(api.resume_automation().await, Ok(Outcome::Done));
        assert_eq!(
            port.asked.get(),
            2,
            "a retry asks again: the confirmation is never kept"
        );
        let sent = seen.lock().unwrap();
        let keys: Vec<&str> = sent
            .iter()
            .filter(|r| r["method"] == "automation.resume")
            .map(|r| r["params"]["idempotency_key"].as_str().unwrap())
            .collect();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], keys[1]);
    });
}

#[test]
fn pause_and_quarantine_are_unconfirmed_and_listed() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "automation.pause" => Reply::Result(json!({"paused": true})),
            "connection.quarantine" => {
                Reply::Result(json!({"connection": "harbor", "quarantined": true}))
            }
            "flow.delete" => Reply::Result(json!({"flow_id": "f", "deleted": true})),
            "flow.set_enabled" => {
                Reply::Result(json!({"flow_id": "f", "enabled": true, "revision": 1}))
            }
            // A dry run answers with the run it made.
            "flow.run" => Reply::Result(json!({"run_id": "run-d1", "state": "queued", "seq": 0})),
            // The builder's save reads the flow first (a new flow: not found).
            "flow.get" => Reply::Err(-32010, "no such flow"),
            "flow.put" => {
                Reply::Result(json!({"flow_id": "f", "revision": 1, "state": "imported_inactive"}))
            }
            _ => Reply::Result(good_info()),
        });
        // A port that must not be asked: these calls have no native dialog.
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.pause_automation().await.expect("pause");
        api.quarantine_connection(&ConnectionName::new("harbor".into()))
            .await
            .expect("quarantine");
        let flow = FlowId::new("f".into());
        api.delete_flow(&flow).await.expect("delete");
        api.set_flow_enabled(&flow, true).await.expect("enable");
        {
            use reyin_editor_core::screens::automation::builder_api::BuilderApi;
            let mut draft = reyin_editor_core::screens::automation::builder::FlowDraft::new_flow();
            draft.id = "f".to_owned();
            api.flow_put(&draft, None).await.expect("put");
        }
        {
            // A dry run, which needs no dialog either.
            use reyin_editor_core::screens::automation::history::HistoryApi;
            let start = api.dry_run(&flow, None).await.expect("dry run");
            assert_eq!(start.run.as_str(), "run-d1");
        }
        assert_eq!(port.asked.get(), 0);
        let sent = seen.lock().unwrap();
        // The hub's own calls: the batch calls are exercised by `batch_tests`, and the two
        // of the import wizard and `flow.discard_held` need a flow file or a waiting run; `import_tests.rs`
        // (`import_sends_inline_with_one_key`, `keep_the_old_one_discards_exactly_the_reviewed_draft_
        // without_a_dialog`) and `answers_tests.rs` (`stop_is_unconfirmed_and_listed`) make the same
        // checks for them.
        for method in UNCONFIRMED_MUTATIONS.iter().filter(|m| {
            !m.starts_with("batch.")
                && !["flow.import", "flow.cancel_run", "flow.discard_held"].contains(m)
        }) {
            let request = sent
                .iter()
                .find(|r| r["method"] == *method)
                .unwrap_or_else(|| panic!("{method} was not called"));
            assert!(
                request["params"].get("confirm").is_none(),
                "{method} sends no confirm"
            );
            assert!(request["params"]["idempotency_key"].is_string(), "{method}");
        }
        assert_eq!(
            UNCONFIRMED_MUTATIONS,
            [
                "flow.set_enabled",
                "flow.delete",
                "automation.pause",
                "connection.quarantine",
                "flow.put",
                "flow.run",
                "flow.import",
                "flow.cancel_run",
                "flow.discard_held",
                "batch.cancel"
            ]
        );
    });
}

#[test]
fn a_missing_feature_is_unavailable_without_a_call() {
    local(async {
        // No transport on this platform: every hub call is "unavailable" and nothing is connected.
        let api = new_api(None);
        let flow = FlowId::new("f".into());
        let name = ConnectionName::new("c".into());
        let errors = [
            api.list_flows(PageRequest::control(25), None)
                .await
                .unwrap_err(),
            api.last_run(&flow).await.unwrap_err(),
            api.set_flow_enabled(&flow, true).await.unwrap_err(),
            api.delete_flow(&flow).await.unwrap_err(),
            api.hooks_status().await.unwrap_err(),
            api.pause_automation().await.unwrap_err(),
            api.list_connections(PageRequest::control(25), None)
                .await
                .unwrap_err(),
            api.connection_quarantined(&name).await.unwrap_err(),
            api.quarantine_connection(&name).await.unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.kind, ApiErrorKind::Unavailable);
            assert_eq!(error.code, Some(ApiError::CODE_NOT_ON_THIS_PLATFORM));
        }
        // A daemon that does not say whether a connection is quarantined is not assumed to say no.
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"connection": "c"})));
        let api = new_api(Some(daemon.path.clone()));
        assert_eq!(
            api.connection_quarantined(&name).await.unwrap_err().kind,
            ApiErrorKind::Unavailable
        );
    });
}

#[test]
fn hooks_status_without_listener_is_listener_off() {
    local(async {
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "hooks.status" {
                Reply::Err(-32070, "no connection is configured")
            } else {
                Reply::Result(good_info())
            }
        });
        let status = new_api(Some(daemon.path.clone()))
            .hooks_status()
            .await
            .expect("not an error");
        assert_eq!(status.listener.state, ListenerState::NotRunning);
        assert!(status.connections.is_empty() && !status.engine_paused());
        // Another busy answer is still an error.
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "hooks.status" {
                Reply::Err(-32017, "journal busy <script>")
            } else {
                Reply::Result(good_info())
            }
        });
        let error = new_api(Some(daemon.path.clone()))
            .hooks_status()
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Busy);
        assert!(!format!("{error:?}").contains("script"));
    });
}

#[test]
fn the_listener_off_phrase_is_the_daemons() {
    // The facade drops the error code, so the adapter matches the daemon's one phrase: read the
    // daemon's source so the two cannot drift.
    let source = std::fs::read_to_string(format!(
        "{}/../../bins/reyind/src/hooks_methods.rs",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("the daemon's hooks source");
    let at = source.find("async fn status(").expect("status handler");
    let handler = &source[at..at + 400];
    assert!(
        handler.contains("-32070") && handler.contains(hub::LISTENER_OFF_PHRASE),
        "{handler}"
    );
}

#[test]
fn hooks_status_parses_the_whole_reply() {
    local(async {
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "hooks.status" {
                Reply::Result(json!({
                    "listener": {"state": "listening", "bind": HOSTILE, "tls": true, "tls_not_after": 1_800_000_000i64, "allow_non_loopback": false},
                    "connections": [{
                        "connection": HOSTILE, "last_verified_at": 1_700_000_000u64, "accepted": 9, "duplicate": 2,
                        "rejected": {"auth": 3, "rate_limited": 2, "body_too_large": 1, "not_found": 1, "weird": 4},
                        "secret_ok": true, "queue_depth": 5, "expiring_soon": 1, "clock_skew_ms": -1500,
                        "polling": [
                            {"topic": "orders", "role": "poll", "every_secs": 300, "state": "backoff",
                             "consecutive_failures": 2, "last_error": HOSTILE, "last_success_at": 1_699_999_000u64,
                             "truncated_runs": 1, "throttled_runs": 0},
                            {"topic": "orders", "role": "reconcile", "state": "not_running", "reason": "engine_paused"}
                        ],
                        "credential": "separate"
                    }],
                    "held_expiring": 1, "expiring_window_secs": 900, "tls_handshake_failures": 7,
                    "warnings": [HOSTILE]
                }))
            } else {
                Reply::Result(good_info())
            }
        });
        let status = new_api(Some(daemon.path.clone()))
            .hooks_status()
            .await
            .expect("status");
        assert_eq!(status.listener.state, ListenerState::Listening);
        assert!(status.listener.tls && status.listener.tls_not_after == Some(1_800_000_000));
        let bind = status.listener.bind.as_ref().unwrap();
        assert!(!bind.as_str().contains('\n') && !bind.as_str().contains('\u{202E}'));
        assert_eq!(
            (
                status.tls_handshake_failures,
                status.held_expiring,
                status.expiring_window_secs
            ),
            (7, 1, 900)
        );
        let c = &status.connections[0];
        assert_eq!(
            (c.accepted, c.duplicate, c.queue_depth, c.clock_skew_ms),
            (9, 2, 5, Some(-1500))
        );
        // The daemon's real keys land on their own counters; only a key it never sends is Other.
        assert_eq!(
            (
                c.rejected.auth,
                c.rejected.rate_limited,
                c.rejected.body_too_large,
                c.rejected.not_found,
                c.rejected.other
            ),
            (3, 2, 1, 1, 4)
        );
        assert_eq!(c.polling[0].state, PollerState::Backoff);
        assert_eq!(c.polling[1].reason, Some(NotRunningReason::EnginePaused));
        assert_eq!(
            c.credential,
            Some(reyin_editor_core::screens::automation::hub::Credential::Separate)
        );
        assert!(status.engine_paused());
        assert_eq!(status.rejected_total(), 11);
        assert!(!status.warnings[0].as_str().contains('\u{202E}'));
        assert_eq!(status.queue_depth(&c.id), Some(5));
        // An older daemon leaves `queue_depth_capped` out: the count reads as exact.
        assert!(!c.queue_depth_capped && !status.queue_depth_capped(&c.id));
    });
}

#[test]
fn hooks_status_reads_the_capped_flag_per_connection() {
    local(async {
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "hooks.status" {
                Reply::Result(json!({
                    "listener": {"state": "listening"},
                    "connections": [
                        {"connection": "shop-a", "queue_depth": 1000, "queue_depth_capped": true},
                        {"connection": "shop-b", "queue_depth": 24, "queue_depth_capped": true},
                        {"connection": "shop-c", "queue_depth": 3, "queue_depth_capped": "yes"}
                    ],
                    "warnings": []
                }))
            } else {
                Reply::Result(good_info())
            }
        });
        let status = new_api(Some(daemon.path.clone()))
            .hooks_status()
            .await
            .expect("status");
        let capped: Vec<_> = status
            .connections
            .iter()
            .map(|c| (c.queue_depth, c.queue_depth_capped))
            .collect();
        // A value that is not a boolean is not a claim: the count stays exact.
        assert_eq!(capped, vec![(1000, true), (24, true), (3, false)]);
    });
}

#[test]
fn last_run_goes_through_the_fixed_tables() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.history" => Reply::Result(json!({"runs": [
                {"run_id": "run_x", "state": "failed", "error_code": "print_count_unknown", "started_at": 100, "ended_at": 160, "excerpt": HOSTILE},
            ], "next_cursor": null})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let flow = FlowId::new("f".into());
        let run = api
            .last_run(&flow)
            .await
            .expect("history")
            .expect("one run");
        assert_eq!(
            (run.state, run.problem),
            (RunState::Failed, Some(RunProblem::PrintCountUnknown))
        );
        assert_eq!((run.started_at, run.ended_at), (Some(100), Some(160)));
        let sent = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "flow.history")
            .cloned()
            .unwrap();
        assert_eq!(sent["params"], json!({"flow_id": "f", "limit": 1}));
        // A hostile state and code become Unknown and Other, never text; no run is None.
        let (daemon, _) = recording(|_, _| {
            Reply::Result(json!({"runs": [
                {"state": HOSTILE, "error_code": HOSTILE}
            ]}))
        });
        let run = new_api(Some(daemon.path.clone()))
            .last_run(&flow)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (run.state, run.problem),
            (RunState::Unknown, Some(RunProblem::Other))
        );
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"runs": []})));
        assert!(
            new_api(Some(daemon.path.clone()))
                .last_run(&flow)
                .await
                .unwrap()
                .is_none()
        );
    });
}

#[test]
fn connections_list_and_quarantine_state_are_read() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({"connections": [
                {"connection": HOSTILE, "preset": HOSTILE, "secret_present": true, "flows": 2},
            ], "next_cursor": "1"})),
            "connection.get" => Reply::Result(json!({"connection": "c", "quarantined": true})),
            _ => Reply::Result(good_info()),
        });
        let api = new_api(Some(daemon.path.clone()));
        let page = api
            .list_connections(PageRequest::control(25), None)
            .await
            .expect("page");
        let row = &page.items()[0];
        assert!(row.secret_present && row.flows == 2);
        for text in [&row.name, &row.preset] {
            assert!(!text.as_str().contains('\u{202E}') && !text.as_str().contains('\n'));
        }
        assert_eq!(page.next, Some(Cursor::new("1".into())));
        assert_eq!(api.connection_quarantined(&row.id).await, Ok(true));
        let get = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "connection.get")
            .cloned()
            .unwrap();
        assert_eq!(get["params"]["connection"].as_str(), Some(row.id.as_str()));
    });
}

#[test]
fn every_hub_reply_is_clean_for_the_whole_corpus() {
    // The corpus goes through the real adapter in every text field of every parsed reply.
    for raw in XSS_CORPUS {
        local(async move {
            let (daemon, _) = recording(move |request, _| {
                match request["method"].as_str().unwrap() {
                    "flow.list" => {
                        Reply::Result(json!({"flows": [flow_json("f", raw)], "next_cursor": null}))
                    }
                    "connection.list" => Reply::Result(
                        json!({"connections": [{"connection": raw, "preset": raw}], "next_cursor": null}),
                    ),
                    "hooks.status" => Reply::Result(json!({
                        "listener": {"state": raw, "bind": raw},
                        "connections": [{"connection": raw, "polling": [{"topic": raw, "last_error": raw}]}],
                        "warnings": [raw]
                    })),
                    _ => Reply::Result(good_info()),
                }
            });
            let api = new_api(Some(daemon.path.clone()));
            let flows = api
                .list_flows(PageRequest::control(25), None)
                .await
                .unwrap();
            let connections = api
                .list_connections(PageRequest::control(25), None)
                .await
                .unwrap();
            let status = api.hooks_status().await.unwrap();
            let shown = format!("{flows:?}{connections:?}{status:?}");
            // Debug of a DisplayText is its text in quotes; no control, bidi or invisible character
            // survives in it (they would show as escapes of a kept character).
            assert!(
                !shown.contains('\u{202E}') && !shown.contains('\u{0}'),
                "{raw:?}"
            );
            for text in flows.items().iter().flat_map(|f| [&f.name]) {
                assert!(text.chars() <= NAME_CHARS_LIMIT, "{raw:?}");
            }
        });
    }
}

const NAME_CHARS_LIMIT: usize = 80;

#[test]
fn automation_paused_reads_automation_status() {
    local(async {
        for (reply, want) in [
            (json!({"paused": true, "quarantined": []}), true),
            (json!({"paused": false, "quarantined": ["a"]}), false),
        ] {
            let (daemon, seen) = recording(move |request, _| {
                if request["method"] == "automation.status" {
                    Reply::Result(reply.clone())
                } else {
                    Reply::Result(good_info())
                }
            });
            let api = new_api(Some(daemon.path.clone()));
            assert_eq!(api.automation_paused().await, Ok(want));
            let sent = seen
                .lock()
                .unwrap()
                .iter()
                .find(|r| r["method"] == "automation.status")
                .cloned()
                .unwrap();
            assert_eq!(sent["params"], json!({}), "a read with no parameters");
        }
        // No answer in the reply is not "running": the kill switch must not lie.
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"quarantined": []})));
        assert_eq!(
            new_api(Some(daemon.path.clone()))
                .automation_paused()
                .await
                .unwrap_err()
                .kind,
            ApiErrorKind::Unavailable
        );
        // A daemon without the read: an error, never a guess.
        let (daemon, _) = recording(|request, _| {
            if request["method"] == "automation.status" {
                Reply::Err(-32601, "method not found <b>x</b>")
            } else {
                Reply::Result(good_info())
            }
        });
        let error = new_api(Some(daemon.path.clone()))
            .automation_paused()
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Refused);
        assert!(!format!("{error:?}").contains("<b>"));
    });
}

// ---- kept keys, expiry and the pairing of method and dialog -------------------------------------------

/// A daemon that loses the connection on the first call of each listed method (the call is
/// counted as seen, so the daemon may have applied it) and answers every other call.
fn flaky(methods: &'static [&'static str]) -> (super::tests::Fake, Seen) {
    let failed = Arc::new(StdMutex::new(Vec::<String>::new()));
    recording(move |request, _| {
        let method = request["method"].as_str().unwrap().to_owned();
        if methods.contains(&method.as_str()) && !failed.lock().unwrap().contains(&method) {
            failed.lock().unwrap().push(method);
            return Reply::Close;
        }
        match method.as_str() {
            "connection.list" => Reply::Result(
                json!({"connections": [{"connection": "harbor", "preset": "s"}], "next_cursor": null}),
            ),
            "automation.pause" => Reply::Result(json!({"paused": true})),
            _ => Reply::Result(
                json!({"paused": false, "flow_id": "f", "enabled": true, "revision": 1, "connection": "harbor", "quarantined": true}),
            ),
        }
    })
}

/// The idempotency keys sent with `method`, in order.
fn keys_of(seen: &Seen, method: &str) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == method)
        .map(|r| r["params"]["idempotency_key"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_kept_key_does_not_outlive_a_later_action() {
    local(async {
        let flow = FlowId::new("f".into());
        let harbor = ConnectionName::new("harbor".into());
        // Pause: the answer is lost (the daemon may have paused), automation is resumed, and the
        // next Pause must act: a replayed key would answer "paused" and do nothing.
        let (daemon, seen) = flaky(&["automation.pause"]);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.pause_automation().await.unwrap_err();
        assert_eq!(api.session.kept_keys(), 1);
        assert_eq!(api.resume_automation().await, Ok(Outcome::Done));
        assert_eq!(
            api.session.kept_keys(),
            0,
            "a later success forgets the kept keys"
        );
        api.pause_automation().await.expect("pause");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys.len(), 2, "the daemon saw two pause calls");
        assert_ne!(keys[0], keys[1], "the second Pause is a new action");
        // Turn on (unknown), turn off (ok), turn on again: a new key.
        let (daemon, seen) = flaky(&["flow.set_enabled"]);
        let api = new_api(Some(daemon.path.clone()));
        api.set_flow_enabled(&flow, true).await.unwrap_err();
        api.set_flow_enabled(&flow, false).await.expect("off");
        api.set_flow_enabled(&flow, true).await.expect("on");
        let keys = keys_of(&seen, "flow.set_enabled");
        assert_eq!(keys.len(), 3);
        assert_ne!(keys[0], keys[2]);
        // Resume (unknown), release (ok), resume again: a new key and a new dialog.
        let (daemon, seen) = flaky(&["automation.resume"]);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.resume_automation().await.unwrap_err();
        assert_eq!(api.release_connection(&harbor).await, Ok(Outcome::Done));
        assert_eq!(api.resume_automation().await, Ok(Outcome::Done));
        let keys = keys_of(&seen, "automation.resume");
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert_eq!(port.asked.get(), 3);
        // Quarantine (unknown), release (ok), quarantine again.
        let (daemon, seen) = flaky(&["connection.quarantine"]);
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        api.quarantine_connection(&harbor).await.unwrap_err();
        assert_eq!(api.release_connection(&harbor).await, Ok(Outcome::Done));
        api.quarantine_connection(&harbor)
            .await
            .expect("quarantine");
        let keys = keys_of(&seen, "connection.quarantine");
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        // The retry that is still the same action keeps its key (the old test, in this setting).
        let (daemon, seen) = flaky(&["automation.pause"]);
        let api = new_api(Some(daemon.path.clone()));
        api.pause_automation().await.unwrap_err();
        api.pause_automation().await.expect("the retry");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys[0], keys[1]);
        // A read in between does not forget it.
        let (daemon, seen) = flaky(&["automation.pause"]);
        let api = new_api(Some(daemon.path.clone()));
        api.pause_automation().await.unwrap_err();
        api.hooks_status().await.ok();
        assert_eq!(api.session.kept_keys(), 1);
        api.pause_automation().await.expect("retry after a read");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys[0], keys[1]);
    });
}

#[test]
fn two_lost_answers_in_a_row_do_not_replay_the_first_key() {
    local(async {
        let flow = FlowId::new("f".into());
        // Pause unknown (applied), Resume unknown (applied), Pause again: a new key. A replay of
        // the first key would answer "paused" and do nothing while automation runs.
        let (daemon, seen) = flaky(&["automation.pause", "automation.resume"]);
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        api.pause_automation().await.unwrap_err();
        api.resume_automation().await.unwrap_err();
        assert_eq!(
            api.session.kept_keys(),
            1,
            "only the latest action waits for its retry"
        );
        api.pause_automation().await.expect("a new action");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        // Turn on unknown, turn off unknown, turn on: a new key.
        let count = Arc::new(StdMutex::new(0usize));
        let counter = Arc::clone(&count);
        let (daemon, seen) = recording(move |request, _| {
            if request["method"] == "flow.set_enabled" {
                let mut n = counter.lock().unwrap();
                *n += 1;
                if *n <= 2 {
                    return Reply::Close;
                }
            }
            Reply::Result(json!({"flow_id": "f", "enabled": true, "revision": 1}))
        });
        let api = new_api(Some(daemon.path.clone()));
        api.set_flow_enabled(&flow, true).await.unwrap_err();
        api.set_flow_enabled(&flow, false).await.unwrap_err();
        api.set_flow_enabled(&flow, true)
            .await
            .expect("a new action");
        let keys = keys_of(&seen, "flow.set_enabled");
        assert_eq!(keys.len(), 3);
        assert_ne!(keys[0], keys[2]);
        // The latest action can still be retried at once.
        let (daemon, seen) = flaky(&["automation.pause", "automation.resume"]);
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        api.pause_automation().await.unwrap_err();
        api.resume_automation().await.unwrap_err();
        api.resume_automation()
            .await
            .expect("the retry of the latest");
        let keys = keys_of(&seen, "automation.resume");
        assert_eq!(keys[0], keys[1]);
    });
}

#[test]
fn a_retry_that_cannot_connect_keeps_its_key() {
    local(async {
        let (daemon, seen) = flaky(&["automation.pause"]);
        let api = new_api(Some(daemon.path.clone()));
        api.pause_automation().await.unwrap_err();
        assert_eq!(api.session.kept_keys(), 1);
        // The daemon is not reachable for a moment (its token file is out of the way): the retry
        // sends nothing and must not use up the one retry.
        let token = daemon.path.join("control.token");
        let away = daemon.path.join("control.token.away");
        std::fs::rename(&token, &away).unwrap();
        let error = api.pause_automation().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Transport, "nothing was sent");
        assert_eq!(api.session.kept_keys(), 1, "the key is given back");
        std::fs::rename(&away, &token).unwrap();
        api.pause_automation().await.expect("the retry");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], keys[1], "the retry used the first key");
    });
}

#[test]
fn a_kept_key_expires() {
    local(async {
        let (daemon, seen) = flaky(&["automation.pause"]);
        let api = new_api(Some(daemon.path.clone()));
        api.pause_automation().await.unwrap_err();
        api.session
            .age_kept(super::session::KEY_TTL + std::time::Duration::from_secs(1));
        api.pause_automation().await.expect("a new action");
        let keys = keys_of(&seen, "automation.pause");
        assert_ne!(keys[0], keys[1]);
        assert_eq!(api.session.kept_keys(), 0);
        // Just inside the window it is still kept.
        let (daemon, seen) = flaky(&["automation.pause"]);
        let api = new_api(Some(daemon.path.clone()));
        api.pause_automation().await.unwrap_err();
        api.session
            .age_kept(super::session::KEY_TTL - std::time::Duration::from_secs(5));
        api.pause_automation().await.expect("the retry");
        let keys = keys_of(&seen, "automation.pause");
        assert_eq!(keys[0], keys[1]);
    });
}

#[test]
fn a_failed_connect_keeps_no_key_and_is_not_an_unknown_outcome() {
    local(async {
        let empty = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            empty.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let api = new_api(Some(std::fs::canonicalize(empty.path()).unwrap()));
        let error = api.pause_automation().await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Transport, "nothing was sent");
        assert_eq!(api.session.kept_keys(), 0);
    });
}

/// The parameters of a call of `method` and the operation of `kind` they name: the target is `t`
/// (empty for a resume), the revision 3 and the digest `h`.
fn confirmed_case(
    method: &str,
    kind: ConfirmKind,
) -> (serde_json::Value, crate::host::confirm::Operation) {
    use crate::host::confirm::Operation;
    let target = if method == "automation.resume" {
        ""
    } else {
        "t"
    };
    let params = match method {
        "flow.approve_import" => {
            json!({"flow_id": "t", "revision": 3, "summary_hash": "h", "bindings": {}})
        }
        "flow.confirm_run" => json!({"run_id": "t"}),
        "flow.resolve_run" => json!({"run_id": "t", "action": "h"}),
        "connection.release" => json!({"connection": "t"}),
        _ => json!({}),
    };
    // An approval's digest is the hash and the bindings of the call (`approval_digest`).
    let digest = if method == "flow.approve_import" {
        super::import::approval_digest("h", &json!({}))
    } else {
        "h".to_owned()
    };
    (params, Operation::new(kind, target, 3, digest))
}

#[test]
fn confirmation_pairs_are_checked_before_the_dialog() {
    use super::session::{Failure, method_of};
    const KINDS: [ConfirmKind; 17] = [
        ConfirmKind::StartBatch,
        ConfirmKind::ApproveImport,
        ConfirmKind::ConfirmRun,
        ConfirmKind::ResolveRun,
        ConfirmKind::ResumeAutomation,
        ConfirmKind::ReleaseConnection,
        ConfirmKind::ResolveBatch,
        ConfirmKind::ReleaseBatch,
        ConfirmKind::StartPack,
        ConfirmKind::QueuePack,
        ConfirmKind::ResumePack,
        ConfirmKind::PrintQueue,
        ConfirmKind::ContinueQueueGroup,
        ConfirmKind::SecretTransport,
        ConfirmKind::ImportPack,
        ConfirmKind::DeletePack,
        ConfirmKind::RestorePack,
    ];
    // The table covers exactly the facade's confirmed methods, one kind each.
    let confirmed: Vec<&str> = reyin::control::METHODS
        .iter()
        .filter(|m| m.confirm)
        .map(|m| m.name)
        .collect();
    let mut mapped: Vec<&str> = KINDS.iter().filter_map(|k| method_of(*k)).collect();
    mapped.sort_unstable();
    let mut want = confirmed.clone();
    want.sort_unstable();
    assert_eq!(mapped, want, "every confirmed method has exactly one kind");
    assert_eq!(method_of(ConfirmKind::StartBatch), None);
    assert_eq!(method_of(ConfirmKind::ResolveBatch), None);
    assert_eq!(method_of(ConfirmKind::ReleaseBatch), None);
    assert_eq!(method_of(ConfirmKind::StartPack), None);
    assert_eq!(method_of(ConfirmKind::QueuePack), None);
    assert_eq!(method_of(ConfirmKind::ResumePack), None);
    assert_eq!(method_of(ConfirmKind::PrintQueue), None);
    assert_eq!(method_of(ConfirmKind::ContinueQueueGroup), None);
    assert_eq!(method_of(ConfirmKind::ImportPack), None);
    assert_eq!(method_of(ConfirmKind::DeletePack), None);
    assert_eq!(method_of(ConfirmKind::RestorePack), None);
    local(async {
        let (daemon, _) = recording(|_, _| Reply::Result(json!({"ok": true})));
        for method in &confirmed {
            for kind in KINDS {
                for summary_kind in KINDS {
                    let port = Rc::new(TestPort::person(true));
                    let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
                    let (params, operation) = confirmed_case(method, kind);
                    let (_, shown) = confirmed_case(method, summary_kind);
                    let result = api
                        .session
                        .mutate_confirmed(
                            method,
                            params,
                            port.as_ref(),
                            crate::host::confirm::ConfirmSummary::new(shown),
                            &operation,
                            async || true,
                        )
                        .await;
                    if method_of(kind) == Some(*method) && summary_kind == kind {
                        assert!(
                            matches!(result, Ok(Some(_))),
                            "{method} with {kind:?}: {result:?}"
                        );
                        assert_eq!(port.asked.get(), 1);
                    } else {
                        assert!(
                            matches!(&result, Err(Failure::Api(e)) if e.kind == ApiErrorKind::Refused && e.code == Some("confirmation_mismatch")),
                            "{method} with {kind:?} and a {summary_kind:?} summary: {result:?}"
                        );
                        assert_eq!(
                            port.asked.get(),
                            0,
                            "the dialog is never asked for a wrong pair"
                        );
                    }
                }
            }
        }
    });
}

// ---- the real adapter into the real screen ----------------------------------------------------------

use crate::corpus_harness::assert_raw_corpus_inert;
use crate::screens::automation::hub::{HubEvent, HubView};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{FlowRow, HooksStatus};
use reyin_editor_core::screens::automation::model::{ConnectionView, HubState, PauseState};

#[derive(Props, Clone, PartialEq)]
struct Fetched {
    rows: Vec<FlowRow>,
    connections: Vec<ConnectionView>,
    hooks: HooksStatus,
}

fn fetched_view(p: Fetched) -> Element {
    rsx! {
        HubView {
            state: HubState::List,
            rows: p.rows,
            has_more: false,
            more_connections: false,
            pause: PauseState::Unknown,
            notice: None,
            connections: p.connections,
            hooks: Some(p.hooks),
            delete_ask: None,
            busy: false,
            on_event: |_: HubEvent| {},
        }
    }
}

#[test]
fn hostile_flow_list_through_the_real_adapter_is_inert() {
    // Every text field of the three replies carries the raw corpus string (control characters and
    // all); the real adapter parses it, the real screen draws what the adapter gave. The per-field
    // labels (`Type.field`) that `tests/corpus_fields.rs` requires are in `screens/automation/hub_tests.rs`.
    assert_raw_corpus_inert(
        "the hub through the real adapter: every text field of the three replies",
        |raw| {
            let raw = raw.to_owned();
            local(async move {
                let hostile = raw.clone();
                let (daemon, _) = recording(move |request, _| {
                    match request["method"].as_str().unwrap() {
                        "flow.list" => Reply::Result(json!({"flows": [{
                        "flow_id": "f", "name": hostile, "enabled": true, "approved": true,
                        "triggers": [{"kind": "poll", "connection": hostile, "topic": hostile, "every_secs": 60}]
                    }], "next_cursor": null})),
                        "connection.list" => Reply::Result(json!({"connections": [
                        {"connection": hostile, "preset": hostile, "secret_present": true, "flows": 1}
                    ], "next_cursor": null})),
                        "hooks.status" => Reply::Result(json!({
                            "listener": {"state": "listening", "bind": hostile},
                            "connections": [], "warnings": [hostile]
                        })),
                        _ => Reply::Result(good_info()),
                    }
                });
                let api = new_api(Some(daemon.path.clone()));
                let rows = api
                    .list_flows(PageRequest::control(25), None)
                    .await
                    .unwrap()
                    .items()
                    .to_vec();
                let page = api
                    .list_connections(PageRequest::control(25), None)
                    .await
                    .unwrap();
                let connections = page
                    .items()
                    .iter()
                    .map(|row| ConnectionView {
                        row: row.clone(),
                        quarantined: Some(true),
                        queue_depth: Some(1),
                        queue_capped: false,
                    })
                    .collect();
                let hooks = api.hooks_status().await.unwrap();
                VirtualDom::new_with_props(
                    fetched_view,
                    Fetched {
                        rows,
                        connections,
                        hooks,
                    },
                )
            })
        },
    );
}

/// The keys of `rejected` that the editor reads are the daemon's: the variants of `RejectClass`
/// (`reyin-hooks`, `inbound/status.rs`), in snake case as `reyind` writes them (`snake` of the
/// `Debug` name). Read from the source, so a class added to the daemon fails here until the editor
/// has a counter for it (the editor's `Rejected` and `REASON_LABELS`). The daemon's own pin is
/// `hooks_status_rejected_keys_are_pinned` in `bins/reyind`.
#[test]
fn rejected_keys_are_the_daemons() {
    use reyin_editor_core::screens::automation::hub::{REJECTED_KEYS, Rejected};
    use reyin_editor_core::screens::automation::inbound_model::REASON_LABELS;
    let source = include_str!("../../../../reyin-hooks/src/inbound/status.rs");
    let start = source.find("pub enum RejectClass {").expect("the enum");
    let body = &source[start..start + source[start..].find("\n}\n").expect("its end")];
    let mut keys: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.starts_with("//") && !l.starts_with('#') && l.ends_with(',') && !l.contains(' ')
        })
        .map(|l| {
            let name = l.trim_end_matches(',');
            let mut out = String::new();
            for (i, c) in name.chars().enumerate() {
                if c.is_ascii_uppercase() {
                    if i > 0 {
                        out.push('_');
                    }
                    out.push(c.to_ascii_lowercase());
                } else {
                    out.push(c);
                }
            }
            out
        })
        .collect();
    assert!(keys.len() >= 10, "{keys:?}");
    keys.sort();
    let mut known: Vec<String> = REJECTED_KEYS.iter().map(|k| (*k).to_owned()).collect();
    known.sort();
    assert_eq!(keys, known, "the editor's keys are not the daemon's");
    for key in &known {
        let mut r = Rejected::default();
        *r.slot(key) += 1;
        assert_eq!(r.other, 0, "{key}");
        assert!(REASON_LABELS.iter().any(|(k, _)| k == key), "{key}");
    }
}
