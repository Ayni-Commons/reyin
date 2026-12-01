//! The flow builder: a person creates or edits a flow in three blocks (when this
//! happens, only when, then do this), sees the checks of the background service in plain words,
//! and saves it.
//!
//! **Saving never activates anything.** The service holds every changed flow for approval, and the
//! screen says so after each save. Turn on is offered only for an approved revision with nothing
//! held, and asks for no more than the hub does (`flow.set_enabled`). The Dry run button and the
//! "Review and approve" button belong to the import wizard and are not here.
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`BuilderView`] draws a [`BuilderModel`] and reports what the person did as a
//!   [`BuilderEvent`]. It holds no API, so a test gives it hostile text in any field and looks at
//!   the result (`assert_corpus_inert`).
//! * [`FlowBuilder`] owns the model, opens it from the installed host's [`AutomationApi`] and turns
//!   each event into the right call: edits change the draft and ask the service to check it again,
//!   Save puts it, Turn on enables it.
//!
//! A text from the document is drawn as a text node or as the value of a control through
//! `display_text`; ids are fixed words and numbers; no `eval`.

mod blocks;
mod fields;
mod side;

use crate::host;
use crate::ui::dialog::Dialog;
use blocks::{ChecksBlock, Ctx, StartBlock, StepsBlock};
use dioxus::prelude::*;
use fields::{Action, Area, Handles, Text, shown};
use reyin_editor_core::screens::automation::builder::{Edit, StepEdit};
use reyin_editor_core::screens::automation::builder_api::Choices;
use reyin_editor_core::screens::automation::builder_model::{
    BuilderModel, BuilderNotice, SaveBlock, TurnOn,
};
use reyin_editor_core::screens::automation::hub::FlowId;
use reyin_editor_core::screens::automation::issues::{FieldRef, StepField, TriggerField};
use reyin_editor_core::screens::automation::model::HubNotice;
use reyin_editor_core::screens::{ApiErrorKind, AutomationApi};
use side::{
    ConflictBanner, IssuesPanel, LimitsPanel, NoticeLine, ReadOnlyBanner, RefusalNote, UseLine,
    UsePanel, VersionPanel, name_of,
};
use std::cell::RefCell;
use std::rc::Rc;

/// What the person did on the builder.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BuilderEvent {
    /// A change to the draft.
    Edit(Edit),
    /// Save the flow.
    Save,
    /// Turn the flow on.
    TurnOn,
    /// Open the review of the revision that waits for approval.
    Review,
    /// Replace the draft with the newer version.
    LoadNewer,
    /// Fold the newer-version banner and go on editing.
    KeepEditing,
    /// Leave the builder.
    Close,
}

/// The flow a builder is opened for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BuilderTarget {
    /// A new flow.
    New,
    /// An existing flow.
    Open(FlowId),
    /// A copy of an existing flow, to be saved as a new one.
    Duplicate(FlowId),
}

/// The lines of a list of aliases: each with the label of the computer's list when it has one, and
/// whether the service said it does not know the name.
fn use_lines(
    aliases: &std::collections::BTreeSet<String>,
    label_of: impl Fn(&str) -> Option<String>,
    missing: &[FieldRef],
    fields: impl Fn(&str) -> Vec<FieldRef>,
) -> Vec<UseLine> {
    aliases
        .iter()
        .map(|alias| UseLine {
            name: name_of(&label_of(alias).unwrap_or_else(|| alias.clone())),
            missing: fields(alias).iter().any(|f| missing.contains(f)),
        })
        .collect()
}

/// The builder, drawn from its model.
#[component]
pub(crate) fn BuilderView(model: BuilderModel, on_event: EventHandler<BuilderEvent>) -> Element {
    let handles = Handles::provide();
    let mut picker = use_signal(|| None::<FieldRef>);
    let issues = model.issues();
    let unbound = model.unbound_fields();
    let draft = model.draft();
    let locked = model.is_read_only();
    let ctx = Ctx {
        draft: draft.clone(),
        choices: model.choices.clone(),
        locked,
        unbound: unbound.clone(),
        problems: issues.iter().map(|i| i.field.clone()).collect(),
    };
    let edit = move |e: Edit| on_event.call(BuilderEvent::Edit(e));
    let go = move |field: FieldRef| handles.focus(&field.dom_id());
    let refs = draft.refs();
    let choices = &model.choices;
    let step_fields = |kind: StepField| {
        (0..draft.steps.len())
            .map(|i| FieldRef::Step(i, kind))
            .collect::<Vec<_>>()
    };
    let connection_lines = use_lines(
        &refs.connections,
        |a| {
            choices
                .connections
                .iter()
                .find(|c| c.alias == a)
                .map(|c| c.label.as_str().to_owned())
        },
        &unbound,
        |_| {
            let mut all = step_fields(StepField::Connection);
            all.push(FieldRef::Trigger(TriggerField::Connection));
            all
        },
    );
    let design_lines = use_lines(
        &refs.templates,
        |a| {
            choices
                .templates
                .iter()
                .find(|c| c.alias == a)
                .map(|c| c.label.as_str().to_owned())
        },
        &unbound,
        |_| step_fields(StepField::Template),
    );
    let printer_lines = use_lines(
        &refs.printers,
        |a| {
            choices
                .printers
                .iter()
                .find(|c| c.alias == a)
                .map(|c| c.label.as_str().to_owned())
        },
        &unbound,
        |_| step_fields(StepField::Printer),
    );
    let name = shown(&draft.name);
    let name = if name.is_empty() {
        model.title.as_str().to_owned()
    } else {
        name
    };
    let title = if name.is_empty() {
        "Untitled flow".to_owned()
    } else {
        name
    };
    let save_block = model.save_block();
    let turn_on = model.turn_on();
    let new_flow = draft.basis.stored.is_none() && draft.basis.held.is_none();
    let state = model.state();
    let validating = !model.validation_current();
    rsx! {
        section { class: "fb", "aria-label": "Flow builder", "data-state": "{state_word(state)}",
            header { class: "fb-head",
                Action {
                    id: "fb-back",
                    class: "text-button",
                    label: "Back to flows",
                    on_press: move |()| on_event.call(BuilderEvent::Close),
                }
                div { class: "fb-titles",
                    h2 { class: "fb-title screen-text", "{title}" }
                    p { class: "fb-sub",
                        if new_flow {
                            "Not saved yet"
                        } else if let Some(stored) = draft.basis.stored {
                            "Revision {stored} saved"
                        } else if let Some(held) = draft.basis.held {
                            "Revision {held} waiting for approval"
                        }
                        if model.enabled {
                            span { class: "chip chip-on", "On" }
                        }
                        if model.dirty() {
                            span { class: "chip chip-waiting", "Unsaved changes" }
                        }
                    }
                }
                div { class: "fb-buttons",
                    Action {
                        id: "fb-save",
                        class: "primary",
                        label: "Save",
                        disabled: save_block.is_some(),
                        on_press: move |()| on_event.call(BuilderEvent::Save),
                    }
                    if draft.basis.held.is_some() && !model.dirty() {
                        Action {
                            id: "fb-review",
                            class: "text-button",
                            label: "Review and approve",
                            on_press: move |()| on_event.call(BuilderEvent::Review),
                        }
                    }
                    match &turn_on {
                        TurnOn::Hidden => rsx! {},
                        TurnOn::Off(_) => rsx! {
                            Action {
                                id: "fb-turn-on",
                                class: "text-button",
                                label: "Turn on",
                                disabled: true,
                                on_press: move |()| on_event.call(BuilderEvent::TurnOn),
                            }
                        },
                        TurnOn::Ready => rsx! {
                            Action {
                                id: "fb-turn-on",
                                class: "text-button",
                                label: "Turn on",
                                on_press: move |()| on_event.call(BuilderEvent::TurnOn),
                            }
                        },
                    }
                }
            }
            if let Some(block) = save_block {
                if !matches!(block, SaveBlock::Saving) {
                    p { class: "fb-save-note", role: "note", "{block.sentence()}" }
                }
            }
            if let TurnOn::Off(reason) = &turn_on {
                p { class: "fb-save-note", role: "note", "{reason}" }
            }
            if let Some(reason) = model.read_only {
                ReadOnlyBanner { reason }
            }
            if let Some(notice) = model.notice.clone() {
                NoticeLine { notice }
            }
            if let Some(refusal) = model.refusal.clone() {
                RefusalNote { refusal, on_go: go }
            }
            if let Some(conflict) = model.conflict.clone() {
                ConflictBanner {
                    conflict,
                    on_load: move |()| on_event.call(BuilderEvent::LoadNewer),
                    on_keep: move |()| on_event.call(BuilderEvent::KeepEditing),
                }
            }
            if !unbound.is_empty() && model.conflict.is_none() {
                div { class: "fb-banner fb-banner-warn", role: "status",
                    p {
                        "This flow names things that do not exist on this computer. This often happens after an import. Pick a replacement for each."
                    }
                }
            }
            if model.read_only.is_none() || !draft.steps.is_empty() || !draft.name.is_empty() {
                div { class: "fb-grid",
                    div { class: "fb-main",
                        section { class: "fb-block", "aria-label": "About this flow",
                            Text {
                                id: FieldRef::Name.dom_id(),
                                label: "Name",
                                value: draft.name.clone(),
                                placeholder: "Print a shipping label for each paid order",
                                problem: ctx.problems.contains(&FieldRef::Name),
                                disabled: locked,
                                on_input: move |v| edit(Edit::Name(v)),
                            }
                            if new_flow {
                                Text {
                                    id: FieldRef::Slug.dom_id(),
                                    label: "Short name",
                                    value: draft.id.clone(),
                                    placeholder: "print-paid-orders",
                                    hint: "Lowercase letters, digits and hyphens. It cannot be changed after the first save.",
                                    problem: ctx.problems.contains(&FieldRef::Slug),
                                    disabled: locked,
                                    on_input: move |v| edit(Edit::Slug(v)),
                                }
                            }
                            Area {
                                id: FieldRef::Description.dom_id(),
                                label: "Description (optional)",
                                value: draft.description.clone().unwrap_or_default(),
                                problem: ctx.problems.contains(&FieldRef::Description),
                                disabled: locked,
                                on_input: move |v| edit(Edit::Description(v)),
                            }
                        }
                        StartBlock { ctx: ctx.clone(), on_edit: edit }
                        ChecksBlock { ctx: ctx.clone(), on_edit: edit }
                        StepsBlock { ctx: ctx.clone(), on_edit: edit }
                    }
                    aside { class: "fb-side", "aria-label": "About this flow's checks",
                        IssuesPanel {
                            issues: issues.clone(),
                            checking: validating && !locked,
                            check_failed: model.check_failed,
                            on_go: go,
                            on_pick: move |field: FieldRef| picker.set(Some(field)),
                        }
                        UsePanel {
                            connections: connection_lines,
                            designs: design_lines,
                            printers: printer_lines,
                            service_connections: model
                                .validation
                                .as_ref()
                                .map(|v| v.connections.clone())
                                .unwrap_or_default(),
                        }
                        LimitsPanel {
                            per_run: draft.limit_per_run.text().to_owned(),
                            per_day: draft.limit_per_day.text().to_owned(),
                            problem: ctx.problems.contains(&FieldRef::Limits),
                            locked,
                            on_edit: edit,
                        }
                        VersionPanel { basis: draft.basis, saved_before: !new_flow }
                    }
                }
            }
            if let Some(field) = picker() {
                PickerDialog {
                    field: field.clone(),
                    choices: model.choices.clone(),
                    current: current_of(draft, &field),
                    on_pick: move |alias: String| {
                        if let Some(e) = pick_edit(&field, alias) {
                            on_event.call(BuilderEvent::Edit(e));
                        }
                        picker.set(None);
                    },
                    on_close: move |()| picker.set(None),
                }
            }
        }
    }
}

/// A word for the state, for the page's `data-state` (tests, styling).
const fn state_word(
    state: reyin_editor_core::screens::automation::builder_model::BuilderState,
) -> &'static str {
    use reyin_editor_core::screens::automation::builder_model::BuilderState as S;
    match state {
        S::NewFlow => "new",
        S::Valid => "valid",
        S::Errors => "errors",
        S::Warnings => "warnings",
        S::SecretRefused => "secret-refused",
        S::MissingReference => "missing-reference",
        S::NewerVersion => "newer-version",
        S::ReadOnly(_) => "read-only",
        S::SavedForApproval => "saved-for-approval",
    }
}

/// The alias now in the field a picker is for.
fn current_of(
    draft: &reyin_editor_core::screens::automation::builder::FlowDraft,
    field: &FieldRef,
) -> String {
    use reyin_editor_core::screens::automation::builder::StepBody;
    match field {
        FieldRef::Trigger(_) => draft.trigger.connection().unwrap_or_default().to_owned(),
        FieldRef::Step(i, kind) => match (draft.steps.get(*i).map(|s| &s.body), kind) {
            (Some(StepBody::Print(p)), StepField::Template) => p.template.clone(),
            (Some(StepBody::Batch(b)), StepField::Template) => b.template.clone(),
            (Some(StepBody::Print(p)), StepField::Printer) => p.printer.clone(),
            (Some(StepBody::Batch(b)), StepField::Printer) => b.printer.clone(),
            (Some(StepBody::Http(h)), StepField::Connection) => h.connection.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// The edit that puts `alias` in the field a picker is for.
fn pick_edit(field: &FieldRef, alias: String) -> Option<Edit> {
    Some(match field {
        FieldRef::Trigger(_) => Edit::TriggerConnection(alias),
        FieldRef::Step(i, StepField::Template) => Edit::Step(*i, StepEdit::Template(alias)),
        FieldRef::Step(i, StepField::Printer) => Edit::Step(*i, StepEdit::Printer(alias)),
        FieldRef::Step(i, StepField::Connection) => Edit::Step(*i, StepEdit::Connection(alias)),
        _ => return None,
    })
}

/// The list of replacements for a name the computer does not know.
#[component]
fn PickerDialog(
    field: FieldRef,
    choices: Choices,
    current: String,
    on_pick: EventHandler<String>,
    on_close: EventHandler<()>,
) -> Element {
    let (title, options): (&'static str, Vec<(String, String)>) = match &field {
        FieldRef::Step(_, StepField::Template) => (
            "Choose a design",
            choices
                .templates
                .iter()
                .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
                .collect(),
        ),
        FieldRef::Step(_, StepField::Printer) => (
            "Choose a printer",
            choices
                .printers
                .iter()
                .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
                .collect(),
        ),
        _ => (
            "Choose a connection",
            choices
                .connections
                .iter()
                .map(|c| (c.alias.clone(), c.label.as_str().to_owned()))
                .collect(),
        ),
    };
    // Dynamic, so the body has an id a test can find (a static one lives in the template).
    let body_id = "fb-picker-body";
    rsx! {
        Dialog {
            id: "fb-picker",
            title: title.to_owned(),
            on_close,
            footer: rsx! {
                button {
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_close.call(()),
                    "Cancel"
                }
            },
            // Escape closes the picker (the native cancel event does too; both only close).
            div {
                id: "{body_id}",
                onkeydown: move |e| {
                    if e.key() == Key::Escape {
                        e.prevent_default();
                        on_close.call(());
                    }
                },
                if options.is_empty() {
                    p { "This computer has nothing to offer here." }
                }
                ul { class: "fb-picker-list",
                    for (at , (alias , label)) in options.into_iter().enumerate() {
                        li { key: "{at}",
                            button {
                                id: "fb-pick-{at}",
                                class: if alias == current { "text-button is-current" } else { "text-button" },
                                r#type: "button",
                                onclick: move |_| on_pick.call(alias.clone()),
                                "{shown(&label)}"
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---- the state-holding layer ----------------------------------------------------------------------

thread_local! {
    /// The last flow read in this session: when the service cannot be reached later, it stays
    /// readable.
    static LAST: RefCell<Option<reyin_editor_core::screens::automation::builder_api::FlowDocView>> =
        const { RefCell::new(None) };
}

/// Ask the service to check the draft again, one check at a time, until its answer is current.
pub(crate) async fn pump(api: Rc<dyn AutomationApi>, mut model: Signal<Option<BuilderModel>>) {
    loop {
        let job = model
            .write()
            .as_mut()
            .and_then(BuilderModel::begin_validation);
        let Some((at, draft)) = job else { break };
        let answer = api.flow_validate(&draft).await;
        if let Some(m) = model.write().as_mut() {
            m.finish_validation(at, answer);
        }
    }
}

/// Open the model for `target`.
pub(crate) async fn open(
    api: &Rc<dyn AutomationApi>,
    target: &BuilderTarget,
) -> Result<BuilderModel, reyin_editor_core::screens::ApiError> {
    let choices = api.choices().await;
    match target {
        BuilderTarget::New => Ok(BuilderModel::new_flow(choices?)),
        BuilderTarget::Open(id) | BuilderTarget::Duplicate(id) => {
            let got = api.flow_get(id).await;
            let view = match (got, choices.as_ref().err().cloned()) {
                (Ok(view), None) => view,
                (got, other) => {
                    let error = got.err().or(other).unwrap_or_else(|| {
                        reyin_editor_core::screens::ApiError::new(ApiErrorKind::Transport)
                    });
                    let kept = LAST.with(|last| last.borrow().clone());
                    return match kept {
                        Some(view)
                            if view.id == *id
                                && matches!(
                                    error.kind,
                                    ApiErrorKind::Transport
                                        | ApiErrorKind::Unavailable
                                        | ApiErrorKind::Permission
                                ) =>
                        {
                            let mut model =
                                BuilderModel::from_view(view, choices.unwrap_or_default());
                            model.go_offline();
                            Ok(model)
                        }
                        _ => Err(error),
                    };
                }
            };
            LAST.with(|last| *last.borrow_mut() = Some(view.clone()));
            let choices = choices?;
            Ok(match target {
                BuilderTarget::Duplicate(_) => {
                    let slug = choices.free_slug(id_text(&view));
                    BuilderModel::duplicate_of(view, &slug, choices)
                }
                _ => BuilderModel::from_view(view, choices),
            })
        }
    }
}

/// The text of a flow's id, for naming its copy.
fn id_text(view: &reyin_editor_core::screens::automation::builder_api::FlowDocView) -> &str {
    view.id.as_str()
}

/// One person action, as one call.
pub(crate) async fn handle(
    api: Rc<dyn AutomationApi>,
    mut model: Signal<Option<BuilderModel>>,
    event: BuilderEvent,
) {
    match event {
        BuilderEvent::Edit(edit) => {
            if let Some(m) = model.write().as_mut() {
                m.edit(edit);
            }
            pump(api, model).await;
        }
        BuilderEvent::LoadNewer => {
            if let Some(m) = model.write().as_mut() {
                m.load_newer();
            }
            pump(api, model).await;
        }
        BuilderEvent::KeepEditing => {
            if let Some(m) = model.write().as_mut() {
                m.keep_editing();
            }
        }
        BuilderEvent::Save => {
            let job = model.write().as_mut().and_then(BuilderModel::begin_save);
            let Some((draft, expected)) = job else { return };
            let result = api.flow_put(&draft, expected).await;
            if let Some(m) = model.write().as_mut() {
                m.finish_save(&draft, result);
            }
            pump(api, model).await;
        }
        BuilderEvent::TurnOn => {
            let flow = model.peek().as_ref().and_then(|m| m.flow.clone());
            let Some(flow) = flow else { return };
            let result = api.set_flow_enabled(&flow, true).await;
            if let Some(m) = model.write().as_mut() {
                match result {
                    Ok(()) => {
                        m.enabled = true;
                        m.notice = Some(BuilderNotice::Hub(HubNotice::TurnedOn));
                    }
                    Err(e) => m.notice = Some(BuilderNotice::Hub(HubNotice::for_error(&e))),
                }
            }
        }
        BuilderEvent::Close | BuilderEvent::Review => {}
    }
}

/// The builder of the installed host.
#[component]
pub(crate) fn FlowBuilder(
    target: BuilderTarget,
    on_close: EventHandler<()>,
    #[props(default)] on_review: Option<EventHandler<FlowId>>,
) -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    let model = use_signal(|| None::<BuilderModel>);
    let mut failure = use_signal(|| None::<ApiErrorKind>);
    let mut leaving = use_signal(|| false);
    let opening = {
        let api = api.clone();
        let target = target.clone();
        move || {
            let (api, target) = (api.clone(), target.clone());
            let mut model = model;
            spawn(async move {
                let Some(api) = api else { return };
                failure.set(None);
                match open(&api, &target).await {
                    Ok(opened) => {
                        *model.write() = Some(opened);
                        pump(api, model).await;
                    }
                    Err(error) => failure.set(Some(error.kind)),
                }
            });
        }
    };
    use_hook({
        let opening = opening.clone();
        move || opening()
    });
    let Some(api) = api else {
        return rsx! {};
    };
    if let Some(kind) = failure() {
        let again = opening.clone();
        return rsx! {
            section { class: "fb", "aria-label": "Flow builder",
                div { class: "hub-error", role: "alert",
                    p { "{kind.sentence()}" }
                    button {
                        class: "primary",
                        r#type: "button",
                        onclick: move |_| again(),
                        "Try again"
                    }
                    button {
                        class: "text-button",
                        r#type: "button",
                        onclick: move |_| on_close.call(()),
                        "Back to flows"
                    }
                }
            }
        };
    }
    let Some(snapshot) = model() else {
        return rsx! {
            p { class: "screen-note", role: "status", "Opening the flow\u{2026}" }
        };
    };
    let dirty = snapshot.dirty();
    let leave_body = "fb-leave-body";
    rsx! {
        BuilderView {
            model: snapshot,
            on_event: move |event| {
                if event == BuilderEvent::Close {
                    if dirty {
                        leaving.set(true);
                    } else {
                        on_close.call(());
                    }
                    return;
                }
                if event == BuilderEvent::Review {
                    if let (Some(review), Some(current)) = (on_review, model.peek().as_ref()) {
                        review.call(FlowId::new(current.draft().id.clone()));
                    }
                    return;
                }
                spawn(handle(api.clone(), model, event));
            },
        }
        if leaving() {
            Dialog {
                id: "fb-leave-dialog",
                title: "Leave without saving?".to_owned(),
                on_close: move |()| leaving.set(false),
                footer: rsx! {
                    button {
                        class: "text-button",
                        r#type: "button",
                        onclick: move |_| leaving.set(false),
                        "Keep editing"
                    }
                    button {
                        class: "primary",
                        r#type: "button",
                        onclick: move |_| {
                            leaving.set(false);
                            on_close.call(());
                        },
                        "Leave without saving"
                    }
                },
                div {
                    id: "{leave_body}",
                    onkeydown: move |e| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            leaving.set(false);
                        }
                    },
                    p { "Your changes to this flow are not saved." }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
