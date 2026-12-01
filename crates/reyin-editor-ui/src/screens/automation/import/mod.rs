//! Import a flow (mockup P-29, UI plan 3.8 and 3.9): choose a file, connect the names it
//! uses, read what the service says it can do, approve it, and have it stored **off**. The same
//! review opens from the flow list ("Review and approve" on a flow that is held) and from the
//! builder (a saved change waits for approval).
//!
//! * [`ImportView`] draws an [`ImportModel`] and reports a click as an [`ImportEvent`]. It holds no
//!   API, so a test gives it hostile text in any field.
//! * [`ImportPanel`] owns the model and turns each event into calls on the installed host's
//!   [`AutomationApi`](reyin_editor_core::screens::AutomationApi).
//!
//! **What the person approves.** The review shows the summary exactly as the service computed it.
//! Approve asks the operating system's own dialog, which the host builds from the same held summary
//! (counts only) and binds to the flow, revision and hash; the page holds only a handle and can set
//! none of them. A flow file is read only after the file dialog and only up to 32 KiB; a file the
//! person drops on the window opens this wizard and is a hint for that dialog: the
//! button says "Choose the file you dropped", and the file is read only from the person's answer.
//!
//! Every text of the file or the service is a `DisplayText` shown as a text node.

mod review;

use crate::host;
use dioxus::prelude::*;
use review::ReviewBlock;
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::import::{
    ApproveOutcome, DiscardOutcome, FileProblem, Opened, Origin, ReviewHandle,
};
use reyin_editor_core::screens::automation::import_model::{
    ConnectState, ImportModel, ImportNotice, ImportStep,
};
use reyin_editor_core::screens::batch::data_step::FileHint;
use reyin_editor_core::screens::{ApiError, AutomationApi};
use std::rc::Rc;

/// What the person did on the import wizard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportEvent {
    /// Open the file dialog.
    ChooseFile,
    /// Connect the name the flow uses to one of this computer's (or to none).
    Pick(String, Option<String>),
    /// Go to the review.
    Continue,
    /// One step back.
    Back,
    /// Approve the flow (opens the native dialog).
    Approve,
    /// Leave the wizard without approving: the held flow stays held.
    Leave,
    /// "Keep the old one": remove the held draft the review showed, keep the stored revision, and
    /// leave the wizard.
    KeepOld,
}

/// Where a wizard starts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImportSource {
    /// A new file the person chooses.
    New,
    /// A flow the service already holds for approval.
    Held(FlowId),
    /// A flow file dropped on the window: its folder and name are offered in the file dialog,
    /// which the person still answers (nothing is read from the drop).
    Dropped(crate::screens::state::DroppedFile),
}

/// The fixed text that opens the first step.
const PROMISE: &str = "An imported flow is stored switched off. It cannot print or contact anything until you approve it and turn it on. Connections are never imported: you pick yours.";

/// The wizard, drawn from its model.
#[component]
pub(crate) fn ImportView(model: ImportModel, on_event: EventHandler<ImportEvent>) -> Element {
    let step = model.step;
    let busy = model.busy;
    let notice = model.notice.as_ref().map(ImportNotice::sentence);
    // Dynamic, so a test can find the button (a static id lives in the template).
    let leave_id = "imp-leave";
    rsx! {
        section {
            class: "hub imp",
            "aria-label": "Import a flow",
            onkeydown: move |e| {
                if e.key() == Key::Escape && !busy {
                    e.prevent_default();
                    on_event.call(ImportEvent::Leave);
                }
            },
            div { class: "hub-bar",
                h2 { class: "hub-title", "Import a flow" }
                button {
                    id: "{leave_id}",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(ImportEvent::Leave),
                    if step == ImportStep::Done {
                        "Back to flows"
                    } else {
                        "Cancel"
                    }
                }
            }
            ol { class: "imp-steps", "aria-label": "Steps",
                for (number , (this , word)) in ImportStep::ALL.iter().enumerate() {
                    li {
                        key: "{number}",
                        class: if *this == step { "imp-step is-current" } else { "imp-step" },
                        "aria-current": if *this == step { "step" } else { "false" },
                        span { class: "imp-step-no", "{number + 1}" }
                        " {word}"
                    }
                }
            }
            if let Some(notice) = notice {
                p { class: "ans-line", role: "status", "{notice}" }
            }
            match step {
                ImportStep::Choose => rsx! {
                    ChooseStep { model: model.clone(), on_event }
                },
                ImportStep::Connect => rsx! {
                    ConnectStep { model: model.clone(), on_event }
                },
                ImportStep::Review => rsx! {
                    if let Some(review) = model.review.clone() {
                        ReviewBlock { review, busy, on_event }
                    }
                },
                ImportStep::Done => rsx! {
                    DoneStep { model: model.clone() }
                },
            }
        }
    }
}

/// Step 1: choose a file.
#[component]
fn ChooseStep(model: ImportModel, on_event: EventHandler<ImportEvent>) -> Element {
    rsx! {
        p { class: "screen-note", "{PROMISE}" }
        if let Some(problem) = model.problem.clone() {
            ProblemBox { problem }
        }
        if let Some(name) = model.dropped.clone() {
            p { class: "screen-note", role: "status",
                "You dropped "
                span { class: "screen-text", "{name}" }
                ". Choose it in the file dialog to read it; nothing was read from the drop."
            }
        }
        div { class: "flow-actions",
            button {
                id: "imp-choose",
                class: "primary",
                r#type: "button",
                disabled: model.busy,
                onclick: move |_| on_event.call(ImportEvent::ChooseFile),
                if model.dropped.is_some() {
                    "Choose the file you dropped\u{2026}"
                } else {
                    "Choose a file\u{2026}"
                }
            }
        }
        p { class: "screen-note",
            "Flow files end in .json and are up to 32 KB. A file from someone else could do harm if turned on without looking, so you review it first. You can also drop a flow file onto the window: it opens this same dialog."
        }
    }
}

/// Why a file cannot be used.
#[component]
fn ProblemBox(problem: FileProblem) -> Element {
    let detail = problem.detail();
    rsx! {
        div { class: "hub-error", role: "alert",
            p { class: "imp-problem-title", "{problem.title()}" }
            p { "{detail}" }
            if let FileProblem::Invalid(checks) = &problem {
                ul { class: "imp-checks",
                    for (index , issue) in checks.issues.iter().enumerate() {
                        li { key: "{index}",
                            span { class: "imp-check-code screen-text", "{issue.code}" }
                            " {issue.sentence} {issue.fix}"
                        }
                    }
                }
            }
        }
    }
}

/// Step 3 of the mockup: connect the names.
#[component]
fn ConnectStep(model: ImportModel, on_event: EventHandler<ImportEvent>) -> Element {
    let Some(candidate) = model.candidate.clone() else {
        return rsx! {};
    };
    let rows = model.rows();
    let (printers, templates) = model.missing();
    let can_continue = model.can_continue();
    let origin = match &candidate.origin {
        Origin::File(name) => format!("from {name}"),
        Origin::Held => "waiting for your approval".to_owned(),
    };
    rsx! {
        h3 { class: "conn-detail-title screen-text", "{candidate.name}" }
        p { class: "screen-note", "Revision {candidate.revision}, {origin}." }
        h4 { class: "inb-card-title", "Connect the names this flow uses" }
        p { class: "screen-note",
            "Pick one of yours for each. Nothing from the sender's computer (printers, addresses, secrets) came with the file."
        }
        if rows.is_empty() {
            p { class: "screen-note", "This flow uses no connection." }
        } else {
            div { class: "flow-table-wrap",
                table { class: "flow-table", "aria-label": "Connections the flow asks for",
                    thead {
                        tr {
                            th { scope: "col", "The flow asks for" }
                            th { scope: "col", "Your choice" }
                            th { scope: "col", "State" }
                        }
                    }
                    tbody {
                        for (index , row) in rows.iter().enumerate() {
                            tr { key: "{index}",
                                th { scope: "row",
                                    "Connection: "
                                    span { class: "screen-text", "{row.name}" }
                                    if let Some(kind) = &row.kind {
                                        " ("
                                        span { class: "screen-text", "{kind}" }
                                        ")"
                                    }
                                }
                                td {
                                    select {
                                        id: "imp-pick-{index}",
                                        "aria-label": "Your connection for {row.name}",
                                        disabled: model.busy || row.options.is_empty(),
                                        value: "{row.selected.clone().unwrap_or_default()}",
                                        onchange: {
                                            let alias = row.alias.clone();
                                            move |e: FormEvent| {
                                                let value = e.value();
                                                let pick = (!value.is_empty()).then_some(value);
                                                on_event.call(ImportEvent::Pick(alias.clone(), pick));
                                            }
                                        },
                                        option { value: "", "Choose\u{2026}" }
                                        for (value , label) in row.options.iter() {
                                            option {
                                                key: "{value}",
                                                value: "{value}",
                                                selected: row.selected.as_deref() == Some(value.as_str()),
                                                "{label}"
                                            }
                                        }
                                    }
                                }
                                td {
                                    span { class: if row.state == ConnectState::Connected { "chip chip-on" } else { "chip chip-attention" },
                                        "{row.state.label()}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !printers.is_empty() || !templates.is_empty() {
            div { class: "hub-error", role: "alert",
                p {
                    "This computer does not have everything the flow names. A printer or a label design cannot be connected to another name, so fix the flow in the builder (the name field), then import it again."
                }
                ul { class: "imp-checks",
                    for (index , name) in printers.iter().enumerate() {
                        li { key: "p{index}",
                            "No printer named "
                            span { class: "screen-text", "{name}" }
                        }
                    }
                    for (index , name) in templates.iter().enumerate() {
                        li { key: "t{index}",
                            "No label design named "
                            span { class: "screen-text", "{name}" }
                        }
                    }
                }
            }
        }
        if let Some(why) = &model.refused {
            div { class: "hub-error", role: "alert",
                p { "The service did not take this flow with these connections:" }
                ul { class: "imp-checks",
                    for (index , issue) in why.issues.iter().enumerate() {
                        li { key: "{index}",
                            span { class: "imp-check-code screen-text", "{issue.code}" }
                            " {issue.sentence} {issue.fix}"
                        }
                    }
                }
            }
        }
        div { class: "flow-actions",
            button {
                id: "imp-back",
                class: "text-button",
                r#type: "button",
                disabled: model.busy,
                onclick: move |_| on_event.call(ImportEvent::Back),
                "Back"
            }
            button {
                id: "imp-continue",
                class: "primary",
                r#type: "button",
                disabled: !can_continue,
                onclick: move |_| on_event.call(ImportEvent::Continue),
                "Review the flow"
            }
        }
        if !can_continue && !model.busy && printers.is_empty() && templates.is_empty() {
            p { class: "screen-note", "Connect every name above to go on." }
        }
    }
}

/// The last step.
#[component]
fn DoneStep(model: ImportModel) -> Element {
    let name = model
        .candidate
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_default();
    let revision = model.stored_revision.unwrap_or(0);
    rsx! {
        div { class: "imp-done", role: "status",
            p { class: "imp-problem-title", "Saved, switched off." }
            p {
                span { class: "screen-text", "{name}" }
                " is in your flow list as revision {revision}. It has not run."
            }
            p { class: "screen-note",
                "To turn it on: open the flow list, read the checks, then press Turn on."
            }
        }
    }
}

type Sig = Signal<ImportModel>;

/// Load the flow of a source into the wizard.
async fn open(api: Rc<dyn AutomationApi>, mut model: Sig, opened: Result<Opened, ApiError>) {
    match opened {
        Ok(Opened::Ready(candidate)) => match api.choices().await {
            Ok(choices) => model.write().set_candidate(*candidate, choices),
            Err(error) => model.write().fail(error),
        },
        Ok(Opened::Problem(problem)) => model.write().set_problem(problem),
        Err(error) => model.write().fail(error),
    }
}

/// Turn one event into calls. `true`: the wizard is finished and closes.
async fn handle(
    api: Rc<dyn AutomationApi>,
    mut model: Sig,
    hint: Option<FileHint>,
    event: ImportEvent,
) -> bool {
    if model.peek().busy {
        return false;
    }
    match event {
        ImportEvent::Pick(alias, host) => model.write().pick(&alias, host.as_deref()),
        ImportEvent::Back => model.write().back(),
        // Leave is the parent's.
        ImportEvent::Leave => {}
        ImportEvent::ChooseFile => {
            model.write().busy = true;
            let opened = match api.pick_flow_file(hint).await {
                Ok(Some(file)) => Some(api.open_file(file.handle).await),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            };
            if let Some(opened) = opened {
                open(api, model, opened).await;
            }
            model.write().busy = false;
        }
        ImportEvent::Continue if !model.peek().can_continue() => {}
        ImportEvent::Continue => {
            let (Some(candidate), bindings) = ({
                let m = model.peek();
                (m.candidate.clone(), m.bindings())
            }) else {
                return false;
            };
            model.write().busy = true;
            match api.review(candidate.id, bindings).await {
                Ok(outcome) => model.write().set_outcome(outcome),
                Err(error) => model.write().fail(error),
            }
            model.write().busy = false;
        }
        ImportEvent::Approve => {
            let Some(handle): Option<ReviewHandle> = model.peek().review.as_ref().map(|r| r.handle)
            else {
                return false;
            };
            model.write().busy = true;
            match api.approve(handle).await {
                Ok(ApproveOutcome::Approved { revision }) => model.write().approved(revision),
                Ok(ApproveOutcome::Declined) => {
                    model.write().notice = Some(ImportNotice::NotConfirmed);
                }
                Ok(ApproveOutcome::Changed(view)) => model.write().set_changed(*view),
                Ok(ApproveOutcome::Expired) => {
                    let mut m = model.write();
                    m.back();
                    m.notice = Some(ImportNotice::ReviewExpired);
                }
                Ok(ApproveOutcome::Gone) => {
                    let mut m = model.write();
                    m.back();
                    m.notice = Some(ImportNotice::Gone);
                }
                Err(error) => model.write().fail(error),
            }
            model.write().busy = false;
        }
        ImportEvent::KeepOld => {
            let Some(handle): Option<ReviewHandle> = model.peek().review.as_ref().map(|r| r.handle)
            else {
                return false;
            };
            model.write().busy = true;
            let done = match api.discard(handle).await {
                Ok(DiscardOutcome::Discarded) => true,
                Ok(DiscardOutcome::Changed(view)) => {
                    let mut m = model.write();
                    m.set_changed(*view);
                    m.notice = Some(ImportNotice::DraftChanged);
                    false
                }
                Ok(DiscardOutcome::Gone) => {
                    let mut m = model.write();
                    m.back();
                    m.notice = Some(ImportNotice::Gone);
                    false
                }
                Ok(DiscardOutcome::Expired) => {
                    let mut m = model.write();
                    m.back();
                    m.notice = Some(ImportNotice::ReviewExpired);
                    false
                }
                Err(error) => {
                    model.write().fail(error);
                    false
                }
            };
            model.write().busy = false;
            return done;
        }
    }
    false
}

/// The wizard of the installed host. `on_close` is called when the person leaves it.
#[component]
pub(crate) fn ImportPanel(source: ImportSource, on_close: EventHandler<()>) -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    // A dropped file: the dialog's hint, built here and nowhere else from the dropped path.
    let hint = match &source {
        ImportSource::Dropped(d) => Some(FileHint::from_dropped(&d.path)),
        _ => None,
    };
    let dropped_name = match &source {
        ImportSource::Dropped(d) => Some(d.name.clone()),
        _ => None,
    };
    let model: Sig = use_signal(move || {
        let mut m = ImportModel::new();
        m.dropped = dropped_name;
        m
    });
    use_hook({
        let api = api.clone();
        move || {
            if let (Some(api), ImportSource::Held(flow)) = (api, source) {
                spawn(async move {
                    let opened = api.open_held(&flow).await;
                    open(api, model, opened).await;
                });
            }
        }
    });
    let Some(api) = api else {
        return rsx! {};
    };
    rsx! {
        ImportView {
            model: model(),
            on_event: move |event: ImportEvent| {
                if event == ImportEvent::Leave {
                    on_close.call(());
                } else {
                    let api = api.clone();
                    let hint = hint.clone();
                    spawn(async move {
                        if handle(api, model, hint, event).await {
                            on_close.call(());
                        }
                    });
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
