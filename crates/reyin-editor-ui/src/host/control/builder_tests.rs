//! The builder adapter against the fake daemon of `tests.rs` (a socket in a temporary directory, a
//! canary token that must never print). Every call that changes state is checked for the parameters
//! it sends and the key it uses; every reply carries hostile text.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::tests::{CANARY, Reply, fake, good_info, local, new_api};
use super::*;
use crate::host::choices::LocalChoices;
use reyin_editor_core::screens::automation::builder::{Basis, Edit, FlowDraft, StepEdit, StepKind};
use reyin_editor_core::screens::automation::builder_api::{
    BuilderApi, PrinterChoice, PutOutcome, TemplateChoice,
};
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::issues::{FieldRef, IssueSeverity, StepField};
use reyin_editor_core::screens::{ApiError, ApiErrorKind};
use serde_json::{Value, json};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};

const HOSTILE: &str = "<img src=x onerror=alert(1)>\u{202E}\n";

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

fn requests(seen: &Seen, method: &str) -> Vec<Value> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == method)
        .cloned()
        .collect()
}

struct Fixed;

impl LocalChoices for Fixed {
    fn templates(&self) -> Vec<TemplateChoice> {
        vec![TemplateChoice::new("shipping-label", HOSTILE, &["name".to_owned()]).unwrap()]
    }
    fn printers(&self) -> Vec<PrinterChoice> {
        vec![PrinterChoice::new("label-printer", HOSTILE).unwrap()]
    }
}

fn api_for(path: &std::path::Path) -> ControlAutomationApi {
    new_api(Some(path.to_path_buf())).with_local_choices(Rc::new(Fixed))
}

fn doc(revision: u32, name: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "ship", "name": name,
        "revision": revision,
        "requires": {"printers": [{"alias": "label-printer"}], "templates": [{"alias": "shipping-label"}]},
        "trigger": {"kind": "manual"},
        "steps": [{"id": "step-1", "kind": "print_label",
                   "params": {"template": "shipping-label", "printer": "label-printer", "data": {"name": "x"}}}]
    })
}

/// A draft of the stored revision 3, changed.
fn draft() -> FlowDraft {
    let mut d = FlowDraft::from_document(
        &doc(3, "Ship"),
        Basis {
            stored: Some(3),
            held: None,
        },
    )
    .unwrap();
    d.apply(Edit::Name("Ship it".into()), &Default::default());
    d
}

fn put_reply(revision: u32) -> Value {
    json!({"flow_id": "ship", "revision": revision, "state": "imported_inactive",
           "running_revision": 3, "running_enabled": true, "enabled": false})
}

/// A `flow.get` reply: the stored revision `stored` (a document named `name`) and, if given, a
/// held revision.
fn get_reply(stored: u32, name: &str, held: Option<(u32, Value)>) -> Value {
    json!({
        "flow": doc(stored, name), "revision": stored, "enabled": true, "state": "active_revision",
        "approved": true,
        "held": held.map(|(revision, flow)| json!({
            "state": "imported_inactive", "revision": revision, "flow": flow
        }))
    })
}

/// The reply of a daemon that has the flow at stored revision 3, unchanged.
fn as_opened(method: &str) -> Option<Reply> {
    (method == "flow.get").then(|| Reply::Result(get_reply(3, "Ship", None)))
}

#[test]
fn put_sends_inline_document_with_one_key() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            let method = request["method"].as_str().unwrap();
            if let Some(reply) = as_opened(method) {
                return reply;
            }
            match method {
                "flow.put" => Reply::Result(put_reply(4)),
                _ => Reply::Result(good_info()),
            }
        });
        let api = api_for(&daemon.path);
        let d = draft();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert!(
            matches!(outcome, PutOutcome::Held { revision: 4, .. }),
            "{outcome:?}"
        );
        let puts = requests(&seen, "flow.put");
        assert_eq!(puts.len(), 1);
        let params = &puts[0]["params"];
        // The document goes inline, as the text of the document that would be saved.
        let sent: Value = serde_json::from_str(params["flow"]["inline"].as_str().unwrap()).unwrap();
        assert_eq!(sent, d.for_save());
        assert_eq!(sent["revision"], json!(4));
        assert_eq!(params["expected_revision"], json!(3));
        // One key, and none of the members a put must not carry (CA-19, CA-20).
        let key = params["idempotency_key"].as_str().unwrap();
        assert!(!key.is_empty());
        for banned in ["enabled", "bindings", "source"] {
            assert!(params.get(banned).is_none(), "{banned}");
        }
        // The flow was read before the put.
        assert_eq!(methods(&seen), ["flow.get", "flow.put"]);
        // Nothing reads or prints the token.
        assert!(!format!("{api:?} {outcome:?}").contains(CANARY));
    });
}

#[test]
fn a_new_flow_is_put_without_an_expected_revision_when_its_name_is_free() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.get" => Reply::Err(-32010, "no such flow"),
            "flow.put" => Reply::Result(
                json!({"flow_id": "brand-new", "revision": 1, "state": "imported_inactive"}),
            ),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let mut new = FlowDraft::new_flow();
        new.apply(Edit::Slug("brand-new".into()), &Default::default());
        new.apply(Edit::AddStep(StepKind::Print), &Default::default());
        api.flow_put(&new, None).await.unwrap();
        assert_eq!(methods(&seen), ["flow.get", "flow.put"]);
        assert!(
            requests(&seen, "flow.put")[0]["params"]
                .get("expected_revision")
                .is_none()
        );
    });
}

#[test]
fn held_reply_maps_to_held_outcome() {
    local(async {
        for (reply, want) in [
            (
                put_reply(4),
                PutOutcome::Held {
                    revision: 4,
                    running_revision: Some(3),
                    running_enabled: Some(true),
                },
            ),
            (
                json!({"flow_id": "ship", "revision": 1, "state": "imported_inactive", "enabled": false}),
                PutOutcome::Held {
                    revision: 1,
                    running_revision: None,
                    running_enabled: None,
                },
            ),
            (
                json!({"flow_id": "ship", "revision": 4, "state": "active_revision", "enabled": false, "reenable_failed": true}),
                PutOutcome::Stored {
                    revision: 4,
                    reenable_failed: true,
                },
            ),
            (
                json!({"flow_id": "ship", "revision": 4, "state": "active_revision"}),
                PutOutcome::Stored {
                    revision: 4,
                    reenable_failed: false,
                },
            ),
        ] {
            let (daemon, _) = recording(move |request, _| {
                let method = request["method"].as_str().unwrap();
                if let Some(reply) = as_opened(method) {
                    return reply;
                }
                if method == "flow.put" {
                    Reply::Result(reply.clone())
                } else {
                    Reply::Result(good_info())
                }
            });
            let api = api_for(&daemon.path);
            let d = draft();
            assert_eq!(api.flow_put(&d, d.expected_revision()).await.unwrap(), want);
        }
    });
}

#[test]
fn revision_conflict_is_found_by_rereading() {
    local(async {
        // The real daemon never refuses a stale put: it would hold it over the other session's slot
        // (CA-20). This daemon says so (it answers `imported_inactive`), and the flow is now at
        // revision 5. The adapter must find that out first, and send nothing.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.put" => Reply::Result(put_reply(4)),
            "flow.get" => Reply::Result(get_reply(5, HOSTILE, None)),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let d = draft();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        let PutOutcome::Conflict { newer } = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!(
            (newer.stored, newer.held, newer.revision),
            (Some(5), None, 5)
        );
        assert!(newer.enabled && newer.approved);
        assert!(!newer.title.as_str().contains('\u{202E}'));
        assert_eq!(methods(&seen), ["flow.get"], "one read and no put");
        // Another session holds its own revision 4 over the stored 3: also a conflict.
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.get" => Reply::Result(get_reply(3, "Ship", Some((4, doc(4, "Held name"))))),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let PutOutcome::Conflict { newer } = api.flow_put(&d, d.expected_revision()).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (newer.stored, newer.held, newer.revision),
            (Some(3), Some(4), 4)
        );
        assert_eq!(newer.draft.unwrap().name, "Held name");
        assert!(requests(&seen, "flow.put").is_empty());
    });
}

#[test]
fn a_new_flow_that_reuses_an_existing_short_name_sends_nothing() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.get" => Reply::Result(get_reply(3, "Somebody else's flow", None)),
            "flow.put" => Reply::Result(put_reply(1)),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let mut new = FlowDraft::new_flow();
        new.apply(Edit::Slug("ship".into()), &Default::default());
        new.apply(Edit::AddStep(StepKind::Print), &Default::default());
        let outcome = api.flow_put(&new, None).await.unwrap();
        let PutOutcome::Conflict { newer } = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!(newer.stored, Some(3));
        assert_eq!(
            methods(&seen),
            ["flow.get"],
            "the existing flow's held slot is not touched"
        );
    });
}

#[test]
fn invalid_put_reruns_validate_for_issues() {
    local(async {
        let (daemon, seen) = recording(|request, _| {
            let method = request["method"].as_str().unwrap();
            if let Some(reply) = as_opened(method) {
                return reply;
            }
            match method {
                "flow.put" => Reply::Err(-32050, "the flow is not valid"),
                "flow.validate" => Reply::Result(json!({
                    "valid": false,
                    "issues": [
                        {"path": "/steps/0/params/template", "code": "unknown_template_variable",
                         "message": HOSTILE, "severity": "error"},
                        {"path": "/steps/0/params/copies", "code": "a_code_from_the_future",
                         "message": "x", "severity": "error"},
                        {"path": "/requires/printers/0", "code": "unused_alias", "message": "y", "severity": "warning"}
                    ],
                    "required_connections": [], "required_hosts": []
                })),
                _ => Reply::Result(good_info()),
            }
        });
        let api = api_for(&daemon.path);
        let d = draft();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        let PutOutcome::Invalid(validation) = outcome else {
            panic!("{outcome:?}")
        };
        assert!(!validation.valid);
        assert_eq!(validation.errors(), 2);
        let first = &validation.issues[0];
        assert_eq!(first.field, FieldRef::Step(0, StepField::Template));
        assert_eq!(first.severity, IssueSeverity::Error);
        assert!(first.blocks_save, "the service could not read the flow");
        assert_eq!(first.detail.as_str(), "<img src=x onerror=alert(1)> ");
        assert_eq!(
            validation.issues[1].sentence,
            reyin_editor_core::screens::automation::issues::GENERIC.sentence
        );
        assert!(!validation.issues[2].blocks_save, "a warning never blocks");
        assert_eq!(methods(&seen), ["flow.get", "flow.put", "flow.validate"]);
    });
}

#[test]
fn unknown_outcome_rereads_before_a_second_put() {
    local(async {
        let d = draft();
        // A: the daemon applied the put and the answer was lost. The second press reads the flow,
        // finds its own revision held (the daemon keeps its own canonical form of the document, so
        // the judge is the revision and the name) and answers from it: no second put is sent.
        let applied = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&applied);
        let mut canonical = d.for_save();
        canonical["meta"] = json!({"x-note": "added by the daemon"});
        // The daemon keeps its own key order (a Value has none) and does not store `meta`.
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.put" => {
                        *flag.lock().unwrap() = true;
                        Reply::Close
                    }
                    "flow.get" => {
                        let held = (*flag.lock().unwrap()).then(|| (4, canonical.clone()));
                        Reply::Result(get_reply(3, "Ship", held))
                    }
                    _ => Reply::Result(good_info()),
                },
            );
        let api = api_for(&daemon.path);
        let lost = api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        assert_eq!(lost.kind, ApiErrorKind::UnknownOutcome);
        assert!(*applied.lock().unwrap());
        let second = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert_eq!(
            second,
            PutOutcome::Held {
                revision: 4,
                running_revision: Some(3),
                running_enabled: Some(true)
            }
        );
        assert_eq!(requests(&seen, "flow.put").len(), 1, "no second put");
        assert_eq!(
            requests(&seen, "flow.get").len(),
            2,
            "one read before each put"
        );

        // B: someone else saved another revision meanwhile: a conflict, no second put.
        let moved = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&moved);
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.put" => {
                        *flag.lock().unwrap() = true;
                        Reply::Close
                    }
                    "flow.get" if *flag.lock().unwrap() => {
                        Reply::Result(get_reply(6, "Other", None))
                    }
                    "flow.get" => Reply::Result(get_reply(3, "Ship", None)),
                    _ => Reply::Result(good_info()),
                },
            );
        let api = api_for(&daemon.path);
        api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert!(
            matches!(outcome, PutOutcome::Conflict { .. }),
            "{outcome:?}"
        );
        assert_eq!(requests(&seen, "flow.put").len(), 1);

        // C: nothing changed, the first put was not applied: the second goes out with the same key.
        let (daemon, seen) = recording(|request, n| match request["method"].as_str().unwrap() {
            "flow.put" if n <= 2 => Reply::Close,
            "flow.put" => Reply::Result(put_reply(4)),
            "flow.get" => Reply::Result(get_reply(3, "Ship", None)),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert!(
            matches!(outcome, PutOutcome::Held { revision: 4, .. }),
            "{outcome:?}"
        );
        let puts = requests(&seen, "flow.put");
        assert_eq!(puts.len(), 2);
        assert_eq!(
            puts[0]["params"]["idempotency_key"],
            puts[1]["params"]["idempotency_key"]
        );
    });
}

#[test]
fn a_lost_answer_for_a_flow_that_already_holds_a_revision_does_not_hide_a_second_edit() {
    local(async {
        // Stored 3, held 4 (named "Ship"). The first put is lost and was NOT applied. The person
        // edits again and saves: the held slot still has revision 4, but not this content, so the
        // second put must go out (with its own key, as it is another document).
        let (daemon, seen) = recording(|request, n| match request["method"].as_str().unwrap() {
            "flow.put" if n <= 2 => Reply::Close,
            "flow.put" => Reply::Result(put_reply(4)),
            "flow.get" => Reply::Result(get_reply(3, "Ship", Some((4, doc(4, "Ship"))))),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let mut d = FlowDraft::from_document(
            &doc(4, "Ship"),
            Basis {
                stored: Some(3),
                held: Some(4),
            },
        )
        .unwrap();
        d.apply(Edit::Description("first edit".into()), &Default::default());
        let lost = api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        assert_eq!(lost.kind, ApiErrorKind::UnknownOutcome);
        d.apply(Edit::Description("second edit".into()), &Default::default());
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert!(
            matches!(outcome, PutOutcome::Held { revision: 4, .. }),
            "{outcome:?}"
        );
        let puts = requests(&seen, "flow.put");
        assert_eq!(puts.len(), 2, "the second edit was sent");
        let sent: Value =
            serde_json::from_str(puts[1]["params"]["flow"]["inline"].as_str().unwrap()).unwrap();
        assert_eq!(sent["description"], json!("second edit"));
        assert_ne!(
            puts[0]["params"]["idempotency_key"], puts[1]["params"]["idempotency_key"],
            "another document is another action"
        );
    });
}

#[test]
fn a_lost_answer_that_was_applied_over_an_older_held_revision_is_recognised() {
    local(async {
        // Stored 3, held 4 ("Ship"). The put with a new description is applied (it replaces the
        // held slot) and its answer is lost. Pressing Save again reads the held slot, finds the
        // same content under the same revision number and answers from the read: one put.
        let applied = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&applied);
        let basis = Basis {
            stored: Some(3),
            held: Some(4),
        };
        let mut d = FlowDraft::from_document(&doc(4, "Ship"), basis).unwrap();
        d.apply(
            Edit::Description("applied edit".into()),
            &Default::default(),
        );
        let after = d.for_save();
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.put" => {
                        *flag.lock().unwrap() = true;
                        Reply::Close
                    }
                    "flow.get" => {
                        let held = if *flag.lock().unwrap() {
                            after.clone()
                        } else {
                            doc(4, "Ship")
                        };
                        Reply::Result(get_reply(3, "Ship", Some((4, held))))
                    }
                    _ => Reply::Result(good_info()),
                },
            );
        let api = api_for(&daemon.path);
        api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        assert!(
            matches!(outcome, PutOutcome::Held { revision: 4, .. }),
            "{outcome:?}"
        );
        assert_eq!(
            requests(&seen, "flow.put").len(),
            1,
            "applied, so not sent again"
        );
    });
}

#[test]
fn a_second_edit_after_an_applied_lost_answer_is_a_safe_false_conflict() {
    local(async {
        // Stored 3, no held revision. The first put (description "first") is applied and its answer
        // is lost. The person edits again and presses Save. The read shows their own first save as
        // held revision 4: the basis (3, none) differs and the content differs, so the answer is a
        // conflict that shows their own save as the newer version. Nothing is sent and nothing is
        // lost: loading the newer version gives the first save back. This is the current behaviour,
        // recorded here; it is a false conflict, never a false "saved".
        let applied = Arc::new(StdMutex::new(false));
        let flag = Arc::clone(&applied);
        let mut d = draft();
        d.apply(Edit::Description("first".into()), &Default::default());
        let first = d.for_save();
        let (daemon, seen) =
            recording(
                move |request, _| match request["method"].as_str().unwrap() {
                    "flow.put" => {
                        *flag.lock().unwrap() = true;
                        Reply::Close
                    }
                    "flow.get" => {
                        let held = (*flag.lock().unwrap()).then(|| (4, first.clone()));
                        Reply::Result(get_reply(3, "Ship", held))
                    }
                    _ => Reply::Result(good_info()),
                },
            );
        let api = api_for(&daemon.path);
        api.flow_put(&d, d.expected_revision()).await.unwrap_err();
        d.apply(Edit::Description("second".into()), &Default::default());
        let outcome = api.flow_put(&d, d.expected_revision()).await.unwrap();
        let PutOutcome::Conflict { newer } = outcome else {
            panic!("{outcome:?}")
        };
        assert_eq!((newer.stored, newer.held), (Some(3), Some(4)));
        assert_eq!(
            newer.draft.as_ref().unwrap().description.as_deref(),
            Some("first")
        );
        assert_eq!(requests(&seen, "flow.put").len(), 1, "no second put");
        // The screen says so in its own words and offers to load the newer version.
        let mut model = BuilderModel::from_view(view_of_draft(&draft()), Default::default());
        model.edit(Edit::Description("second".into()));
        let (sent, _) = model.begin_save().expect("save is on");
        model.finish_save(&sent, Ok(PutOutcome::Conflict { newer }));
        let html = {
            let mut dom = VirtualDom::new_with_props(fetched_view, Fetched { model });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };
        assert!(
            html.contains("Someone saved revision 4 while you were editing."),
            "{html}"
        );
        assert!(html.contains("Load revision 4"), "{html}");
    });
}

/// A `FlowDocView` of a draft, as `flow.get` would give it (for model tests).
fn view_of_draft(
    d: &FlowDraft,
) -> reyin_editor_core::screens::automation::builder_api::FlowDocView {
    reyin_editor_core::screens::automation::builder_api::FlowDocView {
        id: FlowId::new("ship".into()),
        title: reyin_editor_core::screens::display_text(&d.name, 120),
        draft: Ok(d.clone()),
        revision: d.revision,
        stored: d.basis.stored,
        held: d.basis.held,
        enabled: true,
        approved: true,
    }
}

#[test]
fn choices_come_from_connections_and_local_lists() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "connection.list" => Reply::Result(json!({
                "connections": [
                    {"connection": "harbor-shop", "preset": "shopify", "secret_present": true, "flows": 1},
                    {"connection": HOSTILE, "preset": "x", "secret_present": false, "flows": 0},
                    {"connection": "Upper Case", "preset": "x"}
                ],
                "next_cursor": null
            })),
            "flow.list" => Reply::Result(json!({
                "flows": [{"flow_id": "one"}, {"flow_id": "two"}], "next_cursor": null
            })),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        let choices = api.choices().await.unwrap();
        // Only a name that can be an alias is offered; the list says nothing more.
        assert_eq!(choices.connections.len(), 1);
        assert_eq!(choices.connections[0].alias, "harbor-shop");
        assert_eq!(choices.connections[0].kind, "shopify");
        assert_eq!(choices.templates[0].alias, "shipping-label");
        assert_eq!(choices.templates[0].variables, ["name"]);
        assert!(!choices.templates[0].label.as_str().contains('\u{202E}'));
        assert_eq!(choices.printers[0].alias, "label-printer");
        assert_eq!(choices.flows.len(), 2);
        assert!(
            !format!("{choices:?}").contains("\"one\""),
            "ids are opaque"
        );
        let lists = requests(&seen, "connection.list");
        assert_eq!(lists[0]["params"]["limit"], json!(100));
        // The pickers need the connection list: without it the call fails with the fixed sentence.
        let (down, _) = recording(|_, _| Reply::Err(-32070, "no connection is configured <b>"));
        let error = api_for(&down.path).choices().await.unwrap_err();
        assert!(!format!("{error:?}").contains("<b>"));
    });
}

#[test]
fn get_and_validate_read_the_flow_and_clean_the_reply() {
    local(async {
        let (daemon, seen) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.get" => Reply::Result(json!({
                "flow": doc(2, HOSTILE), "revision": 2, "enabled": false,
                "state": "imported_inactive", "approved": false, "approval_hash": null,
                "summary": {}, "summary_hash": "x"
            })),
            "flow.validate" => Reply::Result(json!({
                "valid": true, "bound": false, "runnable": false,
                "issues": [{"path": "/steps/0/params/printer", "code": "printer_not_in_host_config",
                            "message": HOSTILE, "severity": "error"}],
                "required_connections": [{"alias": HOSTILE, "kind": "http"}], "required_hosts": []
            })),
            _ => Reply::Result(good_info()),
        });
        let api = api_for(&daemon.path);
        // A flow that exists only as a held import: no stored revision, not approved.
        let view = api.flow_get(&FlowId::new("ship".into())).await.unwrap();
        assert_eq!(
            (view.stored, view.held, view.approved),
            (None, Some(2), false)
        );
        assert!(!view.title.as_str().contains('\u{202E}'));
        let d = view.draft.unwrap();
        assert_eq!(
            d.basis,
            Basis {
                stored: None,
                held: Some(2)
            }
        );
        let get = requests(&seen, "flow.get");
        assert_eq!(get[0]["params"]["flow_id"], json!("ship"));
        // The check: inline document, and a name the computer lacks does not block a save.
        let v = api.flow_validate(&d).await.unwrap();
        assert!(v.valid && v.runnable == Some(false));
        assert_eq!(v.issues[0].field, FieldRef::Step(0, StepField::Printer));
        assert!(v.issues[0].is_unbound() && !v.issues[0].blocks_save);
        assert!(!v.connections[0].as_str().contains('\u{202E}'));
        let validate = requests(&seen, "flow.validate");
        assert!(validate[0]["params"]["flow"]["inline"].is_string());
        assert!(
            validate[0]["params"].get("idempotency_key").is_none(),
            "a read has no key"
        );
        // Not found is the fixed sentence.
        let (gone, _) = recording(|_, _| Reply::Err(-32010, "no such flow <script>"));
        let error = api_for(&gone.path)
            .flow_get(&FlowId::new("x".into()))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::NotFound);
        assert!(!format!("{error:?}").contains("script"));
    });
}

#[test]
fn over_32_kib_sends_nothing() {
    local(async {
        let (daemon, seen) = recording(|_, _| Reply::Result(good_info()));
        let api = api_for(&daemon.path);
        let mut d = draft();
        d.apply(Edit::Name("x".repeat(40_000)), &Default::default());
        for result in [
            api.flow_put(&d, Some(3)).await.map(|_| ()),
            api.flow_validate(&d).await.map(|_| ()),
        ] {
            let error: ApiError = result.unwrap_err();
            assert_eq!(
                (error.kind, error.code),
                (ApiErrorKind::Limit, Some("too_large"))
            );
        }
        assert!(methods(&seen).is_empty(), "no connection was made");
    });
}

#[test]
fn canary_never_printed() {
    local(async {
        let (daemon, _) = recording(|request, _| match request["method"].as_str().unwrap() {
            "flow.put" => Reply::Err(-32011, "token mismatch"),
            "flow.get" => Reply::Result(get_reply(3, "Ship", None)),
            _ => Reply::Err(-32012, "busy"),
        });
        let api = api_for(&daemon.path);
        let d = draft();
        let outcome = api.flow_put(&d, d.expected_revision()).await;
        let shown = format!("{api:?} {outcome:?} {:?}", api.choices().await);
        assert!(!shown.contains(CANARY));
        assert!(!shown.to_ascii_lowercase().contains("control.token"));
        // And a denied token is a fixed sentence.
        std::fs::write(daemon.path.join("control.token"), "wrong-token-value\n").unwrap();
        let denied = api_for(&daemon.path)
            .flow_get(&FlowId::new("x".into()))
            .await
            .unwrap_err();
        assert_eq!(denied.kind, ApiErrorKind::Permission);
        assert!(!format!("{denied:?}").contains("wrong-token"));
        let _ = (StepEdit::Name(String::new()), IssueSeverity::Error);
    });
}

// ---- the real adapter into the real screen -------------------------------------------------------------

use crate::corpus_harness::assert_raw_corpus_inert;
use crate::screens::automation::builder::{BuilderEvent, BuilderView};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::builder_model::BuilderModel;

#[derive(Props, Clone, PartialEq)]
struct Fetched {
    model: BuilderModel,
}

fn fetched_view(p: Fetched) -> Element {
    rsx! {
        BuilderView { model: p.model, on_event: |_: BuilderEvent| {} }
    }
}

#[test]
fn hostile_flow_document_through_the_real_adapter_is_inert() {
    // Every text field of the three replies carries the raw corpus string (control characters and
    // all); the real adapter parses it, the model is built from what the adapter gave, and the real
    // screen draws that model.
    assert_raw_corpus_inert(
        "the builder through the real adapter: every text field of the replies",
        |raw| {
            let raw = raw.to_owned();
            local(async move {
                let t = raw.clone();
                let flow = json!({
                    "format": "reyin-flow", "format_version": 1, "id": "ship", "name": t,
                    "description": t, "revision": 3,
                    "requires": {"connections": [{"alias": t, "kind": "http"}],
                                 "printers": [{"alias": t}], "templates": [{"alias": t}]},
                    "trigger": {"kind": "webhook", "connection": t, "topic": t,
                                "business_key": format!("trigger.payload.{t}")},
                    "steps": [
                        {"id": "s1", "kind": "print_label",
                         "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{t}"), "value": t}]},
                         "params": {"template": t, "printer": t, "data": {t.clone(): t}}},
                        {"id": "s2", "kind": "http_request",
                         "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{t}"), "value": t}]},
                         "params": {"connection": t, "method": "POST", "path": t,
                                    "query": {t.clone(): t}, "headers": {t.clone(): t}, "body": t}},
                        {"id": t, "kind": "notify",
                         "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{t}"), "value": t}]},
                         "params": {"connection": "local", "message": t}}
                    ]
                });
                let hostile = raw.clone();
                let (daemon, _) =
                    recording(
                        move |request, _| match request["method"].as_str().unwrap() {
                            "flow.get" => Reply::Result(json!({
                                "flow": flow, "revision": 3, "enabled": true,
                                "state": "active_revision", "approved": true, "held": null
                            })),
                            "flow.validate" => Reply::Result(json!({
                                "valid": true, "runnable": false,
                                "issues": [{"path": "/steps/0/params/template", "code": hostile,
                                            "message": hostile, "severity": "error"}],
                                "required_connections": [{"alias": hostile, "kind": "http"}],
                                "required_hosts": []
                            })),
                            "connection.list" => Reply::Result(json!({
                                "connections": [{"connection": "shop", "preset": hostile}],
                                "next_cursor": null
                            })),
                            _ => Reply::Result(good_info()),
                        },
                    );
                let api = api_for(&daemon.path);
                let view = api
                    .flow_get(&FlowId::new("ship".into()))
                    .await
                    .expect("the flow");
                let choices = api.choices().await.expect("the lists");
                let mut model = BuilderModel::from_view(view, choices);
                let (at, draft) = model.begin_validation().expect("a check is due");
                let validation = api.flow_validate(&draft).await;
                model.finish_validation(at, validation);
                VirtualDom::new_with_props(fetched_view, Fetched { model })
            })
        },
    );
}
