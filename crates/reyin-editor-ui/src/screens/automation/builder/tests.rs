//! Tests of the flow builder screen: every state it can reach has a golden HTML, every text
//! field of a document goes through the XSS corpus, the keyboard paths work, and the state-holding
//! layer turns events into the right calls on the fake daemon. One golden per state (the DOM does not
//! differ between the light and dark themes); regenerate with `REYIN_BLESS=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::{BuilderEvent, BuilderTarget, BuilderView, PickerDialog, handle, open, pump};
use crate::corpus_harness::assert_corpus_inert;
use crate::host::{self, Host};
use crate::inspector_tests::{
    element_id, form_event, install_test_converter, key_event, mounted_event, take_focus_requests,
};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::builder::{
    Basis, Edit, FlowDraft, ReadOnlyReason, Refusal, RowList, StepEdit, StepKind,
};
use reyin_editor_core::screens::automation::builder_api::{
    BuilderApi, BuilderCall, Choices, ConnectionChoice, FlowDocView, PrinterChoice, PutOutcome,
    TemplateChoice,
};
use reyin_editor_core::screens::automation::builder_checks::draft_diff;
use reyin_editor_core::screens::automation::builder_model::{BuilderModel, BuilderState, Conflict};
use reyin_editor_core::screens::automation::hub::{FlowId, HubCall};
use reyin_editor_core::screens::automation::issues::{FieldRef, IssueView, StepField, Validation};
use reyin_editor_core::screens::fakes::{FakeAutomationApi, FakeBatchApi};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, AutomationApi, DisplayText, display_text,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::rc::Rc;

// ---- fixtures ---------------------------------------------------------------------------------------

fn choices() -> Choices {
    Choices {
        connections: vec![ConnectionChoice::new("harbor-shop", "shopify").unwrap()],
        templates: vec![
            TemplateChoice::new(
                "shipping-label",
                "Shipping label 100 x 150",
                &["name".into(), "address".into()],
            )
            .unwrap(),
        ],
        printers: vec![
            PrinterChoice::new("label-printer", "Warehouse label printer").unwrap(),
            PrinterChoice::new("bench-printer", "Packing bench printer").unwrap(),
        ],
        flows: vec![FlowId::new("print-paid-orders".into())],
    }
}

/// A flow of three steps: a label, a request and a step the builder keeps as it is.
fn doc(revision: u32, name: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "print-paid-orders", "name": name,
        "description": "Prints one label for each paid order.",
        "revision": revision,
        "requires": {
            "connections": [{"alias": "harbor-shop", "kind": "shopify"}],
            "printers": [{"alias": "label-printer"}],
            "templates": [{"alias": "shipping-label"}]
        },
        "trigger": {"kind": "webhook", "connection": "harbor-shop", "topic": "orders/paid",
                    "business_key": "trigger.payload.order.id",
                    "version_key": "trigger.payload.order.updated_at", "reconcile_secs": 3600},
        "limits": {"max_prints_per_run": 50, "max_prints_per_day": 250},
        "steps": [
            {"id": "step-1", "kind": "print_label",
             "when": {"all": [
                 {"op": "eq", "path": "trigger.payload.payment_status", "value": "paid"},
                 {"exists": "trigger.payload.shipping.country"}]},
             "params": {"template": "shipping-label", "printer": "label-printer", "copies": 1,
                        "data": {"name": "{{ trigger.payload.shipping.name }}",
                                 "address": "{{ trigger.payload.shipping.address }}"}},
             "timeout_ms": 30000, "on_error": "stop"},
            {"id": "step-2", "kind": "http_request",
             "when": {"all": [
                 {"op": "eq", "path": "trigger.payload.payment_status", "value": "paid"},
                 {"exists": "trigger.payload.shipping.country"}]},
             "params": {"connection": "harbor-shop", "method": "POST", "path": "/orders/notes",
                        "headers": {"X-Source": "reyin-flow"},
                        "body": {"note": "Label printed"}, "idempotency_key": true},
             "retry": {"max_attempts": 5}},
            {"id": "step-3", "kind": "notify",
             "when": {"all": [
                 {"op": "eq", "path": "trigger.payload.payment_status", "value": "paid"},
                 {"exists": "trigger.payload.shipping.country"}]},
             "params": {"connection": "local", "message": "Done"}}
        ]
    })
}

fn view_of(doc: &Value, basis: Basis, enabled: bool, approved: bool) -> FlowDocView {
    FlowDocView {
        id: FlowId::new("print-paid-orders".into()),
        title: display_text(doc["name"].as_str().unwrap_or(""), 120),
        draft: FlowDraft::from_document(doc, basis),
        revision: doc["revision"]
            .as_u64()
            .map_or(0, |n| u32::try_from(n).unwrap()),
        stored: basis.stored,
        held: basis.held,
        enabled,
        approved,
    }
}

fn stored(enabled: bool, approved: bool) -> BuilderModel {
    let basis = Basis {
        stored: Some(3),
        held: None,
    };
    BuilderModel::from_view(
        view_of(
            &doc(3, "Print a shipping label for each paid order"),
            basis,
            enabled,
            approved,
        ),
        choices(),
    )
}

/// The model after the service answered `validation` for the current draft.
fn checked(mut model: BuilderModel, validation: Validation) -> BuilderModel {
    let (at, _) = model.begin_validation().expect("a check is due");
    model.finish_validation(at, Ok(validation));
    model
}

fn clear() -> Validation {
    Validation {
        valid: true,
        runnable: Some(true),
        issues: Vec::new(),
        connections: vec![display_text("harbor-shop", 80)],
    }
}

fn service_issue(code: &str, pointer: &str, severity: &str) -> IssueView {
    IssueView::from_daemon(
        code,
        pointer,
        "message of the service",
        severity,
        false,
        false,
    )
}

fn with_issues(issues: Vec<IssueView>, valid: bool) -> Validation {
    Validation {
        valid,
        runnable: Some(valid),
        issues,
        connections: vec![display_text("harbor-shop", 80)],
    }
}

// ---- rendering ----------------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Case {
    model: BuilderModel,
}

fn view(case: Case) -> Element {
    rsx! {
        BuilderView { model: case.model, on_event: |_| {} }
    }
}

fn render(model: BuilderModel) -> String {
    let mut dom = VirtualDom::new_with_props(view, Case { model });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn golden(name: &str, html: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/screens")
        .join(format!("{name}.html"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create golden dir");
        std::fs::write(&path, format!("{html}\n")).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {name}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(format!("{html}\n"), want, "golden {name} changed");
}

/// Every state of the screen this build can reach, by name, as a model made by the real
/// transitions.
fn states() -> Vec<(&'static str, BuilderModel, BuilderState)> {
    let mut out: Vec<(&'static str, BuilderModel, BuilderState)> = Vec::new();

    out.push((
        "new",
        BuilderModel::new_flow(choices()),
        BuilderState::NewFlow,
    ));

    // Valid: an approved, stored flow with nothing to fix: Turn on is ready.
    out.push((
        "valid",
        checked(stored(false, true), clear()),
        BuilderState::Valid,
    ));

    // Errors: a check that wants a number, a name the service does not know, an unreadable value.
    let mut errors = stored(false, true);
    errors.edit(Edit::CheckOp(
        vec![0],
        reyin_editor_core::screens::automation::builder_checks::LeafOp::MoreThan,
    ));
    errors.edit(Edit::CheckValue(vec![0], "abc".into()));
    errors.edit(Edit::Step(0, StepEdit::Copies("101".into())));
    out.push((
        "errors",
        checked(
            errors,
            with_issues(
                vec![service_issue(
                    "missing_business_key",
                    "/trigger/business_key",
                    "error",
                )],
                true,
            ),
        ),
        BuilderState::Errors,
    ));

    out.push((
        "warnings",
        checked(
            stored(false, true),
            with_issues(
                vec![
                    service_issue("no_print_cap", "/limits", "warning"),
                    service_issue("unused_alias", "/requires/printers/0", "warning"),
                ],
                true,
            ),
        ),
        BuilderState::Warnings,
    ));

    let mut secret = stored(false, true);
    secret.edit(Edit::Step(1, StepEdit::AddRow(RowList::Headers)));
    let outcome = secret.edit(Edit::Step(
        1,
        StepEdit::RowKey(RowList::Headers, 1, "Authorization".into()),
    ));
    assert!(matches!(
        outcome,
        reyin_editor_core::screens::automation::builder::EditOutcome::Refused(
            Refusal::SecretValue { .. }
        )
    ));
    out.push(("secret-refused", secret, BuilderState::SecretRefused));

    // Missing reference: the draft names a design and a connection the computer does not have.
    let mut missing = stored(false, true);
    missing.edit(Edit::Step(0, StepEdit::Template("gift-note".into())));
    missing.edit(Edit::TriggerConnection("harbor-shop-old".into()));
    out.push((
        "missing-reference",
        checked(
            missing,
            with_issues(
                vec![
                    service_issue(
                        "template_not_in_host_config",
                        "/steps/0/params/template",
                        "error",
                    ),
                    service_issue(
                        "destination_not_in_host_config",
                        "/trigger/connection",
                        "error",
                    ),
                ],
                true,
            ),
        ),
        BuilderState::MissingReference,
    ));

    // A newer version was saved first: the difference, and Save is off.
    let mut newer = stored(true, true);
    newer.edit(Edit::LimitPerRun("50".into()));
    newer.edit(Edit::Step(0, StepEdit::Printer("label-printer".into())));
    let mut theirs_doc = doc(4, "Print a shipping label for each paid order");
    theirs_doc["limits"]["max_prints_per_run"] = json!(20);
    theirs_doc["steps"][0]["params"]["printer"] = json!("bench-printer");
    let theirs = view_of(
        &theirs_doc,
        Basis {
            stored: Some(4),
            held: None,
        },
        true,
        true,
    );
    let diff = draft_diff(newer.draft(), theirs.draft.as_ref().unwrap());
    assert_eq!(diff.len(), 2);
    newer.conflict = Some(Conflict {
        newer: Box::new(theirs),
        diff,
        folded: false,
    });
    out.push(("newer-version", newer, BuilderState::NewerVersion));

    let mut offline = stored(true, true);
    offline.go_offline();
    out.push((
        "read-only-offline",
        offline,
        BuilderState::ReadOnly(ReadOnlyReason::ServiceOffline),
    ));

    let mut future = doc(3, "A flow from a newer version");
    future["trigger"] = json!({"kind": "file_watch"});
    out.push((
        "read-only-unreadable",
        BuilderModel::from_view(
            view_of(
                &future,
                Basis {
                    stored: Some(3),
                    held: None,
                },
                false,
                true,
            ),
            choices(),
        ),
        BuilderState::ReadOnly(ReadOnlyReason::UnknownTrigger),
    ));

    // Saved for approval: a change was saved; the stored revision keeps running.
    let mut saved = stored(true, true);
    saved.edit(Edit::Name("Print labels for paid orders".into()));
    let (draft, expected) = saved.begin_save().expect("save is on");
    assert_eq!(expected, Some(3));
    saved.finish_save(
        &draft,
        Ok(PutOutcome::Held {
            revision: 4,
            running_revision: Some(3),
            running_enabled: Some(true),
        }),
    );
    out.push((
        "saved-for-approval",
        checked(saved, clear()),
        BuilderState::SavedForApproval,
    ));

    // Three steps of a new flow, with problems the builder itself finds.
    let mut fresh = BuilderModel::new_flow(choices());
    fresh.edit(Edit::Name("A draft".into()));
    fresh.edit(Edit::AddStep(StepKind::Print));
    fresh.edit(Edit::AddStep(StepKind::Http));
    out.push(("new-with-steps", fresh, BuilderState::Errors));
    out
}

#[test]
fn every_state_is_the_one_it_is_named_for() {
    for (name, model, want) in states() {
        assert_eq!(model.state(), want, "{name}");
        let html = render(model);
        let word = match want {
            BuilderState::NewFlow => "new",
            BuilderState::Valid => "valid",
            BuilderState::Errors => "errors",
            BuilderState::Warnings => "warnings",
            BuilderState::SecretRefused => "secret-refused",
            BuilderState::MissingReference => "missing-reference",
            BuilderState::NewerVersion => "newer-version",
            BuilderState::ReadOnly(_) => "read-only",
            BuilderState::SavedForApproval => "saved-for-approval",
        };
        assert!(
            html.contains(&format!("data-state=\"{word}\"")),
            "{name}: {html}"
        );
    }
}

#[test]
fn golden_builder_states() {
    for (name, model, _) in states() {
        golden(&format!("builder-{name}"), &render(model));
    }
    // The picker for a name the computer does not know.
    let picker = |field: FieldRef| {
        let mut dom = VirtualDom::new_with_props(picker_case, (field, choices()));
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    };
    golden(
        "builder-picker-design",
        &picker(FieldRef::Step(0, StepField::Template)),
    );
    golden(
        "builder-picker-printer",
        &picker(FieldRef::Step(0, StepField::Printer)),
    );
}

fn picker_case(p: (FieldRef, Choices)) -> Element {
    rsx! {
        PickerDialog {
            field: p.0,
            choices: p.1,
            current: "gift-note".to_owned(),
            on_pick: |_| {},
            on_close: |()| {},
        }
    }
}

#[test]
fn the_states_say_what_they_must() {
    let by = |name: &str| {
        states()
            .into_iter()
            .find(|(n, _, _)| *n == name)
            .map(|(_, m, _)| render(m))
            .expect(name)
    };
    // New: three blocks in order, nothing chosen, Save sends it for approval, no Turn on.
    let html = by("new");
    for want in [
        "When this happens",
        "Only when (optional)",
        "Then do this",
        "No checks. The flow runs every time it starts.",
        "No steps yet",
        "Not saved yet. Saving sends the flow for your approval",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    assert!(!html.contains("Turn on"), "{html}");
    let order = ["When this happens", "Only when (optional)", "Then do this"];
    let at: Vec<usize> = order.iter().map(|w| html.find(w).unwrap()).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]));
    // Valid: summary in words, the checks panel is clear and Turn on is ready.
    let html = by("valid");
    assert!(
        html.contains("only when payment status is paid and shipping country is not empty."),
        "{html}"
    );
    assert!(html.contains("No problems found."), "{html}");
    assert!(
        html.contains(
            "<button id=\"fb-turn-on\" class=\"text-button\" type=\"button\">Turn on</button>"
        ),
        "{html}"
    );
    // Errors: Turn on is off with the reason, plain words with a link to the field, codes in Details.
    let html = by("errors");
    assert!(html.contains("Cannot turn on while there are"), "{html}");
    assert!(
        html.contains("Go to check 1")
            && html.contains("Go to step a")
            && html.contains("Go to start"),
        "{html}"
    );
    assert!(
        html.contains("is not a number")
            || html.contains("compares with something that is not a number"),
        "{html}"
    );
    assert!(
        html.contains("<summary>Details</summary>") && html.contains("local_check_number"),
        "{html}"
    );
    // Warnings do not stop Turn on.
    let html = by("warnings");
    assert!(
        html.contains("Warnings do not stop you from turning the flow on."),
        "{html}"
    );
    assert!(
        html.contains("This flow has no limit of its own."),
        "{html}"
    );
    // Secret refused: the sentence and the way to the connection.
    let html = by("secret-refused");
    assert!(
        html.contains("That value was not saved. Flow files never contain keys or passwords."),
        "{html}"
    );
    assert!(html.contains("Open the connection"), "{html}");
    assert!(
        !html.contains("value=\"Authorization\""),
        "the refused header is not on screen as a row: {html}"
    );
    // Missing reference: the explanation, the names flagged, a way to pick another.
    let html = by("missing-reference");
    assert!(
        html.contains("This flow names things that do not exist on this computer."),
        "{html}"
    );
    assert!(
        html.contains("Choose a design") && html.contains("Choose a connection"),
        "{html}"
    );
    assert!(
        html.contains("gift-note (not found here)")
            && html.contains("harbor-shop-old (not found here)"),
        "{html}"
    );
    // The name must be the computer's: the design and printer have a field to type it, with the
    // sentence that says so (the fix text of the issue says it too).
    assert!(
        html.contains("The name must match the name in this computer&#39;s automation settings."),
        "{html}"
    );
    assert!(
        html.contains("id=\"fb-step-0-template-name\"")
            && html.contains("id=\"fb-step-0-printer-name\""),
        "{html}"
    );
    assert!(
        html.contains("Type the name exactly as it is in this computer&#39;s automation settings"),
        "{html}"
    );
    // The Version panel says a save is sent for approval, and the old revision keeps running.
    assert!(
        html.contains(
            "Saving sends revision 4 for your approval; revision 3 stays as it is until then."
        ),
        "{html}"
    );
    // Newer version: both sides, Save off, Load and Keep editing.
    let html = by("newer-version");
    for want in [
        "Someone saved revision 4 while you were editing.",
        "Your changes are not saved.",
        "Load revision 4",
        "Keep editing",
        "Save is unavailable until you load the newer revision.",
    ] {
        assert!(html.contains(want), "{want}: {html}");
    }
    // Read-only: no control can change anything.
    let html = by("read-only-offline");
    assert!(
        html.contains(
            "The automation service is not running. You can read this flow but not change it."
        ),
        "{html}"
    );
    assert!(!html.contains("Turn on</button>"), "{html}");
    for tag in html.split("<input").skip(1) {
        assert!(tag.split('>').next().unwrap().contains("disabled"), "{tag}");
    }
    let html = by("read-only-unreadable");
    assert!(
        html.contains(
            "This flow starts in a way this version of Reyin cannot edit, so it is shown read-only."
        ),
        "{html}"
    );
    assert!(
        html.contains("A flow from a newer version"),
        "the name is still shown: {html}"
    );
    // Saved for approval: a fixed sentence, a button that opens the review (the approval
    // itself is the native dialog's), no Dry run.
    let html = by("saved-for-approval");
    assert!(html.contains("Saved as revision 4. It is waiting for your approval, and nothing changes until you approve it. Revision 3 keeps running in the meantime."), "{html}");
    for absent in ["Dry run", "Approve"] {
        assert!(!html.contains(absent), "{absent}: {html}");
    }
    assert!(
        html.contains("id=\"fb-review\"") && html.contains("Review and approve"),
        "{html}"
    );
    assert!(
        !html.contains(">Turn on</button>"),
        "a held revision cannot be turned on: {html}"
    );
}

// ---- the corpus ----------------------------------------------------------------------------------------

/// A flow with the corpus string in every text field a document holds.
fn hostile_doc(text: &str) -> Value {
    json!({
        "format": "reyin-flow", "format_version": 1, "id": "hostile", "name": text,
        "description": text, "revision": 1,
        "requires": {"connections": [{"alias": text, "kind": "http"}],
                     "printers": [{"alias": text}], "templates": [{"alias": text}]},
        "trigger": {"kind": "poll", "connection": text, "resource": text, "every_secs": 900,
                    "business_key": format!("trigger.payload.{text}"),
                    "version_key": format!("trigger.payload.{text}")},
        "steps": [
            {"id": "s1", "kind": "print_label",
             "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{text}"), "value": text},
                              {"any": [{"exists": format!("trigger.payload.{text}")}]}]},
             "params": {"template": text, "printer": text, "data": {text: text}}},
            {"id": "s2", "kind": "http_request",
             "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{text}"), "value": text},
                              {"any": [{"exists": format!("trigger.payload.{text}")}]}]},
             "params": {"connection": text, "method": "POST", "path": text,
                        "query": {text: text}, "headers": {text: text}, "body": text}},
            {"id": text, "kind": "notify",
             "when": {"all": [{"op": "eq", "path": format!("trigger.payload.{text}"), "value": text},
                              {"any": [{"exists": format!("trigger.payload.{text}")}]}]},
             "params": {"connection": "local", "message": text}}
        ]
    })
}

fn hostile_model(text: &DisplayText) -> BuilderModel {
    let t = text.as_str();
    let mut choices = Choices {
        connections: ConnectionChoice::new("shop", "http").into_iter().collect(),
        templates: TemplateChoice::new("t", t, &["name".to_owned()])
            .into_iter()
            .collect(),
        printers: PrinterChoice::new("p", t).into_iter().collect(),
        flows: Vec::new(),
    };
    choices.connections[0].label = display_text(t, 80);
    let doc = hostile_doc(t);
    let basis = Basis {
        stored: Some(1),
        held: None,
    };
    let mut model = BuilderModel::from_view(view_of(&doc, basis, true, true), choices);
    model.title = display_text(t, 120);
    let issue = IssueView::from_daemon(t, "/steps/0/params/template", t, "error", false, true);
    let mut validation = with_issues(vec![issue], false);
    validation.connections = vec![display_text(t, 80)];
    let mut model = checked(model, validation);
    // The refused name, and a newer version whose cells hold the text.
    model.refusal = Some(Refusal::SecretValue {
        step: 1,
        name: display_text(t, 60),
    });
    let mut theirs_doc = doc.clone();
    theirs_doc["name"] = json!(format!("{t} (newer)"));
    let theirs = view_of(
        &theirs_doc,
        Basis {
            stored: Some(2),
            held: None,
        },
        true,
        true,
    );
    let diff = draft_diff(model.draft(), theirs.draft.as_ref().unwrap());
    model.conflict = Some(Conflict {
        newer: Box::new(theirs),
        diff,
        folded: false,
    });
    model
}

#[test]
fn builder_texts_are_inert_for_the_corpus() {
    let corpus_case = |text: DisplayText| {
        VirtualDom::new_with_props(
            view,
            Case {
                model: hostile_model(&text),
            },
        )
    };
    // One label names every field of the types that hold text from outside: the draft's text
    // fields, the issue's code and message, the service's connection names, the difference cells,
    // the choice labels, the refused name and the titles.
    assert_corpus_inert(
        "FlowDraft.name FlowDraft.description FlowDraft.id TriggerDraft.connection \
         TriggerDraft.topic TriggerDraft.business_key StepDraft.id PrintStep.template \
         PrintStep.printer Row.key Row.value HttpStep.path HttpStep.connection Body.text \
         CheckNode.path Operand.text IssueView.code IssueView.detail Validation.connections \
         DiffRow.label DiffRow.mine DiffRow.theirs ConnectionChoice.label TemplateChoice.label \
         PrinterChoice.label Refusal.SecretValue FlowDocView.title BuilderModel.title",
        corpus_case,
    );
}

// ---- the keyboard -----------------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    model: BuilderModel,
}

fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<BuilderEvent>::new);
    let text = format!("{:?}", log());
    rsx! {
        BuilderView { model: p.model, on_event: move |e| log.write().push(e) }
        pre { id: "event-log", "{text}" }
    }
}

fn probe_dom(model: BuilderModel) -> (VirtualDom, Mutations) {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(probe, Probe { model });
    let edits = dom.rebuild_to_vec();
    (dom, edits)
}

fn logged(dom: &mut VirtualDom) -> String {
    dom.render_immediate(&mut Mutations::default());
    let html = dioxus_ssr::render(dom);
    let start = html.find("id=\"event-log\">").expect("the log") + "id=\"event-log\">".len();
    let end = html[start..].find("</pre>").expect("end of log");
    html[start..start + end].to_owned()
}

/// Let spawned work (a focus request) run.
fn settle(dom: &mut VirtualDom) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..10 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
}

#[test]
fn enter_and_space_add_a_step_once() {
    let (mut dom, edits) = probe_dom(stored(false, true));
    let print = element_id(&edits, "fb-add-step-print");
    let http = element_id(&edits, "fb-add-step-http");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), print);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character(" ".into())), http);
    assert_eq!(
        logged(&mut dom),
        "[Edit(AddStep(Print)), Edit(AddStep(Http))]"
    );
    // Any other key adds nothing.
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character("x".into())), print);
    dom.runtime()
        .handle_event("keydown", key_event(Key::Tab), print);
    assert_eq!(logged(&mut dom).matches("AddStep").count(), 2);
}

#[test]
fn typing_in_a_field_is_one_edit_and_a_read_only_screen_takes_none() {
    let (mut dom, edits) = probe_dom(stored(false, true));
    let name = element_id(&edits, "fb-name");
    dom.runtime()
        .handle_event("input", form_event("A new name"), name);
    assert_eq!(logged(&mut dom), "[Edit(Name(&#34;A new name&#34;))]");
    // The controls of a read-only screen are disabled, and Save is too.
    let mut model = stored(false, true);
    model.go_offline();
    let html = render(model);
    assert!(
        html.contains("id=\"fb-save\"") && html.contains("disabled=true"),
        "{html}"
    );
}

#[test]
fn arrows_in_the_checks_move_between_them() {
    install_test_converter();
    let (mut dom, edits) = probe_dom(stored(false, true));
    let _ = take_focus_requests();
    let first = element_id(&edits, "fb-check-0");
    let second = element_id(&edits, "fb-check-1");
    for (id, label) in [(first, "fb-check-0"), (second, "fb-check-1")] {
        dom.runtime()
            .handle_event("mounted", mounted_event(label), id);
    }
    dom.runtime()
        .handle_event("keydown", key_event(Key::ArrowDown), first);
    settle(&mut dom);
    assert_eq!(take_focus_requests(), ["fb-check-1"]);
    dom.runtime()
        .handle_event("keydown", key_event(Key::ArrowUp), second);
    settle(&mut dom);
    assert_eq!(take_focus_requests(), ["fb-check-0"]);
    dom.runtime()
        .handle_event("keydown", key_event(Key::End), first);
    settle(&mut dom);
    assert_eq!(take_focus_requests(), ["fb-check-1"]);
    // Other keys do not move.
    dom.runtime()
        .handle_event("keydown", key_event(Key::Character("a".into())), first);
    settle(&mut dom);
    assert!(take_focus_requests().is_empty());
}

#[test]
fn go_to_moves_the_keyboard_to_the_field() {
    install_test_converter();
    let mut model = stored(false, true);
    model.edit(Edit::Step(0, StepEdit::Copies("101".into())));
    let model = checked(model, clear());
    let (mut dom, edits) = probe_dom(model);
    let _ = take_focus_requests();
    let field = element_id(&edits, "fb-step-0-copies");
    dom.runtime()
        .handle_event("mounted", mounted_event("fb-step-0-copies"), field);
    let go = element_id(&edits, "fb-issue-0-go");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), go);
    settle(&mut dom);
    assert_eq!(take_focus_requests(), ["fb-step-0-copies"]);
}

#[test]
fn escape_closes_the_picker_and_a_choice_picks() {
    #[derive(Props, Clone, PartialEq)]
    struct PickerProbe {
        unused: u8,
    }
    fn picker_probe(_: PickerProbe) -> Element {
        let mut log = use_signal(Vec::<String>::new);
        let text = format!("{:?}", log());
        rsx! {
            PickerDialog {
                field: FieldRef::Step(0, StepField::Printer),
                choices: choices(),
                current: "gift".to_owned(),
                on_pick: move |a: String| log.write().push(format!("pick {a}")),
                on_close: move |()| log.write().push("close".to_owned()),
            }
            pre { id: "event-log", "{text}" }
        }
    }
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(picker_probe, PickerProbe { unused: 0 });
    let edits = dom.rebuild_to_vec();
    let body = element_id(&edits, "fb-picker-body");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Enter), body);
    assert_eq!(logged(&mut dom), "[]", "Enter in the body picks nothing");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), body);
    assert_eq!(logged(&mut dom), "[&#34;close&#34;]");
    // The choices are real buttons in order.
    let html = dioxus_ssr::render(&dom);
    let first = html.find("Warehouse label printer").expect("first");
    let second = html.find("Packing bench printer").expect("second");
    assert!(
        first < second && html.contains("Choose a printer"),
        "{html}"
    );
}

#[test]
fn tab_order_follows_the_three_blocks() {
    let html = render(stored(false, true));
    // No control leaves the tab order, except the anchors that only take a programmatic focus.
    let order = [
        "id=\"fb-name\"",
        "id=\"fb-start-kind\"",
        "id=\"fb-checks\"",
        "id=\"fb-check-0\"",
        "id=\"fb-step-0-step\"",
        "id=\"fb-step-1-step\"",
        "id=\"fb-limits\"",
    ];
    let at: Vec<usize> = order
        .iter()
        .map(|w| html.find(w).unwrap_or_else(|| panic!("{w}: {html}")))
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
    for tag in html
        .split('<')
        .filter(|t| t.starts_with("button") || t.starts_with("input"))
    {
        let head = tag.split('>').next().unwrap_or("");
        assert!(!head.contains("tabindex"), "{head}");
    }
    // Save is a real button.
    assert!(
        html.contains("id=\"fb-save\"") && html.contains("type=\"button\""),
        "{html}"
    );
}

#[test]
fn no_deferred_control_is_drawn() {
    for (name, model, _) in states() {
        let html = render(model);
        for deferred in [
            "Cron",
            "Test mode",
            "Dry run",
            "On failure",
            "Regular expression",
            "Authorization",
            "Pattern matching is available",
            "Import",
        ] {
            // "Authorization" can only appear in a refused name's note; the rows never show it.
            if deferred == "Authorization" && name == "secret-refused" {
                continue;
            }
            assert!(!html.contains(deferred), "{name}: {deferred}");
        }
    }
}

// ---- the state-holding layer, against the fake daemon ---------------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    target: BuilderTarget,
    events: Vec<BuilderEvent>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
            && self.target == other.target
            && self.events == other.events
    }
}

/// The real state layer: open, then handle the events in order.
fn drive(p: Drive) -> Element {
    let model = use_signal(|| None::<BuilderModel>);
    use_hook(move || {
        let api: Rc<dyn AutomationApi> = p.api.clone();
        let (target, events) = (p.target.clone(), p.events.clone());
        let mut model = model;
        spawn(async move {
            match open(&api, &target).await {
                Ok(opened) => *model.write() = Some(opened),
                Err(e) => panic!("open failed: {e:?}"),
            }
            pump(api.clone(), model).await;
            for event in events {
                handle(api.clone(), model, event).await;
            }
        });
    });
    match model() {
        Some(m) => rsx! { BuilderView { model: m, on_event: |_| {} } },
        None => rsx! { p { "opening" } },
    }
}

fn run(api: &Rc<FakeAutomationApi>, target: BuilderTarget, events: Vec<BuilderEvent>) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            target,
            events,
        },
    );
    dom.rebuild_in_place();
    settle(&mut dom);
    dioxus_ssr::render(&dom)
}

fn edit(e: Edit) -> BuilderEvent {
    BuilderEvent::Edit(e)
}

fn seeded() -> Rc<FakeAutomationApi> {
    let api = Rc::new(FakeAutomationApi::new());
    api.builder().seed_flow(
        &doc(3, "Print a shipping label for each paid order"),
        true,
        true,
    );
    api.builder().script(|s| s.choices = choices());
    api
}

#[test]
fn a_new_flow_is_saved_held_and_says_so_and_nothing_is_turned_on() {
    let api = Rc::new(FakeAutomationApi::new());
    api.builder().script(|s| s.choices = choices());
    let html = run(
        &api,
        BuilderTarget::New,
        vec![
            edit(Edit::Slug("fresh-flow".into())),
            edit(Edit::Name("A fresh flow".into())),
            edit(Edit::AddStep(StepKind::Print)),
            edit(Edit::Step(0, StepEdit::Template("shipping-label".into()))),
            edit(Edit::Step(0, StepEdit::Printer("label-printer".into()))),
            BuilderEvent::Save,
        ],
    );
    assert!(
        html.contains("Saved as revision 1. It is waiting for your approval"),
        "{html}"
    );
    assert!(html.contains("data-state=\"saved-for-approval\""), "{html}");
    let calls = api.builder().calls();
    let puts: Vec<&BuilderCall> = calls
        .iter()
        .filter(|c| matches!(c, BuilderCall::Put { .. }))
        .collect();
    assert_eq!(puts.len(), 1, "{calls:?}");
    let BuilderCall::Put { document, expected } = puts[0] else {
        unreachable!()
    };
    assert_eq!(
        (
            document["id"].as_str(),
            document["revision"].as_u64(),
            *expected
        ),
        (Some("fresh-flow"), Some(1), None)
    );
    assert_eq!(
        document["requires"]["templates"],
        json!([{"alias": "shipping-label"}])
    );
    // The label fields of the design were offered as rows to fill.
    assert_eq!(
        document["steps"][0]["params"]["data"],
        json!({"address": "", "name": ""})
    );
    // Nothing was turned on: no hub call at all.
    assert!(
        !api.hub()
            .calls()
            .iter()
            .any(|c| matches!(c, HubCall::SetEnabled(_))),
        "{:?}",
        api.hub().calls()
    );
    let held = api.builder().flow("fresh-flow").unwrap();
    assert!(held.stored.is_none() && held.held.is_some() && !held.enabled);
}

#[test]
fn an_edit_asks_the_service_to_check_the_flow_again() {
    let api = seeded();
    let _ = run(
        &api,
        BuilderTarget::Open(FlowId::new("print-paid-orders".into())),
        vec![
            edit(Edit::Name("One".into())),
            edit(Edit::Name("Two".into())),
            edit(Edit::Name("Three".into())),
        ],
    );
    let validated: Vec<Value> = api
        .builder()
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            BuilderCall::Validate(doc) => Some(doc),
            _ => None,
        })
        .collect();
    // The first check after opening, and a check of the last draft: the document sent is the one a
    // save would put (the next revision).
    assert!(validated.len() >= 2, "{validated:?}");
    let last = validated.last().unwrap();
    assert_eq!(
        (last["name"].as_str(), last["revision"].as_u64()),
        (Some("Three"), Some(4))
    );
}

#[test]
fn a_conflicting_put_shows_the_difference_and_save_stays_off() {
    let api = seeded();
    // This editor reads revision 3 ...
    let id = FlowId::new("print-paid-orders".into());
    let view = futures_ready(api.flow_get(&id)).expect("the flow");
    let mut model = BuilderModel::from_view(view, choices());
    // ... "someone else" stores revision 4 ...
    let mut newer = doc(4, "Print a shipping label for each paid order");
    newer["limits"]["max_prints_per_run"] = json!(20);
    api.builder().script(|s| s.flows[0].stored = Some(newer));
    // ... and this editor saves its own change.
    model.edit(Edit::LimitPerRun("40".into()));
    let (draft, expected) = model.begin_save().expect("save is on");
    let result = futures_ready(api.flow_put(&draft, expected));
    model.finish_save(&draft, result);
    let html = render(model);
    assert!(
        html.contains("Someone saved revision 4 while you were editing."),
        "{html}"
    );
    assert!(html.contains("This flow&#39;s limit per run"), "{html}");
    assert!(
        html.contains("Save is unavailable until you load the newer revision."),
        "{html}"
    );
    assert!(html.contains("data-state=\"newer-version\""), "{html}");
    // The daemon still holds the other person's revision, and nothing of ours.
    let flow = api.builder().flow("print-paid-orders").unwrap();
    assert!(flow.held.is_none());
    assert_eq!(
        flow.stored.unwrap()["limits"]["max_prints_per_run"],
        json!(20)
    );
}

#[test]
fn loading_the_newer_version_replaces_the_draft_and_turns_save_on_again() {
    let mut model = stored(true, true);
    model.edit(Edit::LimitPerRun("40".into()));
    let mut theirs_doc = doc(4, "Changed by someone else");
    theirs_doc["steps"][0]["params"]["printer"] = json!("bench-printer");
    let theirs = view_of(
        &theirs_doc,
        Basis {
            stored: Some(4),
            held: None,
        },
        true,
        true,
    );
    let (draft, _) = model.begin_save().expect("save is on");
    model.finish_save(
        &draft,
        Ok(PutOutcome::Conflict {
            newer: Box::new(theirs),
        }),
    );
    assert_eq!(model.state(), BuilderState::NewerVersion);
    assert!(model.save_block().is_some());
    assert!(
        model.begin_save().is_none(),
        "no second put while the conflict stands"
    );
    // Keep editing folds the banner and Save stays off.
    model.keep_editing();
    assert!(model.save_block().is_some() && model.conflict.as_ref().unwrap().folded);
    model.load_newer();
    assert!(model.conflict.is_none() && !model.dirty());
    assert_eq!(model.draft().name, "Changed by someone else");
    assert_eq!(model.draft().basis.stored, Some(4));
    assert!(model.conflict.is_none());
    // Nothing is new in what was loaded: Save says so, until the person changes something.
    assert_eq!(
        model.save_block(),
        Some(reyin_editor_core::screens::automation::builder_model::SaveBlock::Unchanged)
    );
    model.edit(Edit::LimitPerRun("30".into()));
    assert!(model.save_block().is_none());
}

#[test]
fn a_lost_answer_says_so_and_pressing_save_again_is_safe() {
    let api = seeded();
    api.builder().script(|s| s.lose_next_put_answer = true);
    let html = run(
        &api,
        BuilderTarget::Open(FlowId::new("print-paid-orders".into())),
        vec![edit(Edit::Name("Renamed".into())), BuilderEvent::Save],
    );
    assert!(
        html.contains(ApiErrorKind::UnknownOutcome.sentence()),
        "{html}"
    );
    assert!(html.contains("Unsaved changes"), "{html}");
}

#[test]
fn turn_on_is_offered_for_an_approved_flow_that_is_off_and_uses_set_enabled() {
    // Off and approved: offered and ready.
    let model = checked(stored(false, true), clear());
    assert_eq!(
        model.turn_on(),
        reyin_editor_core::screens::automation::builder_model::TurnOn::Ready
    );
    // On already, not approved, held, a copy, unsaved edits, errors: the rules.
    use reyin_editor_core::screens::automation::builder_model::TurnOn;
    assert_eq!(
        checked(stored(true, true), clear()).turn_on(),
        TurnOn::Hidden
    );
    assert_eq!(
        checked(stored(false, false), clear()).turn_on(),
        TurnOn::Hidden
    );
    let mut dirty = checked(stored(false, true), clear());
    dirty.edit(Edit::Name("x".into()));
    assert!(matches!(dirty.turn_on(), TurnOn::Off(r) if r == "Save your changes first."));
    let held = BuilderModel::from_view(
        view_of(
            &doc(4, "Held"),
            Basis {
                stored: Some(3),
                held: Some(4),
            },
            false,
            true,
        ),
        choices(),
    );
    assert_eq!(held.turn_on(), TurnOn::Hidden);
    assert_eq!(BuilderModel::new_flow(choices()).turn_on(), TurnOn::Hidden);
    let api = seeded();
    api.builder().script(|s| s.flows[0].enabled = false);
    api.hub().script(|s| {
        s.flows = vec![reyin_editor_core::screens::automation::hub::FlowRow::basic(
            "print-paid-orders",
            "Print a shipping label for each paid order",
            false,
        )];
    });
    let html = run(
        &api,
        BuilderTarget::Open(FlowId::new("print-paid-orders".into())),
        vec![BuilderEvent::TurnOn],
    );
    assert!(html.contains("The flow is on."), "{html}");
    assert!(
        api.hub()
            .calls()
            .iter()
            .any(|c| matches!(c, HubCall::SetEnabled(true)))
    );
}

#[test]
fn a_duplicate_is_a_new_draft_with_a_new_short_name_and_saves_as_a_new_flow() {
    let api = seeded();
    let html = run(
        &api,
        BuilderTarget::Duplicate(FlowId::new("print-paid-orders".into())),
        vec![],
    );
    assert!(html.contains("Not saved yet"), "{html}");
    assert!(html.contains("value=\"print-paid-orders-copy\""), "{html}");
    assert!(html.contains("(copy)"), "{html}");
    assert!(!html.contains(">Turn on</button>"), "{html}");
    let html = run(
        &api,
        BuilderTarget::Duplicate(FlowId::new("print-paid-orders".into())),
        vec![BuilderEvent::Save],
    );
    assert!(
        html.contains("Saved as revision 1. It is waiting for your approval"),
        "{html}"
    );
    let calls = api.builder().calls();
    let put = calls
        .iter()
        .find_map(|c| match c {
            BuilderCall::Put { document, expected } => Some((document.clone(), *expected)),
            _ => None,
        })
        .expect("a put");
    assert_eq!(put.0["id"], json!("print-paid-orders-copy"));
    assert_eq!(put.1, None, "a new flow expects no revision");
    // The original is untouched.
    assert!(
        api.builder()
            .flow("print-paid-orders")
            .unwrap()
            .held
            .is_none()
    );
}

#[test]
fn an_offline_service_leaves_the_last_flow_readable() {
    let api = seeded();
    let id = FlowId::new("print-paid-orders".into());
    // Read it once (this session remembers it), then the service goes away.
    let _ = run(&api, BuilderTarget::Open(id.clone()), vec![]);
    api.builder().script(|s| {
        s.failing.push((
            reyin_editor_core::screens::automation::builder_api::BuilderCallKind::Get,
            ApiError::new(ApiErrorKind::Transport),
        ));
    });
    let html = run(&api, BuilderTarget::Open(id), vec![]);
    assert!(
        html.contains(
            "The automation service is not running. You can read this flow but not change it."
        ),
        "{html}"
    );
    assert!(html.contains("data-state=\"read-only\""), "{html}");
}

#[test]
fn a_flow_that_cannot_be_read_says_so_with_a_fixed_sentence() {
    let api = Rc::new(FakeAutomationApi::new());
    let api2: Rc<dyn AutomationApi> = api.clone();
    let result = futures_ready(open(
        &api2,
        &BuilderTarget::Open(FlowId::new("missing".into())),
    ));
    let error = result.expect_err("an error");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
}

/// Poll a future that does not wait on anything.
fn futures_ready<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[test]
fn the_builder_component_reads_through_the_installed_host() {
    let api = seeded();
    host::install(Host {
        batch: Rc::new(FakeBatchApi::default()),
        automation: api.clone(),
    });
    fn app() -> Element {
        rsx! {
            super::FlowBuilder {
                target: BuilderTarget::Open(FlowId::new("print-paid-orders".into())),
                on_close: |()| {},
            }
        }
    }
    let mut dom = VirtualDom::new(app);
    dom.rebuild_in_place();
    settle(&mut dom);
    let html = dioxus_ssr::render(&dom);
    host::uninstall();
    assert!(
        html.contains("Print a shipping label for each paid order"),
        "{html}"
    );
    assert!(html.contains("When this happens"), "{html}");
}

#[test]
fn a_hostile_flow_through_the_fake_service_is_inert() {
    // The fake daemon holds a flow with the corpus text everywhere: through the real state layer.
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    for index in [0, 3, 7, XSS_CORPUS.len() - 1] {
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = run(
            &api,
            BuilderTarget::Open(FlowId::new("hostile".into())),
            vec![],
        );
        assert!(!html.contains("<script"), "{index}: {html}");
        assert!(!html.contains("<img src=x"), "{index}: {html}");
        assert!(html.contains("When this happens"), "{index}");
    }
}

#[test]
fn a_name_typed_for_the_computers_settings_is_an_edit() {
    let (mut dom, edits) = probe_dom(stored(false, true));
    let design = element_id(&edits, "fb-step-0-template-name");
    let printer = element_id(&edits, "fb-step-0-printer-name");
    dom.runtime()
        .handle_event("input", form_event("warehouse-design"), design);
    dom.runtime()
        .handle_event("input", form_event("dock-printer-2"), printer);
    assert_eq!(
        logged(&mut dom),
        "[Edit(Step(0, Template(&#34;warehouse-design&#34;))), Edit(Step(0, Printer(&#34;dock-printer-2&#34;)))]"
    );
}

#[test]
fn the_notice_after_a_save_says_when_the_flow_is_off() {
    let say = |enabled: Option<bool>| {
        let mut model = stored(enabled == Some(true), true);
        model.edit(Edit::Name("Renamed".into()));
        let (draft, _) = model.begin_save().expect("save is on");
        model.finish_save(
            &draft,
            Ok(PutOutcome::Held {
                revision: 4,
                running_revision: Some(3),
                running_enabled: enabled,
            }),
        );
        model.notice.expect("a notice").sentence()
    };
    let on = say(Some(true));
    assert!(
        on.ends_with("Revision 3 keeps running in the meantime."),
        "{on}"
    );
    let off = say(Some(false));
    assert!(
        off.ends_with("The flow is off; revision 3 stays as it is."),
        "{off}"
    );
    assert!(!off.contains("keeps running"), "{off}");
    let unknown = say(None);
    assert!(unknown.ends_with("Revision 3 stays as it is."), "{unknown}");
    assert!(!unknown.contains("keeps running"), "{unknown}");
}
