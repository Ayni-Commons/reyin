//! The Printers section of Settings: the printers the person has used, with a
//! way to make one the default, give it a nickname, open its printer setup and
//! forget it.
//!
//! This module owns no printer state. The list, the driver settings, the
//! default and the printer used last belong to `print::prefs`; every change
//! here is one call to it, and the list is read again from storage after each
//! change (also a refused one), so what is shown is always what is stored.
//! Saved setups belong to the user library and are only read here. The module
//! owns the section's passing state: which row is being renamed, which row
//! waits for the "Forget" answer, the last result line and where the keyboard
//! goes next.

use crate::print::prefs::{self, KnownPrinter, PrinterList};
use crate::printer_picker;
use dioxus::prelude::*;
use std::rc::Rc;

/// Raised after every change so the list is read from storage again.
static REVISION: GlobalSignal<u32> = Signal::global(|| 0);

/// The key of the printer waiting for the "Forget" answer.
static FORGET_ASKING: GlobalSignal<Option<String>> = Signal::global(|| None);

/// The key of the printer whose nickname is being typed.
static RENAMING: GlobalSignal<Option<String>> = Signal::global(|| None);

/// What the last change did, or why it was not kept.
static STATUS: GlobalSignal<String> = Signal::global(String::new);

/// Where the keyboard goes once the page shows the result of an answer: the
/// control that was pressed is often gone by then (a closed box, a forgotten row).
static FOCUS: GlobalSignal<Option<Focus>> = Signal::global(|| None);

/// A place the keyboard is sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Focus {
    /// The Rename button of the row with this key.
    Rename(String),
    /// The Forget button of the row with this key.
    Forget(String),
    /// The result line under the list.
    Status,
}

/// What the section says when no printer was ever used.
const EMPTY_TEXT: &str =
    "No printers yet. Choose a printer from Print, and it will be listed here.";

/// What the web build says about the browser's own USB permission.
const WEB_USB_NOTE: &str = "Forgetting a USB printer here does not take away the browser's permission to use it. To remove that permission, open the browser's site settings for this page.";

/// What the section says when the stored list could not be read and a copy
/// of it is kept.
const LIST_COPY_KEPT: &str = "Your saved printers could not be read, so the list starts again. Reyin kept a copy of the old list.";

/// What the section says when the stored list could not be read and the copy
/// could not be written either. Nothing replaces the list in that state.
const LIST_NOT_READ: &str = "Your saved printers could not be read, and Reyin could not keep a copy. The old list is left as it is, and nothing new is saved in it.";

/// What the section says when the saved setups could not be read.
const SETUPS_NOT_READ: &str =
    "Your saved setups could not be read, so they are not listed here. They are not changed.";

/// The most saved setups named in one line; the rest are counted.
const MAX_SETUPS_NAMED: usize = 8;

/// The longest address shown in a row (characters).
const MAX_ADDRESS: usize = 120;

/// Whether this is the browser build, where the browser keeps USB permissions.
const fn web_build() -> bool {
    !cfg!(feature = "desktop")
}

/// A saved setup of the user library, as far as this section reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedSetup {
    name: String,
    printer_key: String,
}

/// Everything the section shows, read from storage in one go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Shown {
    list: PrinterList,
    last_used: Option<String>,
    setups: Vec<SavedSetup>,
    /// What to say about a stored list that could not be read.
    notice: prefs::ListNotice,
    /// Whether the saved setups could not be read.
    setups_unreadable: bool,
}

/// Read the stored printers and the saved setups. The library is read without
/// changing it. The one thing this may write is the copy of a stored printer
/// list that cannot be read, so the line that says a copy was kept is true.
fn load_shown() -> Shown {
    let notice = prefs::list_notice();
    let library = crate::storage::read_library();
    let setups = library
        .iter()
        .flat_map(|library| library.printer_presets.iter())
        .map(|preset| SavedSetup {
            name: prefs::clean_name(&preset.name, 80),
            printer_key: prefs::printer_key(&preset.printer),
        })
        .collect();
    Shown {
        list: prefs::known_printers(),
        last_used: prefs::last_used_key(),
        setups,
        notice,
        setups_unreadable: library.is_err(),
    }
}

/// How the printer is connected, in plain words; `None` when the entry does
/// not say (an entry written before choices were kept, or a plain choice).
/// A network printer also shows its address, read from the stored choice, so
/// the row always says where a print would go.
pub(crate) fn connection_words(printer: &KnownPrinter) -> Option<String> {
    use reyin_model::transport::TransportKind;
    let choice = printer.choice.as_str();
    if choice == "sim" {
        return Some(printer_picker::transport_label(TransportKind::Sim).to_string());
    }
    if let Some((kind, address, _)) = printer_picker::choice_fields(choice) {
        let label = printer_picker::transport_label(kind);
        let address = prefs::clean_name(address, MAX_ADDRESS);
        return Some(if kind == TransportKind::Tcp && !address.is_empty() {
            format!("{label} · {address}")
        } else {
            label.to_string()
        });
    }
    #[cfg(not(feature = "desktop"))]
    {
        // A network printer shows the address it would print to, as the desktop's does.
        if crate::raster_job::profile_of_choice(choice).is_some()
            && let Some(address) = crate::raster_job::tcp_address_of_choice(choice)
        {
            return Some(format!(
                "{} · {}",
                printer_picker::transport_label(TransportKind::Tcp),
                prefs::clean_name(address, MAX_ADDRESS)
            ));
        }
        if crate::raster_job::profile_of_choice(choice).is_some() {
            let kind = if crate::raster_job::ble_id_of_choice(choice).is_some() {
                TransportKind::Ble
            } else {
                TransportKind::Usb
            };
            return Some(printer_picker::transport_label(kind).to_string());
        }
        if crate::web_print::print_endpoint(choice).is_some() {
            return Some(format!(
                "{} · {}",
                printer_picker::transport_label(TransportKind::Tcp),
                prefs::clean_name(choice, MAX_ADDRESS)
            ));
        }
    }
    None
}

/// Whether the printer is a USB printer the browser keeps the permission for.
fn browser_usb(printer: &KnownPrinter) -> bool {
    #[cfg(not(feature = "desktop"))]
    {
        crate::raster_job::profile_of_choice(&printer.choice).is_some()
            && crate::raster_job::ble_id_of_choice(&printer.choice).is_none()
            && crate::raster_job::tcp_address_of_choice(&printer.choice).is_none()
    }
    #[cfg(feature = "desktop")]
    {
        let _ = printer;
        false
    }
}

/// The printer's profile by its catalogue name. The profile id comes from the
/// stored choice, or from the key (`id@profile`) for an entry without one.
/// `None` for a printer that has no profile to choose here: the Simulator,
/// and in the browser build a print server.
pub(crate) fn profile_words(printer: &KnownPrinter) -> Option<String> {
    if printer.choice == "sim" {
        return None;
    }
    let id = crate::print::discovery::profile_id_of(&printer.choice).or_else(|| {
        printer
            .key
            .rsplit_once('@')
            .map(|(_, profile)| prefs::clean_name(profile, 80))
    });
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        #[cfg(not(feature = "desktop"))]
        if crate::web_print::print_endpoint(&printer.choice).is_some() {
            return None;
        }
        return Some("No profile chosen yet".to_string());
    };
    Some(match reyin_profiles::Catalog::builtin().device(&id) {
        Some(profile) => format!("Profile: {} {}", profile.vendor, profile.model),
        None => format!("Profile: {id} (no longer available)"),
    })
}

/// Why this printer cannot be made the default, when it cannot.
pub(crate) fn default_blocker(printer: &KnownPrinter) -> Option<&'static str> {
    if prefs::can_be_default(printer) {
        None
    } else if printer.choice.is_empty() {
        Some("Use this printer once from Print; after that it can be the default.")
    } else if web_build() {
        Some("The browser keeps this printer itself, so Reyin cannot start with it as the default.")
    } else {
        Some("Reyin cannot start with this printer, so it cannot be the default.")
    }
}

/// The question asked before a printer is forgotten. It names everything that
/// goes and says what stays.
pub(crate) fn forget_question(
    name: &str,
    is_default: bool,
    is_last_used: bool,
    chosen_in_print: bool,
) -> String {
    let mut text = format!(
        "Forget “{name}”? Reyin removes its name and its print settings (extra feed and image shift)."
    );
    text.push_str(match (is_default, is_last_used) {
        (true, true) => {
            " It is the default printer and the printer used last, so Reyin will start with no printer chosen."
        }
        (true, false) => {
            " It is the default printer, so Reyin goes back to starting with the printer used last."
        }
        (false, true) => {
            " It is the printer used last, so Reyin will start with no printer chosen."
        }
        (false, false) => "",
    });
    if chosen_in_print {
        text.push_str(" It is the printer chosen in Print now; Print will have no printer chosen.");
    }
    text.push_str(" Saved setups, labels and prints already in the queue are not changed.");
    text
}

/// Names for a line of saved setups: the first few, then a count of the rest.
fn setup_names(names: &[&str]) -> String {
    let shown = names
        .iter()
        .take(MAX_SETUPS_NAMED)
        .map(|name| format!("“{name}”"))
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(MAX_SETUPS_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Record the result of a change, have the list read again from storage
/// (whether the change was kept or refused) and say where the keyboard goes.
/// The result line is a live region, so the result is announced either way.
fn finish(result: Result<String, String>, focus: Focus) {
    *STATUS.write() = match result {
        Ok(done) => done,
        Err(reason) => format!("Reyin could not save this change. {reason}"),
    };
    *REVISION.write() += 1;
    *FOCUS.write() = Some(focus);
}

/// The name shown for the printer filed under `key`, read from storage.
fn name_of(key: &str) -> String {
    prefs::known_printers()
        .get(key)
        .map_or_else(|| prefs::clean_name(key, 200), KnownPrinter::shown_name)
}

/// "Set as default" was pressed. That button is gone from a default row, so
/// the keyboard goes to the row's Rename button.
fn make_default(key: &str) {
    let name = name_of(key);
    finish(
        prefs::set_default_printer(Some(key))
            .map(|()| format!("The next time Reyin opens, it starts with “{name}”.")),
        Focus::Rename(key.to_string()),
    );
}

/// "Use the printer used last" was pressed: there is no default any more.
/// The button goes with the default, so the result line takes the keyboard.
fn use_last_used() {
    finish(
        prefs::set_default_printer(None).map(|()| {
            "The next time Reyin opens, it starts with the printer used last.".to_string()
        }),
        Focus::Status,
    );
}

/// "OK" on the notice about a list that could not be read: it is not shown
/// again (the copy stays). The button goes, so the result line takes the keyboard.
fn dismiss_notice() {
    finish(
        prefs::dismiss_list_notice()
            .map(|()| "The copy of the old list is still kept.".to_string()),
        Focus::Status,
    );
}

/// "Rename" was pressed: show the nickname box of this row (one at a time).
fn begin_rename(key: &str) {
    *FORGET_ASKING.write() = None;
    *RENAMING.write() = Some(key.to_string());
}

/// The nickname box was left without saving (Cancel or Escape): the keyboard
/// goes back to the row's Rename button.
fn cancel_rename(key: &str) {
    *RENAMING.write() = None;
    *FOCUS.write() = Some(Focus::Rename(key.to_string()));
}

/// Save the typed nickname; an empty one gives the printer its own name back.
fn apply_rename(key: &str, typed: &str) {
    *RENAMING.write() = None;
    finish(
        prefs::rename_printer(key, typed).map(|()| {
            if prefs::clean_name(typed, prefs::MAX_NICKNAME).is_empty() {
                "The printer has its own name again.".to_string()
            } else {
                format!("Renamed to “{}”.", name_of(key))
            }
        }),
        Focus::Rename(key.to_string()),
    );
}

/// "Forget" was pressed: ask first, change nothing.
fn ask_forget(key: &str) {
    *RENAMING.write() = None;
    *FORGET_ASKING.write() = Some(key.to_string());
}

/// The person said no: nothing is forgotten, and the keyboard goes back to
/// the row's Forget button.
fn cancel_forget() {
    if let Some(key) = FORGET_ASKING.write().take() {
        *FOCUS.write() = Some(Focus::Forget(key));
    }
}

/// The person said yes: forget the printer. When it is the printer chosen in
/// this session, the choice is emptied too, so the next print does not file
/// it again without the person choosing it. The row is gone, so the result
/// line takes the keyboard.
fn confirm_forget(session_choice: Option<Signal<String>>) {
    let Some(key) = FORGET_ASKING.write().take() else {
        return;
    };
    let name = name_of(&key);
    let result = prefs::forget_printer(&key);
    if result.is_ok()
        && let Some(mut choice) = session_choice
        && prefs::printer_key(&choice.peek()) == key
    {
        choice.set(String::new());
    }
    finish(
        result.map(|_| format!("Forgot “{name}”. Saved setups were kept.")),
        Focus::Status,
    );
}

/// "Printer setup…" was pressed: Settings closes and the existing printer
/// setup opens on this printer. The desktop build opens it from the stored
/// choice (the printer need not be connected); the browser build has one
/// setup screen for its USB printer and print server.
fn open_printer_setup(printer: &KnownPrinter) {
    let entry = printer_picker::entry_from_choice(&printer.choice);
    if entry.is_none() && !web_build() {
        return;
    }
    crate::settings::close_settings();
    crate::print_tab::open_standalone_setup(entry);
}

/// Whether "Printer setup…" can open the setup for this printer.
pub(crate) fn can_open_setup(printer: &KnownPrinter) -> bool {
    if web_build() {
        !printer.choice.is_empty()
    } else {
        printer_picker::entry_from_choice(&printer.choice).is_some()
    }
}

/// The empty state's button: leave Settings and show the Print screen, through
/// the app's existing "open Print" request.
fn go_to_print() {
    crate::settings::close_settings();
    crate::welcome::close_welcome();
    *crate::inspector::qr::PRINT_TEST_REQUESTED.write() = true;
}

/// Put the keyboard on a mounted control, once the page has drawn it.
fn focus_on(control: Rc<MountedData>) {
    spawn(async move {
        let _ = control.set_focus(true).await;
    });
}

/// The nickname box of one row.
#[component]
fn RenameBox(index: usize, printer: KnownPrinter) -> Element {
    let mut typed = use_signal(|| printer.nickname.clone());
    let input_id = format!("settings-printer-{index}-nickname");
    let hint_id = format!("settings-printer-{index}-nickname-hint");
    let own_name = printer.own_name();
    let key_for_keys = printer.key.clone();
    let key_for_save = printer.key.clone();
    let key_for_cancel = printer.key.clone();
    rsx! {
        div { class: "settings-printer-edit",
            div { class: "field",
                label { r#for: "{input_id}", class: "field-label", "Nickname" }
                span { class: "field-control",
                    input {
                        id: "{input_id}",
                        r#type: "text",
                        maxlength: "{prefs::MAX_NICKNAME}",
                        value: "{typed}",
                        "aria-describedby": "{hint_id}",
                        onmounted: move |e| focus_on(e.data()),
                        oninput: move |e| typed.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter {
                                e.prevent_default();
                                apply_rename(&key_for_keys, &typed.peek());
                            } else if e.key() == Key::Escape {
                                // Escape leaves the box only: the key press is
                                // taken here, so it does not also close Settings.
                                e.prevent_default();
                                e.stop_propagation();
                                cancel_rename(&key_for_keys);
                            }
                        },
                    }
                }
                p { id: "{hint_id}", class: "field-hint",
                    "Up to {prefs::MAX_NICKNAME} characters. Leave it empty to use the printer's own name, “{own_name}”."
                }
            }
            div { class: "printer-actions",
                button {
                    id: "settings-printer-{index}-rename-save",
                    class: "primary",
                    r#type: "button",
                    onclick: move |_| apply_rename(&key_for_save, &typed.peek()),
                    "Save name"
                }
                button {
                    id: "settings-printer-{index}-rename-cancel",
                    r#type: "button",
                    onclick: move |_| cancel_rename(&key_for_cancel),
                    "Cancel"
                }
            }
        }
    }
}

/// The "Forget" question of one row.
#[component]
fn ForgetBox(index: usize, question: String) -> Element {
    let session_choice = try_use_context::<crate::PrinterChoice>().map(|choice| choice.0);
    let question_id = format!("settings-printer-{index}-forget-question");
    rsx! {
        div { class: "settings-printer-edit", role: "group", "aria-labelledby": "{question_id}",
            p { id: "{question_id}", class: "settings-printer-question", role: "alert", "{question}" }
            div { class: "printer-actions",
                button {
                    id: "settings-printer-{index}-forget-cancel",
                    r#type: "button",
                    // The safe answer takes focus when the question appears.
                    onmounted: move |e| focus_on(e.data()),
                    onclick: move |_| cancel_forget(),
                    "Keep printer"
                }
                button {
                    id: "settings-printer-{index}-forget-confirm",
                    class: "danger",
                    r#type: "button",
                    "aria-describedby": "{question_id}",
                    onclick: move |_| confirm_forget(session_choice),
                    "Forget printer"
                }
            }
        }
    }
}

/// What one row of the list shows.
struct Row {
    index: usize,
    printer: KnownPrinter,
    is_default: bool,
    is_last_used: bool,
    /// Another row shows the same name.
    same_name: bool,
    setups: Vec<String>,
}

/// One printer of the list. The buttons keep short words; their accessible
/// names say which printer they act on.
#[component]
fn PrinterRow(
    index: usize,
    printer: KnownPrinter,
    is_default: bool,
    is_last_used: bool,
    same_name: bool,
    setups: Vec<String>,
) -> Element {
    let session_choice = try_use_context::<crate::PrinterChoice>().map(|choice| choice.0);
    let chosen_in_print =
        session_choice.is_some_and(|choice| prefs::printer_key(&choice.read()) == printer.key);
    let name = printer.shown_name();
    let connection = connection_words(&printer);
    let profile = profile_words(&printer);
    let blocker = default_blocker(&printer);
    let can_setup = can_open_setup(&printer);
    let renaming = RENAMING().as_deref() == Some(printer.key.as_str());
    let forgetting = FORGET_ASKING().as_deref() == Some(printer.key.as_str());
    let setup_refs: Vec<&str> = setups.iter().map(String::as_str).collect();
    let setup_line = match setups.len() {
        0 => String::new(),
        1 => format!("1 saved setup: {}", setup_names(&setup_refs)),
        n => format!("{n} saved setups: {}", setup_names(&setup_refs)),
    };
    let question = forget_question(&name, is_default, is_last_used, chosen_in_print);
    let default_why =
        (blocker.is_some() && !is_default).then(|| format!("settings-printer-{index}-default-why"));
    let setup_why = (!can_setup).then(|| format!("settings-printer-{index}-setup-why"));
    let key_default = printer.key.clone();
    let key_rename = printer.key.clone();
    let key_forget = printer.key.clone();
    let printer_for_setup = printer.clone();
    // The buttons the keyboard comes back to after an answer.
    let mut rename_button = use_signal(|| None::<Rc<MountedData>>);
    let mut forget_button = use_signal(|| None::<Rc<MountedData>>);
    let key_for_focus = use_hook(|| printer.key.clone());
    use_effect(move || {
        let wanted = match FOCUS() {
            Some(Focus::Rename(key)) if key == key_for_focus => rename_button.read().clone(),
            Some(Focus::Forget(key)) if key == key_for_focus => forget_button.read().clone(),
            _ => None,
        };
        if let Some(button) = wanted {
            *FOCUS.write() = None;
            focus_on(button);
        }
    });
    rsx! {
        li { class: if is_default { "printer selected settings-printer" } else { "printer settings-printer" },
            div { class: "printer-copy settings-printer-copy",
                b { id: "settings-printer-{index}-name", "{name}" }
                if is_default {
                    small { class: "settings-printer-default", "Default" }
                }
                match (connection, profile) {
                    (Some(connection), Some(profile)) => rsx! { small { "{connection} · {profile}" } },
                    (Some(connection), None) => rsx! { small { "{connection}" } },
                    (None, Some(profile)) => rsx! { small { "{profile}" } },
                    (None, None) => rsx! {},
                }
                if printer.name.is_empty() {
                    small { "Listed by the name its print settings are kept under. Its own name appears after you next use it from Print." }
                } else if !printer.nickname.is_empty() {
                    small { "Own name: {printer.name}" }
                }
                if same_name {
                    small { "Another printer has this name. Rename one to tell them apart." }
                }
                if is_last_used {
                    small { "Used last" }
                }
                if !setup_line.is_empty() {
                    small { "{setup_line}" }
                }
            }
            div { class: "printer-actions",
                if !is_default {
                    button {
                        id: "settings-printer-{index}-default",
                        r#type: "button",
                        "aria-label": "Set {name} as default",
                        disabled: blocker.is_some(),
                        "aria-describedby": default_why.clone(),
                        onclick: move |_| make_default(&key_default),
                        "Set as default"
                    }
                }
                button {
                    id: "settings-printer-{index}-rename",
                    r#type: "button",
                    "aria-label": "Rename {name}",
                    onmounted: move |e| rename_button.set(Some(e.data())),
                    onclick: move |_| begin_rename(&key_rename),
                    "Rename"
                }
                button {
                    id: "settings-printer-{index}-setup",
                    r#type: "button",
                    "aria-label": "Printer setup for {name}",
                    disabled: !can_setup,
                    "aria-describedby": setup_why.clone(),
                    onclick: move |_| open_printer_setup(&printer_for_setup),
                    "Printer setup…"
                }
                button {
                    id: "settings-printer-{index}-forget",
                    r#type: "button",
                    "aria-label": "Forget {name}",
                    onmounted: move |e| forget_button.set(Some(e.data())),
                    onclick: move |_| ask_forget(&key_forget),
                    "Forget"
                }
            }
            if let (Some(why), Some(id)) = (blocker, default_why.as_ref()) {
                p { id: "{id}", class: "field-hint settings-printer-note", "{why}" }
            }
            if let Some(id) = setup_why.as_ref() {
                p { id: "{id}", class: "field-hint settings-printer-note",
                    "Use this printer once from Print; after that its printer setup can be opened from here."
                }
            }
            if renaming {
                RenameBox { index, printer: printer.clone() }
            }
            if forgetting {
                ForgetBox { index, question }
            }
        }
    }
}

/// Printers: the list, the startup choice and what to do when there is none.
#[component]
pub(crate) fn PrintersPane() -> Element {
    // Read from storage when the section opens and again after every change.
    let shown = use_memo(move || {
        REVISION();
        load_shown()
    });
    // The result line takes the keyboard when the row that was acted on is
    // gone (a forgotten printer, a default given up).
    let mut status_line = use_signal(|| None::<Rc<MountedData>>);
    use_effect(move || {
        if FOCUS() != Some(Focus::Status) {
            return;
        }
        if let Some(line) = status_line.read().clone() {
            *FOCUS.write() = None;
            focus_on(line);
        }
    });
    // Leaving the section (or closing Settings) drops a half-typed nickname,
    // an unanswered question and the last result line.
    use_drop(|| {
        *RENAMING.write() = None;
        *FORGET_ASKING.write() = None;
        *STATUS.write() = String::new();
        *FOCUS.write() = None;
    });
    let shown = shown();
    let default_key = shown.list.default.clone();
    let default_name = shown.list.default_printer().map(KnownPrinter::shown_name);
    let names: Vec<String> = shown
        .list
        .printers
        .iter()
        .map(KnownPrinter::shown_name)
        .collect();
    // The printer used last comes first.
    let rows: Vec<Row> = shown
        .list
        .printers
        .iter()
        .rev()
        .enumerate()
        .map(|(index, printer)| {
            let name = printer.shown_name();
            Row {
                index,
                printer: printer.clone(),
                is_default: printer.key == default_key,
                is_last_used: shown.last_used.as_deref() == Some(printer.key.as_str()),
                same_name: names.iter().filter(|other| **other == name).count() > 1,
                setups: shown
                    .setups
                    .iter()
                    .filter(|setup| setup.printer_key == printer.key)
                    .map(|setup| setup.name.clone())
                    .collect(),
            }
        })
        .collect();
    let status = STATUS();
    let orphans: Vec<&str> = shown
        .setups
        .iter()
        .filter(|setup| shown.list.get(&setup.printer_key).is_none())
        .map(|setup| setup.name.as_str())
        .collect();
    let any_browser_usb = shown.list.printers.iter().any(browser_usb);
    rsx! {
        match shown.notice {
            prefs::ListNotice::None => rsx! {},
            prefs::ListNotice::LeftAlone => rsx! {
                p { id: "settings-printers-list-problem", class: "settings-printer-status", role: "status", "{LIST_NOT_READ}" }
            },
            prefs::ListNotice::StartsAgain { can_dismiss } => rsx! {
                div { class: "settings-printers-startup",
                    p { id: "settings-printers-list-problem", class: "settings-printer-status", role: "status", "{LIST_COPY_KEPT}" }
                    if can_dismiss {
                        button {
                            id: "settings-printers-list-problem-ok",
                            r#type: "button",
                            "aria-describedby": "settings-printers-list-problem",
                            onclick: move |_| dismiss_notice(),
                            "OK"
                        }
                    }
                }
            },
        }
        if rows.is_empty() {
            div { class: "print-empty settings-printers-empty",
                p { id: "settings-printers-empty", "{EMPTY_TEXT}" }
                button {
                    id: "settings-printers-go-print",
                    r#type: "button",
                    onclick: move |_| go_to_print(),
                    "Go to Print"
                }
            }
        } else {
            div { class: "settings-printers-startup",
                if let Some(name) = default_name {
                    p { id: "settings-printers-startup", "Reyin starts with the default printer, “{name}”." }
                    button {
                        id: "settings-printers-use-last",
                        r#type: "button",
                        onclick: move |_| use_last_used(),
                        "Use the printer used last"
                    }
                } else {
                    p { id: "settings-printers-startup", "Reyin starts with the printer used last. To always start with the same one, set it as default." }
                }
            }
            ul { class: "settings-printers", "aria-label": "Printers you have used",
                for row in rows {
                    PrinterRow {
                        key: "{row.printer.key}",
                        index: row.index,
                        printer: row.printer.clone(),
                        is_default: row.is_default,
                        is_last_used: row.is_last_used,
                        same_name: row.same_name,
                        setups: row.setups.clone(),
                    }
                }
            }
        }
        if shown.setups_unreadable {
            p { id: "settings-printers-setups-problem", class: "field-hint", "{SETUPS_NOT_READ}" }
        }
        if !orphans.is_empty() {
            p { id: "settings-printers-orphans", class: "field-hint",
                "Saved setups of a forgotten printer (or one not used yet): {setup_names(&orphans)}. They are kept; use or remove them in Print."
            }
        }
        p {
            id: "settings-printers-status",
            class: "settings-printer-status",
            role: "status",
            tabindex: "-1",
            onmounted: move |e| status_line.set(Some(e.data())),
            "{status}"
        }
        p { class: "field-hint", "Print settings (extra feed and image shift) and saved setups are changed in Print." }
        // Said once, here, and not again inside the Forget question.
        if web_build() && any_browser_usb {
            p { id: "settings-printers-web-note", class: "field-hint", "{WEB_USB_NOTE}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer_picker::FIELD;
    use reyin_editor_core::store::{PrinterPreset, UserLibrary};

    /// A choice this build can preselect at startup: a set-up USB printer on
    /// the desktop, a print server in the browser build.
    fn usable_choice(n: u8) -> String {
        if cfg!(feature = "desktop") {
            format!("n|pane-{n}{FIELD}usb{FIELD}1:{n}{FIELD}generic-tspl-203")
        } else {
            format!("http://127.0.0.1:87{n:02}")
        }
    }

    /// No printers, no printer used last, no saved setups.
    fn start_empty() {
        crate::storage::write_setting("print-printer-settings", "{\"version\":2,\"printers\":[]}");
        crate::storage::write_setting("print-last-printer", "");
        crate::storage::save_library(&UserLibrary::new()).expect("empty library");
    }

    /// Two printers: the first is the default, the second was used last and
    /// has a nickname.
    fn two_printers() {
        start_empty();
        let (a, b) = (usable_choice(1), usable_choice(2));
        assert!(prefs::save_last_printer(&a));
        assert!(prefs::save_last_printer(&b));
        prefs::set_default_printer(Some(&prefs::printer_key(&a))).expect("default");
        prefs::rename_printer(&prefs::printer_key(&b), "Packing table").expect("nickname");
    }

    /// A saved setup of the user library that points at `choice`.
    fn save_setup(name: &str, choice: &str) {
        let mut library = crate::storage::read_library().expect("library");
        library
            .save_printer_preset(PrinterPreset {
                name: name.into(),
                printer: choice.into(),
                printer_name: "A printer".into(),
                width: reyin_model::units::Um(40_000),
                length: None,
                extra_feed: reyin_model::units::Um(0),
            })
            .expect("preset");
        crate::storage::save_library(&library).expect("library");
    }

    /// What a test does before the section is drawn.
    #[derive(Clone, Copy)]
    struct Setup(fn());

    impl PartialEq for Setup {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    /// The section as the page would show it after `setup` ran.
    fn rendered(setup: fn()) -> String {
        #[component]
        fn Host(setup: Setup) -> Element {
            use_hook(setup.0);
            rsx! { PrintersPane {} }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new_with_props(
            Host,
            HostProps {
                setup: Setup(setup),
            },
        );
        dom.rebuild_in_place();
        // The page escapes apostrophes; the tests read the text as a person does.
        let html = dioxus_ssr::render(&dom).replace("&#39;", "'");
        start_empty();
        html
    }

    /// A stored printer, built the way the stored list is read.
    fn stored(entry: serde_json::Value) -> KnownPrinter {
        let text = serde_json::json!({"version": 2, "printers": [entry]}).to_string();
        prefs::list_from_json(&text).printers.remove(0)
    }

    #[test]
    fn with_no_printers_the_section_says_so_and_leads_to_print() {
        let html = rendered(start_empty);
        assert!(
            html.contains(
                "No printers yet. Choose a printer from Print, and it will be listed here."
            ),
            "{html}"
        );
        assert!(html.contains("id=\"settings-printers-go-print\""), "{html}");
        assert!(html.contains(">Go to Print</button>"), "{html}");
        assert!(
            !html.contains("class=\"settings-printers\""),
            "no list: {html}"
        );
        assert!(!html.contains("settings-printers-startup"), "{html}");
        // With no USB printer listed there is nothing to say about the browser.
        assert!(!html.contains("site settings for this page"), "{html}");
    }

    /// The browser's USB note is shown only when a browser USB printer is listed.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn the_usb_note_appears_only_with_a_browser_usb_printer() {
        let html = rendered(two_printers);
        assert!(!html.contains("site settings for this page"), "{html}");
        let html = rendered(|| {
            start_empty();
            prefs::save_draft(
                "usb|generic-tspl-203",
                &crate::print::options::OptionsDraft::default(),
            );
            assert!(browser_usb(&prefs::known_printers().printers[0]));
        });
        assert_eq!(
            html.matches(
                "To remove that permission, open the browser's site settings for this page."
            )
            .count(),
            1,
            "{html}"
        );
        assert!(html.contains("<small>USB · "), "{html}");
    }

    #[test]
    fn the_empty_state_button_closes_settings_and_asks_for_the_print_screen() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::settings::open_settings_at(crate::settings::Section::Printers);
                go_to_print();
                assert!(!*crate::settings::SETTINGS_OPEN.peek());
                assert!(*crate::inspector::qr::PRINT_TEST_REQUESTED.peek());
            });
            rsx! { span { "go" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
    }

    #[test]
    fn each_printer_has_a_row_with_its_name_connection_profile_and_actions() {
        let html = rendered(two_printers);
        assert!(html.contains("class=\"settings-printers\""), "{html}");
        assert_eq!(html.matches("<li ").count(), 2, "{html}");
        // The printer used last is first, under its nickname, with its own name beside it.
        let first = html.find("id=\"settings-printer-0-name\"").expect("row 0");
        let second = html.find("id=\"settings-printer-1-name\"").expect("row 1");
        assert!(html[first..second].contains(">Packing table</b>"), "{html}");
        assert!(html[first..second].contains("Own name: "), "{html}");
        assert!(html[first..second].contains(">Used last</small>"), "{html}");
        assert!(!html[first..second].contains(">Default</small>"), "{html}");
        // The other one is the default, and says so once.
        assert!(html[second..].contains(">Default</small>"), "{html}");
        assert_eq!(html.matches(">Default</small>").count(), 1, "{html}");
        assert!(
            html.contains("Reyin starts with the default printer, “"),
            "{html}"
        );
        assert!(html.contains("id=\"settings-printers-use-last\""), "{html}");
        // The connection in plain words and the profile by its catalogue name.
        let connection = if web_build() { "Network" } else { "USB" };
        assert_eq!(
            html.matches(&format!("<small>{connection}")).count(),
            2,
            "{html}"
        );
        if !web_build() {
            let profile = reyin_profiles::Catalog::builtin()
                .device("generic-tspl-203")
                .expect("bundled profile");
            assert!(
                html.contains(&format!("Profile: {} {}", profile.vendor, profile.model)),
                "{html}"
            );
        }
        // Every row has its actions; the default has no "Set as default".
        for id in [
            "settings-printer-0-default",
            "settings-printer-0-rename",
            "settings-printer-0-setup",
            "settings-printer-0-forget",
            "settings-printer-1-rename",
            "settings-printer-1-setup",
            "settings-printer-1-forget",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "{id}: {html}");
        }
        assert!(
            !html.contains("id=\"settings-printer-1-default\""),
            "{html}"
        );
        assert!(
            html.contains("id=\"settings-printer-0-default\" type=\"button\" aria-label=\"Set Packing table as default\">"),
            "a printer that can start is offered as the default: {html}"
        );
        // Nothing is asked and nothing is being typed until a button is pressed.
        assert!(!html.contains("Forget printer"), "{html}");
        assert!(!html.contains("Save name"), "{html}");
    }

    #[test]
    fn without_a_default_the_section_says_reyin_starts_with_the_last_used_printer() {
        let html = rendered(|| {
            start_empty();
            assert!(prefs::save_last_printer(&usable_choice(1)));
        });
        assert!(
            html.contains("Reyin starts with the printer used last."),
            "{html}"
        );
        assert!(
            !html.contains("id=\"settings-printers-use-last\""),
            "{html}"
        );
        // Giving the default up brings the same sentence back.
        let html = rendered(|| {
            two_printers();
            use_last_used();
        });
        assert!(
            html.contains("Reyin starts with the printer used last."),
            "{html}"
        );
        assert!(
            html.contains(">The next time Reyin opens, it starts with the printer used last.</p>"),
            "the result line: {html}"
        );
        assert!(!html.contains(">Default</small>"), "{html}");
    }

    #[test]
    fn an_entry_from_version_1_shows_its_key_and_says_why_it_cannot_do_more_yet() {
        let html = rendered(|| {
            start_empty();
            crate::storage::write_setting(
                "print-printer-settings",
                "{\"version\":1,\"printers\":[{\"key\":\"usb-old@generic-tspl-203\",\"feed\":\"2\",\"right\":\"0\",\"down\":\"0\"}]}",
            );
        });
        assert!(html.contains(">usb-old@generic-tspl-203</b>"), "{html}");
        assert!(
            html.contains("Its own name appears after you next use it from Print."),
            "{html}"
        );
        // The profile is still said, from the key.
        assert!(html.contains("<small>Profile: "), "{html}");
        assert!(!html.contains("(no longer available)"), "{html}");
        assert!(
            html.contains("id=\"settings-printer-0-default\" type=\"button\" aria-label=\"Set usb-old@generic-tspl-203 as default\" disabled=true"),
            "{html}"
        );
        assert!(
            html.contains("Use this printer once from Print; after that it can be the default."),
            "{html}"
        );
        assert!(
            html.contains("id=\"settings-printer-0-setup\" type=\"button\" aria-label=\"Printer setup for usb-old@generic-tspl-203\" disabled=true"),
            "{html}"
        );
        // Rename and Forget work on any entry.
        assert!(
            html.contains("id=\"settings-printer-0-forget\" type=\"button\" aria-label=\"Forget usb-old@generic-tspl-203\">"),
            "{html}"
        );
    }

    #[test]
    fn forget_asks_first_and_names_what_goes() {
        let html = rendered(|| {
            two_printers();
            save_setup("Small roll", &usable_choice(1));
            // The default printer (row 1) is asked about; nothing is forgotten yet.
            ask_forget(&prefs::printer_key(&usable_choice(1)));
        });
        assert_eq!(
            html.matches("<li ").count(),
            2,
            "nothing is forgotten: {html}"
        );
        assert!(
            html.contains("id=\"settings-printer-1-forget-question\""),
            "{html}"
        );
        assert!(html.contains("role=\"alert\""), "{html}");
        assert!(
            html.contains("Reyin removes its name and its print settings (extra feed and image shift). It is the default printer, so Reyin goes back to starting with the printer used last. Saved setups, labels and prints already in the queue are not changed."),
            "{html}"
        );
        assert!(html.contains(">Keep printer</button>"), "{html}");
        assert!(html.contains(">Forget printer</button>"), "{html}");
        assert_eq!(
            html.matches("Forget printer").count(),
            1,
            "one question: {html}"
        );
        assert!(html.contains("1 saved setup: “Small roll”"), "{html}");
    }

    #[test]
    fn the_forget_question_names_the_pointers_only_when_they_point_at_the_printer() {
        const STAYS: &str =
            " Saved setups, labels and prints already in the queue are not changed.";
        assert_eq!(
            forget_question("Desk", false, false, false),
            format!(
                "Forget “Desk”? Reyin removes its name and its print settings (extra feed and image shift).{STAYS}"
            )
        );
        let last = forget_question("Desk", false, true, false);
        assert!(
            last.contains(
                " It is the printer used last, so Reyin will start with no printer chosen."
            )
        );
        assert!(!last.contains("default"));
        let default = forget_question("Desk", true, false, false);
        assert!(default.contains(
            " It is the default printer, so Reyin goes back to starting with the printer used last."
        ));
        let both = forget_question("Desk", true, true, true);
        assert!(both.contains(
            " It is the default printer and the printer used last, so Reyin will start with no printer chosen. It is the printer chosen in Print now; Print will have no printer chosen."
        ));
        for question in [last, default, both] {
            assert!(question.ends_with(STAYS), "{question}");
        }
    }

    /// The buttons keep short words; their names for a screen reader say
    /// which printer each one acts on.
    #[test]
    fn the_row_buttons_are_named_with_their_printer() {
        let html = rendered(two_printers);
        for label in [
            "aria-label=\"Set Packing table as default\"",
            "aria-label=\"Rename Packing table\"",
            "aria-label=\"Printer setup for Packing table\"",
            "aria-label=\"Forget Packing table\"",
        ] {
            assert_eq!(html.matches(label).count(), 1, "{label}: {html}");
        }
        // The other row is named by its own name, and the visible words stay short.
        assert_eq!(html.matches("aria-label=\"Rename ").count(), 2, "{html}");
        assert_eq!(html.matches("aria-label=\"Forget ").count(), 2, "{html}");
        assert_eq!(
            html.matches(">Printer setup…</button>").count(),
            2,
            "{html}"
        );
        assert_eq!(html.matches(">Rename</button>").count(), 2, "{html}");
        assert!(!html.contains("Edit setup"), "{html}");
    }

    /// Where the keyboard is sent after each answer (the page then moves it).
    #[test]
    fn every_answer_says_where_the_keyboard_goes() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                two_printers();
                let key = prefs::printer_key(&usable_choice(2));
                let to_rename = Some(Focus::Rename(key.clone()));
                // Cancel (or Escape) in the nickname box: back to Rename.
                begin_rename(&key);
                cancel_rename(&key);
                assert_eq!(*RENAMING.peek(), None);
                assert_eq!(*FOCUS.peek(), to_rename);
                // A saved name: back to Rename, and the result is announced.
                *FOCUS.write() = None;
                apply_rename(&key, "Desk");
                assert_eq!(*FOCUS.peek(), to_rename);
                assert_eq!(*STATUS.peek(), "Renamed to “Desk”.");
                // Set as default: that button is gone, so Rename of the same row.
                *FOCUS.write() = None;
                make_default(&key);
                assert_eq!(*FOCUS.peek(), to_rename);
                // Keep printer: back to Forget.
                ask_forget(&key);
                cancel_forget();
                assert_eq!(*FOCUS.peek(), Some(Focus::Forget(key.clone())));
                // The default given up, and a forgotten printer: the result line.
                use_last_used();
                assert_eq!(*FOCUS.peek(), Some(Focus::Status));
                *FOCUS.write() = None;
                ask_forget(&key);
                confirm_forget(None);
                assert_eq!(*FOCUS.peek(), Some(Focus::Status));
            });
            rsx! { span { "focus" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        start_empty();
    }

    #[test]
    fn two_rows_with_one_name_say_so() {
        let html = rendered(|| {
            two_printers();
            prefs::rename_printer(&prefs::printer_key(&usable_choice(1)), "Packing table")
                .expect("the same nickname");
        });
        assert_eq!(
            html.matches("Another printer has this name. Rename one to tell them apart.")
                .count(),
            2,
            "{html}"
        );
        let html = rendered(two_printers);
        assert!(!html.contains("Another printer has this name."), "{html}");
    }

    #[test]
    fn forgetting_the_printer_chosen_in_print_says_print_will_have_none() {
        #[component]
        fn Host() -> Element {
            use_hook(|| {
                two_printers();
                ask_forget(&prefs::printer_key(&usable_choice(2)));
            });
            use_context_provider(|| crate::PrinterChoice(Signal::new(usable_choice(2))));
            rsx! { PrintersPane {} }
        }
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        start_empty();
        assert!(
            html.contains("It is the printer used last, so Reyin will start with no printer chosen. It is the printer chosen in Print now; Print will have no printer chosen. Saved setups, labels and prints already in the queue are not changed."),
            "{html}"
        );
        // The browser's USB note is said once in the section, never in the question.
        assert!(
            html.matches("site settings for this page").count() <= 1,
            "{html}"
        );
    }

    #[test]
    fn a_printer_list_that_could_not_be_read_is_said_plainly() {
        const NOTICE: &str = "Your saved printers could not be read, so the list starts again. Reyin kept a copy of the old list.";
        const NEWER: &str = "{\"version\":3,\"printers\":[{\"key\":\"x\"}]}";
        fn clear_copy() {
            crate::storage::write_setting("print-printer-settings.bak", "");
            crate::storage::write_setting("print-printer-settings.bak-seen", "");
        }
        // While the stored text cannot be read: the notice, with no way to put it away.
        let html = rendered(|| {
            start_empty();
            clear_copy();
            crate::storage::write_setting("print-printer-settings", NEWER);
        });
        assert!(html.contains(NOTICE), "{html}");
        assert!(
            !html.contains("settings-printers-list-problem-ok"),
            "{html}"
        );
        assert!(html.contains("No printers yet."), "{html}");
        // Opening the section kept the copy, so the sentence is true.
        assert_eq!(
            crate::storage::read_setting("print-printer-settings.bak").as_deref(),
            Some(NEWER)
        );
        // Once the list starts again, the notice has an OK button.
        let html = rendered(two_printers);
        assert!(html.contains(NOTICE), "{html}");
        assert!(
            html.contains("id=\"settings-printers-list-problem-ok\""),
            "{html}"
        );
        // OK puts it away for good; the copy stays.
        let html = rendered(|| {
            two_printers();
            dismiss_notice();
        });
        assert!(!html.contains(NOTICE), "{html}");
        assert!(
            html.contains("The copy of the old list is still kept.</p>"),
            "{html}"
        );
        let html = rendered(two_printers);
        assert!(!html.contains("could not be read"), "{html}");
        assert_eq!(
            crate::storage::read_setting("print-printer-settings.bak").as_deref(),
            Some(NEWER)
        );
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        clear_copy();
    }

    #[test]
    fn a_network_printer_shows_where_it_prints() {
        let tcp = stored(serde_json::json!({
            "key": "lan-a@generic-tspl-203",
            "name": "Harmless name",
            "choice": format!("n|lan-a{FIELD}tcp{FIELD}192.168.1.50:9100{FIELD}generic-tspl-203"),
        }));
        assert_eq!(
            connection_words(&tcp).as_deref(),
            Some("Network · 192.168.1.50:9100")
        );
        // The name is worked out from the choice, not taken from the stored text.
        assert_ne!(tcp.shown_name(), "Harmless name");
    }

    #[test]
    fn a_yes_forgets_the_printer_and_keeps_its_saved_setups() {
        let html = rendered(|| {
            two_printers();
            let a = usable_choice(1);
            save_setup("Small roll", &a);
            ask_forget(&prefs::printer_key(&a));
            confirm_forget(None);
            // The stored state, read back: the printer and the default are
            // gone, the other printer and the saved setup are untouched.
            let list = prefs::known_printers();
            assert_eq!(list.printers.len(), 1);
            assert_eq!(list.default, "");
            assert_eq!(list.printers[0].nickname, "Packing table");
            let library = crate::storage::read_library().expect("library");
            assert_eq!(library.printer_presets.len(), 1);
            assert_eq!(library.printer_presets[0].name, "Small roll");
            assert_eq!(library.printer_presets[0].printer, a);
        });
        assert_eq!(html.matches("<li ").count(), 1, "{html}");
        assert!(
            !html.contains("Forget printer"),
            "the question is gone: {html}"
        );
        assert!(html.contains("Saved setups were kept.</p>"), "{html}");
        assert!(
            html.contains("Saved setups of a forgotten printer (or one not used yet): “Small roll”. They are kept; use or remove them in Print."),
            "{html}"
        );
        assert!(
            html.contains("Reyin starts with the printer used last."),
            "{html}"
        );
    }

    #[test]
    fn a_no_forgets_nothing() {
        let html = rendered(|| {
            two_printers();
            ask_forget(&prefs::printer_key(&usable_choice(2)));
            cancel_forget();
            assert_eq!(prefs::known_printers().printers.len(), 2);
            // A yes with no question waiting does nothing either.
            confirm_forget(None);
            assert_eq!(prefs::known_printers().printers.len(), 2);
        });
        assert_eq!(html.matches("<li ").count(), 2, "{html}");
        assert!(!html.contains("Forget printer"), "{html}");
    }

    #[test]
    fn forgetting_the_printer_chosen_in_this_session_empties_the_choice() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            let chosen = use_signal(|| usable_choice(2));
            let other = use_signal(|| usable_choice(1));
            use_hook(move || {
                two_printers();
                let key = prefs::printer_key(&usable_choice(2));
                // Another session choice is left alone.
                ask_forget(&key);
                confirm_forget(Some(other));
                assert_eq!(other(), usable_choice(1));
                // The forgotten printer's own choice is emptied.
                two_printers();
                ask_forget(&key);
                confirm_forget(Some(chosen));
                assert_eq!(chosen(), "");
                assert_eq!(prefs::last_used_key(), None);
                assert_eq!(
                    prefs::restored_printer_choice(),
                    usable_choice(1),
                    "the default stays"
                );
            });
            rsx! { span { "forget" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        start_empty();
    }

    #[test]
    fn rename_opens_a_bounded_box_and_saving_shows_the_nickname() {
        let html = rendered(|| {
            two_printers();
            begin_rename(&prefs::printer_key(&usable_choice(2)));
        });
        assert!(
            html.contains("id=\"settings-printer-0-nickname\" type=\"text\" maxlength=\"40\" value=\"Packing table\""),
            "{html}"
        );
        assert!(
            html.contains("for=\"settings-printer-0-nickname\""),
            "{html}"
        );
        assert!(
            html.contains("Leave it empty to use the printer's own name, “"),
            "{html}"
        );
        assert!(html.contains(">Save name</button>"), "{html}");
        assert_eq!(html.matches("Save name").count(), 1, "one box: {html}");

        let html = rendered(|| {
            two_printers();
            let key = prefs::printer_key(&usable_choice(1));
            begin_rename(&key);
            apply_rename(&key, "  Front <b>desk</b>  ");
        });
        // Plain text: shown as typed, escaped by the page, never as markup.
        assert!(
            html.contains(">Front &#60;b&#62;desk&#60;/b&#62;</b>"),
            "{html}"
        );
        assert!(
            html.contains("Renamed to “Front &#60;b&#62;desk&#60;/b&#62;”.</p>"),
            "{html}"
        );
        assert!(!html.contains("<b>desk"), "never markup: {html}");
        assert!(!html.contains("Save name"), "the box is closed: {html}");

        // An empty nickname gives the own name back.
        let html = rendered(|| {
            two_printers();
            apply_rename(&prefs::printer_key(&usable_choice(2)), "   ");
        });
        assert!(!html.contains("Packing table"), "{html}");
        assert!(
            html.contains("The printer has its own name again.</p>"),
            "{html}"
        );
    }

    #[test]
    fn a_change_that_is_not_kept_is_said_and_the_list_is_what_is_stored() {
        let html = rendered(|| {
            two_printers();
            make_default("a printer that is gone");
        });
        assert!(
            html.contains(
                "Reyin could not save this change. This printer is no longer in the list.</p>"
            ),
            "{html}"
        );
        // The default shown is still the stored one.
        assert_eq!(html.matches(">Default</small>").count(), 1, "{html}");
    }

    #[test]
    fn set_as_default_moves_the_default() {
        let html = rendered(|| {
            two_printers();
            make_default(&prefs::printer_key(&usable_choice(2)));
        });
        let first = html.find("id=\"settings-printer-0-name\"").expect("row 0");
        let second = html.find("id=\"settings-printer-1-name\"").expect("row 1");
        assert!(html[first..second].contains(">Default</small>"), "{html}");
        assert!(!html[second..].contains(">Default</small>"), "{html}");
        assert!(
            html.contains("The next time Reyin opens, it starts with “Packing table”.</p>"),
            "{html}"
        );
    }

    /// A phone's network printer says where it prints to, and is not a USB printer whose browser
    /// permission could be forgotten.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_phone_network_printer_shows_its_address_and_is_not_a_usb_printer() {
        let tcp = stored(serde_json::json!({
            "key": "tcp|generic-tspl-203-usb-0416-5011|192.168.1.50:9100",
            "choice": "tcp|generic-tspl-203-usb-0416-5011|192.168.1.50:9100",
        }));
        assert_eq!(
            connection_words(&tcp).as_deref(),
            Some("Network · 192.168.1.50:9100")
        );
        assert!(!browser_usb(&tcp));
        assert!(profile_words(&tcp).is_some_and(|words| words.starts_with("Profile: ")));
        let usb = stored(serde_json::json!({
            "key": "usb|generic-tspl-203-usb-0416-5011",
            "choice": "usb|generic-tspl-203-usb-0416-5011",
        }));
        assert!(browser_usb(&usb));
    }

    #[test]
    fn the_connection_and_the_profile_are_said_in_plain_words() {
        let usb = stored(serde_json::json!({
            "key": "usb-a@generic-tspl-203",
            "choice": format!("n|usb-a{FIELD}usb{FIELD}0416:5011{FIELD}generic-tspl-203"),
        }));
        assert_eq!(connection_words(&usb).as_deref(), Some("USB"));
        assert!(profile_words(&usb).is_some_and(|words| words.starts_with("Profile: ")));
        let ble = stored(serde_json::json!({
            "key": "ble-a@generic-tspl-203",
            "choice": format!("b|ble-a{FIELD}ble{FIELD}aa:bb{FIELD}generic-tspl-203"),
        }));
        assert_eq!(connection_words(&ble).as_deref(), Some("Bluetooth"));
        let sim = stored(serde_json::json!({"key": "sim", "choice": "sim"}));
        assert_eq!(connection_words(&sim).as_deref(), Some("Simulator"));
        assert_eq!(profile_words(&sim), None);
        let bare = stored(serde_json::json!({"key": "usb:1", "choice": "n|usb:1"}));
        assert_eq!(
            profile_words(&bare).as_deref(),
            Some("No profile chosen yet")
        );
        // An entry with no stored choice says nothing about the connection.
        let old = stored(serde_json::json!({"key": "usb-a@removed-profile"}));
        assert_eq!(connection_words(&old), None);
        assert_eq!(
            profile_words(&old).as_deref(),
            Some("Profile: removed-profile (no longer available)")
        );
        assert!(default_blocker(&old).is_some());
        assert!(!can_open_setup(&old));
        // The desktop opens the setup from the stored choice, connected or not.
        assert_eq!(can_open_setup(&usb), !web_build() || !usb.choice.is_empty());
        assert!(printer_picker::entry_from_choice(&usb.choice).is_some());
    }

    #[test]
    fn many_saved_setups_are_named_up_to_a_few_and_then_counted() {
        let names: Vec<String> = (0..12).map(|n| format!("S{n}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let line = setup_names(&refs);
        assert!(line.starts_with("“S0”, “S1”"), "{line}");
        assert!(line.ends_with("“S7” and 4 more"), "{line}");
        assert_eq!(setup_names(&refs[..2]), "“S0”, “S1”");
    }
}
