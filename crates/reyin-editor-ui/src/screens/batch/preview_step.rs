//! Step 4 of the batch job on screen: check the labels (mockup P-22).
//!
//! [`PreviewStepView`] draws a [`PreviewScreen`] and reports what the person did as a
//! [`PreviewEvent`]. The header chooses the printer, the copies and the range; a plan counts what
//! will print; the row list is an ARIA listbox (Arrow keys move, Enter selects) that shows the rows
//! loaded so far, and the detail names the resolved text of every variable of the selected row and
//! says in plain words what is wrong with it. A secret value is never on the screen: a masked text
//! has no value to draw ([`RowText::masked`]).
//!
//! The selected row that has a record is drawn by the editor ([`DrawingLoad`]): the picture comes
//! from the host as PNG bytes, under "Drawn by the editor. The printer may differ.", or the screen
//! says in one fixed sentence why there is none. Nothing prints here: "Continue to print" goes to
//! step 5, which asks the person in a window of the operating system.
//!
//! Every text from a file, a printer or the template is a [`DisplayText`]; ids and keys are row
//! numbers and indices.

use super::FocusHeading;
use crate::print::realsize;
use crate::print_tab::{LabelPreview, Rendered};
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::group_thousands;
use reyin_editor_core::screens::batch::preview_step::{
    BIG_BATCH_LABELS, CODE_DEFAULT_UNFIT, CODE_PLAN_TOO_LARGE, COUNTER_NOTE, CopiesSource,
    DRAWING_HIDDEN_NOTE, DRAWING_IMAGES_NOTE, DRAWING_NOTE, DrawingLoad, Gate, IssueClass, PlanRow,
    PlanSummary, PreviewLoad, PrinterView, QR_CONTENT_MARKER, QR_CONTENT_SENTENCE, RowDrawing,
    RowFilterView, RowState, counts_line, preview_state,
};
use reyin_editor_core::screens::{DisplayText, PrinterChoice};

/// The most rows loaded into the list at once: the list is a window of the plan, not the plan.
pub(crate) const MAX_LOADED_ROWS: usize = 1_000;

/// What the screen draws.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreviewScreen {
    /// What the step is doing.
    pub load: PreviewLoad,
    /// The printers to choose from.
    pub printers: Vec<PrinterView>,
    /// The printer chosen.
    pub printer: Option<PrinterChoice>,
    /// The copies box.
    pub copies: String,
    /// The first row box.
    pub first: String,
    /// The last row box.
    pub last: String,
    /// The filter chip chosen.
    pub filter: RowFilterView,
    /// The rows loaded so far under the filter.
    pub rows: Vec<PlanRow>,
    /// How many rows the filter has, when the host said.
    pub total: Option<u64>,
    /// Whether more rows can be loaded.
    pub more: bool,
    /// A page of rows is being asked for.
    pub loading_rows: bool,
    /// The row selected, by row number.
    pub selected: Option<u64>,
    /// The selected row with the text of every variable.
    pub detail: Option<PlanRow>,
    /// The drawing of the selected row.
    pub drawing: DrawingLoad,
    /// A sentence about the last thing that did not work.
    pub notice: Option<&'static str>,
}

impl PreviewScreen {
    /// A screen that is looking for printers.
    pub(crate) fn new() -> Self {
        Self {
            load: PreviewLoad::Printers,
            printers: Vec::new(),
            printer: None,
            copies: "1".to_owned(),
            first: String::new(),
            last: String::new(),
            filter: RowFilterView::All,
            rows: Vec::new(),
            total: None,
            more: false,
            loading_rows: false,
            selected: None,
            detail: None,
            drawing: DrawingLoad::None,
            notice: None,
        }
    }
}

/// What the person did on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewEvent {
    /// Back to step 3.
    Back,
    /// Back to the columns from a problem that is in the columns.
    BackToColumns,
    /// On to step 5 (not built: the button is disabled).
    Next,
    /// Another printer.
    ChoosePrinter(PrinterChoice),
    /// Look for printers on this computer.
    LookForPrinters,
    /// Ask the engine again (the background service held the data folder).
    CheckAgain,
    /// Try the plan again.
    Retry,
    /// The copies box changed.
    Copies(String),
    /// The first row box changed.
    First(String),
    /// The last row box changed.
    Last(String),
    /// Plan again with the header's choices.
    Apply,
    /// Another filter.
    Filter(RowFilterView),
    /// Load more rows.
    More,
    /// Select a row, by row number.
    Select(u64),
    /// The previous (-1) or next (+1) row of the list.
    StepRow(i8),
    /// Stop the plan that is running.
    Cancel,
}

/// The id of the row list (an interpolated constant: the keyboard test finds it by its id).
pub(crate) const LIST_ID: &str = "pv-list";
/// The id of the filter tabs.
pub(crate) const FILTERS_ID: &str = "pv-filters";
/// The id of the step's root, which takes Escape.
pub(crate) const ROOT_ID: &str = "pv-root";

fn error_sentence(code: Option<&'static str>) -> Option<&'static str> {
    match code {
        Some(CODE_DEFAULT_UNFIT) => Some(
            "A text you typed does not fit its variable (for example a number that is not one, or a text longer than the label allows). Go back to the columns and fix it.",
        ),
        Some(CODE_PLAN_TOO_LARGE) => Some(
            "This file is more than Reyin can check in one go. Choose a smaller range of rows, or split the file.",
        ),
        Some("header_unconfirmed") => Some(
            "Reyin guessed whether the first row holds names. Go back to the first step and confirm it.",
        ),
        Some("plan_refused") => Some(
            "Reyin could not plan these rows. Check the first and last row, and the number of copies.",
        ),
        Some("plan_failed") => Some(
            "Reyin's batch engine could not plan these rows. Try again; if it keeps happening, restart Reyin.",
        ),
        Some("no_printer") => {
            Some("That printer is not known to Reyin any more. Choose one again.")
        }
        Some("copies_secret") => Some(
            "The column chosen for copies is read by a secret variable. Go back to the columns and choose another.",
        ),
        _ => None,
    }
}

fn state_class(state: RowState) -> &'static str {
    match state {
        RowState::Ok => "pv-row ok",
        RowState::Attention => "pv-row attention",
        RowState::Invalid => "pv-row invalid",
        RowState::Skipped => "pv-row skipped",
        RowState::Unchecked => "pv-row unchecked",
    }
}

/// One row of the list.
#[component]
fn ListRow(
    row: PlanRow,
    selected: bool,
    active: bool,
    on_event: EventHandler<PreviewEvent>,
) -> Element {
    let class = match (selected, active) {
        (true, true) => format!("{} selected active", state_class(row.state)),
        (true, false) => format!("{} selected", state_class(row.state)),
        (false, true) => format!("{} active", state_class(row.state)),
        (false, false) => state_class(row.state).to_owned(),
    };
    let n = row.row_no;
    let number = group_thousands(n);
    rsx! {
        div {
            id: "pv-row-{n}",
            class: "{class}",
            role: "option",
            "aria-selected": "{selected}",
            onclick: move |_| on_event.call(PreviewEvent::Select(n)),
            span { class: "pv-row-no", "{number}" }
            span { class: "pv-row-title",
                if let Some(title) = &row.title {
                    "{title}"
                } else {
                    "(no text)"
                }
            }
            span { class: "pv-row-state", "{row.state.label()}" }
        }
    }
}

/// The filter tabs: Left and Right move between them and choose.
#[component]
fn Filters(
    current: RowFilterView,
    summary: PlanSummary,
    on_event: EventHandler<PreviewEvent>,
) -> Element {
    let count = |f: RowFilterView| -> u64 {
        match f {
            RowFilterView::All => summary.rows_in_file,
            RowFilterView::Attention => summary.attention,
            RowFilterView::Invalid => summary.invalid,
            RowFilterView::Skipped => summary.skipped,
        }
    };
    let at = RowFilterView::ALL
        .iter()
        .position(|f| *f == current)
        .unwrap_or(0);
    rsx! {
        div {
            id: "{FILTERS_ID}",
            class: "pv-filters",
            role: "tablist",
            "aria-label": "Which rows to list",
            onkeydown: move |e| {
                let to = match e.key() {
                    Key::ArrowRight => Some((at + 1).min(RowFilterView::ALL.len() - 1)),
                    Key::ArrowLeft => Some(at.saturating_sub(1)),
                    Key::Home => Some(0),
                    Key::End => Some(RowFilterView::ALL.len() - 1),
                    _ => None,
                };
                if let Some(to) = to {
                    e.prevent_default();
                    on_event.call(PreviewEvent::Filter(RowFilterView::ALL[to]));
                }
            },
            for (i, f) in RowFilterView::ALL.iter().copied().enumerate() {
                button {
                    key: "{i}",
                    id: "pv-filter-{i}",
                    class: if f == current { "pv-filter selected" } else { "pv-filter" },
                    r#type: "button",
                    role: "tab",
                    "aria-selected": "{f == current}",
                    tabindex: if f == current { "0" } else { "-1" },
                    onclick: move |_| on_event.call(PreviewEvent::Filter(f)),
                    "{f.label()} {group_thousands(count(f))}"
                }
            }
        }
    }
}

/// The list of rows as one listbox.
#[component]
fn RowList(screen: PreviewScreen, on_event: EventHandler<PreviewEvent>) -> Element {
    let count = screen.rows.len();
    let mut active = use_signal(|| 0usize);
    let current = active().min(count.saturating_sub(1));
    let active_no = screen.rows.get(current).map(|r| r.row_no);
    rsx! {
        div {
            id: "{LIST_ID}",
            class: "pv-list",
            role: "listbox",
            tabindex: "0",
            "aria-label": "Rows",
            "aria-activedescendant": if let Some(n) = active_no { "pv-row-{n}" } else { "" },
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
                    Key::Home => {
                        e.prevent_default();
                        active.set(0);
                    }
                    Key::End => {
                        e.prevent_default();
                        active.set(count.saturating_sub(1));
                    }
                    Key::Enter => {
                        e.prevent_default();
                        if let Some(n) = active_no {
                            on_event.call(PreviewEvent::Select(n));
                        }
                    }
                    _ => {}
                }
            },
            for (i, row) in screen.rows.iter().cloned().enumerate() {
                ListRow {
                    key: "{row.row_no}",
                    selected: screen.selected == Some(row.row_no),
                    active: current == i,
                    row,
                    on_event,
                }
            }
        }
        if screen.rows.is_empty() && !screen.loading_rows {
            p { class: "batch-muted", "No rows here." }
        }
        if screen.more && count < MAX_LOADED_ROWS {
            button {
                class: "btn",
                id: "pv-more",
                r#type: "button",
                disabled: screen.loading_rows,
                onclick: move |_| on_event.call(PreviewEvent::More),
                "Show more rows"
            }
        }
        if count >= MAX_LOADED_ROWS {
            p { class: "batch-muted",
                "Showing the first {group_thousands(MAX_LOADED_ROWS as u64)} rows. Use the filters or the range to see others."
            }
        }
        if let Some(total) = screen.total {
            p { class: "batch-muted", id: "pv-showing",
                "Showing {group_thousands(count as u64)} of {group_thousands(total)}."
            }
        }
    }
}

/// The details of the selected row.
#[component]
fn Detail(
    row: Option<PlanRow>,
    drawing: DrawingLoad,
    summary: PlanSummary,
    on_event: EventHandler<PreviewEvent>,
) -> Element {
    let Some(row) = row else {
        return rsx! {
            aside { class: "pv-detail", "aria-label": "Row details",
                p { class: "batch-muted", "Choose a row to see the text of each variable." }
            }
        };
    };
    let headline = row.headline();
    let label = row.label();
    rsx! {
        aside { class: "pv-detail", "aria-label": "Row details",
            div { class: "pv-detail-head",
                h3 { class: "batch-panel-title", "Row {group_thousands(row.row_no)}" }
                span { class: "batch-muted", "{label}" }
                button { class: "btn", id: "pv-prev", r#type: "button", "aria-label": "Previous row", onclick: move |_| on_event.call(PreviewEvent::StepRow(-1)), "\u{2039}" }
                button { class: "btn", id: "pv-next-row", r#type: "button", "aria-label": "Next row", onclick: move |_| on_event.call(PreviewEvent::StepRow(1)), "\u{203a}" }
            }
            Drawing { drawing, summary: summary.clone() }
            dl { class: "pv-texts",
                for (i, t) in row.texts.iter().enumerate() {
                    div { key: "{i}", class: "pv-text",
                        dt { "{t.name}" }
                        dd {
                            class: if t.masked { "masked" } else { "" },
                            if t.masked {
                                "{t.value}"
                                span { class: "batch-badge", "Secret" }
                            } else if t.value.is_empty() {
                                span { class: "batch-muted", "(empty)" }
                            } else {
                                "{t.value}"
                            }
                        }
                    }
                }
            }
            if let Some(copies) = row.copies {
                p { class: "batch-muted", "Copies of this row: {copies}" }
            }
            div { class: if row.issues.is_empty() { "pv-issues" } else { "pv-issues problem" }, role: "status",
                p { class: "batch-banner-text", "{headline}" }
                for (i, issue) in row.issues.iter().enumerate() {
                    div { key: "{i}",
                        p { class: "batch-muted", "{issue.class.fix()}" }
                        if let Some(code) = &issue.code {
                            details {
                                summary { "Details" }
                                p { class: "batch-muted", "{code}" }
                            }
                        }
                    }
                }
                if row.state == RowState::Unchecked {
                    p { class: "batch-muted", "The printer checks have not run for this row yet." }
                }
            }
        }
    }
}

/// The most pixels wide the drawing is shown: the label is scaled down to it, never up.
const DRAWING_MAX_PX: f64 = 320.0;

/// The picture of a drawing as the Print tab's preview takes it, and the scale to show it at: true
/// size when it fits the panel, smaller when it does not. Shared with the pack check step.
pub(crate) fn drawn_picture(drawn: &RowDrawing) -> (Rendered, u32) {
    let dpi = u32::from(drawn.dpi.max(1));
    let rendered = Rendered {
        png: drawn.png.clone(),
        width_um: i32::try_from(u64::from(drawn.width_px) * 25_400 / u64::from(dpi))
            .unwrap_or(i32::MAX),
        length_um: i32::try_from(u64::from(drawn.height_px) * 25_400 / u64::from(dpi))
            .unwrap_or(i32::MAX),
    };
    let ui = crate::view_scale::UI_SCALE();
    let true_px = realsize::mm_to_px(f64::from(rendered.width_um) / 1000.0, ui);
    let scale = if true_px > DRAWING_MAX_PX {
        (f64::from(ui) * true_px / DRAWING_MAX_PX).ceil() as u32
    } else {
        ui
    };
    (rendered, scale)
}

/// The drawing of the selected row, or the sentence that says why there is none.
#[component]
fn Drawing(drawing: DrawingLoad, summary: PlanSummary) -> Element {
    match drawing {
        DrawingLoad::None => rsx! {},
        DrawingLoad::Asking => rsx! {
            div { class: "pv-thumb", id: "pv-drawing", role: "status",
                if let Some(media) = &summary.media {
                    span { class: "batch-muted", "Label {media}" }
                }
                p { class: "batch-muted", "Drawing the label\u{2026}" }
            }
        },
        DrawingLoad::Reason(reason) => rsx! {
            div { class: "pv-thumb", id: "pv-drawing",
                if let Some(media) = &summary.media {
                    span { class: "batch-muted", "Label {media}" }
                }
                p { class: "batch-muted pv-unavailable", role: "status", "{reason.sentence()}" }
            }
        },
        DrawingLoad::Drawn(drawn) => {
            let (rendered, scale) = drawn_picture(&drawn);
            let none = realsize::Guard {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            };
            rsx! {
                div { class: "pv-drawing", id: "pv-drawing",
                    if let Some(media) = &summary.media {
                        span { class: "batch-muted", "Label {media}" }
                    }
                    LabelPreview {
                        rendered,
                        alt: "Drawing of the selected label".to_owned(),
                        guard: none,
                        scale,
                        bare: true,
                        group_label: "Drawing of the selected label",
                    }
                    p { class: "batch-muted", id: "pv-drawing-note", "{DRAWING_NOTE}" }
                    p { class: "batch-muted", id: "pv-drawing-examples", "{COUNTER_NOTE}" }
                    if drawn.images_not_drawn {
                        p { class: "batch-muted", "{DRAWING_IMAGES_NOTE}" }
                    }
                    if drawn.hidden_symbols {
                        p { class: "batch-muted", "{DRAWING_HIDDEN_NOTE}" }
                    }
                }
            }
        }
    }
}

/// The banners and the counts of a plan.
#[component]
fn Banners(summary: PlanSummary, on_event: EventHandler<PreviewEvent>) -> Element {
    let gate = Gate::of(&summary);
    let counts = counts_line(&summary);
    let big = summary.labels.is_some_and(|l| l >= BIG_BATCH_LABELS);
    let labels_text = summary.labels.map(group_thousands);
    rsx! {
        if summary.selected > 0 && summary.invalid == summary.selected {
            div { class: "batch-banner danger", role: "alert", id: "pv-all-invalid",
                h3 { class: "batch-panel-title", "None of the {group_thousands(summary.selected)} rows can be printed." }
                if let Some(class) = summary.same_problem {
                    p { class: "batch-banner-text", "The same problem is in every row: {class.sentence()}" }
                    if matches!(class, IssueClass::Missing | IssueClass::WrongKind | IssueClass::Data) {
                        p { class: "batch-muted", "This usually means the wrong column is chosen." }
                    }
                }
                button { class: "btn", id: "pv-to-columns", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::BackToColumns), "Back to columns" }
            }
        }
        if let Some(sentence) = gate.sentence() {
            div { class: "batch-banner warning", role: "status", id: "pv-gate",
                p { class: "batch-banner-text", "{sentence}" }
                if let Gate::PrinterNotReady(Some(name)) = &gate {
                    p { class: "batch-muted", "Printer: {name}" }
                }
            }
        }
        for (i, notice) in summary.notices.iter().enumerate() {
            div { key: "{i}", class: "batch-banner", role: "status",
                p { class: "batch-banner-text", "{notice.sentence()}" }
            }
        }
        if summary.secret_present {
            div { class: "batch-banner warning", role: "status", id: "pv-secret",
                p { class: "batch-banner-text",
                    "This batch has a secret variable"
                    if let Some(first) = summary.masked_names.first() {
                        " ({first})"
                    }
                    "."
                }
                p { class: "batch-muted", "If Reyin restarts while printing, it cannot carry on by itself. You would run it again from the file." }
            }
        }
        if big {
            div { class: "batch-banner", role: "status", id: "pv-big",
                p { class: "batch-banner-text", "This is a big batch." }
                p { class: "batch-muted", "It is sent in groups so you can pause. It pauses by itself when the paper runs out." }
            }
        }
        if !summary.counters.is_empty() {
            div { class: "batch-banner", role: "status", id: "pv-counters",
                for (i, c) in summary.counters.iter().enumerate() {
                    p { key: "{i}", class: "batch-muted",
                        "{c.name}: next number "
                        if let Some(first) = c.first { "{first}" } else { "none" }
                        ", then {c.next_after}."
                    }
                }
                p { class: "batch-muted", "{COUNTER_NOTE}" }
            }
        }
        div { class: "pv-counts", role: "status", "aria-label": "What will print",
            span { class: "batch-badge", "{counts}" }
            if summary.skipped > 0 {
                span { class: "batch-muted", "{group_thousands(summary.skipped)} left out by the range." }
            }
        }
        if let Some(labels) = labels_text {
            p { class: "batch-muted", "Rows {group_thousands(summary.range.0)} to {group_thousands(summary.range.1)}. {labels} labels in all." }
        }
        p { class: "batch-muted", id: "pv-qr-marker", "data-marker": "{QR_CONTENT_MARKER}", "{QR_CONTENT_SENTENCE}" }
    }
}

/// The header: printer, size, rows and copies.
#[component]
fn Header(screen: PreviewScreen, on_event: EventHandler<PreviewEvent>) -> Element {
    let running = matches!(screen.load, PreviewLoad::Running);
    let media = match &screen.load {
        PreviewLoad::Ready(s) => s.media.clone(),
        _ => None,
    };
    let copies_from = match &screen.load {
        PreviewLoad::Ready(s) => match &s.copies {
            CopiesSource::Column(name) => Some(name.clone()),
            CopiesSource::Each(_) => None,
        },
        _ => None,
    };
    let chosen = screen.printer.map(PrinterChoice::index);
    rsx! {
        div { class: "pv-header",
            label { class: "pv-field", r#for: "pv-printer",
                span { "Printer" }
                select {
                    id: "pv-printer",
                    disabled: running || screen.printers.is_empty(),
                    onchange: move |e| {
                        if let Ok(i) = e.value().parse::<u32>() {
                            on_event.call(PreviewEvent::ChoosePrinter(PrinterChoice::issue(i)));
                        }
                    },
                    for p in screen.printers.iter() {
                        option {
                            key: "{p.choice.index()}",
                            value: "{p.choice.index()}",
                            selected: chosen == Some(p.choice.index()),
                            "{p.name}"
                        }
                    }
                }
            }
            button { class: "btn", id: "pv-look", r#type: "button", disabled: running, onclick: move |_| on_event.call(PreviewEvent::LookForPrinters), "Look for printers" }
            if let Some(media) = media {
                span { class: "batch-muted", "Label size {media}" }
            }
            label { class: "pv-field", r#for: "pv-first",
                span { "First row" }
                input { id: "pv-first", r#type: "text", inputmode: "numeric", value: "{screen.first}", disabled: running,
                    placeholder: "first",
                    oninput: move |e| on_event.call(PreviewEvent::First(e.value())) }
            }
            label { class: "pv-field", r#for: "pv-last",
                span { "Last row" }
                input { id: "pv-last", r#type: "text", inputmode: "numeric", value: "{screen.last}", disabled: running,
                    placeholder: "last",
                    oninput: move |e| on_event.call(PreviewEvent::Last(e.value())) }
            }
            if let Some(name) = copies_from {
                span { class: "batch-muted", "Copies from the column {name}" }
            } else {
                label { class: "pv-field", r#for: "pv-copies",
                    span { "Copies each" }
                    input { id: "pv-copies", r#type: "text", inputmode: "numeric", value: "{screen.copies}", disabled: running,
                        oninput: move |e| on_event.call(PreviewEvent::Copies(e.value())) }
                }
            }
            button { class: "btn primary", id: "pv-apply", r#type: "button", disabled: running || screen.printer.is_none(), onclick: move |_| on_event.call(PreviewEvent::Apply), "Check again" }
        }
    }
}

/// Step 4.
#[component]
pub(crate) fn PreviewStepView(
    file_name: DisplayText,
    screen: PreviewScreen,
    on_event: EventHandler<PreviewEvent>,
) -> Element {
    let selected_row = screen.detail.clone();
    let state = preview_state(&screen.load, selected_row.as_ref());
    // Print is reachable when a plan is made and something in it can print.
    let can_print = matches!(&screen.load, PreviewLoad::Ready(s) if s.ready > 0 && !matches!(Gate::of(s), Gate::RawElement | Gate::Other(_) | Gate::PrinterNotReady(_)));
    let body = match &screen.load {
        PreviewLoad::Printers => rsx! {
            p { class: "batch-banner", role: "status", "Looking for printers\u{2026}" }
        },
        PreviewLoad::NoPrinters => rsx! {
            div { class: "batch-banner warning", role: "status", id: "pv-no-printers",
                p { class: "batch-banner-text", "Reyin does not know a printer yet." }
                p { class: "batch-muted", "Switch a printer on and press Look for printers. Printers you set up in the Print tab can be added there." }
            }
        },
        PreviewLoad::Locked => rsx! {
            div { class: "batch-banner warning", role: "alert", id: "pv-locked",
                p { class: "batch-banner-text", "Reyin's background service is using the data folder, so a batch cannot be checked from here right now." }
                p { class: "batch-muted", "Stop the background service, or wait until it is done, then check again." }
                button { class: "btn", id: "pv-check-again", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::CheckAgain), "Check again" }
            }
        },
        PreviewLoad::Choose => rsx! {
            p { class: "batch-banner", role: "status", "Choose a printer to check the labels." }
        },
        PreviewLoad::Running => rsx! {
            div { class: "batch-banner", role: "status", id: "pv-running",
                p { class: "batch-banner-text", "Checking your rows\u{2026}" }
                p { class: "batch-muted", "You can stop this and change the rows or the printer." }
                button { class: "btn", id: "pv-cancel", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::Cancel), "Cancel" }
            }
        },
        PreviewLoad::Failed(error) => {
            let sentence = error_sentence(error.code);
            rsx! {
                div { class: "batch-banner danger", role: "alert", id: "pv-failed",
                    p { class: "batch-banner-text", "{error.message}" }
                    if let Some(extra) = sentence {
                        p { class: "batch-muted", "{extra}" }
                    }
                    if let Some(code) = error.code {
                        details {
                            summary { "Details" }
                            p { class: "batch-muted", "{code}" }
                        }
                    }
                    div { class: "batch-actions",
                        button { class: "btn", id: "pv-retry", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::Retry), "Try again" }
                        button { class: "btn", id: "pv-to-columns", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::BackToColumns), "Back to columns" }
                    }
                }
            }
        }
        PreviewLoad::Ready(summary) => {
            let summary = (**summary).clone();
            rsx! {
                Banners { summary: summary.clone(), on_event }
                if summary.has_rows() {
                    div { class: "pv-body",
                        div { class: "pv-left",
                            Filters { current: screen.filter, summary: summary.clone(), on_event }
                            RowList { screen: screen.clone(), on_event }
                        }
                        Detail { row: selected_row.clone(), drawing: screen.drawing.clone(), summary: summary.clone(), on_event }
                    }
                }
            }
        }
    };
    rsx! {
        section {
            id: "{ROOT_ID}",
            class: "batch-step pv-step",
            "aria-label": "Check the labels",
            "data-state": "{state}",
            tabindex: "-1",
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    on_event.call(PreviewEvent::Cancel);
                }
            },
            div { class: "batch-heading",
                FocusHeading { title: "Check the labels" }
                span { class: "batch-step-note", "Step 4 of 5." }
            }
            p { class: "batch-muted", "File: {file_name}. Nothing has been printed." }
            Header { screen: screen.clone(), on_event }
            if let Some(notice) = screen.notice {
                p { class: "batch-banner warning", role: "status", "{notice}" }
            }
            {body}
            div { class: "batch-foot",
                button { class: "btn", id: "pv-back", r#type: "button", onclick: move |_| on_event.call(PreviewEvent::Back), "Back" }
                span { class: "batch-muted", "Nothing is printed until you confirm in the next step." }
                button {
                    class: "btn primary",
                    id: "pv-next",
                    r#type: "button",
                    disabled: !can_print,
                    onclick: move |_| on_event.call(PreviewEvent::Next),
                    "Continue to print"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
