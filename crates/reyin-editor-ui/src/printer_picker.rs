//! Pure printer picker view and choice state, shared by desktop and fake web previews.
//! This module never constructs providers or performs discovery/printing.
use crate::printer_setup::{PrinterSetup, SetupInput};
use dioxus::prelude::*;
use reyin_model::transport::TransportKind;
const SIM: &str = "sim";

/// One printer the user can pick.
#[derive(Clone, Debug, PartialEq)]
pub struct PrinterEntry {
    /// Stable id used to select the printer.
    pub id: String,
    /// Whether Bluetooth was included in this observation, independent of the next search.
    pub scan_bluetooth: bool,
    /// Display name.
    pub name: String,
    /// Where it was found (USB, network, Bluetooth), for the user.
    pub address: String,
    /// The printer was found but not identified: a profile must be chosen.
    pub needs_setup: bool,
    /// The device profile that matched it.
    pub profile_id: String,
    /// The raw device address, so a print can register the printer directly.
    pub device: reyin_model::transport::DeviceAddress,
    /// Provider observations for explicit setup, never a verified model claim.
    pub ids: reyin_model::transport::DeviceIds,
    /// Ranked profile choices; applying a choice is a separate explicit action.
    pub candidates: Vec<reyin_model::device::IdentificationCandidate>,
}

/// First usable choice after a search; unresolved devices require explicit setup.
pub fn first_ready_choice(entries: &[PrinterEntry]) -> Option<String> {
    entries
        .iter()
        .find(|entry| {
            !entry.needs_setup
                && reyin_profiles::Catalog::builtin()
                    .device(&entry.profile_id)
                    .is_some()
        })
        .map(encode_choice_for)
}

/// Apply an explicitly chosen bundled profile, preserving the observed device.
pub fn with_profile(entry: &PrinterEntry, profile_id: &str) -> Result<PrinterEntry, String> {
    if reyin_profiles::Catalog::builtin()
        .device(profile_id)
        .is_none()
    {
        return Err("This profile is no longer available. Choose another profile.".into());
    }
    let mut selected = entry.clone();
    selected.profile_id = profile_id.into();
    selected.needs_setup = false;
    Ok(selected)
}

/// A selection string that remembers whether Bluetooth was needed to find the printer.
pub fn encode_choice(bluetooth: bool, id: &str) -> String {
    format!("{}|{id}", if bluetooth { 'b' } else { 'n' })
}

/// Separates the fields of a choice that also carries the printer's address.
pub(crate) const FIELD: char = '\u{1f}';

/// Like [`encode_choice`], and also remembers the printer's address and profile,
/// so a print can register the printer directly instead of finding it again with
/// a new scan (a Bluetooth printer advertises only now and then).
pub fn encode_choice_for(entry: &PrinterEntry) -> String {
    if entry.needs_setup || entry.profile_id.is_empty() {
        return encode_choice(entry.scan_bluetooth, &entry.id);
    }
    let kind = serde_json::to_string(&entry.device.kind)
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_default();
    format!(
        "{}{FIELD}{kind}{FIELD}{}{FIELD}{}",
        encode_choice(entry.scan_bluetooth, &entry.id),
        entry.device.address,
        entry.profile_id
    )
}

/// The transport kind, address and profile a choice carries, when it was made
/// with [`encode_choice_for`]. A plain choice (an unresolved device, the
/// Simulator, an older saved choice) carries none. The profile may be empty:
/// callers that need an applied profile check it themselves.
pub(crate) fn choice_fields(choice: &str) -> Option<(TransportKind, &str, &str)> {
    let mut parts = choice.split(FIELD).skip(1);
    let (kind, address, profile) = (parts.next()?, parts.next()?, parts.next()?);
    let kind = serde_json::from_str(&format!("\"{kind}\"")).ok()?;
    Some((kind, address, profile))
}

/// The profile a choice names, when the bundled catalog still has it. A choice
/// with no address fields, an empty profile, or a profile that was removed from
/// the catalog names no usable profile. This is the one rule the picker, the
/// "seen" state and the ready check share.
pub(crate) fn valid_profile_of(choice: &str) -> Option<&str> {
    let profile = choice_fields(choice)?.2;
    (!profile.is_empty() && reyin_profiles::Catalog::builtin().device(profile).is_some())
        .then_some(profile)
}

/// Whether this choice names a printer that can still be printed. A plain choice
/// (no address fields: the Simulator, an older saved choice, a web server/USB
/// choice) is left to its send path; one that carries kind, address and profile
/// needs that profile in the catalog. A removed profile makes the choice
/// unusable, so it is neither ready nor seen.
pub(crate) fn choice_is_usable(choice: &str) -> bool {
    let choice = choice.trim();
    if choice.is_empty() {
        return false;
    }
    match choice_fields(choice) {
        Some(_) => valid_profile_of(choice).is_some(),
        None => true,
    }
}

/// Whether this row and the choice name the same link: the same transport kind
/// and address. An address can be reused by a different device (or a platform
/// can rotate a Bluetooth address), so this says "the same address", never "the
/// same model".
pub(crate) fn same_device(entry: &PrinterEntry, choice: &str) -> bool {
    choice_fields(choice).is_some_and(|(kind, address, _)| {
        kind == entry.device.kind && address == entry.device.address
    })
}

/// The profile the current choice applies to this row, when the choice can stand
/// for the row. Only an unresolved row is overridden: a row this search
/// identified with a known profile keeps its own identification, so a reused
/// address cannot put an old profile on a different device. The choice's profile
/// must still exist in the catalog; a removed profile makes the row need setup.
pub(crate) fn applied_profile_for<'a>(entry: &PrinterEntry, choice: &'a str) -> Option<&'a str> {
    let profile = valid_profile_of(choice)?;
    let catalog = reyin_profiles::Catalog::builtin();
    let row_unresolved = entry.needs_setup || catalog.device(&entry.profile_id).is_none();
    (row_unresolved && same_device(entry, choice)).then_some(profile)
}

/// The choice a row selects. A choice that already applies to this unresolved
/// device is kept unchanged: searching again must not drop the applied profile,
/// the address or the key its settings are stored under.
pub(crate) fn choice_for_row(entry: &PrinterEntry, choice: &str) -> String {
    if applied_profile_for(entry, choice).is_some() {
        choice.to_string()
    } else {
        encode_choice_for(entry)
    }
}

/// Whether a listed row already stands for `choice`, so the Print screen does
/// not search again for a saved printer. A new search lists a Bluetooth printer
/// as unresolved in its own journal, so the row is matched by kind and address
/// (and, for a plain choice, by the row's own encoding).
// The desktop print path and its tests call this; the web build keeps it for
// those tests, so the web clippy build allows it to be unused there.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn choice_is_listed(entries: &[PrinterEntry], choice: &str) -> bool {
    !choice.trim().is_empty()
        && entries
            .iter()
            .any(|entry| same_device(entry, choice) || encode_choice_for(entry) == choice)
}

/// A row for a saved choice, so the setup screen can show a printer restored at
/// startup before any search has run (the menu entry has no observed device).
/// The row is solved when the choice's profile is still in the catalog, and
/// needs setup when it is missing or was removed. `None` for a choice with no
/// address fields (the Simulator, a web server) or an unknown kind.
pub(crate) fn entry_from_choice(choice: &str) -> Option<PrinterEntry> {
    let (kind, address, profile) = choice_fields(choice)?;
    let catalog = reyin_profiles::Catalog::builtin();
    let known = catalog.device(profile);
    let head = choice.split(FIELD).next().unwrap_or(choice);
    let id = match head.split_once('|') {
        Some(("b" | "n", id)) => id,
        _ => head,
    };
    let name = known.map_or_else(
        || {
            if id.trim().is_empty() {
                "Saved printer".to_string()
            } else {
                id.trim().to_string()
            }
        },
        |profile| format!("{} {}", profile.vendor, profile.model),
    );
    Some(PrinterEntry {
        id: id.trim().to_string(),
        scan_bluetooth: head.starts_with("b|"),
        name,
        address: address.to_string(),
        needs_setup: known.is_none(),
        profile_id: if known.is_some() {
            profile.to_string()
        } else {
            "unknown".to_string()
        },
        device: reyin_model::transport::DeviceAddress {
            kind,
            address: address.to_string(),
        },
        ids: reyin_model::transport::DeviceIds::default(),
        candidates: Vec::new(),
    })
}

/// A row for each printer saved in Settings, so the chooser offers every printer the person
/// has set up, not only the ones the last search found (a network printer on this computer or
/// a printer that is switched off is never in a search). A printer with no address or an
/// unknown kind has no row; a nickname becomes the row's name.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn saved_rows() -> Vec<PrinterEntry> {
    let mut rows: Vec<PrinterEntry> = Vec::new();
    for printer in crate::print::prefs::known_printers().printers {
        let Some(mut row) = entry_from_choice(&printer.choice) else {
            continue;
        };
        if rows.iter().any(|r| r.device == row.device) {
            continue;
        }
        if !printer.nickname.is_empty() {
            row.name = printer.nickname.clone();
        }
        rows.push(row);
    }
    rows
}

/// The rows of a search followed by the saved printers it did not list again: a row the
/// search made wins over the saved row of the same device (the same kind and address).
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn with_saved_rows(
    found: Vec<PrinterEntry>,
    saved: Vec<PrinterEntry>,
) -> Vec<PrinterEntry> {
    let mut rows = found;
    for row in saved {
        if !rows.iter().any(|r| r.device == row.device) {
            rows.push(row);
        }
    }
    rows
}

/// Where a printer was found, in words for its row.
pub(crate) fn transport_label(kind: TransportKind) -> &'static str {
    match kind {
        TransportKind::Usb => "USB",
        TransportKind::BtClassic | TransportKind::Ble => "Bluetooth",
        TransportKind::Tcp => "Network",
        TransportKind::Sim => "Simulator",
    }
}

/// The row's status word: an unresolved device needs setup before printing, and
/// one whose device already carries an applied setup is ready. `applied` is
/// whether the current choice names this row's device with a profile.
pub(crate) fn row_status(entry: &PrinterEntry, applied: bool, scanning: bool) -> &'static str {
    if entry.needs_setup && !applied {
        "Needs setup"
    } else if scanning {
        "Checking…"
    } else {
        "Ready"
    }
}

/// Open Settings on its Printers section, where the printers used so far are
/// renamed, made the default or forgotten. One dialog at a time: when the
/// picker is inside the printer setup screen, that screen closes first (every
/// choice made in it is already kept).
pub(crate) fn manage_printers() {
    if *crate::SETUP_OPEN.peek() {
        crate::close_setup();
    }
    crate::settings::open_settings_at(crate::settings::Section::Printers);
}

#[derive(Clone, PartialEq)]
struct SetupSession {
    entry: PrinterEntry,
    choice_at_open: String,
}
impl SetupSession {
    fn new(entry: PrinterEntry, choice_at_open: String) -> Self {
        Self {
            entry,
            choice_at_open,
        }
    }
    fn is_current(&self, choice: &str) -> bool {
        self.choice_at_open == choice
    }
    fn apply(&self, choice: &str, profile: &str) -> Result<PrinterEntry, String> {
        if !self.is_current(choice) {
            return Err("The print target changed. Open setup again.".into());
        }
        with_profile(&self.entry, profile)
    }
}

/// Adds a row unless one already names the same device; whether it was added.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn push_new_device(rows: &mut Vec<PrinterEntry>, entry: PrinterEntry) -> bool {
    let new = !rows.iter().any(|row| row.device == entry.device);
    if new {
        rows.push(entry);
    }
    new
}

/// The hand setup of a network printer: desktop only (the browser reaches printers through the
/// browser's own dialog or a print server, and says so on the Print screen).
#[cfg(feature = "desktop")]
fn hand_setup(
    id_prefix: &str,
    disabled: bool,
    on_add: impl FnMut(PrinterEntry) + 'static,
) -> Element {
    rsx! { crate::network_printer::NetworkPrinterForm { id_prefix: id_prefix.to_string(), disabled, on_add: EventHandler::new(on_add) } }
}

#[cfg(not(feature = "desktop"))]
fn hand_setup(_: &str, _: bool, _: impl FnMut(PrinterEntry) + 'static) -> Element {
    rsx! {}
}

/// Picker controls with injected observations and search action; no transport I/O.
///
/// `on_stop` cancels an in-flight search and pauses the automatic hot-plug poll.
/// `on_setup_device` opens the standalone setup screen for an unresolved device;
/// without it the inline profile setup is used (the standalone screen itself
/// passes none, so it does not recurse). `on_choice` hears every explicit choice
/// this picker commits (a row, or an applied profile), so a parent that keeps a
/// draft can commit it at once; the Print screen passes none because its choice
/// signal is already the app's.
#[component]
pub fn PrinterPickerView(
    mut choice: Signal<String>,
    mut entries: Signal<Vec<PrinterEntry>>,
    mut bluetooth: Signal<bool>,
    scanning: Signal<bool>,
    printing: bool,
    mut note: Signal<String>,
    on_search: EventHandler<()>,
    #[props(default = "printer".to_string())] id_prefix: String,
    #[props(default)] on_stop: Option<EventHandler<()>>,
    #[props(default)] on_setup_device: Option<EventHandler<PrinterEntry>>,
    #[props(default)] on_choice: Option<EventHandler<String>>,
    #[props(default)] initial_setup: Option<PrinterEntry>,
    // Told when a printer was typed in by hand (the Print screen counts it as seen).
    #[props(default)] on_added: Option<EventHandler<PrinterEntry>>,
    // What the last finished search listed; `None` before one has finished.
    #[props(default)] last_seen: Option<Vec<PrinterEntry>>,
) -> Element {
    let mut setup = use_signal(|| None::<SetupSession>);
    let mut seeded = use_signal(|| false);
    use_effect(move || {
        if seeded() {
            return;
        }
        if let Some(entry) = initial_setup.clone() {
            seeded.set(true);
            setup.set(Some(SetupSession::new(entry, choice())));
        }
    });
    use_effect(move || {
        let committed = choice();
        if setup
            .peek()
            .as_ref()
            .is_some_and(|session| !session.is_current(&committed))
        {
            setup.set(None);
        }
    });
    let opened = setup().map(|session| {
        let entry = session.entry.clone();
        (session, entry)
    });
    let chosen = choice();
    rsx! {
        div { class: "printer-picker", role: "radiogroup", "aria-label": "Printers",
            for p in entries() {
                {
                    // A search records an unresolved device in its own journal, so a
                    // setup applied earlier is recognised from the choice, by address.
                    let applied = applied_profile_for(&p, &chosen).map(str::to_string);
                    let setup_needed = p.needs_setup && applied.is_none();
                    let selectable = !p.needs_setup || applied.is_some();
                    let checked = selectable
                        && !chosen.is_empty()
                        && choice_for_row(&p, &chosen) == chosen;
                    let shown_profile = applied.clone().unwrap_or_else(|| p.profile_id.clone());
                    let missed = !scanning()
                        && last_seen.as_ref().is_some_and(|seen| {
                            !seen.iter().any(|entry| entry.device == p.device)
                        });
                    let status = match row_status(&p, applied.is_some(), scanning()) {
                        "Ready" if missed => crate::print::one::PrinterState::NotSeen.word(),
                        word => word,
                    };
                    let entry_for_change = p.clone();
                    let entry_for_enter = p.clone();
                    let entry_for_setup = p.clone();
                    let radio_name = format!("{id_prefix}-printer");
                    rsx! {
                        div {
                            key: "{p.id}",
                            class: if checked { "printer selected profile-choice" } else { "printer profile-choice" },
                            label { class: "printer-main",
                                input {
                                    r#type: "radio",
                                    name: "{radio_name}",
                                    checked,
                                    disabled: !selectable || scanning() || printing,
                                    "aria-label": "{p.name}",
                                    onchange: move |_| {
                                        if scanning() || printing || !selectable { return; }
                                        setup.set(None);
                                        let next = { let current = choice.peek(); choice_for_row(&entry_for_change, &current) };
                                        choice.set(next.clone());
                                        if let Some(commit) = on_choice { commit.call(next); }
                                        note.set(format!("Selected {}.", entry_for_change.name));
                                    },
                                    onkeydown: move |e| {
                                        if e.key() == Key::Enter && !scanning() && !printing && selectable {
                                            e.prevent_default();
                                            setup.set(None);
                                            let next = { let current = choice.peek(); choice_for_row(&entry_for_enter, &current) };
                                            choice.set(next.clone());
                                            if let Some(commit) = on_choice { commit.call(next); }
                                            note.set(format!("Selected {}.", entry_for_enter.name));
                                        }
                                    },
                                }
                                span { class: "printer-copy",
                                    b { "{p.name}" }
                                    small { "{transport_label(p.device.kind)} · {status}" }
                                    if setup_needed { small { "Choose a profile before printing." } }
                                    else { small { "Profile: {shown_profile}" } }
                                }
                            }
                            div { class: "printer-actions",
                                button { disabled: scanning() || printing, onclick: move |_| {
                                    if scanning() || printing { return; }
                                    if let Some(open) = on_setup_device {
                                        open.call(entry_for_setup.clone());
                                    } else {
                                        setup.set(Some(SetupSession::new(entry_for_setup.clone(), choice())));
                                    }
                                }, if setup_needed { "Set up" } else { "Change profile" } }
                            }
                        }
                    }
                }
            }
            if entries().is_empty() && !scanning() {
                div { class: "print-empty", role: "status",
                    strong { "No printer yet." }
                    p { class: "hint", "Connect a printer, or use the Simulator. Search again after connecting it." }
                }
            }
            if cfg!(debug_assertions) {
                div {
                    class: if choice() == SIM { "printer selected profile-choice" } else { "printer profile-choice" },
                    label { class: "printer-main",
                        input {
                            r#type: "radio",
                            name: "{id_prefix}-printer",
                            checked: choice() == SIM,
                            disabled: scanning() || printing,
                            "aria-label": "Simulator",
                            onchange: move |_| {
                                if scanning() || printing { return; }
                                setup.set(None);
                                choice.set(SIM.to_string());
                                note.set("Selected Simulator.".to_string());
                            },
                        }
                        span { class: "printer-copy",
                            b { "Simulator" }
                            small { "No printer needed — checks the app only" }
                        }
                    }
                }
            }
            if let Some((session, entry)) = opened {
                PrinterSetup {
                    key: "{entry.id}:{entry.device.address}",
                    target: SetupInput { key: format!("{}:{}", entry.id, entry.device.address), name: entry.name.clone(), ids: entry.ids.clone(), candidates: entry.candidates.clone() },
                    disabled: scanning() || printing,
                    on_cancel: move |_| setup.set(None),
                    on_apply: move |profile: String| {
                        if scanning() || printing { return; }
                        match session.apply(&choice(), &profile) {
                            Ok(selected) => {
                                setup.set(None);
                                let next = encode_choice_for(&selected);
                                choice.set(next.clone());
                                if let Some(commit) = on_choice { commit.call(next); }
                                let mut list = entries.write();
                                if let Some(row) = list.iter_mut().find(|row| row.id == selected.id && row.device == selected.device) { *row = selected; }
                                note.set("Profile selected. You can print a test label or save this setup.".into());
                            }
                            Err(message) => { setup.set(None); note.set(message); },
                        }
                    },
                }
            }
            {hand_setup(&id_prefix, scanning() || printing, move |entry: PrinterEntry| {
                // The row joins the list first, so the model step can replace it.
                push_new_device(&mut entries.write(), entry.clone());
                if let Some(added) = on_added { added.call(entry.clone()); }
                if let Some(open) = on_setup_device {
                    open.call(entry);
                } else {
                    setup.set(Some(SetupSession::new(entry, choice())));
                }
            })}
            div { class: "printer-picker-foot",
                label { class: "hint",
                    input { r#type: "checkbox", disabled: scanning() || printing, checked: bluetooth(), onchange: move |e| bluetooth.set(e.checked()) }
                    " Also search Bluetooth (macOS asks permission the first time)"
                }
                div { class: "actions",
                    button {
                        id: "{id_prefix}-manage-printers",
                        r#type: "button",
                        disabled: scanning() || printing,
                        onclick: move |_| manage_printers(),
                        "Manage printers…"
                    }
                    if scanning() {
                        if let Some(stop) = on_stop {
                            button { r#type: "button", disabled: printing, onclick: move |_| stop.call(()), "Stop" }
                        }
                    } else {
                        button { r#type: "button", disabled: scanning() || printing, onclick: move |_| { setup.set(None); on_search.call(()); }, "Search again" }
                    }
                }
            }
            p { class: "hint", role: "status", "aria-live": "polite", "aria-atomic": "true", "{note}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::transport::{DeviceAddress, DeviceIds, TransportKind};
    fn bluetooth_entry() -> PrinterEntry {
        PrinterEntry {
            id: "ble-a".into(),
            scan_bluetooth: true,
            name: "Fake A".into(),
            address: "fake-address-a".into(),
            needs_setup: true,
            profile_id: "unknown".into(),
            device: DeviceAddress {
                kind: TransportKind::Ble,
                address: "fake-address-a".into(),
            },
            ids: DeviceIds::default(),
            candidates: Vec::new(),
        }
    }
    #[test]
    fn explicit_bluetooth_setup_retains_scan_provenance_address_and_preset() {
        let original = bluetooth_entry();
        let session = SetupSession::new(original.clone(), SIM.into());
        let selected = session
            .apply(SIM, "generic-tspl-203")
            .expect("explicit selection");
        assert_eq!(selected.device, original.device);
        let encoded = encode_choice_for(&selected);
        let fields = encoded.split(FIELD).collect::<Vec<_>>();
        assert_eq!(
            fields,
            ["b|ble-a", "ble", "fake-address-a", "generic-tspl-203"]
        );
        assert_eq!(
            first_ready_choice(&[original, selected.clone()]),
            Some(encoded.clone())
        );
        let preset = reyin_editor_core::store::PrinterPreset {
            name: "Bluetooth preset".into(),
            printer: encoded.clone(),
            printer_name: selected.name,
            width: reyin_model::units::Um(40_000),
            length: None,
            extra_feed: reyin_model::units::Um(0),
        };
        let restored: reyin_editor_core::store::PrinterPreset =
            serde_json::from_str(&serde_json::to_string(&preset).expect("save")).expect("restore");
        assert_eq!(restored.printer, encoded);
    }
    #[test]
    fn committing_another_target_invalidates_the_same_boundary_used_by_apply() {
        let session = SetupSession::new(bluetooth_entry(), SIM.into());
        let target_b = "n|usb-b";
        assert!(!session.is_current(target_b));
        assert!(session.apply(target_b, "generic-tspl-203").is_err());
        // Reopening is a fresh session; changing to Simulator or an external
        // saved target still rejects an Apply queued before reactive cleanup.
        let reopened = SetupSession::new(bluetooth_entry(), target_b.into());
        assert!(reopened.apply(target_b, "generic-tspl-203").is_ok());
        assert!(reopened.apply(SIM, "generic-tspl-203").is_err());
        assert!(
            reopened
                .apply("b|saved-printer", "generic-tspl-203")
                .is_err()
        );
    }
    #[test]
    fn rows_name_the_transport_and_the_setup_state() {
        let mut entry = bluetooth_entry();
        assert_eq!(transport_label(TransportKind::Usb), "USB");
        assert_eq!(transport_label(TransportKind::Ble), "Bluetooth");
        assert_eq!(transport_label(TransportKind::BtClassic), "Bluetooth");
        assert_eq!(transport_label(TransportKind::Tcp), "Network");
        assert_eq!(transport_label(TransportKind::Sim), "Simulator");
        assert_eq!(row_status(&entry, false, false), "Needs setup");
        // The device already has an applied profile: it is ready, not "needs setup".
        assert_eq!(row_status(&entry, true, false), "Ready");
        assert_eq!(row_status(&entry, true, true), "Checking…");
        entry.needs_setup = false;
        assert_eq!(row_status(&entry, false, true), "Checking…");
        assert_eq!(row_status(&entry, false, false), "Ready");
    }

    /// The reported flow: a Bluetooth printer is identified as needing setup, a
    /// profile is applied, and the next search lists the same device as
    /// unresolved again (each search keeps its own journal). The applied
    /// profile, the address and the settings key must survive that search.
    #[test]
    fn a_setup_survives_a_search_that_lists_the_device_as_unresolved() {
        let observed = bluetooth_entry();
        let applied = with_profile(&observed, "generic-tspl-203-usb-0416-5011").expect("profile");
        let saved = encode_choice_for(&applied);
        // The next search starts from a fresh journal: the device is unresolved.
        let rediscovered = observed.clone();
        assert!(rediscovered.needs_setup);
        assert_eq!(rediscovered.profile_id, "unknown");
        assert_eq!(
            applied_profile_for(&rediscovered, &saved),
            Some("generic-tspl-203-usb-0416-5011")
        );
        // Selecting the row keeps the choice the setup wrote, not a plain one.
        assert_eq!(choice_for_row(&rediscovered, &saved), saved);
        assert_ne!(
            encode_choice_for(&rediscovered),
            saved,
            "a plain row would drop the profile and the address"
        );
        // The driver settings are filed under the same key before and after the search.
        assert_eq!(
            crate::print::prefs::printer_key(&choice_for_row(&rediscovered, &saved)),
            crate::print::prefs::printer_key(&saved)
        );
        // A different device still selects its own, unapplied row.
        let mut other = bluetooth_entry();
        other.id = "ble-b".into();
        other.device.address = "fake-address-b".into();
        assert_eq!(choice_for_row(&other, &saved), encode_choice_for(&other));
        // A ready row with no applied choice encodes itself as before.
        assert_eq!(
            choice_for_row(&applied, "n|usb-other"),
            encode_choice_for(&applied)
        );
    }

    #[test]
    fn a_choice_without_an_address_or_profile_names_no_device() {
        assert_eq!(choice_fields(""), None);
        assert_eq!(choice_fields("b|ble-a"), None);
        assert_eq!(choice_fields("sim"), None);
        let encoded = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}generic-tspl-203");
        assert_eq!(
            choice_fields(&encoded),
            Some((TransportKind::Ble, "fake-address-a", "generic-tspl-203"))
        );
        // A profile-less four-field choice is not an applied setup.
        let plain = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}");
        assert_eq!(applied_profile_for(&bluetooth_entry(), &plain), None);
        assert_eq!(choice_for_row(&bluetooth_entry(), &plain), "b|ble-a");
    }

    /// A profile that was removed from the catalog cannot keep an unresolved row
    /// ready: the row needs setup again (the choice is dead).
    #[test]
    fn a_removed_profile_makes_the_row_need_setup_again() {
        let saved = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}removed-profile");
        let row = bluetooth_entry();
        assert_eq!(applied_profile_for(&row, &saved), None);
        assert_eq!(row_status(&row, false, false), "Needs setup");
        // The dead profile is not silently kept: selecting the row re-encodes it.
        assert_eq!(choice_for_row(&row, &saved), "b|ble-a");
    }

    /// A row the search identified with a known profile keeps its own
    /// identification; only an unresolved row inherits the choice. The same
    /// address can be reused by a different device.
    #[test]
    fn an_identified_row_keeps_its_own_profile_over_a_saved_one() {
        let saved = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}generic-tspl-203");
        let mut identified = bluetooth_entry();
        identified.needs_setup = false;
        identified.profile_id = "generic-zpl-203".into();
        assert_eq!(applied_profile_for(&identified, &saved), None);
        assert_eq!(
            choice_for_row(&identified, &saved),
            encode_choice_for(&identified),
            "the refreshed identification wins"
        );
        assert!(same_device(&identified, &saved));
        // The saved row for the same address is still not the listed choice.
        assert!(choice_is_listed(std::slice::from_ref(&identified), &saved));
        // A different device is not listed for this choice.
        let mut other = identified;
        other.device.address = "fake-address-b".into();
        assert!(!choice_is_listed(&[other], &saved));
    }

    /// The chooser lists what the search found and then every saved printer it did not list
    /// again; a printer saved with a nickname shows that name.
    #[test]
    fn saved_printers_follow_the_found_ones_without_repeating_a_device() {
        let saved = format!("n|net-a{FIELD}tcp{FIELD}127.0.0.1:9101{FIELD}generic-tspl-203");
        let row = entry_from_choice(&saved).expect("a saved row");
        let found = bluetooth_entry();
        let rows = with_saved_rows(vec![found.clone()], vec![row.clone()]);
        assert_eq!(rows, vec![found.clone(), row.clone()]);
        // The same device in both: the search's row stands alone.
        let mut seen = row.clone();
        seen.id = "found-by-search".into();
        let rows = with_saved_rows(vec![seen.clone()], vec![row]);
        assert_eq!(rows, vec![seen]);
        assert_eq!(with_saved_rows(Vec::new(), Vec::new()), Vec::new());
        // A saved printer that is switched off is a listed row, so the Print screen does not start
        // another search for it (the stale-choice refresh asks `choice_is_listed`).
        let listed = with_saved_rows(Vec::new(), vec![entry_from_choice(&saved).expect("row")]);
        assert!(choice_is_listed(&listed, &saved));
    }

    /// Every printer saved in Settings is a row, and the nickname is its name.
    #[cfg(feature = "desktop")]
    #[test]
    fn every_saved_printer_has_a_row() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().expect("settings root");
        crate::storage::set_test_root(Some(root.path().to_path_buf()));
        let zpl = format!("n|net-z{FIELD}tcp{FIELD}127.0.0.1:9100{FIELD}generic-zpl-203");
        let tspl = format!("n|net-t{FIELD}tcp{FIELD}127.0.0.1:9101{FIELD}generic-tspl-203");
        assert!(crate::print::prefs::save_last_printer(&zpl));
        assert!(crate::print::prefs::save_last_printer(&tspl));
        let key = crate::print::prefs::printer_key(&tspl);
        crate::print::prefs::rename_printer(&key, "Dock TSPL").expect("renamed");
        let rows = saved_rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().any(|r| encode_choice_for(r) == zpl));
        let named = rows
            .iter()
            .find(|r| encode_choice_for(r) == tspl)
            .expect("tspl");
        assert_eq!(named.name, "Dock TSPL");
        crate::storage::set_test_root(None);
    }

    /// The menu setup screen has no observed device: a row is built from the
    /// saved choice, solved while its profile exists and needing setup when not.
    #[test]
    fn a_saved_choice_becomes_a_ready_or_needs_setup_row() {
        let saved = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}generic-tspl-203");
        let row = entry_from_choice(&saved).expect("a row from the choice");
        assert_eq!(row.id, "ble-a");
        assert_eq!(row.device, bluetooth_entry().device);
        assert!(!row.needs_setup);
        assert_eq!(row.profile_id, "generic-tspl-203");
        // The row reproduces the exact choice, so it is shown checked.
        assert_eq!(encode_choice_for(&row), saved);
        assert!(choice_is_usable(&saved));

        let dead = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}removed-profile");
        let row = entry_from_choice(&dead).expect("a row from the dead choice");
        assert!(row.needs_setup);
        assert_eq!(row.profile_id, "unknown");
        assert_eq!(encode_choice_for(&row), "b|ble-a");
        assert!(!choice_is_usable(&dead));

        // No address fields (the Simulator, a web server) make no row.
        assert!(entry_from_choice("sim").is_none());
        assert!(entry_from_choice("http://127.0.0.1:8632").is_none());
        assert!(choice_is_usable("sim"));
        assert!(choice_is_usable("http://127.0.0.1:8632"));
        assert!(!choice_is_usable(""));
    }

    /// M2: a saved Bluetooth choice and a row the new search lists as unresolved
    /// stand for the same printer, so the Print screen has nothing to refresh.
    #[test]
    fn a_saved_choice_with_an_unresolved_row_needs_no_refresh() {
        let saved = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}generic-tspl-203");
        let row = bluetooth_entry();
        assert!(choice_is_listed(std::slice::from_ref(&row), &saved));
        assert!(!choice_is_listed(&[], &saved));
        assert!(!choice_is_listed(std::slice::from_ref(&row), ""));
        // A plain choice is listed by the row's own encoding.
        assert!(choice_is_listed(
            std::slice::from_ref(&row),
            &encode_choice_for(&row)
        ));
        let mut other = row;
        other.device.address = "fake-address-b".into();
        assert!(!choice_is_listed(&[other], &saved));
    }

    #[test]
    fn a_device_already_listed_is_not_added_twice() {
        let mut rows = vec![bluetooth_entry()];
        assert!(!push_new_device(&mut rows, bluetooth_entry()));
        let mut other = bluetooth_entry();
        other.device.address = "fake-address-b".into();
        assert!(push_new_device(&mut rows, other));
        assert_eq!(rows.len(), 2);
    }

    /// The desktop picker has the hand setup of a network printer; the browser build has none.
    #[test]
    fn the_picker_offers_a_network_printer_by_hand_on_the_desktop_only() {
        fn app() -> Element {
            let choice = use_signal(String::new);
            let entries = use_signal(Vec::new);
            let bluetooth = use_signal(|| false);
            let scanning = use_signal(|| false);
            let note = use_signal(String::new);
            rsx! {
                PrinterPickerView { choice, entries, bluetooth, scanning, printing: false, note, on_search: move |_| {} }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert_eq!(
            html.contains("Set it up by hand"),
            cfg!(feature = "desktop"),
            "{html}"
        );
        assert_eq!(
            html.contains("id=\"printer-hand-address\"") && html.contains("value=\"9100\""),
            cfg!(feature = "desktop"),
            "{html}"
        );
    }

    /// The picker offers the way to the list of printers in Settings.
    #[test]
    fn the_picker_links_to_the_printers_section_of_settings() {
        fn app() -> Element {
            let choice = use_signal(String::new);
            let entries = use_signal(Vec::new);
            let bluetooth = use_signal(|| false);
            let scanning = use_signal(|| false);
            let note = use_signal(String::new);
            // What the button does: the setup screen closes, Settings opens on Printers.
            use_hook(|| {
                *crate::SETUP_OPEN.write() = true;
                manage_printers();
                assert!(!*crate::SETUP_OPEN.peek(), "one dialog at a time");
                assert!(*crate::settings::SETTINGS_OPEN.peek());
                assert_eq!(
                    *crate::settings::SETTINGS_SECTION.peek(),
                    crate::settings::Section::Printers
                );
            });
            rsx! {
                PrinterPickerView {
                    choice,
                    entries,
                    bluetooth,
                    scanning,
                    printing: false,
                    note,
                    on_search: move |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("id=\"printer-manage-printers\""),
            "the button is in the picker: {html}"
        );
        assert!(html.contains("Manage printers…"), "{html}");
    }

    /// L5: the picker itself shows a saved Bluetooth setup as the selected,
    /// ready row even when the search returned the device unresolved.
    #[test]
    fn the_picker_shows_a_saved_setup_ready_on_an_unresolved_row() {
        let saved = format!("b|ble-a{FIELD}ble{FIELD}fake-address-a{FIELD}generic-tspl-203");
        fn app(saved: String) -> Element {
            let choice = use_signal(|| saved);
            let entries = use_signal(|| vec![bluetooth_entry()]);
            let bluetooth = use_signal(|| true);
            let scanning = use_signal(|| false);
            let note = use_signal(String::new);
            rsx! {
                PrinterPickerView {
                    choice,
                    entries,
                    bluetooth,
                    scanning,
                    printing: false,
                    note,
                    on_search: move |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new_with_props(app, saved);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Fake A"), "{html}");
        assert!(html.contains("Bluetooth · Ready"), "{html}");
        assert!(!html.contains("Needs setup"), "{html}");
        assert!(
            html.contains("Profile: generic-tspl-203"),
            "the applied profile is shown: {html}"
        );
        assert!(html.contains("checked=true"), "the row is selected: {html}");
    }

    #[test]
    fn the_rows_are_a_keyboard_radiogroup_with_a_live_note() {
        fn app() -> Element {
            let choice = use_signal(String::new);
            let entries = use_signal(|| vec![bluetooth_entry()]);
            let bluetooth = use_signal(|| false);
            let scanning = use_signal(|| false);
            let note = use_signal(String::new);
            rsx! {
                PrinterPickerView {
                    choice,
                    entries,
                    bluetooth,
                    scanning,
                    printing: false,
                    note,
                    on_search: move |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        let source = include_str!("printer_picker.rs");
        for needle in [
            "role: \"radiogroup\"",
            "r#type: \"radio\"",
            "\"aria-live\": \"polite\"",
        ] {
            assert!(source.contains(needle), "{needle}");
        }
    }
}
