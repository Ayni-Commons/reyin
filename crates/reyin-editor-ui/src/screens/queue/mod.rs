//! The one print queue list of the drawer (decision D2, P3b; mockup P-31 states 9 and 13 and the
//! queue states of UI plan section 2a).
//!
//! On the desktop this is the drawer's only list: pictures (the Print screen's "Add to queue"),
//! labels, packs and batches, read from the contract through [`QueueApi`], in queue order and
//! grouped by printer. The web build
//! draws its own drawer exactly as before and never reaches this module (it needs `native-api`).
//!
//! [`QueueSection`] draws a [`QueueScreen`] and reports what the person did as a [`QueueEvent`];
//! the controller ([`workspace`]) owns the state and talks to the host. Nothing here prints: Print
//! all, Continue and "Print this printer" only ask the host, which asks the person in a window of
//! the operating system. Titles, printer names and failure reasons are
//! [`DisplayText`](reyin_editor_core::screens::DisplayText) and only ever a text node; items and
//! printers are numbers the host issued.

#[cfg(feature = "native-api")]
pub(crate) mod workspace;

#[cfg(all(test, feature = "native-api"))]
mod tests;

#[cfg(feature = "native-api")]
use crate::screens::pack::{RUN_STILL_WAITS_SENTENCE, continue_label, stop_label};
use dioxus::prelude::*;
use reyin_editor_core::queue::{MAX_COPIES, MIN_COPIES, copies_text};
#[cfg(feature = "native-api")]
use reyin_editor_core::screens::ApiErrorKind;
#[cfg(feature = "native-api")]
use reyin_editor_core::screens::pack::send::PackRunAction;
use reyin_editor_core::screens::pack::send::PackRunView;
use reyin_editor_core::screens::queue::{
    COPIES_FIXED_SENTENCE, DrawerGate, DrawerState, GroupEntry, GroupStateView, GroupView, MoveWay,
    PrintScopeView, QueueApi, QueueItemRef, QueueRelease, QueueView, can_print_all,
    move_target_in_group, pending_in_scope,
};
use reyin_editor_core::screens::queue::{ItemStateView, QueueKindView};
use reyin_editor_core::screens::{ApiError, PrinterChoice, queue::QUEUE_CHANGED_SENTENCE};

/// The id of the section.
pub(crate) const ROOT_ID: &str = "cq-root";
/// The id of the ordered list (the keyboard test finds it by its id).
pub(crate) const LIST_ID: &str = "cq-items";

/// The run of an opened pack item.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenRun {
    /// The item the operator opened.
    pub item: QueueItemRef,
    /// The run.
    pub view: PackRunView,
}

/// What the section draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QueueScreen {
    pub view: QueueView,
    /// The 390 px layout: the share of each printer is a line under the title.
    pub narrow: bool,
    /// The editor's own list prints now (the web build's gate; always false on the desktop).
    pub labels_running: bool,
    /// "I checked the printers and paper".
    pub checked_paper: bool,
    /// The item the arrow keys are on.
    pub active: usize,
    /// A fixed sentence about the last action.
    pub notice: Option<&'static str>,
    /// The run of the item that was opened.
    pub open: Option<OpenRun>,
    /// The queue was read at least once.
    pub loaded: bool,
}

/// What the person did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum QueueEvent {
    PrintAll(PrintScopeView),
    Continue(PrinterChoice),
    Pause,
    PauseGroup(PrinterChoice),
    Clear,
    ClearDone,
    Move(PrinterChoice, QueueItemRef, MoveWay),
    Remove(QueueItemRef),
    SetCopies(QueueItemRef, u32),
    Retry(QueueItemRef),
    Open(QueueItemRef),
    #[cfg(feature = "native-api")]
    CloseRun,
    #[cfg(feature = "native-api")]
    Run(QueueItemRef, PackRunAction),
    Checked(bool),
    Step(i32),
}

impl QueueScreen {
    pub(crate) fn gate(&self) -> DrawerGate {
        let state = DrawerState::of(&self.view);
        reyin_editor_core::screens::queue::drawer_gate(self.labels_running, state.printing())
    }

    /// Whether closing the drawer may let go of the engine. The engine is the only record of an
    /// item that holds a value in memory, and a print in flight must keep its manager: the drawer
    /// is let go of only when nothing is printing, nothing is unfinished and no item shown holds a
    /// secret. A drawer that was never read knows nothing, so it lets the engine go.
    #[cfg(feature = "native-api")]
    pub(crate) fn may_release_engine(&self) -> bool {
        if !self.loaded {
            return true;
        }
        !DrawerState::of(&self.view).printing()
            && self.view.totals.items == 0
            && self
                .view
                .items
                .iter()
                .all(|i| i.state.ended() && !i.secret_present)
    }

    /// The item the arrow keys are on, when it is in the page.
    fn active_item(&self) -> Option<QueueItemRef> {
        self.view.items.get(self.active).map(|i| i.item)
    }
}

/// What the drawer says under its heading. The browser's queue holds labels only and has no
/// screen for a batch or a pack, so its empty drawer says how a label gets in.
pub(crate) fn state_sentence(state: DrawerState) -> &'static str {
    if !cfg!(feature = "native-api") && matches!(state, DrawerState::Empty) {
        WEB_EMPTY_SENTENCE
    } else {
        state.sentence()
    }
}

/// The empty drawer of a build without batches or packs.
pub(crate) const WEB_EMPTY_SENTENCE: &str =
    "No labels are waiting. Use Add to queue on the Print screen to add one.";

fn pill(state: ItemStateView) -> String {
    format!("cq-pill {}", state.slug())
}

fn group_pill(state: &GroupStateView) -> String {
    format!("cq-group-pill {}", state.slug())
}

fn prints_text<N: std::fmt::Display>(prints: N) -> String {
    let count = prints.to_string();
    let s = if count == "1" { "" } else { "s" };
    format!("{count} print{s}")
}

fn copies_line(entry: &GroupEntry) -> String {
    match entry.kind {
        QueueKindView::Label | QueueKindView::Picture => {
            format!(
                "{} \u{b7} {} \u{b7}",
                entry.kind.word(),
                copies_text(entry.copies)
            )
        }
        QueueKindView::Pack | QueueKindView::Batch => format!("{} \u{b7}", entry.kind.word()),
    }
}

/// The row's location in the DOM: unique even when one item appears under two printers.
fn row_id(group: &GroupView, entry: &GroupEntry) -> String {
    format!("cq-item-{}-{}", group.printer.index(), entry.number)
}

fn keep_button_key(event: KeyboardEvent) {
    if matches!(event.key(), Key::ArrowDown | Key::ArrowUp | Key::Enter) {
        event.stop_propagation();
    }
}

/// The whole section: one list, in queue order, grouped by printer.
#[component]
pub(crate) fn QueueSection(screen: QueueScreen, on_event: EventHandler<QueueEvent>) -> Element {
    let state = DrawerState::of(&screen.view);
    let gate = screen.gate();
    let layout = if screen.narrow { "cq narrow" } else { "cq" };
    let block = can_print_all(
        &screen.view,
        PrintScopeView::All,
        gate,
        screen.checked_paper,
    );
    let pending = pending_in_scope(&screen.view, PrintScopeView::All);
    let large = reyin_editor_core::screens::batch::run_step::needs_large_confirmation(pending);
    let list_key = move |e: KeyboardEvent| match e.key() {
        Key::ArrowDown => {
            e.prevent_default();
            on_event.call(QueueEvent::Step(1));
        }
        Key::ArrowUp => {
            e.prevent_default();
            on_event.call(QueueEvent::Step(-1));
        }
        Key::Enter => {
            e.prevent_default();
            on_event.call(QueueEvent::Step(0));
        }
        _ => {}
    };
    let active = screen.active_item();
    let active_dom = active.and_then(|active| {
        screen
            .view
            .groups
            .iter()
            .find(|g| g.entries.iter().any(|e| e.item == active))
            .map(|group| {
                row_id(
                    group,
                    group
                        .entries
                        .iter()
                        .find(|e| e.item == active)
                        .expect("the entry found above"),
                )
            })
    });
    let any_done = screen.view.totals.done > 0;
    let any_items = !screen.view.items.is_empty();
    let groups = screen.view.groups.clone();
    let view = screen.view.clone();
    rsx! {
        section { id: "{ROOT_ID}", class: "{layout}", "aria-labelledby": "cq-title",
            h3 { id: "cq-title", "Queue" }
            p { class: "hint cq-state", role: "status", "aria-live": "polite", "{state_sentence(state)}" }
            if let Some(notice) = screen.notice {
                p { class: "hint cq-notice", role: "status", "{notice}" }
            }
            if screen.view.more {
                p { class: "hint", "The queue holds more items than are listed here. Print or remove some to see the rest." }
            }
            if !view.items.is_empty() {
                ul {
                    id: "{LIST_ID}",
                    class: "cq-list",
                    tabindex: "0",
                    "aria-label": "Items in the order they print, grouped by printer",
                    "aria-activedescendant": active_dom,
                    onkeydown: list_key,
                    for group in groups.iter() {
                        GroupBlock {
                            key: "{group.printer.index()}",
                            group: group.clone(),
                            view: view.clone(),
                            gate,
                            checked: screen.checked_paper,
                            narrow: screen.narrow,
                            active,
                            on_event,
                        }
                    }
                }
                if view.items.iter().any(|i| {
                    matches!(i.kind, QueueKindView::Pack | QueueKindView::Batch)
                }) {
                    p { class: "hint", "{COPIES_FIXED_SENTENCE}" }
                }
            }
            {run_panel(&screen, on_event)}
            if large {
                label { class: "cq-check",
                    input {
                        r#type: "checkbox",
                        checked: screen.checked_paper,
                        onchange: move |e| on_event.call(QueueEvent::Checked(e.checked())),
                    }
                    "I checked the printers and paper"
                }
            }
            if let Err(why) = block {
                if !view.items.is_empty() {
                    p { class: "hint cq-why", "{why.sentence()}" }
                }
            }
            div { class: "cq-foot",
                button {
                    id: "cq-clear",
                    class: "ghost",
                    r#type: "button",
                    disabled: !any_items,
                    onclick: move |_| on_event.call(QueueEvent::Clear),
                    "Clear queue"
                }
                button {
                    id: "cq-clear-done",
                    class: "ghost",
                    r#type: "button",
                    disabled: !any_done,
                    onclick: move |_| on_event.call(QueueEvent::ClearDone),
                    "Clear done"
                }
                button {
                    id: "cq-pause",
                    r#type: "button",
                    disabled: !state.printing(),
                    onclick: move |_| on_event.call(QueueEvent::Pause),
                    "Pause all"
                }
                button {
                    id: "cq-print-all",
                    class: "primary",
                    r#type: "button",
                    disabled: block.is_err(),
                    onclick: move |_| on_event.call(QueueEvent::PrintAll(PrintScopeView::All)),
                    "Print all"
                }
            }
        }
    }
}

/// One printer: its state, the sentence that says why it waits, and its items in order.
#[component]
fn GroupBlock(
    group: GroupView,
    view: QueueView,
    gate: DrawerGate,
    checked: bool,
    narrow: bool,
    active: Option<QueueItemRef>,
    on_event: EventHandler<QueueEvent>,
) -> Element {
    let printer = group.printer;
    let scope = PrintScopeView::Printer(printer);
    let print = can_print_all(&view, scope, gate, checked);
    let sentence = group.state.sentence();
    let pending = group.pending_prints();
    let held = group.state.held();
    let what = if narrow {
        "this printer".to_owned()
    } else {
        group.name.as_str().to_owned()
    };
    rsx! {
        li { class: "cq-group-head", role: "presentation",
            span { class: "cq-group-name", "{group.name}" }
            span { class: "cq-group-line", "{prints_text(pending)} waiting" }
            span { class: group_pill(&group.state), "{group.state.word()}" }
        }
        if let Some(sentence) = sentence {
            li { class: "cq-hold", role: "status",
                onkeydown: keep_button_key,
                p { "{sentence}" }
                if group.state.can_continue() {
                    button {
                        class: "primary",
                        r#type: "button",
                        disabled: gate.packs_blocked,
                        "aria-label": "Continue {group.name}",
                        onclick: move |_| on_event.call(QueueEvent::Continue(printer)),
                        if matches!(group.state, GroupStateView::MediaChange { .. }) { "The roll is loaded, continue" } else { "Continue" }
                    }
                }
            }
        }
        for (index, entry) in group.entries.iter().enumerate() {
            ItemRow {
                key: "{entry.item.id()}-{group.printer.index()}",
                group_index: group.printer.index(),
                printer,
                entry: entry.clone(),
                earlier: move_target_in_group(&group.entries, index, MoveWay::Earlier).is_some(),
                later: move_target_in_group(&group.entries, index, MoveWay::Later).is_some(),
                current: active == Some(entry.item),
                on_event,
            }
        }
        li { class: "cq-tools cq-group-tools", role: "group", "aria-label": "Printer {group.name}",
            onkeydown: keep_button_key,
            if !held && pending > 0 {
                button {
                    r#type: "button",
                    class: "step-button",
                    "aria-label": "Pause {group.name} after the copy it is sending",
                    onclick: move |_| on_event.call(QueueEvent::PauseGroup(printer)),
                    "Pause {what}"
                }
            }
            if pending > 0 {
                button {
                    r#type: "button",
                    disabled: print.is_err(),
                    "aria-label": "Print on {group.name}",
                    onclick: move |_| on_event.call(QueueEvent::PrintAll(PrintScopeView::Printer(printer))),
                    "Print this printer"
                }
            }
        }
    }
}

#[component]
fn ItemRow(
    group_index: u32,
    printer: PrinterChoice,
    entry: GroupEntry,
    earlier: bool,
    later: bool,
    current: bool,
    on_event: EventHandler<QueueEvent>,
) -> Element {
    let id = entry.item;
    let number = entry.number;
    let row = format!("cq-item-{group_index}-{number}");
    let movable = entry.movable();
    let copies_editable = entry.copies_editable();
    let copies = entry.copies;
    let failure = entry.failure.clone();
    let retryable = entry.retryable();
    let can_open = entry.can_open();
    let removable = entry.removable();
    let line = copies_line(&entry);
    rsx! {
        li { id: "{row}", class: if current { "cq-item current" } else { "cq-item" },
            div { class: "cq-main",
                b { class: "cq-title", "{number}. {entry.title}" }
                span { class: "cq-line", "{line} {prints_text(entry.prints)}" }
                if let Some(reason) = failure.as_ref() {
                    span { class: "cq-line cq-reason", "Failed: {reason}" }
                }
                if entry.counter_when_printing {
                    span { class: "cq-line", "{reyin_editor_core::screens::queue::model::COUNTER_SENTENCE}" }
                }
                if let Some(note) = entry.note() {
                    span { class: "cq-line cq-note", "{note}" }
                }
            }
            span { class: "{pill(entry.state)}", "{entry.state.word()}" }
            div { class: "cq-tools", role: "group", "aria-label": "Item {number}",
                onkeydown: keep_button_key,
                if copies_editable {
                    button {
                        r#type: "button",
                        class: "step-button",
                        disabled: copies <= entry.sent.max(MIN_COPIES),
                        "aria-label": "One copy fewer of item {number}",
                        onclick: move |_| on_event.call(QueueEvent::SetCopies(id, copies.saturating_sub(1))),
                        "\u{2212}"
                    }
                    span { class: "cq-copies", "aria-label": "{copies_text(copies)}", "{copies}" }
                    button {
                        r#type: "button",
                        class: "step-button",
                        disabled: copies >= MAX_COPIES,
                        "aria-label": "One copy more of item {number}",
                        onclick: move |_| on_event.call(QueueEvent::SetCopies(id, copies.saturating_add(1))),
                        "+"
                    }
                }
                button {
                    r#type: "button",
                    class: "step-button",
                    disabled: !movable || !earlier,
                    "aria-label": "Move item {number} earlier",
                    onclick: move |_| on_event.call(QueueEvent::Move(printer, id, MoveWay::Earlier)),
                    "Up"
                }
                button {
                    r#type: "button",
                    class: "step-button",
                    disabled: !movable || !later,
                    "aria-label": "Move item {number} later",
                    onclick: move |_| on_event.call(QueueEvent::Move(printer, id, MoveWay::Later)),
                    "Down"
                }
                if can_open {
                    button {
                        r#type: "button",
                        class: "step-button",
                        "aria-label": "Open item {number}",
                        onclick: move |_| on_event.call(QueueEvent::Open(id)),
                        "Open"
                    }
                }
                if retryable {
                    button {
                        r#type: "button",
                        class: "primary",
                        "aria-label": "Try item {number} again",
                        onclick: move |_| on_event.call(QueueEvent::Retry(id)),
                        "Try again"
                    }
                }
                button {
                    r#type: "button",
                    class: "step-button",
                    disabled: !removable,
                    "aria-label": "Remove item {number} from the queue",
                    onclick: move |_| on_event.call(QueueEvent::Remove(id)),
                    "Remove"
                }
            }
        }
    }
}

/// The opened run of a pack item: a native-only kind (the web list never holds one, so this
/// draws nothing there).
fn run_panel(screen: &QueueScreen, on_event: EventHandler<QueueEvent>) -> Element {
    #[cfg(feature = "native-api")]
    if let Some(open) = screen.open.as_ref()
        && let Some(entry) = screen
            .view
            .items
            .iter()
            .find(|entry| entry.item == open.item)
    {
        return rsx! { OpenRunPanel { open: open.clone(), number: entry.number, on_event } };
    }
    let _ = (screen, on_event);
    rsx! {}
}

#[cfg(feature = "native-api")]
#[component]
fn OpenRunPanel(open: OpenRun, number: u32, on_event: EventHandler<QueueEvent>) -> Element {
    let item = open.item;
    let run = open.view;
    let actions = run.actions();
    rsx! {
        section { class: "cq-run", "aria-label": "Item {number}",
            p { class: "cq-title", "Item {number}: {run.title}" }
            p { role: "status", "{run.phase.sentence()}" }
            progress { max: "{run.total}", value: "{run.done}" }
            p { "{run.done} of {run.total} printed, {run.failed} failed" }
            div { class: "cq-tools",
                for step in actions {
                    button {
                        key: "{step:?}",
                        r#type: "button",
                        onclick: move |_| on_event.call(QueueEvent::Run(item, step)),
                        match step {
                            PackRunAction::Pause => "Pause",
                            PackRunAction::Resume => continue_label(run.phase),
                            PackRunAction::Cancel => stop_label(run.phase),
                            PackRunAction::RetryFailed => "Retry the failed labels",
                        }
                    }
                }
                button { r#type: "button", class: "ghost", onclick: move |_| on_event.call(QueueEvent::CloseRun), "Close" }
            }
        }
    }
}

/// The sentence of a release that did not happen because the queue changed.
pub(crate) const CHANGED: &str = QUEUE_CHANGED_SENTENCE;

/// What the queue says about the failure of an action.
#[cfg(feature = "native-api")]
pub(crate) fn failure_sentence(error: &ApiError) -> &'static str {
    match (error.kind, error.code) {
        (ApiErrorKind::Busy, Some("data_dir_locked")) => {
            "Reyin's background service is using the data folder. Look again when it has finished."
        }
        (ApiErrorKind::Busy, _) => "Another window is open. Try again in a moment.",
        (_, Some("nothing_to_print")) => "Nothing is waiting to print here.",
        (_, Some("copies_below_sent")) => {
            "More copies were already sent than that. Choose at least the number already sent."
        }
        (_, Some("not_open")) => "This item has no run to open.",
        (_, Some("run_still_waits")) => RUN_STILL_WAITS_SENTENCE,
        (_, Some("item_printing")) => "An item that is printing cannot be removed.",
        _ => "Reyin could not do that. Nothing was sent.",
    }
}

/// The note under a changed-copies action when the template has a counter.
pub(crate) const COPIES_COUNTER_GAP: &str =
    "The copies changed. A counter may skip the numbers of the copies left out.";

/// The note under a retried item: it waits for its printer's next release.
const RETRIED: &str = "The item will print again with Print all.";

fn release_notice(out: QueueRelease) -> Option<&'static str> {
    match out {
        QueueRelease::Declined => Some("Nothing was sent."),
        QueueRelease::Changed => Some(CHANGED),
        _ => None,
    }
}

/// The calls one action of the list makes, through the host. `None` for an event that is about
/// the screen itself (the arrow keys, an opened run, the check box): the controller owns those.
/// Every call here is the host's; nothing sends to a printer except the two confirmed releases.
/// Both drawers call it: the desktop controller and the web one (D2, P4).
pub(crate) async fn act(
    queue: &dyn QueueApi,
    event: &QueueEvent,
    view: &QueueView,
    checked_paper: bool,
) -> Option<Result<Option<&'static str>, ApiError>> {
    let result = match event {
        QueueEvent::Move(printer, item, way) => match move_in_group(view, *printer, *item, *way) {
            Some(before) => queue.queue_move(*item, before).await.map(|()| None),
            None => Ok(None),
        },
        QueueEvent::Remove(item) => queue.queue_remove(*item).await.map(|()| None),
        QueueEvent::Clear => queue.queue_clear().await.map(|()| None),
        QueueEvent::ClearDone => queue.queue_clear_done().await.map(|()| None),
        QueueEvent::Pause => queue.queue_pause().await.map(|()| None),
        QueueEvent::PauseGroup(printer) => queue.queue_pause_group(*printer).await.map(|()| None),
        QueueEvent::SetCopies(item, copies) => match queue.queue_set_copies(*item, *copies).await {
            Ok(counter_gap) => Ok(counter_gap.then_some(COPIES_COUNTER_GAP)),
            Err(error) => Err(error),
        },
        QueueEvent::Retry(item) => queue.queue_resume_item(*item).await.map(|()| Some(RETRIED)),
        QueueEvent::PrintAll(scope) => queue
            .queue_print_all(*scope, checked_paper)
            .await
            .map(release_notice),
        QueueEvent::Continue(printer) => queue
            .queue_continue_group(*printer)
            .await
            .map(release_notice),
        _ => return None,
    };
    Some(result)
}

/// The move of `item` within the entries of `printer`, as the host wants it: the item before
/// which it goes (`None`: the end of that printer's group), or nothing when it cannot move that
/// way. An item on two printers moves in the group the person used, never the first one found.
pub(crate) fn move_in_group(
    view: &QueueView,
    printer: PrinterChoice,
    item: QueueItemRef,
    way: MoveWay,
) -> Option<Option<QueueItemRef>> {
    let group = view.groups.iter().find(|g| g.printer == printer)?;
    let index = group.entries.iter().position(|e| e.item == item)?;
    move_target_in_group(&group.entries, index, way)
}

#[cfg(test)]
mod web_sentence_tests {
    use super::*;

    /// The browser's empty drawer says how a label gets in, not that a batch has its own screen.
    #[cfg(not(feature = "native-api"))]
    #[test]
    fn the_browser_empty_drawer_names_add_to_queue() {
        assert_eq!(
            state_sentence(DrawerState::Empty),
            "No labels are waiting. Use Add to queue on the Print screen to add one."
        );
        assert!(!state_sentence(DrawerState::Empty).contains("pack"));
        assert_eq!(
            state_sentence(DrawerState::Waiting),
            DrawerState::Waiting.sentence()
        );
    }

    /// The desktop drawer keeps the sentence about batches and packs.
    #[cfg(feature = "native-api")]
    #[test]
    fn the_desktop_empty_drawer_keeps_the_batch_sentence() {
        assert_eq!(
            state_sentence(DrawerState::Empty),
            DrawerState::Empty.sentence()
        );
    }
}
