//! The import adapter against the fake daemon of `tests/mod.rs`, with a scripted file dialog and
//! real files in a temporary directory. A hostile flow file goes through the real adapter; the
//! approval is checked for the hash its dialog showed and for what happens when the summary changed.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local};
use super::*;
use crate::host::confirm::{ConfirmKind, Operation, TestPort};
use crate::host::pick::TestPicker;
use reyin_editor_core::screens::ApiErrorKind;
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::import::{
    ApproveOutcome, Bindings, DiscardOutcome, ExportOutcome, FLOW_FILE_MAX, FileProblem, ImportApi,
    Opened, Origin, ReviewHandle, ReviewOutcome,
};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

type Seen = Arc<StdMutex<Vec<Value>>>;

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";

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

fn flow_doc(name: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "harbor-label", "name": name,
        "revision": 1,
        "requires": {
            "connections": [{"alias": "shop", "kind": "shop"}],
            "printers": [{"alias": "label-printer"}],
            "templates": [{"alias": "shipping-label"}]
        },
        "trigger": {"kind": "manual"}, "steps": []
    })
}

fn summary(hash_marker: &str) -> Value {
    json!({
        "trigger": {"kind": "manual"}, "printers": ["label-printer"], "templates": ["shipping-label"],
        "destinations": [{"alias": "harbor-shop", "kind": "shop", "requests": ["GET /orders"]}],
        "outbound_fields": [], "step_kinds": {"print_label": 1}, "prints": true,
        "print_steps": [{"step": "label", "kind": "print_label", "copies": 2}], "copies_total": 2,
        "notifications": [{"step": "n", "connection": "local", "message": hash_marker}],
        "renamed_connections": [{"alias": "shop", "host": "harbor-shop"}]
    })
}

/// A daemon with one held flow `harbor-label`, summary hash `current` (shared, so a test changes it).
fn daemon(current: Arc<StdMutex<String>>) -> (super::tests::Fake, Seen) {
    daemon_with(current, false)
}

/// The same, and `held_visible` says whether `flow.get` without bindings shows the held flow.
fn daemon_with(current: Arc<StdMutex<String>>, held_visible: bool) -> (super::tests::Fake, Seen) {
    recording(
        move |request, _| match request["method"].as_str().unwrap() {
            "flow.validate" => Reply::Result(json!({
                "valid": true, "bound": true, "runnable": true, "issues": [],
                "required_connections": [{"alias": "shop", "kind": "shop"}]
            })),
            "flow.get" => {
                let hash = current.lock().unwrap().clone();
                if request["params"].get("bindings").is_some() {
                    Reply::Result(json!({
                        "state": "imported_inactive", "revision": 1, "enabled": false, "approved": false,
                        "flow": flow_doc("x"), "summary": summary(&hash), "summary_hash": hash,
                        "held": {"state": "imported_inactive", "revision": 1, "summary": summary(&hash),
                                 "summary_hash": hash}
                    }))
                } else if let Some(stored) = stored_state(&hash) {
                    Reply::Result(stored)
                } else if held_visible {
                    Reply::Result(json!({
                        "state": "imported_inactive", "revision": 1, "enabled": false, "approved": false,
                        "flow": flow_doc("Harbor"), "summary": summary(&hash), "summary_hash": hash
                    }))
                } else {
                    Reply::Err(-32010, "no such flow")
                }
            }
            "flow.import" => {
                let hash = current.lock().unwrap().clone();
                Reply::Result(json!({
                    "flow_id": "harbor-label", "revision": 1, "state": "imported_inactive",
                    "enabled": false, "running_revision": null, "running_enabled": false,
                    "summary": summary(&hash), "summary_hash": hash
                }))
            }
            "flow.approve_import" => {
                let given = request["params"]["summary_hash"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if given == *current.lock().unwrap() {
                    Reply::Result(
                        json!({"flow_id": "harbor-label", "revision": 1, "state": "inactive",
                                     "enabled": false, "approved": true, "summary_hash": given}),
                    )
                } else {
                    Reply::Err(-32011, "summary_changed")
                }
            }
            "flow.discard_held" => {
                let current = current.lock().unwrap().clone();
                if current == "nothing-held"
                    || ["approved", "stored-2", "stored-1-clean"].contains(&current.as_str())
                {
                    Reply::Err(-32010, "nothing held")
                } else if current == "unbound" {
                    Reply::Err(-32054, "binding no longer applies")
                } else if request["params"]["summary_hash"] == current.as_str() {
                    Reply::Result(json!({"flow_id": "harbor-label", "discarded": true}))
                } else {
                    Reply::Err(-32011, "held revision differs")
                }
            }
            "flow.export" => Reply::Result(json!({
                "flow": flow_doc("Harbor"), "requirements": {"connections": [], "printers": [], "templates": []}
            })),
            _ => Reply::Result(good_info()),
        },
    )
}

/// What `flow.get` without bindings says for the stages of a race: a stored revision (with the
/// draft held beside it, or not), or none.
fn stored_state(stage: &str) -> Option<Value> {
    let stored = |revision: u32, held: bool| {
        let mut reply = json!({
            "state": "active_revision", "revision": revision, "enabled": true, "approved": true,
            "flow": flow_doc("Harbor"), "summary": summary("stored"), "summary_hash": "stored"
        });
        if held {
            reply["held"] = json!({"state": "imported_inactive", "revision": 2});
        }
        reply
    };
    match stage {
        "approved" | "stored-1-clean" => Some(stored(1, false)),
        "stored-1" => Some(stored(1, true)),
        "stored-2" => Some(stored(2, false)),
        _ => None,
    }
}

fn write_flow(dir: &std::path::Path, doc: &Value) -> std::path::PathBuf {
    let path = dir.join("harbor-flow.json");
    std::fs::write(&path, serde_json::to_vec_pretty(doc).unwrap()).unwrap();
    path
}

fn bound() -> Bindings {
    Bindings {
        connections: vec![("shop".into(), "harbor-shop".into())],
    }
}

/// An adapter on `daemon` with the dialog scripted: it opens `path`; the person `confirm`s.
fn adapter(
    daemon: &super::tests::Fake,
    path: &std::path::Path,
    confirm: bool,
) -> (ControlAutomationApi, Rc<TestPort>, Rc<TestPicker>) {
    let port = Rc::new(TestPort::person(confirm));
    let picker = Rc::new(TestPicker::choosing(path));
    let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone())
        .with_picker(picker.clone());
    (api, port, picker)
}

async fn open(
    api: &ControlAutomationApi,
) -> Box<reyin_editor_core::screens::automation::import::Candidate> {
    let picked = api.pick_flow_file(None).await.unwrap().expect("a file");
    match api.open_file(picked.handle).await.unwrap() {
        Opened::Ready(candidate) => candidate,
        Opened::Problem(problem) => panic!("{problem:?}"),
    }
}

async fn review_of(
    api: &ControlAutomationApi,
    candidate: &reyin_editor_core::screens::automation::import::Candidate,
) -> Box<reyin_editor_core::screens::automation::import::ReviewView> {
    match api.review(candidate.id, bound()).await.unwrap() {
        ReviewOutcome::Review(view) => view,
        ReviewOutcome::Refused(why) => panic!("{why:?}"),
    }
}

#[test]
fn import_reads_only_after_the_native_dialog() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        // A cancelled dialog: nothing is read and the daemon is asked nothing.
        let port = Rc::new(TestPort::person(true));
        let cancelling = Rc::new(TestPicker::cancelling());
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port)
            .with_picker(cancelling.clone());
        assert_eq!(api.pick_flow_file(None).await.unwrap(), None);
        // A handle the picker did not make opens nothing (a replayed drop has none).
        // A handle another table made (here: the picker of a second adapter) opens nothing.
        let other_picker = Rc::new(TestPicker::choosing(&path));
        let other =
            ControlAutomationApi::new(Some(daemon.path.clone()), Rc::new(TestPort::person(true)))
                .with_picker(other_picker);
        let foreign = other.pick_flow_file(None).await.unwrap().unwrap().handle;
        let foreign_again = foreign;
        assert_eq!(
            api.open_file(foreign_again).await.unwrap_err().kind,
            ApiErrorKind::NotFound
        );
        assert!(seen.lock().unwrap().is_empty(), "the daemon saw nothing");
        // After the dialog the file is read.
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        assert_eq!(candidate.flow.as_str(), "harbor-label");
        assert!(matches!(candidate.origin, Origin::File(_)));
        assert_eq!(calls(&seen, "flow.validate").len(), 1);
    });
}

#[test]
fn flow_file_over_32_kib_is_not_read() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.json");
        std::fs::write(&path, vec![b' '; (FLOW_FILE_MAX + 1) as usize]).unwrap();
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        let (api, _, _) = adapter(&daemon, &path, true);
        let picked = api.pick_flow_file(None).await.unwrap().unwrap();
        let opened = api.open_file(picked.handle).await.unwrap();
        assert_eq!(
            opened,
            Opened::Problem(FileProblem::TooLarge(FLOW_FILE_MAX + 1))
        );
        assert!(calls(&seen, "flow.validate").is_empty(), "nothing was sent");
    });
}

#[test]
fn unknown_flow_version_and_other_files_are_states_not_calls() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        let mut newer = flow_doc("Harbor");
        newer["format_version"] = json!(2);
        for (doc, want) in [
            (newer, FileProblem::UnknownVersion),
            (json!({"hello": "world"}), FileProblem::NotAFlow),
            (json!([1, 2, 3]), FileProblem::NotAFlow),
        ] {
            let path = write_flow(dir.path(), &doc);
            let (api, _, _) = adapter(&daemon, &path, true);
            let picked = api.pick_flow_file(None).await.unwrap().unwrap();
            assert_eq!(
                api.open_file(picked.handle).await.unwrap(),
                Opened::Problem(want)
            );
        }
        // Text that is not JSON.
        let path = dir.path().join("x.json");
        std::fs::write(&path, "not json {").unwrap();
        let (api, _, _) = adapter(&daemon, &path, true);
        let picked = api.pick_flow_file(None).await.unwrap().unwrap();
        assert_eq!(
            api.open_file(picked.handle).await.unwrap(),
            Opened::Problem(FileProblem::NotAFlow)
        );
        assert!(calls(&seen, "flow.validate").is_empty());
    });
}

#[test]
fn a_file_that_changed_after_the_dialog_is_not_read() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        let (api, _, _) = adapter(&daemon, &path, true);
        let picked = api.pick_flow_file(None).await.unwrap().unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec(&flow_doc(
                "A much longer name than before, to change the size",
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            api.open_file(picked.handle).await.unwrap(),
            Opened::Problem(FileProblem::Changed)
        );
        assert!(calls(&seen, "flow.validate").is_empty());
    });
}

#[test]
fn import_sends_inline_with_one_key() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let text = std::fs::read_to_string(&path).unwrap();
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        review_of(&api, &candidate).await;
        let sent = calls(&seen, "flow.import");
        assert_eq!(sent.len(), 1);
        let params = &sent[0]["params"];
        assert_eq!(
            params["flow"],
            json!({"inline": text}),
            "inline, never a path"
        );
        assert!(params["flow"].get("path").is_none());
        assert_eq!(
            params["bindings"],
            json!({
                "connections": {"shop": "harbor-shop"},
                "printers": {"label-printer": "label-printer"},
                "templates": {"shipping-label": "shipping-label"}
            })
        );
        assert!(
            params["idempotency_key"]
                .as_str()
                .is_some_and(|k| !k.is_empty())
        );
        assert_eq!(
            port.asked.get(),
            0,
            "an import asks no dialog: it holds, stores nothing"
        );
        assert!(super::UNCONFIRMED_MUTATIONS.contains(&"flow.import"));
    });
}

#[test]
fn bindings_must_fit_what_the_flow_requires() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("h1".into())));
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        for bad in [
            Bindings::default(),
            Bindings {
                connections: vec![("shop".into(), String::new())],
            },
            Bindings {
                connections: vec![
                    ("shop".into(), "harbor-shop".into()),
                    ("extra".into(), "x".into()),
                ],
            },
        ] {
            let error = api.review(candidate.id, bad).await.unwrap_err();
            assert_eq!(error.kind, ApiErrorKind::Refused);
        }
        assert!(calls(&seen, "flow.import").is_empty());
        // An id the host did not make is not held.
        let unknown = reyin_editor_core::screens::automation::import::ImportId::issue(5);
        assert_eq!(
            api.review(unknown, bound()).await.unwrap_err().kind,
            ApiErrorKind::NotFound
        );
    });
}

#[test]
fn approve_sends_the_hash_the_dialog_showed() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        assert_eq!(review.summary.destination_count(), 1);
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Approved { revision: 1 }
        );
        let dialog = &port.summaries()[0];
        let sent_bindings = calls(&seen, "flow.approve_import")[0]["params"]["bindings"].clone();
        assert_eq!(
            dialog.operation,
            Operation::new(
                ConfirmKind::ApproveImport,
                "harbor-label",
                1,
                super::import::approval_digest("hash-one", &sent_bindings)
            ),
            "the dialog is bound to the hash and to the bindings sent"
        );
        assert!(
            dialog.body().contains("Connection: shop = harbor-shop"),
            "{}",
            dialog.body()
        );
        assert_eq!(dialog.destinations, Some(1));
        assert_eq!(dialog.printers, Some(1));
        assert_eq!(dialog.templates, Some(1));
        assert_eq!(dialog.copies, Some(2));
        assert_eq!(dialog.notifications, Some(1));
        let sent = calls(&seen, "flow.approve_import");
        assert_eq!(sent.len(), 1);
        let params = &sent[0]["params"];
        assert_eq!(
            params["summary_hash"], "hash-one",
            "the hash the dialog showed"
        );
        assert_eq!(params["flow_id"], "harbor-label");
        assert_eq!(params["revision"], 1);
        assert_eq!(params["confirm"], true);
        assert_eq!(params["bindings"]["connections"]["shop"], "harbor-shop");
        // The handle is spent.
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Expired
        );
        assert_eq!(calls(&seen, "flow.approve_import").len(), 1);
    });
}

#[test]
fn the_dialog_lists_the_connections_the_page_bound_and_cleans_them() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, _) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        // The page chose a connection with a hostile name (the daemon of this test accepts it).
        let hostile = "<img src=x>\u{202E}\n";
        let review = match api
            .review(
                candidate.id,
                Bindings {
                    connections: vec![("shop".into(), hostile.into())],
                },
            )
            .await
            .unwrap()
        {
            ReviewOutcome::Review(view) => view,
            ReviewOutcome::Refused(why) => panic!("{why:?}"),
        };
        api.approve(review.handle).await.unwrap();
        let body = port.summaries()[0].body();
        assert!(body.contains("Connection: shop = "), "{body}");
        assert!(
            !body.contains('\u{202E}') && !body.contains("<img src=x>\u{202E}"),
            "{body}"
        );
        assert_eq!(body.lines().filter(|l| l.contains('\n')).count(), 0);
    });
}

#[test]
fn a_review_with_other_bindings_is_another_operation() {
    local(async {
        use crate::host::confirm::OtherOperationPort;
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        // Review A (the person looked at connection `harbor-shop`) and review B (a script asked again
        // with `rates`): the answers are bound to the bindings too.
        let port = Rc::new(TestPort::person(true));
        let picker = Rc::new(TestPicker::choosing(&path));
        let api =
            ControlAutomationApi::new(Some(daemon.path.clone()), port.clone()).with_picker(picker);
        let candidate = open(&api).await;
        let review = |name: &str| {
            let bindings = Bindings {
                connections: vec![("shop".into(), name.into())],
            };
            api.review(candidate.id, bindings)
        };
        let ReviewOutcome::Review(a) = review("harbor-shop").await.unwrap() else {
            panic!("a")
        };
        let ReviewOutcome::Review(b) = review("rates").await.unwrap() else {
            panic!("b")
        };
        api.approve(a.handle).await.unwrap();
        api.approve(b.handle).await.unwrap();
        let (first, second) = (&port.summaries()[0], &port.summaries()[1]);
        assert_ne!(first.operation.digest(), second.operation.digest());
        assert!(first.body().contains("shop = harbor-shop"));
        assert!(second.body().contains("shop = rates"));
        // The answer the person gave for A cannot approve B.
        let answering_a = Rc::new(OtherOperationPort::answering(first.operation.clone()));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), answering_a)
            .with_picker(Rc::new(TestPicker::choosing(&path)));
        let candidate = open(&api).await;
        let ReviewOutcome::Review(b) = api
            .review(
                candidate.id,
                Bindings {
                    connections: vec![("shop".into(), "rates".into())],
                },
            )
            .await
            .unwrap()
        else {
            panic!("b again")
        };
        let before = calls(&seen, "flow.approve_import").len();
        assert_eq!(
            api.approve(b.handle).await.unwrap(),
            ApproveOutcome::Declined
        );
        assert_eq!(
            calls(&seen, "flow.approve_import").len(),
            before,
            "nothing was approved"
        );
    });
}

#[test]
fn a_call_with_other_bindings_than_the_dialog_stated_is_refused_before_any_dialog() {
    local(async {
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        let bindings = json!({"connections": {"shop": "harbor-shop"}});
        let operation = Operation::new(
            ConfirmKind::ApproveImport,
            "harbor-label",
            1,
            super::import::approval_digest("hash-one", &bindings),
        );
        let params = |b: &Value| json!({"flow_id": "harbor-label", "revision": 1, "summary_hash": "hash-one", "bindings": b});
        let call = |b: Value| {
            api.session.mutate_confirmed(
                "flow.approve_import",
                params(&b),
                port.as_ref(),
                crate::host::confirm::ConfirmSummary::new(operation.clone()),
                &operation,
                async || true,
            )
        };
        // The same bindings pass; other bindings, or none, are refused before the dialog.
        assert!(matches!(call(bindings.clone()).await, Ok(Some(_))));
        let asked = port.asked.get();
        for other in [json!({"connections": {"shop": "rates"}}), Value::Null] {
            assert!(
                matches!(call(other).await, Err(session::Failure::Api(e)) if e.code == Some("confirmation_mismatch"))
            );
        }
        assert_eq!(
            port.asked.get(),
            asked,
            "no dialog for a call that names other bindings"
        );
        assert_eq!(calls(&seen, "flow.approve_import").len(), 1);
    });
}

#[test]
fn counts_over_the_cap_say_or_more() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let many: Vec<Value> = (0..60).map(|n| json!(format!("p{n}"))).collect();
        let (daemon, _) = recording(
            move |request, _| match request["method"].as_str().unwrap() {
                "flow.validate" => Reply::Result(json!({"valid": true, "issues": []})),
                "flow.get" => Reply::Err(-32010, "no such flow"),
                "flow.import" => Reply::Result(json!({
                    "flow_id": "harbor-label", "revision": 1,
                    "summary": {"printers": many.clone(), "copies_total": 7},
                    "summary_hash": "h"
                })),
                "flow.approve_import" => Reply::Result(json!({"revision": 1})),
                _ => Reply::Result(good_info()),
            },
        );
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        assert!(review.summary.more);
        api.approve(review.handle).await.unwrap();
        let body = port.summaries()[0].body();
        assert!(body.contains("Printers: 50 or more"), "{body}");
        assert!(body.contains("Copies in all: 7"), "{body}");
    });
}

#[test]
fn the_suggested_file_name_is_made_of_safe_characters() {
    assert_eq!(
        super::import::suggested_name_for_tests("harbor-label"),
        "harbor-label.json"
    );
    assert_eq!(
        super::import::suggested_name_for_tests("../../etc/pass wd"),
        "etcpasswd.json"
    );
    assert_eq!(
        super::import::suggested_name_for_tests("\u{202E}"),
        "flow.json"
    );
    assert!(super::import::suggested_name_for_tests(&"a".repeat(500)).len() <= 70);
}

#[test]
fn declined_approval_sends_nothing_and_keeps_the_review() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, port, _) = adapter(&daemon, &path, false);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Declined
        );
        assert_eq!(port.asked.get(), 1);
        assert!(calls(&seen, "flow.approve_import").is_empty());
        // It can be approved later: the review is still held.
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Declined
        );
        assert_eq!(port.asked.get(), 2);
    });
}

#[test]
fn forged_or_expired_handle_is_refused_without_a_dialog() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        // A handle the host never made.
        for forged in [0, 1, 42, review.handle.id().wrapping_add(1), u64::MAX] {
            assert_eq!(
                api.approve(ReviewHandle::issue(forged)).await.unwrap(),
                ApproveOutcome::Expired,
                "{forged}"
            );
        }
        // A handle that is too old.
        api.tables
            .reviews
            .age(super::pending::PENDING_TTL + std::time::Duration::from_secs(1));
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Expired
        );
        assert_eq!(port.asked.get(), 0, "no dialog opened for any of them");
        assert!(calls(&seen, "flow.approve_import").is_empty());
    });
}

#[test]
fn changed_summary_rereads_and_asks_again_never_retries_the_old_hash() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (daemon, seen) = daemon(Arc::clone(&current));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        // The held flow changes after the review was shown (another client, the builder).
        *current.lock().unwrap() = "hash-two".to_owned();
        let outcome = api.approve(review.handle).await.unwrap();
        let ApproveOutcome::Changed(new) = outcome else {
            panic!("{outcome:?}");
        };
        // One dialog (for the old summary), one approve call (with the old hash), refused by the daemon.
        assert_eq!(port.asked.get(), 1);
        let sent = calls(&seen, "flow.approve_import");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["summary_hash"], "hash-one");
        // The old review is gone; the new one carries the new summary.
        assert_ne!(new.handle, review.handle);
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Expired
        );
        assert_eq!(port.asked.get(), 1, "the old handle opens no dialog");
        // Approving the new review asks a new dialog and sends the new hash, never the old one.
        assert_eq!(
            api.approve(new.handle).await.unwrap(),
            ApproveOutcome::Approved { revision: 1 }
        );
        assert_eq!(port.asked.get(), 2);
        let sent = calls(&seen, "flow.approve_import");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1]["params"]["summary_hash"], "hash-two");
        let second = &port.summaries()[1];
        assert!(second.operation.digest().starts_with("hash-two#"));
    });
}

#[test]
fn an_answer_for_another_summary_cannot_approve_this_one() {
    local(async {
        use crate::host::confirm::OtherOperationPort;
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        for other in [
            Operation::new(ConfirmKind::ApproveImport, "harbor-label", 1, "hash-STALE"),
            Operation::new(ConfirmKind::ApproveImport, "harbor-label", 2, "hash-one"),
            Operation::new(ConfirmKind::ApproveImport, "other-flow", 1, "hash-one"),
        ] {
            let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
            let port = Rc::new(OtherOperationPort::answering(other.clone()));
            let picker = Rc::new(TestPicker::choosing(&path));
            let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone())
                .with_picker(picker);
            let candidate = open(&api).await;
            let review = review_of(&api, &candidate).await;
            assert_eq!(
                api.approve(review.handle).await.unwrap(),
                ApproveOutcome::Declined,
                "{other:?}"
            );
            assert!(
                calls(&seen, "flow.approve_import").is_empty(),
                "an answer for {other:?} approved the flow"
            );
        }
    });
}

#[test]
fn a_flow_the_service_refuses_is_explained_by_its_checks() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.validate" if request["params"]["flow"]["inline"].is_string() => {
                // The first call (opening) is fine; the refusal's re-ask lists the unbound printer.
                Reply::Result(json!({
                    "valid": true, "bound": false, "runnable": true,
                    "issues": [{"path": "/requires/printers/0", "code": "printer_not_in_host_config",
                                "message": HOSTILE, "severity": "error"}],
                    "required_connections": []
                }))
            }
            "flow.get" => Reply::Err(-32010, "no such flow"),
            "flow.import" => Reply::Err(-32054, "needs bindings"),
            _ => Reply::Result(good_info()),
        });
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let ReviewOutcome::Refused(why) = api.review(candidate.id, bound()).await.unwrap() else {
            panic!("refused");
        };
        assert_eq!(why.issues[0].code.as_str(), "printer_not_in_host_config");
        assert!(why.issues[0].is_unbound());
        assert!(!why.issues[0].detail.as_str().contains('\u{202E}'));
    });
}

#[test]
fn a_stored_flow_takes_only_its_next_revision() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.validate" => Reply::Result(json!({"valid": true, "issues": []})),
            "flow.get" => Reply::Result(json!({"state": "active_revision", "revision": 4,
                                               "enabled": true, "summary": {}})),
            _ => Reply::Result(good_info()),
        });
        let (api, _, _) = adapter(&daemon, &path, true);
        let picked = api.pick_flow_file(None).await.unwrap().unwrap();
        assert_eq!(
            api.open_file(picked.handle).await.unwrap(),
            Opened::Problem(FileProblem::RevisionClash(4))
        );
    });
}

#[test]
fn hostile_flow_file_through_the_real_adapter_is_inert() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = flow_doc(HOSTILE);
        doc["description"] = json!(HOSTILE);
        let path = write_flow(dir.path(), &doc);
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (daemon, _) = recording(
            move |request, _| match request["method"].as_str().unwrap() {
                "flow.validate" => Reply::Result(json!({"valid": true, "issues": []})),
                "flow.get" => Reply::Err(-32010, "no such flow"),
                "flow.import" => Reply::Result(json!({
                    "flow_id": "harbor-label", "revision": 1,
                    "summary": {
                        "trigger": {"kind": HOSTILE, "connection": HOSTILE},
                        "printers": [HOSTILE], "templates": [HOSTILE],
                        "destinations": [{"alias": HOSTILE, "requests": [HOSTILE]}],
                        "outbound_fields": [{"destination": HOSTILE, "path": HOSTILE}],
                        "notifications": [{"step": HOSTILE, "connection": HOSTILE, "message": HOSTILE}],
                        "renamed_connections": [{"alias": HOSTILE, "host": HOSTILE}],
                        "step_kinds": {HOSTILE: 1}, "print_steps": [{"step": HOSTILE, "kind": HOSTILE, "copies": 1}]
                    },
                    "summary_hash": current.lock().unwrap().clone()
                })),
                _ => Reply::Result(good_info()),
            },
        );
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        assert!(!candidate.name.as_str().contains('\u{202E}'));
        let review = review_of(&api, &candidate).await;
        let shown = format!("{review:?}");
        assert!(!shown.contains('\u{202E}'), "{shown}");
        assert!(
            !shown.contains(CANARY),
            "the token never reaches a Debug output"
        );
        for text in [
            review.name.as_str(),
            review.summary.printers[0].as_str(),
            review.summary.templates[0].as_str(),
            review.summary.notifications[0].message.as_str(),
            review.summary.destinations[0].alias.as_str(),
            review.summary.destinations[0].requests[0].as_str(),
            review.summary.outbound[0].1.as_str(),
            review.summary.renamed[0].0.as_str(),
        ] {
            assert!(
                !text.contains('\n') && !text.contains('\u{202E}'),
                "{text:?}"
            );
        }
    });
}

#[test]
fn canary_never_printed() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, _) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        let outcome = api.approve(review.handle).await.unwrap();
        for text in [
            format!("{candidate:?}"),
            format!("{review:?}"),
            format!("{outcome:?}"),
            format!("{api:?}"),
        ] {
            assert!(!text.contains(CANARY));
        }
    });
}

#[test]
fn export_writes_through_the_save_dialog_only() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let target = dir.path().join("chosen-by-the-person.json");
        let port = Rc::new(TestPort::person(true));
        let picker = Rc::new(TestPicker::cancelling());
        *picker.save_to.borrow_mut() = Some(target.clone());
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone())
            .with_picker(picker.clone());
        let flow = FlowId::new("harbor-label".to_owned());
        let outcome = api.export_flow(&flow).await.unwrap();
        assert_eq!(outcome, ExportOutcome::Saved);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(written["id"], "harbor-label");
        assert_eq!(picker.saves.get(), 1);
        assert_eq!(calls(&seen, "flow.export").len(), 1);
        assert_eq!(port.asked.get(), 0, "an export is a read: no confirmation");
        // A cancelled dialog writes nothing.
        let other = dir.path().join("never.json");
        *picker.save_to.borrow_mut() = None;
        assert_eq!(
            api.export_flow(&flow).await.unwrap(),
            ExportOutcome::Cancelled
        );
        assert!(!other.exists());
        // Only the dialog's path is written: the directory holds exactly the one file.
        let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(files.len(), 1);
    });
}

#[test]
fn a_held_flow_is_reviewed_with_bindings_and_approved_with_the_same() {
    local(async {
        let (daemon, seen) = daemon_with(Arc::new(StdMutex::new("hash-one".into())), true);
        let port = Rc::new(TestPort::person(true));
        let api = ControlAutomationApi::new(Some(daemon.path.clone()), port.clone());
        // The held flow's document comes from `flow.get`.
        let candidate = match api.open_held(&FlowId::new("harbor-label".to_owned())).await {
            Ok(Opened::Ready(c)) => c,
            other => panic!("{other:?}"),
        };
        assert!(matches!(candidate.origin, Origin::Held));
        let review = review_of(&api, &candidate).await;
        assert!(
            calls(&seen, "flow.import").is_empty(),
            "a held flow is read, not imported again"
        );
        let gets: Vec<Value> = calls(&seen, "flow.get")
            .into_iter()
            .filter(|c| c["params"].get("bindings").is_some())
            .collect();
        assert_eq!(gets.len(), 1);
        assert_eq!(
            api.approve(review.handle).await.unwrap(),
            ApproveOutcome::Approved { revision: 1 }
        );
        let sent = &calls(&seen, "flow.approve_import")[0]["params"];
        assert_eq!(sent["bindings"], gets[0]["params"]["bindings"]);
        assert_eq!(sent["summary_hash"], "hash-one");
    });
}

#[test]
fn keep_the_old_one_discards_exactly_the_reviewed_draft_without_a_dialog() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let (daemon, seen) = daemon(Arc::new(StdMutex::new("hash-one".into())));
        let (api, port, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Discarded
        );
        assert_eq!(
            port.asked.get(),
            0,
            "discarding unapproved content asks no dialog"
        );
        let sent = calls(&seen, "flow.discard_held");
        assert_eq!(sent.len(), 1);
        let params = &sent[0]["params"];
        assert_eq!(params["flow_id"], "harbor-label");
        assert_eq!(params["revision"], 1);
        assert_eq!(params["summary_hash"], "hash-one");
        assert_eq!(params["bindings"]["connections"]["shop"], "harbor-shop");
        assert!(params.get("confirm").is_none(), "{params}");
        // The review is used up: the handle sends nothing again.
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Expired
        );
        assert_eq!(calls(&seen, "flow.discard_held").len(), 1);
    });
}

#[test]
fn a_changed_draft_is_read_again_and_never_discarded_with_another_hash() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (daemon, seen) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        *current.lock().unwrap() = "hash-two".to_owned();
        let outcome = api.discard(review.handle).await.unwrap();
        let DiscardOutcome::Changed(new) = outcome else {
            panic!("{outcome:?}");
        };
        let sent = calls(&seen, "flow.discard_held");
        assert_eq!(sent.len(), 1, "no retry with the new hash");
        assert_eq!(sent[0]["params"]["summary_hash"], "hash-one");
        assert_ne!(new.handle, review.handle);
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Expired
        );
        // Discarding the new review sends the new hash, after the person saw it.
        assert_eq!(
            api.discard(new.handle).await.unwrap(),
            DiscardOutcome::Discarded
        );
        assert_eq!(
            calls(&seen, "flow.discard_held")[1]["params"]["summary_hash"],
            "hash-two"
        );
    });
}

#[test]
fn a_draft_that_is_already_gone_counts_as_discarded() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (daemon, seen) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        *current.lock().unwrap() = "nothing-held".to_owned();
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Discarded
        );
        assert_eq!(calls(&seen, "flow.discard_held").len(), 1);
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Expired
        );
    });
}

/// A review over stored revision 1: the file is opened before the flow is stored, so it is not a
/// revision clash for this fake.
async fn review_over_stored(
    api: &ControlAutomationApi,
    current: &Arc<StdMutex<String>>,
) -> Box<reyin_editor_core::screens::automation::import::ReviewView> {
    let candidate = open(api).await;
    *current.lock().unwrap() = "stored-1".to_owned();
    let review = review_of(api, &candidate).await;
    assert_eq!(review.running, Some(1));
    review
}

#[test]
fn nothing_held_after_an_approval_won_the_race_is_not_called_discarded() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        // No stored revision when reviewed; the draft was approved before the discard arrived.
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (fake_daemon, _) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&fake_daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        *current.lock().unwrap() = "approved".to_owned();
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Gone
        );
        // The stored revision was bumped meanwhile (the reviewed draft became revision 2).
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (fake_daemon, seen) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&fake_daemon, &path, true);
        let review = review_over_stored(&api, &current).await;
        *current.lock().unwrap() = "stored-2".to_owned();
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Gone
        );
        assert_eq!(calls(&seen, "flow.discard_held").len(), 1);
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Expired,
            "the review is used up either way"
        );
        // The control: the stored revision is the one the review showed, nothing held.
        let current = Arc::new(StdMutex::new("hash-one".to_owned()));
        let (fake_daemon, _) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&fake_daemon, &path, true);
        let review = review_over_stored(&api, &current).await;
        *current.lock().unwrap() = "stored-1-clean".to_owned();
        assert_eq!(
            api.discard(review.handle).await.unwrap(),
            DiscardOutcome::Discarded
        );
    });
}

#[test]
fn bindings_that_no_longer_apply_are_a_refusal_and_keep_the_review() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let path = write_flow(dir.path(), &flow_doc("Harbor"));
        let current = Arc::new(StdMutex::new("unbound".to_owned()));
        let (daemon, seen) = daemon(Arc::clone(&current));
        let (api, _, _) = adapter(&daemon, &path, true);
        let candidate = open(&api).await;
        let review = review_of(&api, &candidate).await;
        // -32054 maps to a refusal; read again, the same draft is held, so the refusal is shown.
        let error = api.discard(review.handle).await.unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Refused);
        assert_eq!(calls(&seen, "flow.discard_held").len(), 1, "never retried");
        // The review is kept: the person can fix the connections or try again.
        assert_eq!(
            api.discard(review.handle).await.unwrap_err().kind,
            ApiErrorKind::Refused
        );
    });
}
