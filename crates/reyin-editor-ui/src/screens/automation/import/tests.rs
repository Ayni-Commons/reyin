//! Tests of the import wizard: a golden for each state it can reach, every text of a file
//! or a summary through the XSS corpus, the keyboard paths, and the events turned into calls on the
//! fake daemon (nothing the page holds can name a hash, a revision or a path).

use super::{ImportEvent, ImportView, handle};
use crate::corpus_harness::assert_corpus_inert;
use crate::inspector_tests::{element_id, form_event, install_test_converter, key_event};
use crate::screens::state::{DroppedFile, FlowDrop, route_flow_drop};
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::builder_api::{
    Choices, ConnectionChoice, PrinterChoice, TemplateChoice,
};
use reyin_editor_core::screens::automation::import::{
    ApproveOutcome, Bindings, DiscardOutcome, FileProblem, ImportCall, ImportScript, NotifyLine,
    Origin, ReviewHandle, ReviewOutcome, ReviewSummary,
};
use reyin_editor_core::screens::automation::import_model::{ImportModel, ImportNotice};
use reyin_editor_core::screens::automation::issues::{IssueView, Validation};
use reyin_editor_core::screens::batch::data_step::{FileHint, MAX_FILE_NAME_CHARS};
use reyin_editor_core::screens::fakes::FakeAutomationApi;
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, AutomationApi, DisplayText, display_text,
};
use std::path::PathBuf;
use std::rc::Rc;

// ---- fixtures -----------------------------------------------------------------------------------

fn choices() -> Choices {
    Choices {
        connections: vec![
            ConnectionChoice::new("harbor-shop", "shop").expect("alias"),
            ConnectionChoice::new("rates", "http").expect("alias"),
        ],
        templates: vec![TemplateChoice::new("shipping-label", "Shipping", &[]).expect("alias")],
        printers: vec![PrinterChoice::new("label-printer", "Warehouse").expect("alias")],
        flows: Vec::new(),
    }
}

fn connect() -> ImportModel {
    let mut m = ImportModel::new();
    m.set_candidate(ImportScript::sample_candidate(), choices());
    m
}

fn connected() -> ImportModel {
    let mut m = connect();
    m.pick("shop", Some("harbor-shop"));
    m
}

fn review() -> ImportModel {
    let mut m = connected();
    m.set_outcome(ReviewOutcome::Review(Box::new(
        ImportScript::sample_review(1),
    )));
    m
}

fn check(code: &str, pointer: &str) -> IssueView {
    IssueView::from_daemon(code, pointer, "service text", "error", false, true)
}

fn validation(codes: &[(&str, &str)]) -> Validation {
    Validation {
        valid: true,
        runnable: None,
        issues: codes.iter().map(|(c, p)| check(c, p)).collect(),
        connections: Vec::new(),
    }
}

fn cases() -> Vec<(&'static str, ImportModel)> {
    let mut out: Vec<(&'static str, ImportModel)> = Vec::new();
    out.push(("choose", ImportModel::new()));
    for (label, problem) in [
        ("too-large", FileProblem::TooLarge(1_800_000)),
        ("unknown-version", FileProblem::UnknownVersion),
        ("not-a-flow", FileProblem::NotAFlow),
        ("unreadable", FileProblem::Unreadable),
        ("changed", FileProblem::Changed),
        ("revision-clash", FileProblem::RevisionClash(4)),
        (
            "invalid",
            FileProblem::Invalid(validation(&[("literal_secret", "/steps/0/params/value")])),
        ),
    ] {
        let mut m = ImportModel::new();
        m.set_problem(problem);
        out.push((label, m));
    }
    out.push(("connect", connect()));
    out.push(("connect-connected", connected()));
    let mut none = ImportModel::new();
    none.set_candidate(ImportScript::sample_candidate(), Choices::default());
    out.push(("connect-nothing-on-this-computer", none));
    let mut refused = connected();
    refused.set_outcome(ReviewOutcome::Refused(validation(&[(
        "printer_not_in_host_config",
        "/requires/printers/0",
    )])));
    out.push(("connect-refused", refused));
    out.push(("review", review()));
    let mut changed = review();
    changed.set_changed(ImportScript::sample_review(2));
    out.push(("review-summary-changed", changed));
    let mut running = connected();
    let mut view = ImportScript::sample_review(3);
    view.running = Some(2);
    view.running_on = true;
    let old = ReviewSummary {
        printers: view.summary.printers.clone(),
        copies_total: 1,
        ..ReviewSummary::default()
    };
    view.difference = view.summary.difference_from(Some(&old));
    running.set_outcome(ReviewOutcome::Review(Box::new(view)));
    out.push(("review-over-a-running-revision", running));
    let mut declined = review();
    declined.notice = Some(ImportNotice::NotConfirmed);
    out.push(("review-not-confirmed", declined));
    let mut done = review();
    done.approved(2);
    out.push(("done", done));
    let mut held = ImportModel::new();
    let mut candidate = ImportScript::sample_candidate();
    candidate.origin = Origin::Held;
    candidate.size_bytes = None;
    held.set_candidate(candidate, choices());
    out.push(("connect-held-flow", held));
    out
}

#[derive(Props, Clone, PartialEq)]
struct Case {
    model: ImportModel,
}

fn view(case: Case) -> Element {
    rsx! {
        ImportView { model: case.model, on_event: |_| {} }
    }
}

fn render(model: ImportModel) -> String {
    let mut dom = VirtualDom::new_with_props(view, Case { model });
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

fn mount(model: ImportModel) -> VirtualDom {
    VirtualDom::new_with_props(view, Case { model })
}

fn golden(label: &str, html: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/screens")
        .join(format!("{label}.html"));
    if std::env::var_os("REYIN_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().expect("dir")).expect("create golden dir");
        std::fs::write(&path, format!("{html}\n")).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {label}: {e}; run with REYIN_BLESS=1"));
    assert_eq!(format!("{html}\n"), want, "golden {label} changed");
}

#[test]
fn golden_import_states() {
    for (label, model) in cases() {
        golden(&format!("import-{label}"), &render(model));
    }
}

// ---- what the screens say ----------------------------------------------------------------------------

#[test]
fn the_first_step_names_the_limits_and_every_problem_has_words() {
    let html = render(ImportModel::new());
    assert!(
        html.contains("Nothing") || html.contains("switched off"),
        "{html}"
    );
    assert!(html.contains("up to 32 KB"), "{html}");
    assert!(html.contains("Choose a file"), "{html}");
    let big = cases()
        .into_iter()
        .find(|(l, _)| *l == "too-large")
        .expect("case")
        .1;
    let html = render(big);
    assert!(
        html.contains("This file is too big.") && html.contains("Nothing was read"),
        "{html}"
    );
    let version = cases()
        .into_iter()
        .find(|(l, _)| *l == "unknown-version")
        .expect("case")
        .1;
    assert!(render(version).contains("Reyin cannot read this file."));
}

#[test]
fn a_missing_printer_or_design_is_named_and_blocks_continue() {
    let mut m = ImportModel::new();
    let mut c = choices();
    c.printers.clear();
    c.templates.clear();
    m.set_candidate(ImportScript::sample_candidate(), c);
    m.pick("shop", Some("harbor-shop"));
    let html = render(m);
    assert!(html.contains("No printer named"), "{html}");
    assert!(html.contains("No label design named"), "{html}");
    assert!(html.contains("fix the flow in the builder"), "{html}");
    assert!(
        html.contains("id=\"imp-continue\"") && html.contains("disabled"),
        "{html}"
    );
}

#[test]
fn review_lists_what_the_service_computed() {
    let html = render(review());
    assert!(html.contains("This flow will contact 1 address."), "{html}");
    assert!(
        html.contains("label-printer") && html.contains("shipping-label"),
        "{html}"
    );
    assert!(html.contains("Per run 5"), "{html}");
    assert!(html.contains("2 in all"), "{html}");
    assert!(
        html.contains("chosen by whoever supplied the data"),
        "{html}"
    );
    assert!(html.contains("Approve"), "{html}");
    // A flow that is new has no "what is new since" block; one over a stored revision does.
    assert!(!html.contains("What is new since"), "{html}");
    let over = cases()
        .into_iter()
        .find(|(l, _)| *l == "review-over-a-running-revision")
        .expect("case")
        .1;
    let html = render(over);
    assert!(
        html.contains("What is new since the stored revision"),
        "{html}"
    );
    assert!(html.contains("Keep the old one"), "{html}");
    assert!(html.contains("keeps running until you approve"), "{html}");
}

#[test]
fn nothing_in_the_wizard_shows_a_hash_or_a_deferred_word() {
    for (label, model) in cases() {
        let html = render(model);
        for banned in ["summary_hash", "hash", "Test mode", "cron", "keychain"] {
            assert!(!html.contains(banned), "{banned} in {label}: {html}");
        }
    }
}

// ---- hostile text --------------------------------------------------------------------------------------

#[test]
fn engine_text_of_a_file_and_a_summary_is_inert() {
    let with = |change: &dyn Fn(&mut ImportScriptParts, DisplayText), t: DisplayText| {
        let mut parts = ImportScriptParts {
            candidate: ImportScript::sample_candidate(),
            review: ImportScript::sample_review(1),
        };
        change(&mut parts, t);
        let mut m = ImportModel::new();
        m.set_candidate(parts.candidate, choices());
        m.pick("shop", Some("harbor-shop"));
        m.set_outcome(ReviewOutcome::Review(Box::new(parts.review)));
        mount(m)
    };
    assert_corpus_inert("Candidate.name FileFacts.name", |t| {
        with(&|p, t| p.candidate.name = t, t)
    });
    assert_corpus_inert("ImportModel.dropped", |t| {
        let mut m = ImportModel::new();
        m.dropped = Some(t);
        mount(m)
    });
    assert_corpus_inert("Origin.File", |t| {
        let mut m = ImportModel::new();
        let mut c = ImportScript::sample_candidate();
        c.origin = Origin::File(t);
        m.set_candidate(c, choices());
        mount(m)
    });
    assert_corpus_inert("ReviewView.name", |t| with(&|p, t| p.review.name = t, t));
    assert_corpus_inert(
        "TriggerLine.kind TriggerLine.connection TriggerLine.topic",
        |t| {
            with(
                &|p, t| {
                    let trigger = p.review.summary.trigger.as_mut().expect("trigger");
                    trigger.kind = t.clone();
                    trigger.connection = Some(t.clone());
                    trigger.topic = Some(t);
                },
                t,
            )
        },
    );
    assert_corpus_inert("ReviewSummary.printers ReviewSummary.templates", |t| {
        with(
            &|p, t| {
                p.review.summary.printers = vec![t.clone()];
                p.review.summary.templates = vec![t];
            },
            t,
        )
    });
    assert_corpus_inert("Destination.alias Destination.requests", |t| {
        with(
            &|p, t| {
                p.review.summary.destinations[0].alias = t.clone();
                p.review.summary.destinations[0].requests = vec![t];
            },
            t,
        )
    });
    assert_corpus_inert("ReviewSummary.outbound", |t| {
        with(&|p, t| p.review.summary.outbound = vec![(t.clone(), t)], t)
    });
    assert_corpus_inert(
        "ReviewSummary.step_kinds PrintLine.step PrintLine.kind",
        |t| {
            with(
                &|p, t| {
                    p.review.summary.step_kinds = vec![(t.clone(), 1)];
                    p.review.summary.print_steps[0].step = t;
                },
                t,
            )
        },
    );
    assert_corpus_inert(
        "NotifyLine.step NotifyLine.connection NotifyLine.message",
        |t| {
            with(
                &|p, t| {
                    p.review.summary.notifications = vec![NotifyLine {
                        step: t.clone(),
                        connection: t.clone(),
                        message: t,
                    }];
                },
                t,
            )
        },
    );
    assert_corpus_inert("ReviewSummary.renamed", |t| {
        with(&|p, t| p.review.summary.renamed = vec![(t.clone(), t)], t)
    });
    assert_corpus_inert(
        "Difference.new_places Difference.new_requests Difference.new_printers Difference.new_templates Difference.new_fields",
        |t| {
            with(
                &|p, t| {
                    p.review.difference.new_places = vec![t.clone()];
                    p.review.difference.new_requests = vec![(t.clone(), t.clone())];
                    p.review.difference.new_printers = vec![t.clone()];
                    p.review.difference.new_templates = vec![t.clone()];
                    p.review.difference.new_fields = vec![(t.clone(), t)];
                    p.review.difference.against_nothing = false;
                },
                t,
            )
        },
    );
    // The name and kind a flow asks for, and the labels of the connections offered for them.
    assert_corpus_inert("ConnectRow.name ConnectRow.kind", |t| {
        let mut m = ImportModel::new();
        let mut c = ImportScript::sample_candidate();
        c.requires.connections[0].alias = t.as_str().to_owned();
        c.requires.connections[0].kind = Some(t.as_str().to_owned());
        m.set_candidate(c, choices());
        mount(m)
    });
    // A connection's label in the picker is a service's text too.
    assert_corpus_inert("ConnectRow.options ConnectionChoice.label (picker)", |t| {
        let mut c = choices();
        c.connections[0].label = t;
        let mut m = ImportModel::new();
        m.set_candidate(ImportScript::sample_candidate(), c);
        mount(m)
    });
}

struct ImportScriptParts {
    candidate: reyin_editor_core::screens::automation::import::Candidate,
    review: reyin_editor_core::screens::automation::import::ReviewView,
}

#[test]
fn a_flow_with_markup_in_every_field_draws_no_tag() {
    let mut m = ImportModel::new();
    let mut c = ImportScript::sample_candidate();
    c.name = display_text("<img src=x onerror=alert(1)>", 80);
    m.set_candidate(c, choices());
    m.pick("shop", Some("harbor-shop"));
    let html = render(m);
    assert!(!html.contains("<img"), "{html}");
    assert!(html.contains("&#60;img"), "{html}");
}

// ---- the keyboard ----------------------------------------------------------------------------------------

#[derive(Props, Clone, PartialEq)]
struct Probe {
    model: ImportModel,
}

fn probe(p: Probe) -> Element {
    let mut log = use_signal(Vec::<String>::new);
    rsx! {
        ImportView {
            model: p.model,
            on_event: move |e: ImportEvent| log.write().push(format!("{e:?}")),
        }
        pre { id: "event-log", "{log().join(\"|\")}" }
    }
}

fn logged(dom: &mut VirtualDom) -> String {
    dom.render_immediate(&mut Mutations::default());
    let html = dioxus_ssr::render(dom);
    let start = html.find("id=\"event-log\">").expect("the log") + "id=\"event-log\">".len();
    let end = html[start..].find("</pre>").expect("end of log");
    // The renderer escapes the quotes of the Debug text.
    html[start..start + end].replace("&#34;", "\"")
}

#[test]
fn escape_leaves_unless_a_call_is_running_and_a_choice_is_a_pick() {
    install_test_converter();
    let mut dom = VirtualDom::new_with_props(probe, Probe { model: connect() });
    let edits = dom.rebuild_to_vec();
    // The `keydown` handler sits on the section; the select is inside it, so the key bubbles up.
    let select = element_id(&edits, "imp-pick-0");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), select);
    assert_eq!(logged(&mut dom), "Leave");
    dom.runtime()
        .handle_event("change", form_event("harbor-shop"), select);
    assert_eq!(
        logged(&mut dom),
        "Leave|Pick(\"shop\", Some(\"harbor-shop\"))"
    );
    dom.runtime().handle_event("change", form_event(""), select);
    assert_eq!(
        logged(&mut dom),
        "Leave|Pick(\"shop\", Some(\"harbor-shop\"))|Pick(\"shop\", None)"
    );
    // While a call runs Escape does nothing.
    let mut busy = connect();
    busy.busy = true;
    let mut dom = VirtualDom::new_with_props(probe, Probe { model: busy });
    let edits = dom.rebuild_to_vec();
    let select = element_id(&edits, "imp-pick-0");
    dom.runtime()
        .handle_event("keydown", key_event(Key::Escape), select);
    assert_eq!(logged(&mut dom), "");
}

// ---- events turned into calls ---------------------------------------------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    events: Vec<ImportEvent>,
    dropped: Option<DroppedFile>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api)
            && self.events == other.events
            && self.dropped == other.dropped
    }
}

fn drive(props: Drive) -> Element {
    let dropped = props.dropped.clone();
    let model = use_signal(|| {
        let mut m = ImportModel::new();
        m.dropped = dropped.as_ref().map(|d| d.name.clone());
        m
    });
    use_hook(|| {
        let api: Rc<dyn AutomationApi> = props.api.clone();
        let events = props.events.clone();
        let hint = dropped.as_ref().map(|d| FileHint::from_dropped(&d.path));
        spawn(async move {
            for event in events {
                handle(api.clone(), model, hint.clone(), event).await;
            }
        });
    });
    rsx! {
        ImportView { model: model(), on_event: |_| {} }
    }
}

fn settle(api: &Rc<FakeAutomationApi>, events: Vec<ImportEvent>) -> String {
    settle_dropped(api, None, events)
}

fn settle_dropped(
    api: &Rc<FakeAutomationApi>,
    dropped: Option<DroppedFile>,
    events: Vec<ImportEvent>,
) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            events,
            dropped,
        },
    );
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..30 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    dioxus_ssr::render(&dom)
}

fn scripted() -> Rc<FakeAutomationApi> {
    let api = Rc::new(FakeAutomationApi::new());
    api.builder().script(|s| s.choices = choices());
    api
}

fn pick(alias: &str, host: &str) -> ImportEvent {
    ImportEvent::Pick(alias.to_owned(), Some(host.to_owned()))
}

#[test]
fn a_file_is_chosen_connected_reviewed_and_approved() {
    let api = scripted();
    let html = settle(
        &api,
        vec![
            ImportEvent::ChooseFile,
            pick("shop", "harbor-shop"),
            ImportEvent::Continue,
            ImportEvent::Approve,
        ],
    );
    assert!(html.contains("Saved, switched off."), "{html}");
    let calls = api.import().calls();
    assert_eq!(calls[0], ImportCall::Pick);
    assert_eq!(calls[1], ImportCall::OpenFile);
    assert_eq!(
        calls[2],
        ImportCall::Review(Bindings {
            connections: vec![("shop".into(), "harbor-shop".into())]
        })
    );
    assert_eq!(calls[3], ImportCall::Approve(ReviewHandle::issue(1)));
    assert_eq!(calls.len(), 4, "{calls:?}");
}

/// A flow file dropped on the window (backlog item 12): the wizard opens on its first step,
/// offers the dropped file in the same file dialog (the hint is its folder and name only), and
/// goes through the same reading, connecting and review; nothing is approved without the person
/// pressing Approve.
#[test]
fn a_dropped_flow_file_opens_the_same_review_and_sends_no_approve() {
    let FlowDrop::Ready(dropped) =
        route_flow_drop(&[(PathBuf::from("/tmp/flows/<img src=x>.json"), 900)])
    else {
        panic!("a flow file");
    };
    // Before anything is pressed: the first step, naming the file as text, and no call.
    let api = scripted();
    let html = settle_dropped(&api, Some(dropped.clone()), Vec::new());
    assert!(html.contains("Choose the file you dropped"), "{html}");
    assert!(html.contains("&#60;img src=x&#62;.json"), "{html}");
    assert!(!html.contains("<img"), "{html}");
    assert!(api.import().calls().is_empty());
    // Through the dialog to the review.
    let api = scripted();
    let html = settle_dropped(
        &api,
        Some(dropped),
        vec![
            ImportEvent::ChooseFile,
            pick("shop", "harbor-shop"),
            ImportEvent::Continue,
        ],
    );
    assert!(html.contains("Approve"), "{html}");
    let calls = api.import().calls();
    assert_eq!(calls[0], ImportCall::Pick);
    assert_eq!(calls[1], ImportCall::OpenFile);
    assert!(matches!(calls[2], ImportCall::Review(_)), "{calls:?}");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, ImportCall::Approve(_) | ImportCall::Discard(_)))
    );
    // The dialog got the dropped folder and name as a hint, nothing else.
    let hints = api.import().hints();
    assert_eq!(
        hints,
        vec![Some(FileHint {
            folder: Some(PathBuf::from("/tmp/flows")),
            file_name: Some(display_text("<img src=x>.json", MAX_FILE_NAME_CHARS)),
        })]
    );
}

#[test]
fn without_a_drop_the_dialog_gets_no_hint() {
    let api = scripted();
    settle(&api, vec![ImportEvent::ChooseFile]);
    assert_eq!(api.import().hints(), vec![None]);
}

#[test]
fn a_cancelled_file_dialog_changes_nothing() {
    let api = scripted();
    api.import().script(|s| s.picked = None);
    let html = settle(&api, vec![ImportEvent::ChooseFile]);
    assert!(html.contains("Choose a file"), "{html}");
    assert_eq!(api.import().calls(), [ImportCall::Pick]);
}

#[test]
fn a_file_with_a_problem_stays_on_the_first_step() {
    let api = scripted();
    api.import().script(|s| {
        s.opened = reyin_editor_core::screens::automation::import::Opened::Problem(
            FileProblem::UnknownVersion,
        );
    });
    let html = settle(&api, vec![ImportEvent::ChooseFile]);
    assert!(html.contains("Reyin cannot read this file."), "{html}");
    assert!(html.contains("id=\"imp-choose\""), "{html}");
}

#[test]
fn continue_is_refused_until_every_name_is_connected() {
    let api = scripted();
    settle(&api, vec![ImportEvent::ChooseFile, ImportEvent::Continue]);
    assert!(
        !api.import()
            .calls()
            .iter()
            .any(|c| matches!(c, ImportCall::Review(_))),
        "nothing is held before every name is connected"
    );
}

#[test]
fn a_declined_dialog_says_so_and_a_changed_summary_is_shown_again() {
    let api = scripted();
    api.import()
        .script(|s| s.approve = ApproveOutcome::Declined);
    let html = settle(
        &api,
        vec![
            ImportEvent::ChooseFile,
            pick("shop", "harbor-shop"),
            ImportEvent::Continue,
            ImportEvent::Approve,
        ],
    );
    assert!(
        html.contains("Not confirmed, so nothing was approved"),
        "{html}"
    );
    assert!(
        html.contains("id=\"imp-approve\""),
        "the review stays: {html}"
    );
    let api = scripted();
    api.import().script(|s| {
        s.approve = ApproveOutcome::Changed(Box::new(ImportScript::sample_review(2)));
    });
    let html = settle(
        &api,
        vec![
            ImportEvent::ChooseFile,
            pick("shop", "harbor-shop"),
            ImportEvent::Continue,
            ImportEvent::Approve,
        ],
    );
    assert!(
        html.contains("The flow changed after you looked at it"),
        "{html}"
    );
    assert!(html.contains("id=\"imp-approve\""), "{html}");
}

fn reviewed_then(last: ImportEvent) -> Vec<ImportEvent> {
    vec![
        ImportEvent::ChooseFile,
        pick("shop", "harbor-shop"),
        ImportEvent::Continue,
        last,
    ]
}

#[test]
fn keep_the_old_one_discards_the_reviewed_draft_and_not_now_leaves_it_held() {
    // The button: over a stored revision it discards; with none it only leaves.
    let mut view = ImportScript::sample_review(1);
    assert_eq!(
        super::review::leave_choice(&view),
        ("Not now", ImportEvent::Leave)
    );
    view.running = Some(3);
    assert_eq!(
        super::review::leave_choice(&view),
        ("Keep the old one", ImportEvent::KeepOld)
    );
    // Keep the old one: one call, with the review's handle only.
    let api = scripted();
    settle(&api, reviewed_then(ImportEvent::KeepOld));
    let calls = api.import().calls();
    assert_eq!(calls[3], ImportCall::Discard(ReviewHandle::issue(1)));
    assert_eq!(calls.len(), 4, "{calls:?}");
    // Not now: nothing is sent, the held draft stays.
    let api = scripted();
    settle(&api, reviewed_then(ImportEvent::Leave));
    let calls = api.import().calls();
    assert!(
        !calls.iter().any(|c| matches!(c, ImportCall::Discard(_))),
        "{calls:?}"
    );
    assert_eq!(calls.len(), 3, "{calls:?}");
}

#[test]
fn a_changed_draft_is_shown_again_and_nothing_is_removed() {
    let api = scripted();
    api.import().script(|s| {
        s.discard = DiscardOutcome::Changed(Box::new(ImportScript::sample_review(2)));
    });
    let html = settle(&api, reviewed_then(ImportEvent::KeepOld));
    assert!(html.contains("Nothing was removed"), "{html}");
    assert!(
        html.contains("id=\"imp-approve\""),
        "the new review: {html}"
    );
    let api = scripted();
    api.import().script(|s| s.discard = DiscardOutcome::Expired);
    let html = settle(&api, reviewed_then(ImportEvent::KeepOld));
    assert!(html.contains("too old to use"), "{html}");
    assert!(
        html.contains("id=\"imp-continue\""),
        "back to connecting: {html}"
    );
    // Something else (an approval) won the race: the person is told, not shown "removed".
    let api = scripted();
    api.import().script(|s| s.discard = DiscardOutcome::Gone);
    let html = settle(&api, reviewed_then(ImportEvent::KeepOld));
    assert!(html.contains("not waiting for approval any more"), "{html}");
    let calls = api.import().calls();
    assert_eq!(calls[3], ImportCall::Discard(ReviewHandle::issue(1)));
}

#[test]
fn an_expired_review_goes_back_to_connecting() {
    let api = scripted();
    api.import().script(|s| s.approve = ApproveOutcome::Expired);
    let html = settle(
        &api,
        vec![
            ImportEvent::ChooseFile,
            pick("shop", "harbor-shop"),
            ImportEvent::Continue,
            ImportEvent::Approve,
        ],
    );
    assert!(html.contains("too old to use"), "{html}");
    assert!(html.contains("id=\"imp-continue\""), "{html}");
}

#[test]
fn a_failed_call_shows_the_fixed_sentence_of_its_kind() {
    let api = scripted();
    api.import()
        .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Transport)));
    let html = settle(&api, vec![ImportEvent::ChooseFile]);
    assert!(html.contains(ApiErrorKind::Transport.sentence()), "{html}");
    let _ = (display_text("x", 1),);
}

// ---- the import review end to end on the hostile fake ---------------------------------------

#[test]
fn a_hostile_flow_is_chosen_connected_reviewed_and_approved_without_being_enabled() {
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    for (index, seed) in XSS_CORPUS.iter().copied().enumerate() {
        // The hostile fake: file name, review summary and the connection alias all carry the string.
        let api = Rc::new(FakeAutomationApi::hostile(index));
        api.builder().script(|s| s.choices = choices());
        // A flow that names a printer or a design this computer lacks cannot go on (its own test):
        // here the printer and the design exist, so the review and the approval can be reached.
        api.import().script(|s| {
            if let reyin_editor_core::screens::automation::import::Opened::Ready(c) = &mut s.opened
            {
                c.requires.printers = vec!["label-printer".to_owned()];
                c.requires.templates = vec!["shipping-label".to_owned()];
            }
        });
        let html = settle(
            &api,
            vec![
                ImportEvent::ChooseFile,
                pick(seed, "harbor-shop"),
                ImportEvent::Continue,
                ImportEvent::Approve,
            ],
        );
        for banned in ["<script", "<img", "<svg", "<iframe", "<style", "<a href"] {
            assert!(!html.contains(banned), "{banned} #{index}: {html}");
        }
        // The calls: pick, open, review with exactly the binding the person made, approve. Nothing
        // else: the approval does not turn the flow on.
        let calls = api.import().calls();
        assert_eq!(calls[0], ImportCall::Pick, "#{index}");
        assert_eq!(calls[1], ImportCall::OpenFile, "#{index}");
        assert!(calls.len() >= 3, "#{index}: {calls:?} {html}");
        if let ImportCall::Review(bindings) = &calls[2] {
            assert_eq!(
                bindings.connections,
                vec![(seed.to_owned(), "harbor-shop".to_owned())],
                "#{index}: only the binding the person picked"
            );
        } else {
            panic!("#{index}: the third call is the review: {calls:?}");
        }
        assert!(
            matches!(calls.last(), Some(ImportCall::Approve(_))),
            "#{index}: {calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, ImportCall::OpenHeld(_) | ImportCall::Export(_))),
            "#{index}: {calls:?}"
        );
        assert!(
            html.contains("Saved, switched off."),
            "the approved flow is held off, #{index}: {html}"
        );
    }
}

#[test]
fn the_wizard_actions_are_native_buttons_in_tab_order_with_names() {
    // Keyboard row "import wizard and Approve": every action of the steps is a real
    // `<button type="button">` with a name, none is taken out of the tab order, and Approve comes
    // after the review it is about.
    for (label, model) in [("connect", connected()), ("review", review())] {
        let html = render(model);
        assert!(!html.contains("tabindex"), "{label}: {html}");
        let buttons: Vec<&str> = html.split("<button").skip(1).collect();
        assert!(!buttons.is_empty(), "{label}: {html}");
        for button in &buttons {
            let (tag, rest) = button.split_once('>').expect("a tag");
            assert!(tag.contains("type=\"button\""), "{label}: {tag}");
            let named = tag.contains("aria-label=\"")
                || !rest.split('<').next().unwrap_or("").trim().is_empty();
            assert!(named, "{label}: a button without a name: {tag}");
        }
    }
    let html = render(review());
    let approve = html
        .find("Approve")
        .or_else(|| html.find("Allow"))
        .expect("an approve action");
    let summary = html.find("label-printer").expect("the summary");
    assert!(
        summary < approve,
        "the summary comes before Approve: {html}"
    );
}
