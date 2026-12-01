//! The service's batches against the fake daemon of `tests.rs` (decision D4): a flow's batch
//! that waits is listed, opened and started (after the native window), the unfinished ones are
//! looked at, and a hostile reply never reaches a screen. The canary token must never print.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, local};
use super::*;
use crate::host::confirm::{ConfirmPort, MislabelledPort, TestPort};
use crate::host::run::DaemonBatches;
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, RunFilter, RunLoad, RunPhase, RunScreen, RunState, run_state,
};
use reyin_editor_core::screens::{ApiErrorKind, PageRequest};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

const ID: &str = "bat_01ARZ3NDEKTSV4RRFFQ69G5FAV";
const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}";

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

fn methods(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|r| r["method"].as_str().unwrap().to_owned())
        .collect()
}

/// A daemon with one pending batch (a flow made it), whose replies carry hostile text and a token.
fn pending_daemon() -> (super::tests::Fake, Seen) {
    recording(|request, _| match request["method"].as_str().unwrap() {
        "batch.list" => Reply::Result(json!({
            "batches": [
                {"batch_id": ID, "state": "pending", "created_at": 1, "counts": {"pending": 5}},
                {"batch_id": HOSTILE, "state": "running", "created_at": 2, "counts": {}},
            ],
            "next_cursor": null
        })),
        "batch.status" => Reply::Result(json!({
            "batch_id": ID, "state": "pending", "pause_reason": null, "seq": 3,
            "counts": {"pending": 5, "queued": 0, "printing": 0, "printed": 0, "failed": 0,
                       "skipped": 0, "interrupted": 0},
            "rows": 5, "labels": 5, "resumable": true, "contains_secrets": false,
            "printer": HOSTILE, "error": null, "token": CANARY,
        })),
        "batch.release" => Reply::Result(json!({"batch_id": ID, "state": "running", "seq": 4})),
        "batch.cancel" => Reply::Result(json!({"batch_id": ID, "state": "canceling", "seq": 5})),
        "batch.rows" => {
            // The first page has a next cursor, the second (asked with the cursor) ends the list.
            let more = request["params"].get("cursor").is_none();
            Reply::Result(json!({
                "rows": [
                    {"row_no": 1, "source_line": 2, "state": "failed", "error_code": HOSTILE},
                    {"row_no": 2, "source_line": 3, "state": "pending", "error_code": null},
                    {"state": "pending"},
                ],
                "next_cursor": if more { json!("r3") } else { Value::Null }
            }))
        }
        _ => Reply::Err(-32601, "unknown"),
    })
}

fn batches(daemon: &super::tests::Fake, port: Rc<dyn ConfirmPort>) -> Rc<dyn DaemonBatches> {
    let api = Rc::new(ControlAutomationApi::new(Some(daemon.path.clone()), port));
    api.batches()
}

#[test]
fn pending_flow_batch_is_listed_and_released() {
    local(async {
        let (daemon, seen) = pending_daemon();
        let port = Rc::new(TestPort::person(true));
        let dynamic: Rc<dyn ConfirmPort> = port.clone();
        let batches = batches(&daemon, Rc::clone(&dynamic));
        // The list: the well-formed id gets a number, the hostile one is dropped (never sent back).
        let (list, _) = batches.list(PageRequest::control(10)).await.unwrap();
        assert_eq!(list.len(), 1);
        let BatchRef::Daemon(number) = list[0].batch else {
            panic!("a daemon batch");
        };
        assert_eq!(list[0].phase, RunPhase::Pending);
        assert_eq!(list[0].title.as_str(), "Batch from a flow");
        // The status: awaiting start, the service's printer id and the token are nowhere in it.
        let status = batches.status(number).await.unwrap();
        assert_eq!(status.phase, RunPhase::Pending);
        let screen = RunScreen::with_load(RunLoad::Status(Box::new(status.clone())));
        assert_eq!(run_state(&screen), RunState::AwaitingStart);
        let shown = format!("{status:?}");
        assert!(!shown.contains(CANARY) && !shown.contains("img src"));
        // The release goes through the host's own run side, which asks the native window first.
        let mut local_api = crate::host::batch::LocalBatchApi::new();
        local_api.set_ports(
            dynamic,
            Rc::new(crate::host::run::NoSaver),
            Rc::clone(&batches),
        );
        use reyin_editor_core::screens::BatchApi;
        let released = local_api
            .release_batch(BatchRef::Daemon(number))
            .await
            .unwrap()
            .expect("confirmed");
        assert_eq!(released.batch, BatchRef::Daemon(number));
        assert_eq!(port.asked.get(), 1, "the person was asked before the call");
        let sent = methods(&seen);
        assert!(sent.contains(&"batch.release".to_owned()), "{sent:?}");
        // The rows: a page within the cap, hostile codes become fixed sentences, a row with no
        // number is dropped, the cursor is a row number.
        let page = batches
            .result_rows(number, RunFilter::Failures, 0, PageRequest::new(500, 100))
            .await
            .unwrap();
        assert_eq!(page.items().len(), 2);
        assert_eq!(
            page.items()[0].reason,
            Some("The printer reported an error.")
        );
        assert_eq!(page.next.as_ref().map(|c| c.as_str()), Some("3"));
        let rows_request = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "batch.rows")
            .cloned()
            .unwrap();
        assert_eq!(rows_request["params"]["limit"], 100);
        assert_eq!(
            rows_request["params"]["states"],
            json!(["failed", "interrupted"])
        );
        // The canary token appears in no Debug output of the adapter.
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        assert!(!format!("{api:?}").contains(CANARY));
    });
}

#[test]
fn a_declined_release_sends_nothing() {
    local(async {
        let (daemon, seen) = pending_daemon();
        let port = Rc::new(TestPort::person(false));
        let dynamic: Rc<dyn ConfirmPort> = port.clone();
        let batches = batches(&daemon, Rc::clone(&dynamic));
        let (list, _) = batches.list(PageRequest::control(10)).await.unwrap();
        let BatchRef::Daemon(number) = list[0].batch else {
            panic!()
        };
        let mut api = crate::host::batch::LocalBatchApi::new();
        api.set_ports(dynamic, Rc::new(crate::host::run::NoSaver), batches);
        use reyin_editor_core::screens::BatchApi;
        assert_eq!(
            api.release_batch(BatchRef::Daemon(number)).await.unwrap(),
            None
        );
        assert_eq!(port.asked.get(), 1);
        assert!(!methods(&seen).contains(&"batch.release".to_owned()));
        // An answer for another kind of dialog sends nothing either.
        let wrong: Rc<dyn ConfirmPort> = Rc::new(MislabelledPort {
            answers_for: crate::host::confirm::ConfirmKind::ConfirmRun,
        });
        // The batch must be readable (a batch that cannot be read is never asked about), so the
        // daemon is the same one; only the window's answer is for another kind.
        let wrong_batches = crate::host::control::batch_tests::batches(&daemon, Rc::clone(&wrong));
        // A new adapter numbers the service's batches when it lists them.
        let (listed, _) = wrong_batches.list(PageRequest::control(10)).await.unwrap();
        let BatchRef::Daemon(number) = listed[0].batch else {
            panic!()
        };
        api.set_ports(wrong, Rc::new(crate::host::run::NoSaver), wrong_batches);
        assert_eq!(
            api.release_batch(BatchRef::Daemon(number)).await.unwrap(),
            None
        );
        assert!(!methods(&seen).contains(&"batch.release".to_owned()));
        // A pause, a continue, a retry and the choice after an interrupted run are not offered
        // for a flow's batch (no call is made).
        for result in [
            api.pause_batch(BatchRef::Daemon(number)).await,
            api.resume_batch(BatchRef::Daemon(number)).await,
            api.retry_batch(BatchRef::Daemon(number)).await,
        ] {
            assert_eq!(result.unwrap_err().kind, ApiErrorKind::Refused);
        }
        let sent = methods(&seen);
        for method in [
            "batch.pause",
            "batch.resume",
            "batch.retry",
            "batch.resolve",
        ] {
            assert!(!sent.contains(&method.to_owned()), "{method}");
        }
    });
}

#[test]
fn a_session_method_refuses_a_proof_for_another_method() {
    // The session pairs the method with the kind before anything is sent.
    use crate::host::confirm::{ConfirmKind, ConfirmSummary, Operation};
    use crate::host::origin;
    local(async {
        let (daemon, seen) = pending_daemon();
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let port = TestPort::person(true);
        let operation = Operation::new(ConfirmKind::ResolveBatch, "daemon:1", 1, "x");
        let answer = port.ask(ConfirmSummary::new(operation.clone())).unwrap();
        let proof = origin::host_confirmation(answer, &operation).unwrap();
        let refused = api
            .session
            .mutate_asked("batch.release", json!({"batch_id": ID}), &proof, "daemon:1")
            .await;
        assert!(
            matches!(refused, Err(session::Failure::Api(e)) if e.code == Some("confirmation_mismatch"))
        );
        assert!(methods(&seen).is_empty(), "nothing was sent");
    });
}

#[test]
fn a_release_proof_for_one_batch_is_refused_for_another() {
    // The proof carries the whole operation: the right kind, but the window was about batch 2.
    use crate::host::confirm::{ConfirmKind, ConfirmSummary, Operation};
    use crate::host::origin;
    local(async {
        let (daemon, seen) = pending_daemon();
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let port = TestPort::person(true);
        let operation = Operation::new(ConfirmKind::ReleaseBatch, "daemon:2", 2, "10");
        let answer = port.ask(ConfirmSummary::new(operation.clone())).unwrap();
        let proof = origin::host_confirmation(answer, &operation).unwrap();
        let refused = api
            .session
            .mutate_asked("batch.release", json!({"batch_id": ID}), &proof, "daemon:1")
            .await;
        assert!(
            matches!(refused, Err(session::Failure::Api(e)) if e.code == Some("confirmation_mismatch"))
        );
        assert!(methods(&seen).is_empty(), "nothing was sent");
        // An answer for batch 2 does not make a proof for batch 1 (the mint compares the whole operation).
        let other = Operation::new(ConfirmKind::ReleaseBatch, "daemon:1", 1, "10");
        let answer = port.ask(ConfirmSummary::new(operation)).unwrap();
        assert!(origin::host_confirmation(answer, &other).is_err());
    });
}

#[test]
fn a_flow_batch_can_be_stopped_without_a_window_and_the_call_is_listed() {
    local(async {
        let (daemon, seen) = pending_daemon();
        let port = Rc::new(TestPort::person(false));
        let dynamic: Rc<dyn ConfirmPort> = port.clone();
        let batches = batches(&daemon, dynamic);
        let (list, _) = batches.list(PageRequest::control(10)).await.unwrap();
        let BatchRef::Daemon(number) = list[0].batch else {
            panic!()
        };
        batches.cancel(number).await.unwrap();
        assert_eq!(
            port.asked.get(),
            0,
            "an unconfirmed call asks nobody (BA-23)"
        );
        let request = seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["method"] == "batch.cancel")
            .cloned()
            .unwrap();
        assert!(request["params"].get("confirm").is_none());
        assert!(request["params"]["idempotency_key"].is_string());
        assert!(UNCONFIRMED_MUTATIONS.contains(&"batch.cancel"));
        // An id the screen never got from a list is not sent.
        assert_eq!(
            batches.cancel(999).await.unwrap_err().kind,
            ApiErrorKind::NotFound
        );
    });
}

/// A save window that keeps what it was asked to write.
#[derive(Default)]
struct KeepSaver {
    saved: std::cell::RefCell<Vec<String>>,
}

#[async_trait::async_trait(?Send)]
impl crate::host::run::FailedRowsSaver for KeepSaver {
    async fn save(
        &self,
        _name: &str,
        text: String,
    ) -> Result<bool, reyin_editor_core::screens::ApiError> {
        self.saved.borrow_mut().push(text);
        Ok(true)
    }
}

#[test]
fn the_failed_rows_of_a_flow_batch_are_saved_as_fixed_sentences() {
    local(async {
        let (daemon, _) = pending_daemon();
        let port: Rc<dyn ConfirmPort> = Rc::new(TestPort::person(true));
        let batches = batches(&daemon, Rc::clone(&port));
        let (list, _) = batches.list(PageRequest::control(10)).await.unwrap();
        let BatchRef::Daemon(number) = list[0].batch else {
            panic!()
        };
        let saver = Rc::new(KeepSaver::default());
        let mut api = crate::host::batch::LocalBatchApi::new();
        api.set_ports(port, saver.clone(), batches);
        use reyin_editor_core::screens::BatchApi;
        use reyin_editor_core::screens::batch::run_step::FailedRowsOutcome;
        let outcome = api
            .save_failed_rows(BatchRef::Daemon(number))
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            FailedRowsOutcome::Saved(_) | FailedRowsOutcome::SavedCut(_)
        ));
        let text = saver.saved.borrow().concat();
        assert!(text.starts_with("\"row\",\"line\""), "{text}");
        assert!(text.contains("The printer reported an error."), "{text}");
        // A file of text, not a page: markup is inert text here, direction marks are cleaned.
        assert!(!text.contains('\u{202E}'), "{text}");
    });
}
