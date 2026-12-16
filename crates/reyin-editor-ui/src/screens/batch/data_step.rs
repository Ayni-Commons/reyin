//! Step 1 of the batch job on screen: pick a data file and see how it was read (mockup P-19).
//!
//! [`DataStepView`] is a pure component: it draws a [`DataState`] and reports what the person did as
//! a [`DataEvent`]. The workspace ([`super::stepper`]) owns the state and talks to the host. Every
//! text from the file (its name, the column names, the cells) is a `DisplayText` and reaches the
//! page as a text node; nothing from a file is an id, a key, a class or an address (ids and keys are
//! indices). The file is chosen in the native open dialog: a dropped file only offers a button that
//! opens it with a hint.

use crate::screens::batch::FocusHeading;
use dioxus::prelude::*;
use reyin_editor_core::screens::DisplayText;
use reyin_editor_core::screens::batch::data_step::{
    DataLimits, DataState, DataSummary, DelimiterChoice, EncodingChoice, Failure, FormatChoice,
    HeaderChoice, LoadedKind, LoadedView, ReadChoices, Unsure, limits_text, size_text,
};

/// The id of the reading section (an interpolated constant: the keyboard test finds it by its id).
const READING_ID: &str = "data-reading";
/// The id of the Cancel button of the reading state (found by id in the focus test).
const CANCEL_ID: &str = "data-cancel";
/// The most columns the table of first rows shows; the rest are counted.
pub(crate) const SHOWN_COLUMNS: usize = 12;

/// What the person did on the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DataEvent {
    /// "Choose a file": open the native dialog.
    Choose,
    /// "Choose the file you dropped": open the native dialog with the dropped file as a hint.
    ChooseDropped,
    /// "Try with sample data": use the sample of the `n`-th template of the sample list (`library::sample_presets`).
    Sample(usize),
    /// Stop reading.
    Cancel,
    /// Read the same file again with other choices.
    Choices(ReadChoices),
    /// The column names row is right.
    ConfirmHeader,
    /// The reading (encoding, separator) is right.
    ConfirmReading,
    /// Show the next page of rows.
    MoreRows,
    /// Read the file again (it changed on disk).
    Reload,
    /// Keep what is shown (the file changed on disk).
    Keep,
    /// Go on to step 2.
    Next,
}

/// "Try with sample data": a template to pick and a button, for a first look without a file.
#[component]
fn TrySample(on_event: EventHandler<DataEvent>) -> Element {
    let names = use_hook(|| {
        reyin_editor_core::library::sample_presets()
            .into_iter()
            .map(|preset| preset.name)
            .collect::<Vec<_>>()
    });
    let mut picked = use_signal(|| 0usize);
    rsx! {
        div { class: "batch-panel", role: "group", "aria-labelledby": "data-sample-title",
            h3 { class: "batch-panel-title", id: "data-sample-title", "No file yet?" }
            p { class: "batch-muted", "Try the batch job with sample data that comes with a template." }
            div { class: "batch-choice",
                label { r#for: "data-sample-template", class: "batch-choice-label", "Template" }
                select {
                    id: "data-sample-template",
                    class: "batch-select",
                    onchange: move |e| {
                        if let Ok(index) = e.value().parse::<usize>() {
                            picked.set(index);
                        }
                    },
                    for (i, name) in names.iter().enumerate() {
                        option { key: "{i}", value: "{i}", selected: i == picked(), "{name}" }
                    }
                }
            }
            div { class: "batch-actions",
                button { class: "btn", id: "data-sample", r#type: "button", onclick: move |_| on_event.call(DataEvent::Sample(picked())), "Try with sample data" }
            }
        }
    }
}

/// The banner of a file dropped while something else is on screen: the drop opened nothing, so the
/// screen offers the native dialog for it (and says nothing was read).
#[component]
pub(crate) fn DroppedBanner(name: DisplayText, on_choose: EventHandler<()>) -> Element {
    rsx! {
        div { class: "batch-banner", role: "status",
            p { class: "batch-banner-text",
                "You dropped "
                span { class: "batch-name", "{name}" }
                ". Nothing was read. Reyin opens its file picker so that you choose the file yourself."
            }
            div { class: "batch-actions",
                button { class: "btn", id: "data-choose-dropped", r#type: "button", onclick: move |_| on_choose.call(()), "Choose the file you dropped" }
            }
        }
    }
}

/// "Pick your data file" ... the heading block every state of the step starts with.
#[component]
fn StepHeading(
    title: &'static str,
    note: &'static str,
    #[props(default = true)] focus: bool,
) -> Element {
    rsx! {
        div { class: "batch-heading",
            FocusHeading { title, focus }
            span { class: "batch-step-note", "{note}" }
        }
    }
}

/// The panel that lists what can be read and the limits.
#[component]
fn FilesWeCanRead(formats: Vec<FormatChoice>) -> Element {
    rsx! {
        div { class: "batch-panel",
            h3 { class: "batch-panel-title", "Files we can read" }
            ul { class: "batch-list",
                for (i, format) in formats.iter().copied().enumerate() {
                    li { key: "{i}",
                        match format {
                            FormatChoice::Csv => "CSV (text with separators)",
                            FormatChoice::Tsv => "TSV (text with tabs)",
                            FormatChoice::Json => "JSON (a list of records)",
                            FormatChoice::Ndjson => "JSON lines (one record per line)",
                        }
                    }
                }
            }
            p { class: "batch-muted", "{limits_text()}" }
            p { class: "batch-muted",
                "Using Google Sheets or Excel? Download or save the sheet as CSV first, then choose it here."
            }
        }
    }
}

/// A labelled drop-down. `options[0]` is the first option; `on_pick` gets the index chosen.
#[component]
fn ChoiceSelect(
    id: &'static str,
    label: &'static str,
    options: Vec<&'static str>,
    selected: usize,
    on_pick: EventHandler<usize>,
) -> Element {
    rsx! {
        div { class: "batch-choice",
            label { r#for: "{id}", class: "batch-choice-label", "{label}" }
            select {
                id: "{id}",
                class: "batch-select",
                onchange: move |e| {
                    if let Ok(index) = e.value().parse::<usize>() {
                        on_pick.call(index);
                    }
                },
                for (i, text) in options.iter().copied().enumerate() {
                    option { key: "{i}", value: "{i}", selected: i == selected, "{text}" }
                }
            }
        }
    }
}

/// "How we read this file": file type, encoding, separator, column names.
#[component]
fn ReadSettings(
    format: FormatChoice,
    choices: ReadChoices,
    on_event: EventHandler<DataEvent>,
) -> Element {
    let formats: Vec<&'static str> = std::iter::once("Detect automatically")
        .chain(FormatChoice::ALL.iter().map(|f| f.label()))
        .collect();
    let format_at = choices
        .format
        .and_then(|f| FormatChoice::ALL.iter().position(|x| *x == f))
        .map_or(0, |i| i + 1);
    let encodings: Vec<&'static str> = std::iter::once("Detect automatically")
        .chain(EncodingChoice::ALL.iter().map(|e| e.label()))
        .collect();
    let encoding_at = choices
        .encoding
        .and_then(|e| EncodingChoice::ALL.iter().position(|x| *x == e))
        .map_or(0, |i| i + 1);
    let separators: Vec<&'static str> = std::iter::once("Detect automatically")
        .chain(DelimiterChoice::ALL.iter().map(|d| d.label()))
        .collect();
    let separator_at = choices
        .delimiter
        .and_then(|d| DelimiterChoice::ALL.iter().position(|x| *x == d))
        .map_or(0, |i| i + 1);
    let headers: Vec<&'static str> = HeaderChoice::ALL.iter().map(|h| h.label()).collect();
    let header_at = HeaderChoice::ALL
        .iter()
        .position(|h| *h == choices.header)
        .unwrap_or(0);
    rsx! {
        div { class: "batch-panel", role: "group", "aria-label": "How we read this file",
            h3 { class: "batch-panel-title", "How we read this file" }
            ChoiceSelect {
                id: "data-format",
                label: "File type",
                options: formats,
                selected: format_at,
                on_pick: move |i: usize| {
                    let mut next = choices;
                    next.format = i.checked_sub(1).and_then(|n| FormatChoice::ALL.get(n)).copied();
                    on_event.call(DataEvent::Choices(next));
                },
            }
            if format.is_delimited() {
                ChoiceSelect {
                    id: "data-encoding",
                    label: "Text encoding",
                    options: encodings,
                    selected: encoding_at,
                    on_pick: move |i: usize| {
                        let mut next = choices;
                        next.encoding = i.checked_sub(1).and_then(|n| EncodingChoice::ALL.get(n)).copied();
                        on_event.call(DataEvent::Choices(next));
                    },
                }
                ChoiceSelect {
                    id: "data-separator",
                    label: "Separator",
                    options: separators,
                    selected: separator_at,
                    on_pick: move |i: usize| {
                        let mut next = choices;
                        next.delimiter = i.checked_sub(1).and_then(|n| DelimiterChoice::ALL.get(n)).copied();
                        on_event.call(DataEvent::Choices(next));
                    },
                }
            }
            ChoiceSelect {
                id: "data-header",
                label: "Column names",
                options: headers,
                selected: header_at,
                on_pick: move |i: usize| {
                    let mut next = choices;
                    next.header = HeaderChoice::ALL.get(i).copied().unwrap_or_default();
                    on_event.call(DataEvent::Choices(next));
                },
            }
            p { class: "batch-muted", "Changing a setting reads the file again at once." }
        }
    }
}

/// The table of the first rows: the row number with its line, then the cells.
#[component]
fn RowsTable(
    summary: DataSummary,
    rows: Vec<reyin_editor_core::screens::batch::data_step::RowView>,
) -> Element {
    let shown = summary.columns.len().min(SHOWN_COLUMNS);
    rsx! {
        div { class: "batch-table-wrap", role: "region", "aria-label": "First rows of the file", tabindex: "0",
            table { class: "batch-table",
                thead {
                    tr {
                        th { scope: "col", "Row" }
                        for (i, name) in summary.columns.iter().take(shown).enumerate() {
                            th { key: "{i}", scope: "col", "{name}" }
                        }
                    }
                }
                tbody {
                    for (r, row) in rows.iter().enumerate() {
                        tr { key: "{r}",
                            th { scope: "row", class: "batch-rowno",
                                "{row.row_no}"
                                span { class: "batch-muted", " (line {row.line})" }
                            }
                            for (c, cell) in row.cells.iter().take(shown).enumerate() {
                                td { key: "{c}", "{cell}" }
                            }
                        }
                    }
                }
            }
        }
        if summary.columns.len() > shown {
            p { class: "batch-muted",
                "Showing the first {shown} of {summary.columns.len()} columns."
            }
        }
    }
}

/// The notice of a loaded file that needs something from the person, if any.
#[component]
fn LoadedNotice(view: LoadedView, on_event: EventHandler<DataEvent>) -> Element {
    match view.kind {
        LoadedKind::Changed => rsx! {
            div { class: "batch-banner warning", role: "status",
                p { class: "batch-banner-text",
                    "This file changed on your computer. You are looking at the older copy."
                }
                div { class: "batch-actions",
                    button { class: "btn primary", r#type: "button", onclick: move |_| on_event.call(DataEvent::Reload), "Reload the file" }
                    button { class: "btn", r#type: "button", onclick: move |_| on_event.call(DataEvent::Keep), "Keep what I have" }
                }
            }
        },
        LoadedKind::Unsure(unsure) => rsx! {
            div { class: "batch-banner warning", role: "status",
                p { class: "batch-banner-text",
                    match unsure {
                        Unsure::Encoding => "Some letters may look wrong. The file may use a different text encoding. Pick the one that shows your names correctly, or confirm that it looks right.",
                        Unsure::Separator => "Everything landed in one column. The file may use another separator. Pick the right one, or confirm that it looks right.",
                    }
                }
                div { class: "batch-actions",
                    button { class: "btn", r#type: "button", onclick: move |_| on_event.call(DataEvent::ConfirmReading), "This looks right" }
                }
            }
        },
        LoadedKind::HeaderFound => rsx! {
            div { class: "batch-banner warning", role: "status",
                p { class: "batch-banner-text",
                    if let Some(sentence) = view.summary.header_sentence() {
                        "{sentence}"
                    } else {
                        "Check where the column names are."
                    }
                }
                div { class: "batch-actions",
                    button { class: "btn primary", r#type: "button", onclick: move |_| on_event.call(DataEvent::ConfirmHeader), "Use this" }
                }
            }
        },
        LoadedKind::Notes => rsx! {
            div { class: "batch-banner", role: "note",
                h3 { class: "batch-panel-title", "Things to know about this file" }
                ul { class: "batch-list",
                    for (i, note) in view.summary.notes.iter().enumerate() {
                        li { key: "{i}", "{note.sentence()}" }
                    }
                }
            }
        },
        LoadedKind::Large => rsx! {
            p { class: "batch-muted",
                "This is a large file. Rows load as you ask for more, up to a limit; the whole file is never drawn at once."
            }
        },
        LoadedKind::Plain => rsx! {},
    }
}

/// The failure states: cannot read, over a limit, type not supported, empty file.
#[component]
fn FailedView(
    failure: Failure,
    formats: Vec<FormatChoice>,
    on_event: EventHandler<DataEvent>,
) -> Element {
    rsx! {
        div { class: "batch-heading",
            FocusHeading { title: failure.heading() }
            span { class: "batch-step-note", "Step 1 of 5." }
        }
        div { class: "batch-banner danger", role: "alert",
            p { class: "batch-banner-text", "{failure.sentence()}" }
            p { class: "batch-banner-text", "{failure.cause()}" }
            p { class: "batch-banner-text",
                strong { "What to do: " }
                "{failure.fix()}"
            }
            div { class: "batch-actions",
                button { class: "btn primary", id: "data-choose", r#type: "button", onclick: move |_| on_event.call(DataEvent::Choose), "Choose another file" }
            }
            details { class: "batch-details",
                summary { "Details" }
                p { class: "batch-muted", "{failure.details()}" }
            }
        }
        FilesWeCanRead { formats }
    }
}

/// Step 1.
#[component]
pub(crate) fn DataStepView(
    state: DataState,
    choices: ReadChoices,
    on_event: EventHandler<DataEvent>,
    /// A file dropped while a file or an error is on screen.
    #[props(default)]
    dropped: Option<DisplayText>,
) -> Element {
    let blocker = state.continue_blocker();
    let can_continue = state.can_continue();
    let body = match &state {
        DataState::Empty { formats } => rsx! {
            StepHeading { title: "Pick your data file", note: "Step 1 of 5. Each row of the file becomes one label." }
            div { class: "batch-two",
                div { class: "batch-drop",
                    div { class: "batch-drop-big", "Drop a data file on this window" }
                    span { class: "batch-muted", "or" }
                    button { class: "btn primary", id: "data-choose", r#type: "button", onclick: move |_| on_event.call(DataEvent::Choose), "Choose a file" }
                }
                div { class: "batch-side",
                    FilesWeCanRead { formats: formats.clone() }
                    TrySample { on_event }
                }
            }
        },
        DataState::Dropped { name } => rsx! {
            StepHeading { title: "Choose the file you dropped", note: "Step 1 of 5." }
            div { class: "batch-banner", role: "status",
                p { class: "batch-banner-text",
                    "You dropped "
                    span { class: "batch-name", "{name}" }
                    ". Reyin opens its file picker so that you choose the file yourself; nothing is read until you do."
                }
                div { class: "batch-actions",
                    button { class: "btn primary", id: "data-choose-dropped", r#type: "button", onclick: move |_| on_event.call(DataEvent::ChooseDropped), "Choose the file you dropped" }
                    button { class: "btn", r#type: "button", onclick: move |_| on_event.call(DataEvent::Choose), "Choose a different file" }
                }
            }
        },
        DataState::Dragging => rsx! {
            StepHeading { title: "Pick your data file", note: "Step 1 of 5." }
            div { class: "batch-drop dragging", role: "status",
                div { class: "batch-drop-big", "Release to choose the file" }
                span { class: "batch-muted", "Drop it anywhere in this window. You confirm the file in the next window." }
            }
        },
        DataState::Reading { name, size_bytes } => rsx! {
            section {
                id: "{READING_ID}",
                class: "batch-reading",
                "aria-label": "Reading your file",
                onkeydown: move |e| {
                    if e.key() == Key::Escape {
                        on_event.call(DataEvent::Cancel);
                    }
                },
                StepHeading { title: "Reading your file", note: "Step 1 of 5.", focus: false }
                div { class: "batch-banner", role: "status",
                    p { class: "batch-banner-text",
                        span { class: "batch-name", "{name}" }
                        if let Some(bytes) = size_bytes {
                            " \u{b7} {size_text(*bytes)} of {size_text(DataLimits::MAX_INPUT_BYTES)} allowed"
                        }
                    }
                    p { class: "batch-muted", "You can wait here or cancel. Nothing has been printed." }
                    div { class: "batch-actions",
                        button {
                            class: "btn",
                            id: "{CANCEL_ID}",
                            r#type: "button",
                            onmounted: move |e| {
                                let button = e.data();
                                spawn(async move {
                                    let _ = button.set_focus(true).await;
                                });
                            },
                            onclick: move |_| on_event.call(DataEvent::Cancel),
                            "Cancel"
                        }
                    }
                }
            }
        },
        DataState::Loaded(view) => {
            let summary = view.summary.clone();
            rsx! {
                StepHeading { title: "Check your file", note: "Step 1 of 5." }
                div { class: "batch-file",
                    span { class: "batch-badge", "{summary.format.label()}" }
                    span { class: "batch-name", "{summary.file_name}" }
                    span { class: "batch-muted", "{summary.facts_line()}" }
                    button { class: "btn", id: "data-choose", r#type: "button", onclick: move |_| on_event.call(DataEvent::Choose), "Choose another file" }
                }
                LoadedNotice { view: (**view).clone(), on_event }
                h3 { class: "batch-panel-title", "First rows" }
                RowsTable { summary: summary.clone(), rows: view.rows.clone() }
                p { class: "batch-muted",
                    "{view.rows_line()} Cells are shown as text: markup and formulas are never run. Long values are cut and hidden characters are left out."
                }
                if view.more_rows {
                    div { class: "batch-actions",
                        button { class: "btn", id: "data-more", r#type: "button", onclick: move |_| on_event.call(DataEvent::MoreRows), "Show more rows" }
                    }
                }
                ReadSettings { format: summary.format, choices, on_event }
            }
        }
        DataState::Failed(failure) => {
            let formats = FormatChoice::ALL.to_vec();
            rsx! { FailedView { failure: failure.clone(), formats, on_event } }
        }
    };
    let banner = dropped.filter(|_| matches!(state, DataState::Loaded(_) | DataState::Failed(_)));
    rsx! {
        section { class: "batch-step", "aria-label": "Pick your data file",
            if let Some(name) = banner {
                DroppedBanner { name, on_choose: move |()| on_event.call(DataEvent::ChooseDropped) }
            }
            {body}
            div { class: "batch-foot",
                if let Some(blocker) = blocker {
                    span { class: "batch-muted", "{blocker}" }
                }
                button {
                    class: "btn primary",
                    id: "data-next",
                    r#type: "button",
                    disabled: !can_continue,
                    onclick: move |_| on_event.call(DataEvent::Next),
                    "Continue to templates"
                }
            }
        }
    }
}
