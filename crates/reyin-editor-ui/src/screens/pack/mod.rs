//! The label pack flow on screen (mockup P-31): pick a pack, choose the file, match, check
//! the labels, send.
//!
//! [`PackView`] draws a [`PackScreen`] and reports what the person did as a [`PackEvent`]; the
//! workspace ([`workspace`]) owns the state and talks to the host. Nothing here starts anything:
//! "Print now" and "Add to queue" only ask the host, which asks the person in a window of the
//! operating system. Every text from a pack file, the library, a printer or the data file is a
//! [`DisplayText`] and only ever a text node; ids are numbers.
//!
//! The text table is the preview. The selected entry is also drawn by the editor, as a layout drawing
//! of the engine's sampled text under "Drawn by the editor. The printer may differ."
//! ([`ENTRY_LAYOUT_NOTE`]); the picture is PNG bytes made by the host and nothing else crosses.

pub(crate) mod editor;
pub(crate) mod entry;
pub(crate) mod import_review;
pub(crate) mod library;
pub(crate) mod prompt;
pub(crate) mod workspace;

#[cfg(test)]
mod tests;

use crate::screens::batch::FocusHeading;
use crate::ui::stepper::{Step as StepItem, Stepper};
use dioxus::prelude::*;
use library::{LibEvent, LibraryScreen, ListActions, RowActions, SavePanel, SavePanelView};
use reyin_editor_core::screens::PrinterChoice;
use reyin_editor_core::screens::batch::data_step::{DataSummary, group_thousands};
use reyin_editor_core::screens::batch::preview_step::{DRAWING_NOTE, DrawingLoad, PrinterView};
use reyin_editor_core::screens::batch::run_step::CONFIRM_LARGE_PRINTS;
#[cfg(test)]
use reyin_editor_core::screens::pack::PackState;
use reyin_editor_core::screens::pack::PackStep;
use reyin_editor_core::screens::pack::api::{GroupRef, PackRef};
use reyin_editor_core::screens::pack::check::{
    COUNTERS_SENTENCE, CheckLoad, ENTRY_LAYOUT_NOTE, EntryRow, EntryStateView, GroupRow,
    PICK_ENTRY_SENTENCE, PackLimit, PackSummary, SECRET_REFUSED_SENTENCE, pack_needs_secret,
};
use reyin_editor_core::screens::pack::entry::{
    ENTRY_REFUSED_SENTENCE, PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE,
};
use reyin_editor_core::screens::pack::key::{
    ENTRY_FORM_AVAILABLE, ENTRY_FORM_BUILTIN_ONLY_SENTENCE, ENTRY_FORM_OFFER_SENTENCE,
    KEY_REFUSED_SENTENCE, LINK_REFUSED_SENTENCE, PREVIEW_NOTE, PromptState,
};
use reyin_editor_core::screens::pack::list::{
    FitRow, NO_FIT_SENTENCE, NO_PACKS_SENTENCE, PackRow, PackRowState, RECOGNISED_SENTENCE,
    missing_member_sentence,
};
use reyin_editor_core::screens::pack::match_step::{MemberCard, RoleView, ShapeCheck};
use reyin_editor_core::screens::pack::send::{
    ADDED_SENTENCE, BLOCKED_SENTENCE, PackRunAction, PackRunView, STOP_DISCARDS_SENTENCE,
    SendBlock, SendChoices, SendKind, blocked_sentence, can_send, key_gate,
};

/// The id of the root, which takes Escape.
pub(crate) const ROOT_ID: &str = "pk-root";
/// The id of the pack list (the keyboard test finds it by its id).
pub(crate) const PACK_LIST_ID: &str = "pk-packs";
/// The id of the group list.
pub(crate) const GROUP_LIST_ID: &str = "pk-groups";

/// What the file step shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FileLoad {
    /// Nothing chosen yet.
    Empty,
    /// The file is being read.
    Reading,
    /// The file is read.
    Read(Box<DataSummary>),
    /// The file could not be read: a fixed sentence.
    Failed(&'static str),
}

/// What happened to the plan after a send.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sent {
    /// Nothing yet.
    No,
    /// Added to the queue (`created` false: it was there already).
    Queued { created: bool },
    /// A run exists.
    Running { created: bool },
}

/// What the screen draws.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PackScreen {
    pub step: PackStep,
    /// The 390 px layout: entries are cards, not a table.
    pub narrow: bool,
    pub packs: Vec<PackRow>,
    pub packs_more: bool,
    /// The packs ranked against a file that was chosen first (`None`: no ranking asked).
    pub fits: Option<Vec<FitRow>>,
    pub chosen: Option<PackRef>,
    pub active_pack: Option<usize>,
    pub file: FileLoad,
    pub header_confirmed: bool,
    pub shape: Option<ShapeCheck>,
    pub cards: Vec<MemberCard>,
    pub roles: Vec<RoleView>,
    pub printers: Vec<PrinterView>,
    pub load: CheckLoad,
    pub groups: Vec<GroupRow>,
    pub group: Option<GroupRef>,
    pub entries: Vec<EntryRow>,
    /// The entry selected for a drawing, and what its drawing is now.
    pub entry: Option<u32>,
    pub drawing: DrawingLoad,
    /// The number of the newest request for a drawing: an answer for another is dropped.
    pub draw_no: u64,
    pub problems: Vec<EntryRow>,
    pub choices: SendChoices,
    pub sent: Sent,
    pub run: Option<PackRunView>,
    pub recovered: Vec<reyin_editor_core::screens::pack::send::RecoveredRun>,
    pub run_ref: Option<reyin_editor_core::screens::PackRunRef>,
    /// What the key box says when it is empty: asked now, wiped by time, or refused. A state word,
    /// never a length, never a character.
    pub key_hint: PromptState,
    /// A sentence about the last thing that did not work.
    pub notice: Option<&'static str>,
    /// The library screen that replaces the steps (the editor, the import review), when one is open.
    pub library: Option<LibraryScreen>,
    /// The save panel of the Match step (P-31 state 10).
    pub save_panel: Option<SavePanel>,
}

impl PackScreen {
    /// A screen at the first step with nothing loaded.
    pub(crate) fn new() -> Self {
        Self {
            step: PackStep::Pack,
            narrow: false,
            packs: Vec::new(),
            packs_more: false,
            fits: None,
            chosen: None,
            active_pack: None,
            file: FileLoad::Empty,
            header_confirmed: false,
            shape: None,
            cards: Vec::new(),
            roles: Vec::new(),
            printers: Vec::new(),
            load: CheckLoad::Planning,
            groups: Vec::new(),
            group: None,
            entries: Vec::new(),
            entry: None,
            drawing: DrawingLoad::None,
            draw_no: 0,
            problems: Vec::new(),
            choices: SendChoices::default(),
            sent: Sent::No,
            run: None,
            recovered: Vec::new(),
            run_ref: None,
            key_hint: PromptState::Empty,
            notice: None,
            library: None,
            save_panel: None,
        }
    }

    /// Whether the entry form is offered: the chosen pack takes it (the host marks the built-in key
    /// backup set, and only that one) and the build has it on.
    pub(crate) fn entry_form_open(&self) -> bool {
        ENTRY_FORM_AVAILABLE
            && self
                .chosen
                .is_some_and(|c| self.packs.iter().any(|p| p.pack == c && p.entry_form))
    }

    fn summary(&self) -> Option<&PackSummary> {
        match &self.load {
            CheckLoad::Ready(s) => Some(s),
            _ => None,
        }
    }

    /// Whether the match step may go on.
    pub(crate) fn match_ready(&self) -> bool {
        self.shape.as_ref().is_some_and(|s| {
            reyin_editor_core::screens::pack::match_step::can_continue(s, &self.cards, &self.roles)
        })
    }

    /// The state of mockup P-31 this screen is in (the check states come from the plan).
    #[cfg(test)]
    pub(crate) fn state(&self) -> PackState {
        match self.step {
            PackStep::Pack => match (&self.fits, self.chosen) {
                (Some(f), _) if f.is_empty() => PackState::NoFit,
                (_, Some(_)) => PackState::PackChosen,
                _ => PackState::PickPack,
            },
            PackStep::File => match self.file {
                FileLoad::Read(_) => PackState::FileRead,
                _ => PackState::DropFile,
            },
            PackStep::Match => {
                if self.cards.iter().any(|c| !c.problems.is_empty()) {
                    PackState::MissingColumn
                } else {
                    PackState::Match
                }
            }
            PackStep::Check | PackStep::Send => match &self.load {
                CheckLoad::Limit(_) => PackState::TooLarge,
                CheckLoad::Ready(s) => {
                    if !matches!(self.sent, Sent::No) {
                        PackState::Added
                    } else if self.step == PackStep::Send
                        && reyin_editor_core::screens::batch::run_step::needs_large_confirmation(
                            s.prints,
                        )
                    {
                        PackState::Large
                    } else if self.narrow && self.step == PackStep::Check {
                        PackState::Narrow
                    } else {
                        PackState::of_check(s)
                    }
                }
                _ => PackState::Check,
            },
        }
    }
}

/// What the person did on the screen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PackEvent {
    Back,
    Next,
    Goto(PackStep),
    ChooseFile,
    ConfirmHeader,
    Cancel,
    SelectPack(usize),
    StepPack(i8),
    BindRole(u32, PrinterChoice),
    RememberToggle(bool),
    ContinueRecovered(reyin_editor_core::screens::PackRunRef),
    StopRecovered(reyin_editor_core::screens::PackRunRef),
    SelectGroup(GroupRef),
    /// Draw this entry of the job (an entry number the host gave).
    SelectEntry(u32),
    StepGroup(i8),
    ValidOnly(bool),
    CheckedPaper(bool),
    Send(SendKind),
    /// Copy the chosen pack under this name (cleaned text by the host).
    Duplicate(String),
    /// The key box wiped itself after its time.
    KeyExpired,
    /// Check the labels of the details typed in the entry form. Carries nothing: the workspace
    /// takes the typed fields from its own draft, so no text is ever in an event.
    PlanEntered,
    Run(PackRunAction),
    CheckAgain,
    /// The pack library: new, edit, import, export, delete, save the pack.
    Lib(LibEvent),
}

fn steps(current: PackStep) -> Vec<StepItem> {
    PackStep::ALL
        .iter()
        .map(|s| match s.number().cmp(&current.number()) {
            std::cmp::Ordering::Less => StepItem::complete(s.title()),
            std::cmp::Ordering::Equal => StepItem::current(s.title()),
            std::cmp::Ordering::Greater => StepItem::upcoming(s.title()),
        })
        .collect()
}

fn limit_sentence(limit: PackLimit) -> &'static str {
    limit.sentence()
}

/// A Continue that did not get an interrupted run going.
pub(crate) const RUN_STILL_WAITS_SENTENCE: &str =
    "The run still waits. Check that every printer it uses is on and ready, then continue again.";

/// A failed read or plan, in plain words.
pub(crate) fn failure_sentence(code: Option<&'static str>) -> &'static str {
    match code {
        Some(c) if PackLimit::of_code(c).is_some() => {
            PackLimit::of_code(c).map_or("", limit_sentence)
        }
        Some("secret_refused") => SECRET_REFUSED_SENTENCE,
        Some("entry_private_key") => PRIVATE_KEY_IN_PUBLIC_FIELD_SENTENCE,
        Some("entry_refused") => ENTRY_REFUSED_SENTENCE,
        Some("key_missing") => "Type or paste the key first.",
        Some("key_not_queued") => reyin_editor_core::screens::pack::key::KEY_NOT_QUEUED_SENTENCE,
        Some("key_refused") => KEY_REFUSED_SENTENCE,
        Some("key_link_refused") => LINK_REFUSED_SENTENCE,
        Some("name_empty") => "Give the copy a name.",
        Some("pack_changed") => "The pack changed. Open it again.",
        Some("builtin_read_only") => {
            "A built-in pack cannot be changed. Duplicate it to change a copy."
        }
        Some("dialog_busy") => reyin_editor_core::screens::ApiError::DIALOG_BUSY_SENTENCE,
        Some("no_dialog") => "This build has no window to choose a file in.",
        Some("export_refused" | "export_failed") => "The pack file could not be written.",
        Some("export_inside_library") => {
            "Choose a folder outside Reyin's own folders. Nothing was written."
        }
        Some("export_not_plain") => {
            "That name is a link or a folder. Choose another file name. Nothing was written."
        }
        Some("previous_unreadable") => "The previous version cannot be read. Nothing was changed.",
        Some("save_failed") => "Reyin could not save the pack. Nothing was changed.",
        Some("review_gone") | Some("file_gone") => "Choose the file again.",
        Some("duplicate_failed") => "Reyin could not make the copy. Nothing was changed.",
        Some("role_unbound") => "Choose a printer for every role first.",
        Some("template_missing") => {
            "A label design this pack uses is not in your library. Choose another pack."
        }
        Some("data_dir_locked") => {
            "Reyin's background service is using the data folder. Check again when it has finished."
        }
        Some("invalid_not_accepted") => SendBlock::InvalidNotAccepted.sentence(),
        Some("batch_busy" | "sending") => "Reyin is busy right now. Try again in a moment.",
        Some("run_still_waits") => RUN_STILL_WAITS_SENTENCE,
        Some("already_started") => "This plan was already started, so it was not queued.",
        Some("already_queued") => "This plan is already in the queue, so it was not started.",
        Some("blocked") => BLOCKED_SENTENCE,
        _ => "Reyin could not do that. Nothing was sent.",
    }
}

/// Whether the findings list is on the screen now (only the Check step draws it).
fn findings_rendered(screen: &PackScreen) -> bool {
    screen.library.is_none()
        && screen.step == PackStep::Check
        && matches!(&screen.load, CheckLoad::Ready(s) if !s.blocking.is_empty())
}

/// The notice as shown: a refusal points at the findings only when some are rendered.
pub(crate) fn shown_notice(notice: &'static str, screen: &PackScreen) -> &'static str {
    if notice == BLOCKED_SENTENCE {
        blocked_sentence(findings_rendered(screen))
    } else {
        notice
    }
}

/// Said on the Check step when every entry has a problem: Continue is off and no finding explains it.
/// (An empty file has its own sentence, "Nothing in this file makes a label.")
pub(crate) const ALL_INVALID_SENTENCE: &str =
    "Every label has a problem, so nothing can be printed.";

/// The whole screen.
#[component]
pub(crate) fn PackView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    let layout = if screen.narrow { "pk narrow" } else { "pk" };
    rsx! {
        div {
            id: "{ROOT_ID}",
            class: "{layout}",
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    on_event.call(PackEvent::Back);
                }
            },
            Stepper {
                id: "pk-stepper",
                label: "Label pack steps",
                steps: steps(screen.step),
                on_step: move |i: usize| {
                    if let Some(step) = PackStep::ALL.get(i) {
                        on_event.call(PackEvent::Goto(*step));
                    }
                },
            }
            if let Some(notice) = screen.notice.map(|n| shown_notice(n, &screen)) {
                p { class: "pk-notice", role: "alert", "{notice}" }
            }
            if let Some(library) = screen.library.clone() {
                match library {
                    LibraryScreen::Editor(editor) => {
                        let mut editor = *editor;
                        editor.narrow = screen.narrow;
                        rsx! { editor::EditorView { screen: editor, on_event } }
                    }
                    LibraryScreen::Import(state) => rsx! {
                        import_review::ImportView { state: *state, narrow: screen.narrow, on_event }
                    },
                }
            } else {
            match screen.step {
                PackStep::Pack => rsx! { PackStepView { screen: screen.clone(), on_event } },
                PackStep::File => rsx! { FileStepView { screen: screen.clone(), on_event } },
                PackStep::Match => rsx! { MatchStepView { screen: screen.clone(), on_event } },
                PackStep::Check => rsx! { CheckStepView { screen: screen.clone(), on_event } },
                PackStep::Send => rsx! { SendStepView { screen: screen.clone(), on_event } },
            }
            }
        }
    }
}

#[component]
fn Nav(
    back: bool,
    next: Option<(&'static str, bool)>,
    on_event: EventHandler<PackEvent>,
) -> Element {
    rsx! {
        div { class: "pk-nav",
            if back {
                button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::Back), "Back" }
            }
            if let Some((label, enabled)) = next {
                button {
                    class: "primary",
                    r#type: "button",
                    disabled: !enabled,
                    onclick: move |_| on_event.call(PackEvent::Next),
                    "{label}"
                }
            }
        }
    }
}

// ---- step 1 -----------------------------------------------------------------------------------

#[component]
fn PackStepView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    let list_key = move |e: KeyboardEvent| match e.key() {
        Key::ArrowDown => {
            e.prevent_default();
            on_event.call(PackEvent::StepPack(1));
        }
        Key::ArrowUp => {
            e.prevent_default();
            on_event.call(PackEvent::StepPack(-1));
        }
        Key::Enter => {
            e.prevent_default();
            on_event.call(PackEvent::Next);
        }
        _ => {}
    };
    let active = screen
        .active_pack
        .or((!screen.packs.is_empty()).then_some(0));
    rsx! {
        FocusHeading { title: "Pick a pack" }
        p { class: "pk-lead",
            "A pack is a set of different labels for one job. It reads one file and prints the labels that file calls for, once. It is not a batch, which prints one label again and again."
        }
        if let Some(fits) = &screen.fits {
            section { class: "pk-fits", "aria-label": "Packs that fit your file",
                h3 { "Packs that fit your file" }
                if fits.is_empty() {
                    p { class: "pk-empty", "{NO_FIT_SENTENCE}" }
                }
                for (i, fit) in fits.iter().enumerate() {
                    div { key: "{i}", class: "pk-fit",
                        span { class: "pk-chip", "{fit.band.label()}" }
                        span { class: "pk-name", "{fit.name}" }
                        if fit.recognised {
                            span { class: "pk-chip", "{RECOGNISED_SENTENCE}" }
                        }
                        if let Some(sentence) = missing_member_sentence(fit) {
                            span { class: "pk-missing", "{sentence}" }
                        }
                        if fit.ambiguous {
                            span { class: "pk-missing", "Another pack fits about as well." }
                        }
                    }
                }
            }
        }
        if !screen.recovered.is_empty() {
            section { class: "pk-recovered", "aria-label": "Runs waiting",
                h3 { "Runs waiting for you" }
                p { class: "pk-sub", "These runs were not finished. Nothing prints until you continue one." }
                for (i, found) in screen.recovered.iter().enumerate() {
                    RecoveredView { key: "{i}", found: found.clone(), on_event }
                }
            }
        }
        ListActions { on_event }
        if screen.packs.is_empty() && screen.fits.is_none() {
            p { class: "pk-empty", "{NO_PACKS_SENTENCE}" }
        }
        div {
            id: "{PACK_LIST_ID}",
            class: "pk-list",
            role: "listbox",
            tabindex: "0",
            "aria-label": "Your packs",
            "aria-activedescendant": active.map(|i| format!("pk-pack-{i}")),
            onkeydown: list_key,
            for (i, pack) in screen.packs.iter().enumerate() {
                div {
                    key: "{i}",
                    id: "pk-pack-{i}",
                    class: if screen.chosen == Some(pack.pack) { "pk-card selected" } else { "pk-card" },
                    role: "option",
                    "aria-selected": "{screen.chosen == Some(pack.pack)}",
                    "aria-disabled": "{pack.state == PackRowState::Unreadable}",
                    onclick: move |_| on_event.call(PackEvent::SelectPack(i)),
                    h4 {
                        "{pack.name}"
                        if let Some(chip) = pack.badge.chip() {
                            " "
                            span { class: "pk-chip", "{chip}" }
                        }
                        if pack.asks_for_key {
                            " "
                            span { class: "pk-chip", "Asks for a key" }
                        }
                    }
                    if let Some(sentence) = pack.state.sentence() {
                        p { class: "pk-bad", "{sentence}" }
                    } else {
                        if let Some(d) = &pack.description {
                            p { "{d}" }
                        }
                        p { class: "pk-members", "{pack.member_summary()}" }
                        p { class: "pk-sub", "{pack.shape.label()}" }
                        if !pack.badge.editable() {
                            p { class: "pk-sub", "Built in: it cannot be changed. Duplicate it to make your own." }
                        }
                        if pack.asks_for_key {
                            if ENTRY_FORM_AVAILABLE && pack.entry_form {
                                p { class: "pk-sub", "The private key is asked when you print and is never saved. {ENTRY_FORM_OFFER_SENTENCE}" }
                            } else {
                                p { class: "pk-sub", "The private key is asked when you print and is never saved. {ENTRY_FORM_BUILTIN_ONLY_SENTENCE}" }
                            }
                        }
                        if let Some(last) = &pack.last_used {
                            p { class: "pk-sub", "Last used {last}" }
                        }
                    }
                    RowActions { index: i, pack: pack.clone(), on_event }
                }
            }
        }
        if screen.packs_more {
            p { class: "pk-sub", "More packs are saved than shown. Only the first {screen.packs.len()} are listed." }
        }
        DuplicateBox { enabled: screen.chosen.is_some(), on_event }
        Nav { back: false, next: Some(("Choose the file", screen.chosen.is_some())), on_event }
    }
}

/// "Duplicate this pack": a name and a button. A built-in pack cannot be changed, so a copy is how
/// the person makes one of their own.
#[component]
fn DuplicateBox(enabled: bool, on_event: EventHandler<PackEvent>) -> Element {
    let mut open = use_signal(|| false);
    let mut name = use_signal(String::new);
    rsx! {
        div { class: "pk-dup",
            if open() {
                label { r#for: "pk-dup-name", "Name of the copy" }
                input {
                    id: "pk-dup-name",
                    r#type: "text",
                    maxlength: "80",
                    value: "{name}",
                    oninput: move |e| name.set(e.value()),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            e.stop_propagation();
                            on_event.call(PackEvent::Duplicate(name()));
                            open.set(false);
                            name.set(String::new());
                        } else if e.key() == Key::Escape {
                            e.stop_propagation();
                            open.set(false);
                        }
                    },
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    onclick: move |_| {
                        on_event.call(PackEvent::Duplicate(name()));
                        open.set(false);
                        name.set(String::new());
                    },
                    "Make the copy"
                }
            } else {
                button {
                    class: "secondary",
                    r#type: "button",
                    disabled: !enabled,
                    onclick: move |_| open.set(true),
                    "Duplicate this pack\u{2026}"
                }
            }
        }
    }
}

// ---- step 2 -----------------------------------------------------------------------------------

#[component]
fn FileStepView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    rsx! {
        FocusHeading { title: "Choose the file" }
        if screen.entry_form_open() {
            entry::EntryFormView { on_event }
            h3 { "Or choose a file" }
        }
        match &screen.file {
            FileLoad::Empty => rsx! {
                p { class: "pk-lead", "Choose the file the labels come from. Reyin opens the window of your computer so you pick it yourself." }
                button { class: "primary", r#type: "button", onclick: move |_| on_event.call(PackEvent::ChooseFile), "Choose a file\u{2026}" }
            },
            FileLoad::Reading => rsx! {
                p { role: "status", "Reading the file\u{2026}" }
                button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::Cancel), "Cancel" }
            },
            FileLoad::Failed(sentence) => rsx! {
                p { class: "pk-bad", role: "alert", "{sentence}" }
                button { class: "primary", r#type: "button", onclick: move |_| on_event.call(PackEvent::ChooseFile), "Choose another file" }
            },
            FileLoad::Read(summary) => rsx! {
                dl { class: "pk-facts",
                    div { dt { "File" } dd { "{summary.file_name}" } }
                    div { dt { "Rows" } dd { "{group_thousands(summary.rows)}" } }
                    div { dt { "Columns" } dd { "{summary.columns.len()}" } }
                }
                if summary.header_needs_confirmation && !screen.header_confirmed {
                    p { class: "pk-notice", role: "alert", "Reyin is not sure whether the first row holds the column names." }
                    button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::ConfirmHeader), "Yes, the first row holds names" }
                }
                ul { class: "pk-columns", "aria-label": "Columns",
                    for (i, name) in summary.columns.iter().enumerate().take(24) {
                        li { key: "{i}", "{name}" }
                    }
                }
                button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::ChooseFile), "Choose another file" }
            },
        }
        Nav {
            back: true,
            next: Some((
                "Match the file",
                matches!(&screen.file, FileLoad::Read(s) if !s.header_needs_confirmation || screen.header_confirmed),
            )),
            on_event,
        }
    }
}

// ---- step 3 -----------------------------------------------------------------------------------

#[component]
fn MatchStepView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    let ready = screen.match_ready();
    rsx! {
        FocusHeading { title: "Match the file to the pack" }
        if let Some(shape) = &screen.shape {
            if let Some(sentence) = shape.sentence() {
                p { class: "pk-bad", role: "alert", "{sentence}" }
            }
        }
        if screen.cards.is_empty() {
            p { class: "pk-ok", "Every label of the pack finds its columns in this file." }
        }
        for (i, card) in screen.cards.iter().enumerate() {
            details { key: "{i}", class: "pk-member", open: true,
                summary { "{card.title}" }
                ul {
                    for (j, problem) in card.problems.iter().enumerate() {
                        li { key: "{j}", class: "pk-bad", "{problem.sentence()}" }
                    }
                }
            }
        }
        section { class: "pk-roles", "aria-label": "Printers",
            h3 { "Printers" }
            for (i, role) in screen.roles.iter().enumerate() {
                div { key: "{i}", class: "pk-role",
                    label { r#for: "pk-role-{i}", "{role.role}" }
                    select {
                        id: "pk-role-{i}",
                        onchange: move |e| {
                            if let Ok(n) = e.value().parse::<u32>() {
                                on_event.call(PackEvent::BindRole(i as u32, PrinterChoice::issue(n)));
                            }
                        },
                        option { value: "", selected: role.printer.is_none(), "Choose a printer" }
                        for printer in screen.printers.iter() {
                            option {
                                key: "{printer.choice.index()}",
                                value: "{printer.choice.index()}",
                                selected: role.printer == Some(printer.choice),
                                "{printer.name}"
                            }
                        }
                    }
                    if role.remembered {
                        span { class: "pk-sub", "Remembered for this pack" }
                    }
                }
            }
            if screen.printers.is_empty() {
                p { class: "pk-sub", "Reyin has not found a printer yet." }
            }
        }
        if let Some(panel) = screen.save_panel.clone() {
            SavePanelView { panel, on_event }
        }
        Nav { back: true, next: Some(("Check the labels", ready)), on_event }
    }
}

// ---- step 4 -----------------------------------------------------------------------------------

#[component]
fn EntryView(
    entry: EntryRow,
    narrow: bool,
    selected: bool,
    on_event: EventHandler<PackEvent>,
) -> Element {
    let state = match &entry.state {
        EntryStateView::Ready => "Ready",
        EntryStateView::Skipped(_) => "Left out",
        EntryStateView::Invalid(_) => "Problem",
    };
    let sentence = entry.state.sentence();
    let number = entry.number;
    if narrow {
        return rsx! {
            li { class: if selected { "pk-entry-card selected" } else { "pk-entry-card" },
                button {
                    id: "pk-entry-{number}",
                    class: "pk-pick",
                    r#type: "button",
                    "aria-pressed": "{selected}",
                    onclick: move |_| on_event.call(PackEvent::SelectEntry(number)),
                    strong { "{entry.member}" }
                }
                span { class: "pk-sub", "{state}, {entry.copies} copies" }
                if let Some(s) = sentence { span { class: "pk-bad", "{s}" } }
                for (i, t) in entry.texts.iter().enumerate() {
                    span { key: "{i}", "{t.name}: {t.value}" }
                }
            }
        };
    }
    rsx! {
        tr { class: if selected { "selected" } else { "" },
            td {
                button {
                    id: "pk-entry-{number}",
                    class: "pk-pick",
                    r#type: "button",
                    "aria-pressed": "{selected}",
                    onclick: move |_| on_event.call(PackEvent::SelectEntry(number)),
                    "{entry.member}"
                }
            }
            td { "{entry.copies}" }
            td { "{state}" }
            td {
                if let Some(s) = sentence { span { class: "pk-bad", "{s}" } }
                for (i, t) in entry.texts.iter().enumerate() {
                    span { key: "{i}", class: "pk-text", "{t.name}: {t.value}" }
                }
            }
        }
    }
}

/// The drawing of the selected entry, or the sentence that says why there is none.
#[component]
fn EntryDrawing(drawing: DrawingLoad) -> Element {
    rsx! {
        section { class: "pk-drawing", id: "pk-drawing", "aria-label": "Drawing of the selected label",
            match drawing {
                DrawingLoad::None => rsx! { p { class: "pk-sub", "{PICK_ENTRY_SENTENCE}" } },
                DrawingLoad::Asking => rsx! { p { class: "pk-sub", role: "status", "Drawing the label\u{2026}" } },
                DrawingLoad::Reason(reason) => rsx! { p { class: "pk-sub", role: "status", "{reason.sentence()}" } },
                DrawingLoad::Drawn(drawn) => {
                    let (rendered, scale) = crate::screens::batch::preview_step::drawn_picture(&drawn);
                    let none = crate::print::realsize::Guard { top: 0.0, right: 0.0, bottom: 0.0, left: 0.0 };
                    rsx! {
                        crate::print_tab::LabelPreview {
                            rendered,
                            alt: "Drawing of the selected label".to_owned(),
                            guard: none,
                            scale,
                            bare: true,
                            group_label: "Drawing of the selected label",
                        }
                        p { class: "pk-sub", id: "pk-drawing-note", "{DRAWING_NOTE}" }
                        p { class: "pk-sub", id: "pk-drawing-layout", "{ENTRY_LAYOUT_NOTE}" }
                    }
                }
            }
        }
    }
}

#[component]
fn CheckStepView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    let summary = screen.summary().cloned();
    let can_go = summary
        .as_ref()
        .is_some_and(|s| s.has_labels() && pack_needs_secret(s).is_none() && s.blocking.is_empty());
    rsx! {
        FocusHeading { title: "Check the labels" }
        match &screen.load {
            CheckLoad::Planning => rsx! {
                p { role: "status", "Checking the labels\u{2026}" }
                button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::Cancel), "Cancel" }
            },
            CheckLoad::Limit(limit) => rsx! { p { class: "pk-bad", role: "alert", "{limit.sentence()}" } },
            CheckLoad::Failed(code) => rsx! {
                p { class: "pk-bad", role: "alert", "{failure_sentence(*code)}" }
                if *code == Some("data_dir_locked") {
                    button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::CheckAgain), "Check again" }
                }
            },
            CheckLoad::Ready(s) => rsx! { CheckBody { screen: screen.clone(), summary: (**s).clone(), on_event } },
        }
        Nav { back: true, next: Some(("Continue to send", can_go)), on_event }
    }
}

#[component]
fn CheckBody(
    screen: PackScreen,
    summary: PackSummary,
    on_event: EventHandler<PackEvent>,
) -> Element {
    let group_key = move |e: KeyboardEvent| match e.key() {
        Key::ArrowDown => {
            e.prevent_default();
            on_event.call(PackEvent::StepGroup(1));
        }
        Key::ArrowUp => {
            e.prevent_default();
            on_event.call(PackEvent::StepGroup(-1));
        }
        _ => {}
    };
    let counts = summary.counts_line();
    let printers = summary.printer_line();
    let secret = pack_needs_secret(&summary);
    rsx! {
        h3 { class: "pk-counts", "{counts}" }
        if !printers.is_empty() {
            p { class: "pk-printers", "{printers}" }
        }
        if let Some(sentence) = secret {
            p { class: "pk-bad", role: "alert", "{sentence}" }
        }
        if summary.key_prompt.is_some() {
            p { class: "pk-notice", "{PREVIEW_NOTE}" }
        }
        for (i, b) in summary.blocking.iter().enumerate() {
            p { key: "b{i}", class: "pk-bad", role: "alert", "{b.sentence()}" }
        }
        for (i, n) in summary.notices.iter().enumerate() {
            p { key: "n{i}", class: "pk-notice", "{n.sentence()}" }
        }
        if summary.key_empty_rows > 0 {
            p { class: "pk-notice", "{summary.key_empty_rows} rows have no job name and are left out." }
        }
        if summary.has_counters {
            p { class: "pk-sub", "{COUNTERS_SENTENCE}" }
        }
        if !summary.has_labels() && summary.invalid == 0 {
            p { class: "pk-empty", "Nothing in this file makes a label." }
        }
        if !summary.has_labels() && summary.invalid > 0 {
            p { class: "pk-bad", role: "alert", "{ALL_INVALID_SENTENCE}" }
        }
        ul { class: "pk-members-total", "aria-label": "Labels by member",
            for (i, m) in summary.members.iter().enumerate() {
                li { key: "{i}", "{m.member}: {m.labels}" }
            }
        }
        div { class: "pk-check",
            div {
                id: "{GROUP_LIST_ID}",
                class: "pk-groups",
                role: "listbox",
                tabindex: "0",
                "aria-label": "Jobs",
                "aria-activedescendant": screen
                    .groups
                    .iter()
                    .find(|g| screen.group == Some(g.group))
                    .or(screen.groups.first())
                    .map(|g| format!("pk-group-{}", g.number)),
                onkeydown: group_key,
                for g in screen.groups.iter() {
                    {
                        let group = g.group;
                        let selected = screen.group == Some(group);
                        rsx! {
                            div {
                                key: "{g.number}",
                                id: "pk-group-{g.number}",
                                class: if selected { "pk-group selected" } else { "pk-group" },
                                role: "option",
                                "aria-selected": "{selected}",
                                onclick: move |_| on_event.call(PackEvent::SelectGroup(group)),
                                span { "{g.key}" }
                                span { class: "pk-chip", "{g.state.label()}" }
                            }
                        }
                    }
                }
            }
            div { class: "pk-entries",
                if screen.narrow {
                    ul { class: "pk-entry-cards", "aria-label": "Labels of the job",
                        for e in screen.entries.iter() {
                            EntryView { key: "{e.number}", entry: e.clone(), narrow: true, selected: screen.entry == Some(e.number), on_event }
                        }
                    }
                } else {
                    table { class: "pk-table", "aria-label": "Labels of the job",
                        thead { tr { th { "Label" } th { "Copies" } th { "State" } th { "Text" } } }
                        tbody {
                            for e in screen.entries.iter() {
                                EntryView { key: "{e.number}", entry: e.clone(), narrow: false, selected: screen.entry == Some(e.number), on_event }
                            }
                        }
                    }
                }
                EntryDrawing { drawing: screen.drawing.clone() }
            }
        }
        if summary.skipped + summary.invalid > 0 {
            section { class: "pk-skipped", "aria-label": "Left out",
                h3 { "Skipped ({summary.skipped + summary.invalid})" }
                ul {
                    for e in screen.problems.iter().take(100) {
                        li { key: "{e.number}",
                            span { "{e.member}" }
                            if let Some(s) = e.state.sentence() { span { class: "pk-sub", " {s}" } }
                        }
                    }
                }
            }
        }
    }
}

// ---- step 5 -----------------------------------------------------------------------------------

#[component]
fn SendStepView(screen: PackScreen, on_event: EventHandler<PackEvent>) -> Element {
    let Some(summary) = screen.summary().cloned() else {
        return rsx! { FocusHeading { title: "Send" } p { "Check the labels first." } };
    };
    let allowed = can_send(&summary, screen.choices);
    // Whether the key box holds something: a yes or no, never the key (the buffer is the field's).
    let filled = !prompt::use_key_buffer().buffer.read().is_empty();
    let print_gate = allowed.and_then(|_| key_gate(&summary, filled, SendKind::PrintNow));
    let queue_gate = allowed.and_then(|_| key_gate(&summary, filled, SendKind::AddToQueue));
    let reason = print_gate.err().or(queue_gate.err()).map(|b| match b {
        // The send step does not draw the findings, so do not point at them.
        SendBlock::Blocking => blocked_sentence(false),
        other => other.sentence(),
    });
    let ok = allowed.is_ok();
    let print_ok = print_gate.is_ok();
    let queue_ok = queue_gate.is_ok();
    let key_prompt = summary.key_prompt.clone();
    let counts = summary.counts_line();
    let printers = summary.printer_line();
    let large =
        reyin_editor_core::screens::batch::run_step::needs_large_confirmation(summary.prints);
    rsx! {
        match &screen.sent {
            Sent::Queued { created } => rsx! {
                FocusHeading { title: "Added to the queue" }
                p { role: "status", "{ADDED_SENTENCE}" }
                if !*created { p { class: "pk-sub", "It was in the queue already." } }
            },
            Sent::Running { created } => rsx! {
                FocusHeading { title: "Printing" }
                if !*created { p { class: "pk-sub", "This plan was already started." } }
                if let Some(run) = &screen.run { RunPanel { run: run.clone(), on_event } }
            },
            Sent::No => rsx! {
                FocusHeading { title: "Send" }
                p { class: "pk-counts", "{counts}" }
                if !printers.is_empty() { p { class: "pk-printers", "{printers}" } }
                if summary.invalid > 0 {
                    label { class: "pk-check-row",
                        input {
                            r#type: "checkbox",
                            checked: screen.choices.valid_only,
                            onchange: move |e| on_event.call(PackEvent::ValidOnly(e.checked())),
                        }
                        "Print the valid ones ({summary.invalid} with a problem are left out)"
                    }
                }
                if large {
                    p { class: "pk-notice", "That is more than {group_thousands(CONFIRM_LARGE_PRINTS)} prints, counting every copy: {group_thousands(summary.prints)}." }
                    label { class: "pk-check-row",
                        input {
                            r#type: "checkbox",
                            checked: screen.choices.checked_paper,
                            onchange: move |e| on_event.call(PackEvent::CheckedPaper(e.checked())),
                        }
                        "I checked the printers and paper"
                    }
                }
                label { class: "pk-check-row",
                    input {
                        r#type: "checkbox",
                        checked: screen.choices.remember,
                        onchange: move |e| on_event.call(PackEvent::RememberToggle(e.checked())),
                    }
                    "Remember these printers for this pack (only the printers you confirm in the window)"
                }
                if let Some(prompt) = key_prompt.clone() {
                    p { class: "pk-notice", "{PREVIEW_NOTE}" }
                    prompt::PromptField {
                        prompt,
                        hint: screen.key_hint,
                        on_expired: move |()| on_event.call(PackEvent::KeyExpired),
                    }
                    prompt::KeyGuideView {}
                }
                if let Some(reason) = reason { p { class: "pk-sub", "{reason}" } }
                div { class: "pk-nav",
                    button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::Back), "Back" }
                    button { class: "primary", r#type: "button", disabled: !(ok && queue_ok), onclick: move |_| on_event.call(PackEvent::Send(SendKind::AddToQueue)), "Add to queue" }
                    button { class: "secondary", r#type: "button", disabled: !(ok && print_ok), onclick: move |_| on_event.call(PackEvent::Send(SendKind::PrintNow)), "Print now" }
                }
                p { class: "pk-sub", "Reyin asks you in a window of your computer before anything is sent or queued." }
            },
        }
    }
}

#[component]
fn RunPanel(run: PackRunView, on_event: EventHandler<PackEvent>) -> Element {
    let actions = run.actions();
    rsx! {
        section { class: "pk-run", "aria-label": "Run",
            p { class: "pk-name", "{run.title}" }
            p { role: "status", "{run.phase.sentence()}" }
            if run.phase.in_doubt() {
                p { class: "pk-notice", "{STOP_DISCARDS_SENTENCE}" }
            }
            progress { max: "{run.total}", value: "{run.done}" }
            p { "{run.done} of {run.total} printed, {run.failed} failed" }
            div { class: "pk-nav",
                for step in actions {
                    button {
                        key: "{step:?}",
                        class: "secondary",
                        r#type: "button",
                        onclick: move |_| on_event.call(PackEvent::Run(step)),
                        match step {
                            PackRunAction::Pause => "Pause",
                            PackRunAction::Resume => continue_label(run.phase),
                            PackRunAction::Cancel => stop_label(run.phase),
                            PackRunAction::RetryFailed => "Retry the failed labels",
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn RecoveredView(
    found: reyin_editor_core::screens::pack::send::RecoveredRun,
    on_event: EventHandler<PackEvent>,
) -> Element {
    let run = found.run;
    let actions = found.view.actions();
    rsx! {
        div { class: "pk-fit",
            span { class: "pk-name", "{found.view.title}" }
            span { "{found.view.phase.sentence()}" }
            span { class: "pk-sub", "{found.view.done} of {found.view.total} printed" }
            for step in actions {
                match step {
                    PackRunAction::Resume => rsx! {
                        button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::ContinueRecovered(run)), "{continue_label(found.view.phase)}" }
                    },
                    PackRunAction::Cancel => rsx! {
                        button { class: "secondary", r#type: "button", onclick: move |_| on_event.call(PackEvent::StopRecovered(run)), "{stop_label(found.view.phase)}" }
                    },
                    _ => rsx! {},
                }
            }
        }
    }
}

/// The Continue button's words: on an interrupted run it says what it risks.
pub(crate) fn continue_label(
    phase: reyin_editor_core::screens::pack::send::PackRunPhase,
) -> &'static str {
    if phase == reyin_editor_core::screens::pack::send::PackRunPhase::Interrupted {
        "Continue (labels may come out twice)"
    } else {
        "Continue"
    }
}

/// The Stop button's words: on a run with a label in doubt it says what is lost.
pub(crate) fn stop_label(
    phase: reyin_editor_core::screens::pack::send::PackRunPhase,
) -> &'static str {
    if phase.in_doubt() {
        "Stop (the labels not yet printed are discarded)"
    } else {
        "Stop"
    }
}
