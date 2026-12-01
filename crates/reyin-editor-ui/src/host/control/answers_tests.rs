//! The answers adapter against the fake daemon of `tests/mod.rs`. Each confirmed call is checked for
//! what the dialog showed (built from what the host read), the parameters it sent, and what happens
//! when the answer is for another operation, is declined, or is retried.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{Reply, fake, good_info, local};
use super::*;
use crate::host::confirm::{ConfirmKind, Operation, OtherOperationPort, SummaryNote, TestPort};
use reyin_editor_core::screens::ApiErrorKind;
use reyin_editor_core::screens::automation::answers::{
    AnswerApi, AnswerOutcome, INBOX_FLOW_CAP, INBOX_ROW_CAP, NotNow,
};
use reyin_editor_core::screens::automation::history::RunId;
use reyin_editor_core::screens::automation::hub::RunState;
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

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

fn run(id: &str) -> RunId {
    RunId::new(id.to_owned())
}

/// A daemon with one run: its `flow.run_status` says `status`; `automation.status` says `paused`.
fn daemon(status: Value, paused: bool) -> (super::tests::Fake, Seen) {
    recording(
        move |request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(status.clone()),
            "automation.status" => Reply::Result(json!({"paused": paused, "quarantined": []})),
            "flow.resolve_run" if request["params"]["action"] == "skip" => Reply::Result(
                json!({"run_id": "run-1", "state": "running", "seq": 9, "batches_untouched": true}),
            ),
            "flow.confirm_run" | "flow.resolve_run" | "flow.cancel_run" => {
                Reply::Result(json!({"run_id": "run-1", "state": "running", "seq": 9}))
            }
            _ => Reply::Result(good_info()),
        },
    )
}

fn cap_status() -> Value {
    json!({
        "state": "awaiting_confirmation", "seq": 7, "steps": [], "batches": [],
        "awaiting": {"hold": "cap", "step": "label", "labels": 12}
    })
}

#[test]
fn confirm_dialog_is_built_from_what_the_host_read() {
    local(async {
        let (daemon, seen) = daemon(cap_status(), false);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.remember_runs("harbor-label", Some("Harbor label"), &[run("run-1")]);
        let outcome = api.confirm_run(&run("run-1")).await.unwrap();
        assert!(matches!(outcome, AnswerOutcome::Done(_)), "{outcome:?}");
        let shown = port.summaries();
        assert_eq!(shown.len(), 1);
        let dialog = &shown[0];
        assert_eq!(dialog.labels, Some(12), "the count the service reported");
        assert_eq!(dialog.note, SummaryNote::UpToThisStep);
        assert_eq!(
            dialog.name.as_ref().unwrap().as_str(),
            "Harbor label, run run-1",
            "the flow's name and the run's own id"
        );
        assert_eq!(
            dialog.operation,
            Operation::new(ConfirmKind::ConfirmRun, "run-1", 7, "cap|label|12")
        );
        assert!(dialog.body().contains("A later step may ask again"));
        let sent = calls(&seen, "flow.confirm_run");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["run_id"], "run-1");
        assert_eq!(sent[0]["params"]["confirm"], true);
        assert!(
            calls(&seen, "automation.status").len() == 1,
            "the pause is read before the dialog"
        );
    });
}

#[test]
fn a_run_the_host_never_listed_is_still_named_by_flow_and_id() {
    local(async {
        // The dialog is for a run the host has not seen in a list: it finds the flow among the
        // flows' waiting runs, and always shows the run's own id.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(cap_status()),
            "automation.status" => Reply::Result(json!({"paused": false, "quarantined": []})),
            "flow.list" => Reply::Result(json!({
                "flows": [flow_row(1), flow_row(2)], "next_cursor": null
            })),
            "flow.history" => {
                let wanted = request["params"]["flow_id"] == "flow-2";
                Reply::Result(json!({
                    "runs": if wanted {
                        vec![json!({"run_id": "run-9", "state": "awaiting_confirmation"})]
                    } else {
                        vec![]
                    },
                    "next_cursor": null
                }))
            }
            "flow.confirm_run" => {
                Reply::Result(json!({"run_id": "run-9", "state": "running", "seq": 9}))
            }
            _ => Reply::Result(good_info()),
        });
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.confirm_run(&run("run-9")).await.unwrap();
        let name = port.summaries()[0].name.clone().unwrap();
        assert_eq!(name.as_str(), "Flow 2, run run-9");
        // A run no flow lists is named by its id alone, never by nothing.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(cap_status()),
            "automation.status" => Reply::Result(json!({"paused": false, "quarantined": []})),
            "flow.list" => Reply::Result(json!({"flows": [], "next_cursor": null})),
            _ => Reply::Result(json!({"run_id": "run-x", "state": "running", "seq": 1})),
        });
        let port = Rc::new(TestPort::person(false));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.confirm_run(&run("run-x")).await.unwrap();
        assert_eq!(
            port.summaries()[0].name.clone().unwrap().as_str(),
            "run run-x"
        );
    });
}

#[test]
fn run_that_changed_after_the_dialog_is_refused() {
    use crate::host::confirm::SpyPort;
    local(async {
        // The person is looking at the dialog; meanwhile the run parks again with another count (the
        // same person confirmed from a terminal). The answer is not spent.
        let changed = Arc::new(StdMutex::new(false));
        let seen = Arc::clone(&changed);
        let (daemon, sent) = recording(move |request, _| {
            match request["method"].as_str().unwrap() {
                "flow.run_status" => {
                    if *seen.lock().unwrap() {
                        Reply::Result(json!({
                            "state": "awaiting_confirmation", "seq": 8, "steps": [], "batches": [],
                            "awaiting": {"hold": "cap", "step": "second", "labels": 900}
                        }))
                    } else {
                        Reply::Result(cap_status())
                    }
                }
                "automation.status" => Reply::Result(json!({"paused": false, "quarantined": []})),
                "flow.confirm_run" => {
                    Reply::Result(json!({"run_id": "run-1", "state": "running", "seq": 9}))
                }
                _ => Reply::Result(good_info()),
            }
        });
        let flag = Arc::clone(&changed);
        let port = Rc::new(SpyPort::new(true, move || *flag.lock().unwrap() = true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::Changed))
        );
        assert_eq!(port.asked(), 1, "the dialog was shown");
        assert!(
            calls(&sent, "flow.confirm_run").is_empty(),
            "and nothing was sent"
        );
        // The same for a decision: the change counter moved while the dialog was open.
        let moved = Arc::new(StdMutex::new(false));
        let seen = Arc::clone(&moved);
        let (daemon, sent) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.run_status" => Reply::Result(json!({
                        "state": "interrupted", "seq": if *seen.lock().unwrap() { 12 } else { 4 },
                        "steps": [], "batches": []
                    })),
                    "automation.status" => {
                        Reply::Result(json!({"paused": false, "quarantined": []}))
                    }
                    "flow.resolve_run" => {
                        Reply::Result(json!({"run_id": "run-1", "state": "running", "seq": 13}))
                    }
                    _ => Reply::Result(good_info()),
                },
            );
        let flag = Arc::clone(&moved);
        let port = Rc::new(SpyPort::new(true, move || *flag.lock().unwrap() = true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port);
        assert_eq!(
            api.retry_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::Changed))
        );
        assert!(calls(&sent, "flow.resolve_run").is_empty());
        // A run that did not change is answered (the control).
        let (daemon, sent) = daemon_default();
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        assert!(matches!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        assert_eq!(calls(&sent, "flow.confirm_run").len(), 1);
    });
}

fn daemon_default() -> (super::tests::Fake, Seen) {
    daemon(cap_status(), false)
}

#[test]
fn a_count_the_service_does_not_give_is_said_so() {
    local(async {
        let status = json!({
            "state": "awaiting_confirmation", "seq": 3, "steps": [], "batches": [],
            "awaiting": {"hold": "cap", "step": null, "labels": null}
        });
        let (daemon, _) = daemon(status, false);
        let port = Rc::new(TestPort::person(false));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        api.confirm_run(&run("run-1")).await.unwrap();
        let dialog = &port.summaries()[0];
        assert_eq!(dialog.labels, None);
        assert_eq!(dialog.note, SummaryNote::NotShown);
        assert!(dialog.body().contains("not shown by the service"));
    });
}

#[test]
fn declined_dialog_sends_nothing() {
    local(async {
        let (daemon, seen) = daemon(cap_status(), false);
        let port = Rc::new(TestPort::person(false));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::Declined)
        );
        assert_eq!(port.asked.get(), 1);
        assert!(calls(&seen, "flow.confirm_run").is_empty());
    });
}

#[test]
fn an_unknown_run_opens_no_dialog() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Err(-32010, "no such run"),
            _ => Reply::Result(good_info()),
        });
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        let error = api.confirm_run(&run("forged")).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert_eq!(port.asked.get(), 0);
        assert!(calls(&seen, "flow.confirm_run").is_empty());
    });
}

#[test]
fn a_run_is_asked_about_only_when_it_can_be_answered() {
    local(async {
        // Paused: the service refuses a confirmation first; no dialog opens.
        let (paused, seen) = daemon(cap_status(), true);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(paused.path.clone()), port.clone());
        assert_eq!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::Paused))
        );
        assert_eq!(port.asked.get(), 0);
        assert!(calls(&seen, "flow.confirm_run").is_empty());
        // A pause or quarantine hold, an unknown hold, and a run that is not waiting.
        for (status, want) in [
            (
                json!({"state": "awaiting_confirmation", "seq": 1, "awaiting": {"hold": "paused"}}),
                NotNow::Paused,
            ),
            (
                json!({"state": "awaiting_confirmation", "seq": 1, "awaiting": {"hold": "quarantined"}}),
                NotNow::Quarantined,
            ),
            (
                json!({"state": "awaiting_confirmation", "seq": 1, "awaiting": {"hold": "x"}}),
                NotNow::HoldUnknown,
            ),
            (
                json!({"state": "awaiting_confirmation", "seq": 1}),
                NotNow::HoldUnknown,
            ),
            (
                json!({"state": "succeeded", "seq": 1}),
                NotNow::NotWaiting(RunState::Succeeded),
            ),
        ] {
            let (d, _) = daemon(status, false);
            let port = Rc::new(TestPort::person(true));
            let api = ControlAutomationApi::new(Some(d.path.clone()), port.clone());
            assert_eq!(
                api.confirm_run(&run("run-1")).await,
                Ok(AnswerOutcome::NotNow(want))
            );
            assert_eq!(port.asked.get(), 0);
        }
    });
}

#[test]
fn answer_for_operation_a_cannot_confirm_operation_b_of_the_same_kind() {
    local(async {
        // The person confirmed a dialog for another run, another change counter, another step or
        // count, or a flow: each answer has the right kind and is spent on this run. None confirms.
        let others = [
            Operation::new(ConfirmKind::ConfirmRun, "run-OTHER", 7, "cap|label|12"),
            Operation::new(ConfirmKind::ConfirmRun, "run-1", 8, "cap|label|12"),
            Operation::new(ConfirmKind::ConfirmRun, "run-1", 7, "cap|label|500"),
            Operation::new(ConfirmKind::ConfirmRun, "run-1", 7, "cap|other|12"),
        ];
        for other in others {
            let (daemon, seen) = daemon(cap_status(), false);
            let port = Rc::new(OtherOperationPort::answering(other.clone()));
            let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
            assert_eq!(
                api.confirm_run(&run("run-1")).await,
                Ok(AnswerOutcome::Declined),
                "{other:?}"
            );
            assert_eq!(port.asked.get(), 1);
            assert!(
                calls(&seen, "flow.confirm_run").is_empty(),
                "an answer for {other:?} was spent on run-1"
            );
        }
        // The same operation is accepted (the control).
        let (daemon, seen) = daemon(cap_status(), false);
        let same = Operation::new(ConfirmKind::ConfirmRun, "run-1", 7, "cap|label|12");
        let port = Rc::new(OtherOperationPort::answering(same));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port);
        assert!(matches!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        assert_eq!(calls(&seen, "flow.confirm_run").len(), 1);
    });
}

#[test]
fn the_run_is_read_again_after_the_answer_and_says_when_it_waits_again() {
    local(async {
        let reads = Arc::new(StdMutex::new(0usize));
        let counter = Arc::clone(&reads);
        let (daemon, _) = recording(
            move |request, _| match request["method"].as_str().unwrap() {
                "flow.run_status" => {
                    let mut n = counter.lock().unwrap();
                    *n += 1;
                    // Before the dialog and again before the answer is spent: the same run. After the
                    // answer: it went on and parked again.
                    if *n <= 2 {
                        Reply::Result(cap_status())
                    } else {
                        // After the answer the run went on and parked at the next step.
                        Reply::Result(json!({
                            "state": "awaiting_confirmation", "seq": 8, "steps": [], "batches": [],
                            "awaiting": {"hold": "cap", "step": "second", "labels": 30}
                        }))
                    }
                }
                "automation.status" => Reply::Result(json!({"paused": false, "quarantined": []})),
                "flow.confirm_run" => {
                    Reply::Result(json!({"run_id": "run-1", "state": "running", "seq": 8}))
                }
                _ => Reply::Result(good_info()),
            },
        );
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let AnswerOutcome::Done(done) = api.confirm_run(&run("run-1")).await.unwrap() else {
            panic!("done");
        };
        assert_eq!(
            *reads.lock().unwrap(),
            3,
            "read before the dialog, again before the answer is spent, and after it"
        );
        assert_eq!(done.state, RunState::AwaitingConfirmation);
        let again = done.awaiting.expect("waits again");
        assert_eq!(again.labels, Some(30));
        assert_eq!(again.step.unwrap().as_str(), "second");
    });
}

#[test]
fn a_refused_confirm_is_explained_by_asking_again() {
    local(async {
        // The daemon refuses; the run is not waiting any more.
        let gone = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&gone);
        let (d, _) = recording(
            move |request, _| match request["method"].as_str().unwrap() {
                "flow.run_status" => {
                    if *flag.lock().unwrap() {
                        Reply::Result(json!({"state": "succeeded", "seq": 9}))
                    } else {
                        Reply::Result(cap_status())
                    }
                }
                "automation.status" => Reply::Result(json!({"paused": false, "quarantined": []})),
                "flow.confirm_run" => {
                    *flag.lock().unwrap() = true;
                    Reply::Err(-32011, "not waiting <script>")
                }
                _ => Reply::Result(good_info()),
            },
        );
        let api = ControlAutomationApi::new(Some(d.path.clone()), Rc::new(TestPort::person(true)));
        assert_eq!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(
                RunState::Succeeded
            )))
        );
    });
}

#[test]
fn a_refusal_while_a_connection_is_quarantined_says_so() {
    local(async {
        let (d, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.run_status" => Reply::Result(cap_status()),
            "automation.status" => {
                Reply::Result(json!({"paused": false, "quarantined": ["harbor"]}))
            }
            "flow.confirm_run" => Reply::Err(-32011, "quarantined"),
            _ => Reply::Result(good_info()),
        });
        let api = ControlAutomationApi::new(Some(d.path.clone()), Rc::new(TestPort::person(true)));
        assert_eq!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::Quarantined))
        );
    });
}

#[test]
fn retry_of_a_confirmed_call_asks_a_new_dialog() {
    local(async {
        let confirms = Arc::new(StdMutex::new(0u32));
        let counter = Arc::clone(&confirms);
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.run_status" => Reply::Result(cap_status()),
                    "automation.status" => {
                        Reply::Result(json!({"paused": false, "quarantined": []}))
                    }
                    "flow.confirm_run" => {
                        let mut n = counter.lock().unwrap();
                        *n += 1;
                        if *n == 1 {
                            Reply::Close
                        } else {
                            Reply::Result(json!({"run_id": "run-1", "state": "running", "seq": 8}))
                        }
                    }
                    _ => Reply::Result(good_info()),
                },
            );
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        let first = api.confirm_run(&run("run-1")).await.unwrap_err();
        assert_eq!(first.kind, ApiErrorKind::UnknownOutcome);
        assert!(matches!(
            api.confirm_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        assert_eq!(port.asked.get(), 2, "the confirmation is never kept");
        let sent = calls(&seen, "flow.confirm_run");
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0]["params"]["idempotency_key"], sent[1]["params"]["idempotency_key"],
            "the retry repeats the action safely, with a new confirmation"
        );
    });
}

#[test]
fn retry_asks_resolve_with_retry_only() {
    local(async {
        let status = json!({"state": "interrupted", "seq": 4, "steps": [], "batches": []});
        let (daemon, seen) = daemon(status, false);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert!(matches!(
            api.retry_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        let dialog = &port.summaries()[0];
        assert_eq!(
            dialog.operation,
            Operation::new(ConfirmKind::ResolveRun, "run-1", 4, "retry")
        );
        assert_eq!(dialog.note, SummaryNote::RetryStep);
        let sent = calls(&seen, "flow.resolve_run");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["action"], "retry");
        assert_eq!(sent[0]["params"]["confirm"], true);
        // A run that is not interrupted is not asked about.
        let (waiting, _) = daemon_with(cap_status());
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(waiting.path.clone()), port.clone());
        assert_eq!(
            api.retry_run(&run("run-1")).await,
            Ok(AnswerOutcome::NotNow(NotNow::NotWaiting(
                RunState::AwaitingConfirmation
            )))
        );
        assert_eq!(port.asked.get(), 0);
        // The word skip is in no request a retry makes.
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["params"].to_string().contains("skip"))
        );
    });
}

#[test]
fn skip_asks_resolve_with_skip_through_the_native_dialog() {
    local(async {
        let status = json!({"state": "interrupted", "seq": 4, "steps": [], "batches": []});
        let (daemon, seen) = daemon(status, false);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        let outcome = api.skip_run(&run("run-1")).await;
        let Ok(AnswerOutcome::Done(done)) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(
            done.batches_untouched,
            "the reply's batches_untouched is kept"
        );
        assert_eq!(port.asked.get(), 1);
        let dialog = &port.summaries()[0];
        assert_eq!(
            dialog.operation,
            Operation::new(ConfirmKind::ResolveRun, "run-1", 4, "skip")
        );
        assert_eq!(dialog.note, SummaryNote::SkipStep);
        let note = SummaryNote::SkipStep.sentence().unwrap();
        assert!(
            note.contains("not done again")
                && note.contains("stay printed")
                && note.contains("batch"),
            "{note}"
        );
        let sent = calls(&seen, "flow.resolve_run");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["action"], "skip");
        assert_eq!(sent[0]["params"]["confirm"], true);
        assert_eq!(sent[0]["params"]["run_id"], "run-1");
    });
}

#[test]
fn a_declined_skip_sends_nothing() {
    local(async {
        let status = json!({"state": "interrupted", "seq": 4, "steps": [], "batches": []});
        let (daemon, seen) = daemon(status, false);
        let port = Rc::new(TestPort::person(false));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert_eq!(
            api.skip_run(&run("run-1")).await,
            Ok(AnswerOutcome::Declined)
        );
        assert_eq!(port.asked.get(), 1);
        assert!(calls(&seen, "flow.resolve_run").is_empty());
    });
}

#[test]
fn an_answer_for_a_retry_cannot_skip_and_one_for_a_skip_cannot_retry() {
    local(async {
        let status = json!({"state": "interrupted", "seq": 4, "steps": [], "batches": []});
        let retry = Operation::new(ConfirmKind::ResolveRun, "run-1", 4, "retry");
        let skip = Operation::new(ConfirmKind::ResolveRun, "run-1", 4, "skip");
        assert!(!retry.is_same_as(&skip), "the action is part of the digest");
        // A skip confirmed with an answer for the retry dialog: nothing is sent.
        let (fake_daemon, seen) = daemon(status.clone(), false);
        let port = Rc::new(OtherOperationPort::answering(retry.clone()));
        let api = ControlAutomationApi::new(Some(fake_daemon.path.clone()), port.clone());
        assert_eq!(
            api.skip_run(&run("run-1")).await,
            Ok(AnswerOutcome::Declined)
        );
        assert!(calls(&seen, "flow.resolve_run").is_empty());
        // And the other way round.
        let (fake_daemon, seen) = daemon(status.clone(), false);
        let port = Rc::new(OtherOperationPort::answering(skip.clone()));
        let api = ControlAutomationApi::new(Some(fake_daemon.path.clone()), port);
        assert_eq!(
            api.retry_run(&run("run-1")).await,
            Ok(AnswerOutcome::Declined)
        );
        assert!(calls(&seen, "flow.resolve_run").is_empty());
        // Parameters that name another action than the dialog are refused before any dialog.
        assert!(!super::session::params_name(
            "flow.resolve_run",
            &json!({"run_id": "run-1", "action": "skip"}),
            &retry
        ));
        assert!(super::session::params_name(
            "flow.resolve_run",
            &json!({"run_id": "run-1", "action": "skip"}),
            &skip
        ));
        // The control: the matching answer is spent.
        let (fake_daemon, seen) = daemon(status, false);
        let port = Rc::new(OtherOperationPort::answering(skip));
        let api = ControlAutomationApi::new(Some(fake_daemon.path.clone()), port);
        assert!(matches!(
            api.skip_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        assert_eq!(
            calls(&seen, "flow.resolve_run")[0]["params"]["action"],
            "skip"
        );
    });
}

fn daemon_with(status: Value) -> (super::tests::Fake, Seen) {
    daemon(status, false)
}

#[test]
fn stop_is_sent_only_for_a_run_that_waits_or_was_interrupted() {
    local(async {
        for (state, sent) in [
            ("running", false),
            ("queued", false),
            ("succeeded", false),
            ("awaiting_confirmation", true),
            ("interrupted", true),
        ] {
            let status = json!({"state": state, "seq": 2, "steps": [], "batches": []});
            let (daemon, seen) = daemon(status, false);
            let api = ControlAutomationApi::new(
                Some(daemon.path.clone()),
                Rc::new(TestPort::person(true)),
            );
            let outcome = api.stop_run(&run("run-1")).await.unwrap();
            assert_eq!(
                calls(&seen, "flow.cancel_run").len(),
                usize::from(sent),
                "{state}"
            );
            if !sent {
                assert!(matches!(
                    outcome,
                    AnswerOutcome::NotNow(NotNow::NotWaiting(_))
                ));
            }
        }
    });
}

#[test]
fn stop_is_unconfirmed_and_listed() {
    local(async {
        let (daemon, seen) = daemon(cap_status(), false);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        assert!(matches!(
            api.stop_run(&run("run-1")).await,
            Ok(AnswerOutcome::Done(_))
        ));
        assert_eq!(port.asked.get(), 0, "no dialog for a stop");
        let sent = calls(&seen, "flow.cancel_run");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["run_id"], "run-1");
        assert!(sent[0]["params"].get("confirm").is_none());
        assert!(sent[0]["params"]["idempotency_key"].is_string());
        assert!(super::UNCONFIRMED_MUTATIONS.contains(&"flow.cancel_run"));
    });
}

fn flow_row(n: usize) -> Value {
    json!({"flow_id": format!("flow-{n}"), "name": format!("Flow {n}"), "revision": 1,
           "enabled": true, "approved": true, "state": "active_revision"})
}

#[test]
fn inbox_is_bounded_and_says_so() {
    local(async {
        // 120 flows over two pages; none has a waiting run: the inbox reads the first 50 only.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => {
                let cursor = request["params"].get("cursor").and_then(Value::as_str);
                let (from, to, next) = if cursor.is_none() {
                    (0, 100, json!("100"))
                } else {
                    (100, 120, Value::Null)
                };
                Reply::Result(json!({
                    "flows": (from..to).map(flow_row).collect::<Vec<_>>(), "next_cursor": next
                }))
            }
            "flow.history" => Reply::Result(json!({"runs": [], "next_cursor": null})),
            _ => Reply::Result(good_info()),
        });
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let inbox = api.awaiting_runs().await.unwrap();
        assert!(inbox.rows.is_empty());
        assert!(inbox.more_flows, "it says the flows are cut");
        assert_eq!(calls(&seen, "flow.history").len(), INBOX_FLOW_CAP);
        for call in calls(&seen, "flow.history") {
            assert_eq!(call["params"]["limit"], 5);
            assert_eq!(
                call["params"]["states"],
                json!(["awaiting_confirmation", "interrupted"])
            );
        }
        assert_eq!(inbox.cut_line(), Some("Showing the first 50 flows."));
    });
}

#[test]
fn the_inbox_asks_by_state_and_says_when_a_flow_has_more_waiting_runs_than_it_lists() {
    local(async {
        // The service filters by state before its 200-run window, so the inbox's
        // question is exactly "this flow's waiting runs, five of them": a next page means more.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => Reply::Result(json!({"flows": [flow_row(1)], "next_cursor": null})),
            "flow.history" => Reply::Result(json!({
                "runs": [{"run_id": "run-1", "state": "interrupted"}],
                "next_cursor": "5"
            })),
            _ => Reply::Result(good_info()),
        });
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let inbox = api.awaiting_runs().await.unwrap();
        assert!(inbox.more_runs, "a next page is a cut");
        assert!(inbox.cut_line().unwrap().contains("waiting runs"));
        let asked = calls(&seen, "flow.history");
        assert_eq!(
            asked[0]["params"]["states"],
            json!(["awaiting_confirmation", "interrupted"])
        );
        // An empty inbox is complete for what it looked at: no cut line.
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => Reply::Result(json!({"flows": [flow_row(1)], "next_cursor": null})),
            "flow.history" => Reply::Result(json!({"runs": [], "next_cursor": null})),
            _ => Reply::Result(good_info()),
        });
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let inbox = api.awaiting_runs().await.unwrap();
        assert!(inbox.rows.is_empty() && inbox.cut_line().is_none());
    });
}

#[test]
fn the_inbox_lists_at_most_sixteen_runs() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.list" => Reply::Result(json!({
                "flows": (0..30).map(flow_row).collect::<Vec<_>>(), "next_cursor": null
            })),
            "flow.history" => {
                let flow = request["params"]["flow_id"].as_str().unwrap().to_owned();
                Reply::Result(json!({
                    "runs": [{"run_id": format!("run-of-{flow}"), "state": "awaiting_confirmation",
                              "trigger_kind": "event", "started_at": 1_700_000_000u64}],
                    "next_cursor": null
                }))
            }
            "flow.run_status" => Reply::Result(cap_status()),
            _ => Reply::Result(good_info()),
        });
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let inbox = api.awaiting_runs().await.unwrap();
        assert_eq!(inbox.rows.len(), INBOX_ROW_CAP);
        assert!(inbox.more_runs);
        assert_eq!(inbox.rows[0].state, RunState::AwaitingConfirmation);
        assert_eq!(inbox.rows[0].awaiting.as_ref().unwrap().labels, Some(12));
        assert_eq!(inbox.rows[0].flow.as_str(), "Flow 0");
    });
}

#[test]
fn the_inbox_text_is_cleaned() {
    local(async {
        let hostile = "<img src=x onerror=alert(1)>\u{202E}\n";
        let (daemon, _) = recording(
            move |request, _| match request["method"].as_str().unwrap() {
                "flow.list" => Reply::Result(json!({
                    "flows": [{"flow_id": "f", "name": hostile, "enabled": true}], "next_cursor": null
                })),
                "flow.history" => Reply::Result(json!({
                    "runs": [{"run_id": "r1", "state": "interrupted", "trigger_kind": "event"}],
                    "next_cursor": null
                })),
                _ => Reply::Result(good_info()),
            },
        );
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)));
        let inbox = api.awaiting_runs().await.unwrap();
        let name = inbox.rows[0].flow.as_str();
        assert!(
            !name.contains('\u{202E}') && !name.contains('\n'),
            "{name:?}"
        );
    });
}
