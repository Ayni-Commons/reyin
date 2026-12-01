//! Step 3 of the batch job on screen: match the columns to the label (mockup P-21).
//!
//! [`MapStepView`] draws a [`MapLoad`] and reports what the person did as a [`MapEvent`]. The
//! rows are a table (a variable, its column, how sure the host is, the fix); the column of a
//! variable is picked in a filterable listbox under its button (Arrow keys move, Enter picks, Escape
//! closes and gives the focus back to the button). Every name, sample and mapping name is a
//! `DisplayText`; every id and key on the page is an index, never text from the file or the
//! template. A secret variable's samples are masks, and no field of this screen can hold a secret:
//! the only text the person types here is a name for a saved mapping, a filter and "the same text on
//! every label", which the view-model refuses for a secret variable.
//!
//! Headings take focus when the screen or a panel appears (a step, a state, the saved mapping's
//! differences, a refused column), so a keyboard or screen reader person lands on what changed.

use super::FocusHeading;
use crate::ui::dialog::Dialog;
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::DataSummary;
use reyin_editor_core::screens::batch::map_step::{
    ColumnView, CopiesChoice, CopiesOffer, EditView, FixKind, LocaleChoice, LocaleQuestion,
    MapStep, MappingId, MappingStatus, MappingSummary, Panel, Problem, SampleCell, SaveForm,
    SaveNotice, VarKind, VariableRow,
};
use reyin_editor_core::screens::{ApiError, DisplayText};

/// What step 3 is doing. One value lives in a signal and is replaced as a whole, so the size of the
/// ready variant costs nothing worth a box.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum MapLoad {
    /// The proposal is being made.
    Loading,
    /// There is a mapping on screen.
    Ready(MapStep),
    /// The proposal failed; the error says why in a fixed sentence.
    Failed(ApiError),
}

impl MapLoad {
    /// A short stable name of the state, to key the heading by: it takes focus again when the state
    /// changes.
    fn key(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready(_) => "ready",
            Self::Failed(_) => "failed",
        }
    }
}

/// The open column picker of one variable.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PickerState {
    /// The variable's position.
    pub(crate) variable: usize,
    /// The filter typed.
    pub(crate) query: String,
    /// The columns shown (at most one page per request, added to by "Show more").
    pub(crate) items: Vec<ColumnView>,
    /// How many columns pass the filter, if known.
    pub(crate) total: Option<u64>,
    /// Whether another page exists.
    pub(crate) more: bool,
    /// Whether a page is being asked for.
    pub(crate) loading: bool,
}

/// What the person did on the screen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MapEvent {
    /// Back to step 2.
    Back,
    /// On to step 4.
    Next,
    /// Open the column picker of a variable.
    OpenPicker(usize),
    /// Close it.
    ClosePicker,
    /// The filter changed.
    PickerQuery(String),
    /// Another page of columns.
    PickerMore,
    /// A column was picked for a variable.
    Pick {
        /// The variable's position.
        variable: usize,
        /// The column's position.
        column: usize,
    },
    /// Any other edit of the mapping.
    Edit(EditView),
    /// Type a text that is the same on every label.
    SubmitDefault {
        /// The variable's position.
        variable: usize,
        /// The text.
        text: String,
    },
    /// Open the save dialog.
    OpenSave,
    /// The name in the save dialog changed.
    SaveName(String),
    /// Save (and replace when asked to).
    SaveSubmit {
        /// Whether to replace a saved mapping of the same name.
        replace: bool,
    },
    /// Close the save dialog.
    SaveCancel,
    /// A saved mapping was chosen in the list: show its differences.
    ChooseSaved(MappingId),
    /// Another page of the saved mappings.
    SavedMore,
    /// Apply the saved mapping whose differences are shown.
    ApplySaved(MappingId),
    /// Keep the mapping as it is; close the differences.
    KeepMine,
    /// Ask for the proposal again.
    Retry,
}

/// The ids of the controls of the save dialog (interpolated constants: the keyboard tests find them
/// by id).
const SAVE_NAME_ID: &str = "map-save-name";
const SAVE_GO_ID: &str = "map-save-go";

/// The heading of a panel that appears over the mapping: it takes focus when it mounts. Its id is
/// a fixed name, one per panel.
#[component]
fn PanelTitle(id: &'static str, title: &'static str) -> Element {
    rsx! {
        h3 {
            id: "{id}",
            class: "batch-panel-title",
            tabindex: "-1",
            onmounted: move |e| {
                let heading = e.data();
                spawn(async move {
                    let _ = heading.set_focus(true).await;
                });
            },
            "{title}"
        }
    }
}

fn kind_line(row: &VariableRow) -> String {
    format!(
        "{}, {}",
        if row.required { "Required" } else { "Optional" },
        row.kind.label()
    )
}

/// The samples of a column, comma separated; masks stay masks.
#[component]
fn Samples(samples: Vec<SampleCell>) -> Element {
    rsx! {
        span { class: "map-samples",
            for (i, sample) in samples.iter().enumerate() {
                span { key: "{i}", class: if sample.is_masked() { "map-sample masked" } else { "map-sample" },
                    if i > 0 {
                        ", "
                    }
                    "{sample.text()}"
                }
            }
        }
    }
}

/// The listbox of columns under a variable's button.
#[component]
fn ColumnPicker(variable: usize, state: PickerState, on_event: EventHandler<MapEvent>) -> Element {
    let count = state.items.len();
    let mut active = use_signal(|| 0usize);
    let current = active().min(count.saturating_sub(1));
    let picked = state.items.get(current).map(|c| c.index);
    rsx! {
        div { class: "map-picker",
            input {
                id: "map-filter-{variable}",
                class: "map-filter",
                r#type: "text",
                role: "combobox",
                "aria-label": "Filter the columns",
                "aria-expanded": "true",
                "aria-controls": "map-list-{variable}",
                "aria-activedescendant": "map-opt-{variable}-{current}",
                autocomplete: "off",
                value: "{state.query}",
                placeholder: "Type to filter",
                onmounted: move |e| {
                    let input = e.data();
                    spawn(async move {
                        let _ = input.set_focus(true).await;
                    });
                },
                oninput: move |e| {
                    active.set(0);
                    on_event.call(MapEvent::PickerQuery(e.value()));
                },
                onkeydown: move |e| {
                    match e.key() {
                        Key::ArrowDown => {
                            e.prevent_default();
                            active.set((current + 1).min(count.saturating_sub(1)));
                        }
                        Key::ArrowUp => {
                            e.prevent_default();
                            active.set(current.saturating_sub(1));
                        }
                        Key::Enter => {
                            e.prevent_default();
                            if let Some(column) = picked {
                                on_event.call(MapEvent::Pick { variable, column });
                            }
                        }
                        Key::Escape => {
                            e.prevent_default();
                            on_event.call(MapEvent::ClosePicker);
                        }
                        _ => {}
                    }
                },
            }
            div {
                id: "map-list-{variable}",
                class: "map-columns",
                role: "listbox",
                "aria-label": "Columns of your file",
                for (i, column) in state.items.iter().cloned().enumerate() {
                    div {
                        key: "{i}",
                        id: "map-opt-{variable}-{i}",
                        class: if current == i { "map-option active" } else { "map-option" },
                        role: "option",
                        "aria-selected": "{current == i}",
                        onclick: move |_| on_event.call(MapEvent::Pick { variable, column: column.index }),
                        span { class: "batch-name", "{column.name}" }
                        span { class: "batch-muted", "{column.kind.label()}" }
                        Samples { samples: column.samples().to_vec() }
                        if column.used_by.is_some() {
                            span { class: "batch-muted", "In use" }
                        }
                    }
                }
            }
            if state.items.is_empty() && !state.loading {
                p { class: "batch-muted", role: "status", "No column has that in its name." }
            }
            div { class: "batch-actions",
                if state.more {
                    button { class: "btn", id: "map-more-{variable}", r#type: "button", disabled: state.loading, onclick: move |_| on_event.call(MapEvent::PickerMore), "Show more columns" }
                }
                button { class: "btn", id: "map-close-{variable}", r#type: "button", onclick: move |_| on_event.call(MapEvent::ClosePicker), "Close" }
            }
            if let Some(total) = state.total {
                p { class: "batch-muted", "Showing {count} of {total}" }
            }
        }
    }
}

/// The problems of a row and what can be done about them.
#[component]
fn Fixes(
    row: VariableRow,
    on_event: EventHandler<MapEvent>,
    on_pick: EventHandler<usize>,
) -> Element {
    let variable = row.index;
    let mut typing = use_signal(|| false);
    let mut typed = use_signal(String::new);
    let problems = row.problems.clone();
    let fixes: Vec<FixKind> = {
        let mut all: Vec<FixKind> = Vec::new();
        for p in &problems {
            for f in p.kind.fixes() {
                if !all.contains(f) {
                    all.push(*f);
                }
            }
        }
        all
    };
    let wrong_column = problems.iter().find_map(|p| p.column);
    let optional = !row.required;
    rsx! {
        div { class: "map-fix",
            if problems.is_empty() && row.default_text.is_none() && !row.is_secret() {
                span { class: "batch-muted", "Nothing to fix" }
            }
            for (i, problem) in problems.iter().enumerate() {
                ProblemNote { key: "{i}", problem: problem.clone() }
            }
            if row.is_secret() {
                details { class: "batch-details",
                    summary { "Hidden everywhere. What does this mean?" }
                    p { class: "batch-muted",
                        "The values of this column are never shown after this screen, never written to logs, and are not kept if Reyin restarts."
                    }
                }
            }
            if row.default_text.is_some() {
                button {
                    class: "btn",
                    id: "map-remove-text-{variable}",
                    r#type: "button",
                    onclick: move |_| on_event.call(MapEvent::Edit(EditView::SetDefault { variable, text: None })),
                    "Remove the text"
                }
            }
            div { class: "batch-actions",
                for fix in fixes.iter().copied() {
                    match fix {
                        FixKind::AnotherColumn => rsx! {
                            button { class: "btn", id: "map-fix-column-{variable}", r#type: "button", onclick: move |_| on_pick.call(variable), "{fix.label()}" }
                        },
                        FixKind::LeaveEmpty if optional => rsx! {
                            button { class: "btn", id: "map-fix-empty-{variable}", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::Unbind { variable })), "{fix.label()}" }
                        },
                        FixKind::SameText if !row.is_secret() => rsx! {
                            button { class: "btn", id: "map-fix-text-{variable}", r#type: "button", "aria-expanded": "{typing()}", onclick: move |_| typing.set(!typing()), "{fix.label()}" }
                        },
                        FixKind::TreatAsText => match wrong_column {
                            Some(column) => rsx! {
                                button { class: "btn", id: "map-fix-astext-{variable}", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::BindAsText { variable, column })), "{fix.label()}" }
                            },
                            None => rsx! {},
                        },
                        FixKind::ColumnLocale => rsx! {
                            select {
                                id: "map-fix-locale-{variable}",
                                class: "batch-select",
                                "aria-label": "How the values are written",
                                onchange: move |e| {
                                    if let Some(locale) = e.value().parse::<usize>().ok().and_then(|n| LocaleChoice::CONCRETE.get(n)) {
                                        on_event.call(MapEvent::Edit(EditView::SetLocale { variable, locale: Some(*locale) }));
                                    }
                                },
                                option { value: "", selected: true, disabled: true, "Say how the values are written" }
                                for (n, locale) in LocaleChoice::CONCRETE.iter().enumerate() {
                                    option { key: "{n}", value: "{n}", "{locale.label()}" }
                                }
                            }
                        },
                        _ => rsx! {},
                    }
                }
            }
            if typing() && !row.is_secret() {
                div { class: "map-typed",
                    label { r#for: "map-text-{variable}", class: "batch-muted", "Text for every label" }
                    input {
                        id: "map-text-{variable}",
                        class: "map-filter",
                        r#type: "text",
                        value: "{typed}",
                        oninput: move |e| typed.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter {
                                e.prevent_default();
                                on_event.call(MapEvent::SubmitDefault { variable, text: typed() });
                            }
                        },
                    }
                    button {
                        class: "btn primary",
                        id: "map-use-text-{variable}",
                        r#type: "button",
                        onclick: move |_| on_event.call(MapEvent::SubmitDefault { variable, text: typed() }),
                        "Use this text"
                    }
                    if row.kind == VarKind::Number {
                        p { class: "batch-muted", id: "map-text-help-{variable}",
                            "Write a number with a point, like 1.5. A comma is not accepted."
                        }
                    }
                }
            }
        }
    }
}

/// One problem: the sentence, a detail, and why and how in a disclosure.
#[component]
fn ProblemNote(problem: Problem) -> Element {
    rsx! {
        div { class: if problem.blocking { "map-problem blocking" } else { "map-problem" },
            p { class: "batch-banner-text", "{problem.kind.sentence()}" }
            if let Some(detail) = &problem.detail {
                p { class: "batch-muted", "{detail}" }
            }
            details { class: "batch-details",
                summary { "Why? What can I do?" }
                p { class: "batch-muted", "{problem.kind.cause()}" }
                p { class: "batch-muted", "{problem.kind.fix_text()}" }
            }
        }
    }
}

/// One row of the table.
#[component]
fn VariableRowView(
    row: VariableRow,
    picker: Option<PickerState>,
    on_event: EventHandler<MapEvent>,
) -> Element {
    let variable = row.index;
    let button = use_signal(|| None::<std::rc::Rc<MountedData>>);
    let open = picker.is_some();
    let needs_column = row.needs_column();
    let column_text = row.bound.as_ref().map(|b| b.name.clone());
    let on_pick = move |v: usize| on_event.call(MapEvent::OpenPicker(v));
    // Closing or picking gives the focus back to the button that opened the list.
    let give_back = move |event: MapEvent| {
        // After a pick, a close or a fix the focus goes back to this row's column button (the
        // fix button that was pressed is gone).
        let close = matches!(
            event,
            MapEvent::ClosePicker
                | MapEvent::Pick { .. }
                | MapEvent::Edit(_)
                | MapEvent::SubmitDefault { .. }
        );
        on_event.call(event);
        if close && let Some(mounted) = button.peek().clone() {
            spawn(async move {
                let _ = mounted.set_focus(true).await;
            });
        }
    };
    rsx! {
        tr { class: if row.is_blocked() { "map-row blocked" } else { "map-row" },
            th { scope: "row", class: "map-variable",
                span { class: "batch-name", "{row.name}" }
                span { class: "batch-muted", "{kind_line(&row)}" }
                if row.is_secret() {
                    span { class: "batch-badge", "Secret" }
                }
            }
            td { class: "map-column",
                if needs_column {
                    button {
                        class: "btn map-column-button",
                        id: "map-col-{variable}",
                        r#type: "button",
                        "aria-haspopup": "listbox",
                        "aria-expanded": "{open}",
                        onmounted: move |e| {
                            let mut slot = button;
                            slot.set(Some(e.data()));
                        },
                        onclick: move |_| {
                            if open {
                                give_back(MapEvent::ClosePicker);
                            } else {
                                on_event.call(MapEvent::OpenPicker(variable));
                            }
                        },
                        if let Some(name) = column_text {
                            "{name} \u{25be}"
                        } else if row.default_text.is_some() {
                            "Same text on every label \u{25be}"
                        } else {
                            "Choose a column \u{25be}"
                        }
                    }
                    if let Some(text) = &row.default_text {
                        p { class: "batch-muted", "{text}" }
                    } else if row.bound.is_some() {
                        Samples { samples: row.samples().to_vec() }
                    }
                    if row.is_secret() && row.bound.is_some() {
                        p { class: "batch-muted", "The values are hidden on screen." }
                    }
                    if let Some(state) = picker {
                        ColumnPicker { variable, state, on_event: give_back }
                    }
                } else if row.kind == VarKind::Counter {
                    span { class: "batch-muted", "Filled in by the label" }
                } else {
                    span { class: "batch-muted", "Not filled from a column" }
                }
            }
            td { class: "map-sure",
                if needs_column {
                    span { class: "batch-badge", "{row.confidence.label()}" }
                    p { class: "batch-muted", "{row.confidence_reason()}" }
                }
            }
            td { class: "map-fixes",
                Fixes { row: row.clone(), on_event: give_back, on_pick }
            }
        }
    }
}

/// The question about how dates or numbers are written (P-21 state 4).
#[component]
fn LocalePanel(question: LocaleQuestion, on_event: EventHandler<MapEvent>) -> Element {
    let auto = question.request_auto();
    rsx! {
        div { class: "batch-banner warning", role: "group", "aria-label": "How the values are written",
            p { class: "batch-banner-text", "{question.sentence()}" }
            div { class: "batch-actions",
                for (i, reading) in question.readings.iter().enumerate() {
                    if let Some(answer) = question.answer(i) {
                        button {
                            key: "{i}",
                            class: "btn",
                            id: "map-locale-{i}",
                            r#type: "button",
                            onclick: move |_| on_event.call(MapEvent::Edit(answer.clone())),
                            span { class: "batch-name", "{reading.kind.label()}" }
                            span { class: "batch-muted", " {reading.example} means {reading.meaning}" }
                        }
                    }
                }
            }
            button {
                class: "text-button",
                id: "map-locale-auto",
                r#type: "button",
                onclick: move |_| on_event.call(MapEvent::Edit(auto.clone())),
                "Let Reyin work it out for each value (it warns when it is not sure)"
            }
        }
    }
}

/// The question about a column that looks like a number of copies (P-21 state 6).
#[component]
fn CopiesPanel(offer: CopiesOffer, on_event: EventHandler<MapEvent>) -> Element {
    let column = offer.column.index;
    rsx! {
        div { class: "batch-banner", role: "group", "aria-label": "Number of copies",
            match offer.choice {
                CopiesChoice::Undecided => rsx! {
                    p { class: "batch-banner-text", "{offer.sentence()}" }
                    if let Some(total) = offer.total_sentence() {
                        p { class: "batch-muted", "{total}" }
                    }
                    div { class: "batch-actions",
                        button { class: "btn primary", id: "map-copies-use", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::UseCopies { column: Some(column) })), "Use {offer.column.name} as copies per row" }
                        button { class: "btn", id: "map-copies-no", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::IgnoreColumn { column })), "No, ignore it" }
                    }
                },
                CopiesChoice::Use => rsx! {
                    p { class: "batch-banner-text", "{offer.column.name} is used as the number of copies per row." }
                    if let Some(total) = offer.total_sentence() {
                        p { class: "batch-muted", "{total}" }
                    }
                    button { class: "btn", id: "map-copies-stop", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::UseCopies { column: None })), "Stop using it" }
                },
                CopiesChoice::Ignore => rsx! {
                    p { class: "batch-banner-text", "{offer.column.name} is ignored." }
                    button { class: "btn", id: "map-copies-back", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::UseCopies { column: Some(column) })), "Use it as copies per row" }
                },
            }
        }
    }
}

/// The differences of a saved mapping, shown before it is applied (P-21 state 9).
#[component]
fn DiffPanel(
    id: MappingId,
    diff: reyin_editor_core::screens::batch::map_step::MappingDiff,
    on_event: EventHandler<MapEvent>,
) -> Element {
    rsx! {
        div { class: "batch-banner warning", role: "group", "aria-label": "Saved mapping",
            PanelTitle { id: "map-diff-title", title: "Check this saved mapping before it is applied" }
            if diff.total() == 0 {
                p { class: "batch-banner-text", "The saved mapping matches what Reyin found. Nothing would change." }
            } else {
                p { class: "batch-banner-text",
                    "Applying it would change {diff.total()} variable(s). Check the differences before you decide."
                }
                div { class: "batch-table-wrap",
                    table { class: "batch-table",
                        thead {
                            tr {
                                th { scope: "col", "Variable" }
                                th { scope: "col", "When you saved it" }
                                th { scope: "col", "Now" }
                            }
                        }
                        tbody {
                            for (i, line) in diff.shown().iter().enumerate() {
                                tr { key: "{i}",
                                    th { scope: "row", "{line.variable}" }
                                    td {
                                        if let Some(saved) = &line.saved {
                                            "{saved}"
                                        } else {
                                            "(none)"
                                        }
                                    }
                                    td {
                                        if let Some(now) = &line.now {
                                            "{now}"
                                        } else {
                                            "(none)"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(more) = diff.more_sentence() {
                    p { class: "batch-muted", "{more}" }
                }
            }
            div { class: "batch-actions",
                button { class: "btn primary", id: "map-apply-saved", r#type: "button", onclick: move |_| on_event.call(MapEvent::ApplySaved(id)), "Apply the saved mapping" }
                button { class: "btn", id: "map-keep-mine", r#type: "button", onclick: move |_| on_event.call(MapEvent::KeepMine), "Keep what I have" }
            }
        }
    }
}

/// The save dialog (P-21 state 8).
#[component]
fn SaveDialog(
    form: SaveForm,
    template: DisplayText,
    shape: String,
    on_event: EventHandler<MapEvent>,
) -> Element {
    let exists = matches!(form.notice, Some(SaveNotice::Exists(_)));
    rsx! {
        Dialog {
            id: "map-save",
            title: "Save this mapping".to_owned(),
            on_close: move |()| on_event.call(MapEvent::SaveCancel),
            footer: rsx! {
                button { class: "btn", id: "map-save-cancel", r#type: "button", onclick: move |_| on_event.call(MapEvent::SaveCancel), "Cancel" }
                button {
                    class: "btn primary",
                    id: "{SAVE_GO_ID}",
                    r#type: "button",
                    onclick: move |_| on_event.call(MapEvent::SaveSubmit { replace: exists }),
                    if exists { "Replace the saved mapping" } else { "Save mapping" }
                }
            },
            div { class: "map-save",
                label { r#for: "map-save-name", class: "field-label", "Name" }
                input {
                    id: "{SAVE_NAME_ID}",
                    class: "map-filter",
                    r#type: "text",
                    value: "{form.name}",
                    onmounted: move |e| {
                        let input = e.data();
                        spawn(async move {
                            let _ = input.set_focus(true).await;
                        });
                    },
                    oninput: move |e| on_event.call(MapEvent::SaveName(e.value())),
                    onkeydown: move |e| {
                        // Enter saves; it never replaces by itself: that is the button's job.
                        if e.key() == Key::Enter {
                            e.prevent_default();
                            if !exists {
                                on_event.call(MapEvent::SaveSubmit { replace: false });
                            }
                        }
                    },
                }
                if let Some(notice) = &form.notice {
                    p { class: "batch-banner-text", role: "alert", "{notice.sentence()}" }
                }
                p { class: "batch-muted", "Template: {template}" }
                p { class: "batch-muted", "File shape: {shape}" }
                p { class: "batch-muted", "Kept on: this computer only" }
                p { class: "batch-muted",
                    "Saved mappings live in their own list, apart from your templates. Secret values are never saved."
                }
            }
        }
    }
}

/// The saved mappings drop-down and the save button.
#[component]
fn SavedControls(
    saved: Vec<MappingSummary>,
    total: Option<u64>,
    failed: bool,
    diff_open: bool,
    on_event: EventHandler<MapEvent>,
) -> Element {
    let readable: Vec<MappingSummary> = saved
        .iter()
        .filter(|m| m.status == MappingStatus::Readable)
        .cloned()
        .collect();
    let damaged = saved.len() - readable.len();
    let shown = saved.len() as u64;
    let more = total.filter(|t| *t > shown);
    let choices = saved.clone();
    rsx! {
        div { class: "batch-panel", role: "group", "aria-label": "Saved mappings",
            h3 { class: "batch-panel-title", "Saved mappings" }
            // The drop-down is made again when the differences open or close, so it goes back to
            // "None" and the same entry can be chosen again after "Keep what I have".
            for reset in [diff_open] {
                div { key: "{reset}", class: "batch-choice",
                    label { r#for: "map-saved", class: "batch-choice-label", "Use a saved mapping" }
                    select {
                        id: "map-saved",
                        class: "batch-select",
                        onchange: {
                            let choices = choices.clone();
                            move |e| {
                                if let Some(entry) = e.value().parse::<usize>().ok().and_then(|n| readable_at(&choices, n)) {
                                    on_event.call(MapEvent::ChooseSaved(entry.id));
                                }
                            }
                        },
                        option { value: "", selected: true, "None" }
                        for (i, entry) in readable.iter().enumerate() {
                            option { key: "{i}", value: "{i}", "{entry.name}" }
                        }
                    }
                }
            }
            if failed {
                p { class: "batch-banner danger", role: "alert", "Reyin could not read the saved mappings." }
            }
            if damaged > 0 {
                p { class: "batch-muted", "{damaged} saved mapping(s) could not be read and were left out." }
            }
            if let Some(total) = more {
                p { class: "batch-muted", role: "status", "Showing {shown} of {total} saved mappings" }
                button { class: "btn", id: "map-saved-more", r#type: "button", onclick: move |_| on_event.call(MapEvent::SavedMore), "Show more saved mappings" }
            }
            div { class: "batch-actions",
                button { class: "btn", id: "map-save-open", r#type: "button", onclick: move |_| on_event.call(MapEvent::OpenSave), "Save this mapping\u{2026}" }
            }
        }
    }
}

/// The `n`-th readable saved mapping.
fn readable_at(saved: &[MappingSummary], n: usize) -> Option<MappingSummary> {
    saved
        .iter()
        .filter(|m| m.status == MappingStatus::Readable)
        .nth(n)
        .cloned()
}

/// Step 3.
#[component]
pub(crate) fn MapStepView(
    file: DataSummary,
    template: DisplayText,
    load: MapLoad,
    on_event: EventHandler<MapEvent>,
    #[props(default)] picker: Option<PickerState>,
    #[props(default)] saved: Vec<MappingSummary>,
    #[props(default)] saved_total: Option<u64>,
    #[props(default)] saved_failed: bool,
    #[props(default)] notice: Option<&'static str>,
) -> Element {
    let (can_continue, blocker) = match &load {
        MapLoad::Ready(step) => (step.can_continue(), step.continue_blocker()),
        MapLoad::Loading => (
            false,
            Some(DisplayText::fixed_sentence("Matching the columns\u{2026}")),
        ),
        MapLoad::Failed(_) => (false, None),
    };
    let shape = {
        let names: Vec<&str> = file
            .columns
            .iter()
            .take(3)
            .map(DisplayText::as_str)
            .collect();
        let more = if file.columns.len() > 3 {
            ", \u{2026}"
        } else {
            ""
        };
        format!("{} columns: {}{more}", file.columns.len(), names.join(", "))
    };
    rsx! {
        section { class: "batch-step", "aria-label": "Match columns to the label",
            div { class: "batch-heading",
                for heading_key in [load.key()] {
                    FocusHeading { key: "{heading_key}", title: "Match columns to the label" }
                }
                span { class: "batch-step-note", "Step 3 of 5. Rows with problems are counted in the next step." }
            }
            div { class: "batch-file",
                span { class: "batch-badge", "{file.format.label()}" }
                span { class: "batch-name", "{file.file_name}" }
                span { class: "batch-muted", "{file.facts_line()} \u{b7} template: {template}" }
            }
            if let Some(text) = notice {
                p { class: "batch-banner danger", role: "alert", "{text}" }
            }
            match &load {
                MapLoad::Loading => rsx! {
                    p { class: "batch-banner", role: "status", "Matching the columns to the label\u{2026}" }
                },
                MapLoad::Failed(error) => rsx! {
                    div { class: "batch-banner danger", role: "alert",
                        p { class: "batch-banner-text", "{error.message}" }
                        button { class: "btn", id: "map-retry", r#type: "button", onclick: move |_| on_event.call(MapEvent::Retry), "Try again" }
                    }
                },
                MapLoad::Ready(step) => {
                    let view = step.view();
                    rsx! {
                        p { class: "batch-muted", role: "status",
                            "{step.summary_line()}"
                            if let Some(problem) = step.headline_problem() {
                                " \u{b7} {problem}"
                            }
                            if view.unused_columns > 0 {
                                " \u{b7} {view.unused_columns} column(s) not used"
                            }
                        }
                        if let Some(name) = &view.applied {
                            p { class: "batch-banner", role: "status", "Saved mapping applied: {name}" }
                        }
                        if let Some(note) = &view.duplicate_headers {
                            p { class: "batch-banner warning", role: "status", "{note.sentence()}" }
                        }
                        if view.has_secret() {
                            p { class: "batch-banner", role: "status",
                                "This label has a secret variable. Its values are never shown after this screen, never written to logs, and are not kept if Reyin restarts. If Reyin restarts during printing, you start the batch again from the file."
                            }
                        }
                        if let Some(rejected) = &view.rejected {
                            div { class: "batch-banner danger", role: "alert",
                                PanelTitle { id: "map-rejected-title", title: "That column does not fit" }
                                p { class: "batch-banner-text",
                                    "{rejected.column.name} holds the wrong kind of data for this variable. Nothing was changed."
                                }
                                {
                                    let (variable, column) = (rejected.variable, rejected.column.index);
                                    rsx! {
                                        div { class: "batch-actions",
                                            button { class: "btn", id: "map-rejected-astext", r#type: "button", onclick: move |_| on_event.call(MapEvent::Edit(EditView::BindAsText { variable, column })), "Read it as text" }
                                            button { class: "btn", id: "map-rejected-another", r#type: "button", onclick: move |_| on_event.call(MapEvent::OpenPicker(variable)), "Choose another column" }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(question) = &view.locale_question {
                            LocalePanel { question: question.clone(), on_event }
                        }
                        if let Some(offer) = &view.copies {
                            CopiesPanel { offer: offer.clone(), on_event }
                        }
                        if let Panel::Diff { id, diff } = step.panel() {
                            DiffPanel { id: *id, diff: diff.clone(), on_event }
                        }
                        div { class: "batch-table-wrap",
                            table { class: "batch-table map-table",
                                thead {
                                    tr {
                                        th { scope: "col", "Label variable" }
                                        th { scope: "col", "Column in your file" }
                                        th { scope: "col", "How sure we are" }
                                        th { scope: "col", "Fix" }
                                    }
                                }
                                tbody {
                                    for row in view.variables.iter().cloned() {
                                        VariableRowView {
                                            key: "{row.index}",
                                            picker: picker.clone().filter(|p| p.variable == row.index),
                                            row,
                                            on_event,
                                        }
                                    }
                                }
                            }
                        }
                        SavedControls { saved: saved.clone(), total: saved_total, failed: saved_failed, diff_open: matches!(step.panel(), Panel::Diff { .. }), on_event }
                        if let Panel::Save(form) = step.panel() {
                            SaveDialog { form: form.clone(), template: template.clone(), shape: shape.clone(), on_event }
                        }
                    }
                }
            }
            div { class: "batch-foot",
                button { class: "btn", id: "map-back", r#type: "button", onclick: move |_| on_event.call(MapEvent::Back), "Back" }
                if let Some(blocker) = blocker {
                    span { class: "batch-muted", "{blocker}" }
                }
                button {
                    class: "btn primary",
                    id: "map-next",
                    r#type: "button",
                    disabled: !can_continue,
                    onclick: move |_| on_event.call(MapEvent::Next),
                    "Continue to preview"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
