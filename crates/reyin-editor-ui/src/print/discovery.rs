//! Printer discovery wrappers for the Print screen and the standalone setup
//! screen. The wrappers construct providers (desktop) or use the limited WebUSB
//! path (browser); the previews and unit tests inject observations instead.

use crate::printer_picker::PrinterEntry;
#[cfg(feature = "desktop")]
use crate::printer_picker::PrinterPickerView;
use dioxus::prelude::*;

/// The bundled profile id a choice carries, when it carries one. The desktop
/// and browser print paths expose this differently, so keep the difference here.
#[cfg(feature = "desktop")]
pub(crate) fn profile_id_of(choice: &str) -> Option<String> {
    crate::real_print::profile_of_choice(choice)
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn profile_id_of(choice: &str) -> Option<String> {
    crate::raster_job::profile_of_choice(choice).map(|profile| profile.id.clone())
}

const SIM: &str = "sim";

/// H3: only the scan generation that owns the search may publish a result,
/// and never after Stop or while a print is in flight. Kept pure for tests.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn accept_scan(started: u32, current: u32, paused: bool, printing: bool) -> bool {
    started == current && !paused && !printing
}

/// The printer shown for a choice in a summary or heading. For a print server this is the first
/// printer it listed, when it was found (`print::server_printer`): shown, never stored.
pub(crate) fn printer_display(choice: &str) -> String {
    display(choice, true)
}

/// The name that is stored (the saved printer list, a queued job, a saved setup): the same words
/// as [`printer_display`] except that a print server is always named by its address, so text
/// fetched from a server never reaches storage.
pub(crate) fn printer_display_stored(choice: &str) -> String {
    display(choice, false)
}

fn display(choice: &str, fetched_name: bool) -> String {
    // The desktop has no print server field, so it never reads the fetched name.
    #[cfg(feature = "desktop")]
    let _ = fetched_name;
    if choice.is_empty() {
        return "Not chosen".to_string();
    }
    if choice == SIM {
        return "Simulator".to_string();
    }
    if let Some(profile_id) = profile_id_of(choice) {
        return reyin_profiles::Catalog::builtin()
            .device(&profile_id)
            .map(|profile| format!("{} {}", profile.vendor, profile.model))
            .unwrap_or(profile_id);
    }
    #[cfg(not(feature = "desktop"))]
    if crate::web_print::print_endpoint(choice).is_some() {
        // The printer the server lists (`GET /printers`) names it when it was found.
        if fetched_name && let Some(name) = crate::print::server_printer::name_for(choice) {
            return format!("{name} (print server)");
        }
        return format!("Print server ({choice})");
    }
    let head = choice
        .split(crate::printer_picker::FIELD)
        .next()
        .unwrap_or(choice);
    head.split_once('|').map_or(head, |(_, id)| id).to_string()
}

/// Read by a screen that shows `printer_display`, so it is drawn again when a print server's
/// printer name arrives. Always 0 on the desktop, which has no print server field.
#[cfg(not(feature = "desktop"))]
pub(crate) fn listing_revision() -> u32 {
    crate::print::server_printer::revision()
}

#[cfg(feature = "desktop")]
pub(crate) fn listing_revision() -> u32 {
    0
}

/// The adjustable ranges of the chosen printer's profile, when the profile is
/// known. The web print server has no profile; an externally saved desktop
/// target may be unknown too, so callers treat `None` carefully.
pub(crate) fn profile_ranges(choice: &str) -> Option<crate::print::options::ProfileRanges> {
    let profile_id = profile_id_of(choice)?;
    reyin_profiles::Catalog::builtin()
        .device(&profile_id)
        .map(crate::print::options::ProfileRanges::of_profile)
}

/// Whether the printer choice identifies a supported output for this build.
#[cfg(feature = "desktop")]
pub(crate) fn choice_ready(choice: &str) -> bool {
    crate::printer_picker::choice_is_usable(choice)
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn choice_ready(choice: &str) -> bool {
    crate::raster_job::profile_of_choice(choice).is_some()
        || crate::web_print::print_endpoint(choice).is_some()
}

/// Desktop discovery: starts automatically only when `auto_scan` is set (the
/// Print screen's first visit), supports Stop, and keeps polling USB/network for
/// hot-plugged printers while the screen is active and discovery is not paused.
#[cfg(feature = "desktop")]
#[component]
pub(crate) fn PrinterPicker(
    mut choice: Signal<String>,
    printing: Signal<bool>,
    mut scanning: Signal<bool>,
    id_prefix: &'static str,
    active: Signal<bool>,
    #[props(default)] auto_scan: bool,
    #[props(default)] initial_entries: Vec<PrinterEntry>,
    #[props(default)] initial_setup: Option<PrinterEntry>,
    #[props(default)] on_setup_device: Option<EventHandler<PrinterEntry>>,
    #[props(default)] on_choice: Option<EventHandler<String>>,
    // Told what searches listed (the Print screen is the only listener), never the saved rows or
    // `initial_entries`: only a printer a search saw counts as seen.
    #[props(default)] on_found: Option<EventHandler<Vec<PrinterEntry>>>,
) -> Element {
    use crate::printer_picker::first_ready_choice;
    use crate::real_print::discover;
    // Every saved printer is a row from the start, so one that no search lists can be chosen.
    let mut printers = use_signal(|| {
        crate::printer_picker::with_saved_rows(
            initial_entries.clone(),
            crate::printer_picker::saved_rows(),
        )
    });
    // What searches listed, without the saved rows: only these were seen.
    let mut discovered = use_signal(Vec::<PrinterEntry>::new);
    // Set once a search has finished: from then on a row it did not list says so.
    let mut looked = use_signal(|| false);
    let mut note = use_signal(|| {
        if auto_scan {
            "Looking for printers…".to_string()
        } else {
            "Press Search again to look for printers.".to_string()
        }
    });
    let mut paused = use_signal(|| !auto_scan);
    let mut scan_token = use_signal(|| 0u32);
    let bluetooth = use_context::<crate::PrinterDiscovery>().bluetooth;

    let mut scan = move || {
        // H3: never search while a print is in flight.
        if scanning() || printing() {
            return;
        }
        // A job sent from anywhere (this screen, the queue, while the setup
        // dialog is open) owns the transports until it returns.
        if crate::print::wire::send_in_flight() {
            note.set(crate::print::wire::SEARCH_REFUSED.into());
            return;
        }
        let token = scan_token().wrapping_add(1);
        scan_token.set(token);
        paused.set(false);
        scanning.set(true);
        let want_bt = bluetooth();
        note.set(if want_bt {
            crate::print::bluetooth_look::LOOKING.into()
        } else {
            "Looking for printers (USB, network)…".into()
        });
        // Counted here, on the UI thread, before the search is handed over.
        let running = crate::print::wire::SearchInFlight::start();
        spawn(async move {
            // Printers are listed as they appear: USB and network first, then Bluetooth
            // printers round by round (a slow one can take seconds to be heard).
            let (progress, mut lists) = tokio::sync::mpsc::unbounded_channel();
            let search = tokio::task::spawn_blocking(move || {
                let _running = running;
                // One check, one answer: the search and the note use the same one.
                crate::real_print::discover_progressively(want_bt, |list| {
                    let _ = progress.send(list);
                })
            });
            while let Some(list) = lists.recv().await {
                if scan_token() != token || paused() || printing() {
                    break;
                }
                printers.set(crate::printer_picker::with_saved_rows(
                    list.clone(),
                    crate::printer_picker::saved_rows(),
                ));
                discovered.set(list);
            }
            let (found, bluetooth_note) =
                search.await.unwrap_or_else(|e| (Err(e.to_string()), None));
            // H3: a newer search owns the flags; otherwise Stop/print mid-scan
            // releases the scanning state without publishing stale results.
            if scan_token() != token {
                return;
            }
            if paused() || printing() {
                scanning.set(false);
                return;
            }
            scanning.set(false);
            match found {
                Ok(list) => {
                    let mut text = if list.is_empty() {
                        format!(
                            "No printer found. Check it is on and connected (USB cable, or the same network), then Search again. Last search: {}.",
                            crate::print::status::clock_now()
                        )
                    } else {
                        let ready = list.iter().any(|entry| !entry.needs_setup);
                        if ready {
                            format!("Found {}.", list.len())
                        } else {
                            format!(
                                "Found {}. No printer is ready; set one up from its row.",
                                list.len()
                            )
                        }
                    };
                    if let Some(reason) = bluetooth_note {
                        text.push_str(&format!(" Bluetooth was skipped: {reason}."));
                    }
                    note.set(text);
                    // Publish the rows before the automatic choice, so a choice
                    // effect does not mistake a fresh row for a stale one.
                    printers.set(crate::printer_picker::with_saved_rows(
                        list.clone(),
                        crate::printer_picker::saved_rows(),
                    ));
                    discovered.set(list.clone());
                    looked.set(true);
                    // The owner of the picker hears about every published list.
                    if let Some(found) = on_found {
                        found.call(list.clone());
                    }
                    // Unresolved devices must be set up explicitly before physical printing.
                    // Entries retain raw IDs; choice encoding happens only on selection.
                    if choice.read().is_empty() {
                        choice.set(first_ready_choice(&list).unwrap_or_else(|| {
                            if cfg!(debug_assertions) {
                                SIM.to_string()
                            } else {
                                String::new()
                            }
                        }));
                    }
                }
                Err(e) => note.set(format!("Search failed: {e}")),
            }
        });
    };
    // One automatic search on the first Print visit; the standalone setup screen
    // passes auto_scan = false so opening it never starts discovery.
    use_hook(move || {
        if auto_scan {
            scan();
        }
    });
    let mut stop = move |_| {
        if printing() {
            return;
        }
        scan_token.set(scan_token().wrapping_add(1));
        scanning.set(false);
        paused.set(true);
        note.set("Search stopped. Press Search again to look for printers.".into());
    };
    // USB printers can be plugged in after the app opened. Poll USB/network only
    // (no Bluetooth permission prompt) and append anything new; never drop a
    // Bluetooth entry the user already selected. Stop pauses this poll too.
    let printing_signal = printing;
    let active_signal = active;
    use_future(move || async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            if !active_signal() || scanning() || printing_signal() || paused() {
                continue;
            }
            let token = scan_token();
            // Never start a search while a job may be on the wire.
            if printing_signal() || crate::print::wire::send_in_flight() {
                continue;
            }
            let running = crate::print::wire::SearchInFlight::start();
            let found = tokio::task::spawn_blocking(move || {
                let _running = running;
                discover(false)
            })
            .await;
            let Ok(Ok(list)) = found else { continue };
            // H3: recheck after the blocking call; Stop/generation/print may
            // have happened while the OS scan was running.
            if !accept_scan(token, scan_token(), paused(), printing_signal()) || !active_signal() {
                continue;
            }
            let known = printers.read().clone();
            let added: Vec<_> = list
                .into_iter()
                .filter(|entry| !known.iter().any(|k| k.id == entry.id))
                .collect();
            if added.is_empty() {
                continue;
            }
            if choice.read().is_empty() {
                choice.set(first_ready_choice(&added).unwrap_or_default());
            }
            let count = added.len();
            {
                // A saved printer that has just been plugged in is the same row as the saved one.
                let mut rows = printers.write();
                rows.retain(|k| !added.iter().any(|e| e.device == k.device));
                rows.extend(added.iter().cloned());
            }
            discovered.write().extend(added.iter().cloned());
            if let Some(found) = on_found {
                found.call(discovered.peek().clone());
            }
            note.set(format!("USB printer connected ({} new).", count));
        }
    });

    // H3/medium: a standalone setup can commit a printer the current list does
    // not contain. Refresh once for that choice so the picker is not stale.
    let mut stale_checked = use_signal(String::new);
    use_effect(move || {
        // Opening the standalone setup must never start discovery (H3/card).
        if !auto_scan {
            return;
        }
        let chosen = choice();
        if chosen.is_empty() || scanning() || printing_signal() {
            return;
        }
        // A saved Bluetooth printer comes back unresolved from a fresh journal, so
        // the row is matched by kind and address; otherwise every saved choice
        // would trigger a redundant search and a Ready → Checking → Ready flicker.
        if crate::printer_picker::choice_is_listed(&printers.read(), &chosen) {
            return;
        }
        if stale_checked() == chosen {
            return;
        }
        stale_checked.set(chosen);
        scan();
    });

    rsx! {
        PrinterPickerView {
            choice,
            entries: printers,
            bluetooth,
            scanning,
            printing: printing_signal(),
            note,
            id_prefix: id_prefix.to_string(),
            on_search: move |_| scan(),
            on_stop: Some(EventHandler::new(move |_| stop(()) )),
            on_setup_device,
            on_choice,
            initial_setup,
            last_seen: looked().then(|| discovered.read().clone()),
            // A printer typed in by hand is known to be there: it counts as seen, so the Print
            // screen does not say "Not found" about an address the person just entered.
            on_added: Some(EventHandler::new(move |entry: PrinterEntry| {
                crate::printer_picker::push_new_device(&mut discovered.write(), entry);
                if let Some(found) = on_found {
                    found.call(discovered.peek().clone());
                }
            })),
        }
    }
}

/// Browser picker: the browser's own device dialog for a USB printer
/// (remembered across reloads) and an optional print server. There is no
/// automatic discovery, so opening setup never asks for a device.
#[cfg(not(feature = "desktop"))]
#[component]
pub(crate) fn PrinterPicker(
    mut choice: Signal<String>,
    printing: Signal<bool>,
    scanning: Signal<bool>,
    id_prefix: &'static str,
    active: Signal<bool>,
    #[props(default)] auto_scan: bool,
    #[props(default)] initial_entries: Vec<PrinterEntry>,
    #[props(default)] initial_setup: Option<PrinterEntry>,
    #[props(default)] on_setup_device: Option<EventHandler<PrinterEntry>>,
    #[props(default)] on_choice: Option<EventHandler<String>>,
    #[props(default)] on_found: Option<EventHandler<Vec<PrinterEntry>>>,
) -> Element {
    let _ = (
        active,
        auto_scan,
        initial_entries,
        initial_setup,
        on_setup_device,
        on_found,
    );
    let printing = printing();
    let _ = scanning;
    use crate::raster_job::{usb_choice, usb_filters};
    use crate::web_print::{UsbSelection, profile_of_device, select_printer, selected_usb};
    use crate::web_usb::{self, UsbError};

    let mut note = use_signal(String::new);
    let mut usb_pick = use_signal(selected_usb);
    // Shared with the other picker so an address entered in one is visible in the other.
    let mut server = use_context::<crate::PrinterDiscovery>().server;
    let server_id = format!("{id_prefix}-server-address");
    let server_error_id = format!("{id_prefix}-server-error");
    let support = web_usb::check_support();

    // Restore a previously allowed printer when there is exactly one supported device.
    // If there are several, the browser chooser lets the person identify the right one.
    use_hook(move || {
        if usb_pick.peek().is_some() || web_usb::check_support().is_err() {
            return;
        }
        spawn(async move {
            let Ok(found) = web_usb::remembered(&usb_filters()).await else {
                return;
            };
            // An explicit choice could have arrived through either picker while waiting.
            if let Some(current) = selected_usb() {
                usb_pick.set(Some(current));
                return;
            }
            let mut supported = found.into_iter().filter_map(|printer| {
                let profile = profile_of_device(&printer)?;
                Some((printer, profile))
            });
            let (Some((printer, profile)), None) = (supported.next(), supported.next()) else {
                return;
            };
            let selection = UsbSelection::new(printer);
            let target = usb_choice(profile);
            if choice.peek().is_empty() || *choice.peek() == target {
                select_printer(selection.clone());
                choice.set(target);
            }
            usb_pick.set(Some(selection));
        });
    });

    let choose = move |_| {
        spawn(async move {
            match web_usb::choose(&usb_filters()).await {
                Ok(printer) => match profile_of_device(&printer) {
                    Some(profile) => {
                        let chosen = usb_choice(profile);
                        let selection = UsbSelection::new(printer);
                        select_printer(selection.clone());
                        usb_pick.set(Some(selection));
                        choice.set(chosen.clone());
                        // The setup screen keeps a draft; an explicit device
                        // choice commits it at once, as a row does on desktop.
                        if let Some(commit) = on_choice { commit.call(chosen); }
                        note.set(String::new());
                    }
                    None => note.set(
                        "That device is not a printer this app knows how to drive in the browser (only TSPL label printers so far)."
                            .into(),
                    ),
                },
                Err(UsbError::Cancelled) => note.set(UsbError::Cancelled.message()),
                Err(e) => note.set(e.message()),
            }
        });
    };

    let shown = usb_pick().and_then(|selection| {
        let profile = selection.profile()?;
        let target = usb_choice(profile);
        let selected = *choice.read() == target
            && selected_usb().is_some_and(|current| current.id == selection.id);
        Some((describe(&selection.printer), selection, target, selected))
    });
    // Ask the print server which printer it offers, so the Print screen can name it. Only a valid
    // address is asked, after it has stopped changing; a failure leaves the address as the name.
    // One request at a time for the whole app, ended when the address changes
    // (`print::server_printer::begin`). Printing never waits for this.
    use_effect(move || {
        use crate::print::server_printer as listed;
        let typed = server();
        let Some(ticket) = listed::begin(&typed) else {
            return;
        };
        spawn(async move {
            // Counts as pending work in capture mode, so "idle" waits for the name.
            let _pending = crate::capture::pending_through_frame();
            crate::web_print::sleep_ms(listed::SETTLE_MS).await;
            if !ticket.is_current() {
                return;
            }
            let found = crate::web_print::get_printers(&ticket.list, &ticket.cancel)
                .await
                .ok()
                .and_then(|reply| listed::first_name(&reply));
            // An answer for an address that is no longer typed is dropped.
            if listed::finish(&ticket, found.as_deref()) {
                listed::changed();
            }
        });
    });
    let invalid_server = !server.read().trim().is_empty()
        && crate::web_print::print_endpoint(&server.read()).is_none();
    rsx! {
        div { class: "printer-picker",
            if let Err(why) = &support {
                p { class: "preview-error", "{why.message()}" }
            } else {
                button { disabled: printing, onclick: choose, "Choose a printer" }
                if let Some((name, selection, target, selected)) = shown {
                    BrowserUsbRow {
                        name,
                        detail: "USB · Connected",
                        selected,
                        disabled: printing,
                        on_select: move |()| {
                            select_printer(selection.clone());
                            choice.set(target.clone());
                            if let Some(commit) = on_choice { commit.call(target.clone()); }
                        },
                    }
                }
                p { class: "hint", "The browser asks which printer this page may use, and remembers your answer. Close other programs that use the printer first." }
            }
            if !note.read().is_empty() {
                p { class: "hint", "{note}" }
            }
            {bluetooth_section(choice, printing, on_choice)}
            {network_section(choice, printing, on_choice)}
            details { class: "printer-advanced", "data-testid": "print-server-toggle",
                summary { "Advanced: print through a server" }
                p { class: "hint", "{SERVER_NOTE}" }
                label { class: "hint", r#for: "{server_id}", "Print server address" }
                ServerAddressInput {
                    id: server_id.clone(),
                    value: server.read().clone(),
                    disabled: printing,
                    invalid: invalid_server,
                    error_id: server_error_id.clone(),
                    on_input: move |typed: String| {
                        server.set(typed.clone());
                        if !typed.trim().is_empty() {
                            // Filed with the scheme and host in lower case, as it is used.
                            choice.set(crate::web_print::normalized_address(&typed));
                        } else if crate::raster_job::profile_of_choice(&choice.read()).is_none() {
                            let target = usb_pick().and_then(|selection| {
                                let target = usb_choice(selection.profile()?);
                                select_printer(selection);
                                Some(target)
                            });
                            choice.set(target.unwrap_or_default());
                        }
                    },
                }
                if invalid_server {
                    p { id: "{server_error_id}", class: "notice warn", "Enter a print server address such as {crate::web_print::server_example()}." }
                }
            }
        }
    }
}

/// The phone app's Bluetooth action; nothing in the browser build.
#[cfg(kind_mobile)]
fn bluetooth_section(
    choice: Signal<String>,
    printing: bool,
    on_choice: Option<EventHandler<String>>,
) -> Element {
    rsx! { crate::mobile_ble::BluetoothPrinters { choice, printing, on_choice } }
}

#[cfg(all(not(feature = "desktop"), not(kind_mobile)))]
fn bluetooth_section(_: Signal<String>, _: bool, _: Option<EventHandler<String>>) -> Element {
    rsx! {}
}

/// The phone app's network printer by its address; nothing in the browser build, which cannot
/// open a socket.
#[cfg(kind_mobile)]
fn network_section(
    choice: Signal<String>,
    printing: bool,
    on_choice: Option<EventHandler<String>>,
) -> Element {
    rsx! { crate::mobile_tcp::NetworkPrinters { choice, printing, on_choice } }
}

#[cfg(all(not(feature = "desktop"), not(kind_mobile)))]
fn network_section(_: Signal<String>, _: bool, _: Option<EventHandler<String>>) -> Element {
    rsx! {}
}

#[cfg(not(feature = "desktop"))]
#[component]
pub(crate) fn BrowserUsbRow(
    name: String,
    detail: String,
    selected: bool,
    disabled: bool,
    on_select: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: if selected { "printer selected" } else { "printer" },
            label { class: "printer-main",
                input {
                    r#type: "radio",
                    checked: selected,
                    disabled,
                    onchange: move |_| on_select.call(()),
                }
                span { class: "printer-copy",
                    b { "{name}" }
                    small { "{detail}" }
                }
            }
        }
    }
}

/// How a chosen USB printer is shown in the list.
#[cfg(not(feature = "desktop"))]
fn describe(printer: &crate::web_usb::UsbPrinter) -> String {
    printer
        .product
        .clone()
        .unwrap_or_else(|| format!("USB printer {:04x}:{:04x}", printer.vid, printer.pid))
}

/// The print server address field. A phone keyboard must not change what is typed: no capital
/// first letter (Mobile Safari wrote "Http://..."), no autocorrection, no spell check, and the
/// URL keyboard.
#[cfg(not(feature = "desktop"))]
#[component]
fn ServerAddressInput(
    id: String,
    value: String,
    disabled: bool,
    invalid: bool,
    error_id: String,
    on_input: EventHandler<String>,
) -> Element {
    rsx! {
        input {
            id: "{id}",
            "data-testid": "print-server",
            r#type: "text",
            placeholder: crate::web_print::server_example(),
            value: "{value}",
            disabled,
            autocapitalize: "none",
            autocorrect: "off",
            spellcheck: "false",
            inputmode: "url",
            "aria-invalid": invalid,
            "aria-describedby": invalid.then_some(error_id),
            oninput: move |e| on_input.call(e.value()),
        }
    }
}

/// What the print server is, in the words of this build. The web page needs the server to allow
/// its origin; the mobile app (iOS and Android) talks to the server directly, so it has no page
/// origin to name.
#[cfg(not(feature = "desktop"))]
pub(crate) const SERVER_NOTE: &str = if cfg!(kind_mobile) {
    "Optional. A print server (reyin-server on a computer on your network) sends labels from this device to a printer there. Today it only drives the built-in test printer."
} else {
    "Optional. A print server (reyin-server, started with --allow-origin for this page) sends labels from this page to a printer on another computer. Today it only drives the built-in test printer."
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "desktop")]
    fn a_desktop_choice_is_ready_with_a_supported_profile() {
        assert!(!choice_ready(""));
        assert!(!choice_ready("   "));
        assert!(choice_ready("sim"));
        assert!(choice_ready("n|usb:1"));
        // One validated rule: a choice whose profile was removed is not ready.
        let dead = "n|usb:1\u{1f}usb\u{1f}addr\u{1f}removed-profile";
        assert!(!choice_ready(dead));
        let live = "n|usb:1\u{1f}usb\u{1f}addr\u{1f}generic-tspl-203";
        assert!(choice_ready(live));
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn the_web_picker_requires_a_valid_server_address_or_usb_profile() {
        for invalid in [
            "",
            "   ",
            "sim",
            "print-server",
            "localhost:no",
            "usb|removed-profile",
        ] {
            assert!(!choice_ready(invalid), "{invalid}");
        }
        for valid in [
            "localhost:8632",
            "https://example.test/print",
            "Http://127.0.0.1:8632",
            "HTTP://LOCALHOST:8632",
            "usb|generic-tspl-203",
        ] {
            assert!(choice_ready(valid), "{valid}");
        }
    }

    /// A phone keyboard must leave the typed address alone (Mobile Safari wrote "Http://...").
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn the_server_address_field_asks_the_keyboard_not_to_change_it() {
        fn field() -> Element {
            rsx! { ServerAddressInput {
                id: "server".to_string(),
                value: String::new(),
                disabled: false,
                invalid: false,
                error_id: "server-error".to_string(),
                on_input: |_: String| {},
            } }
        }
        let mut dom = VirtualDom::new(field);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        for attribute in [
            "autocapitalize=\"none\"",
            "autocorrect=\"off\"",
            "spellcheck=\"false\"",
            "inputmode=\"url\"",
            "data-testid=\"print-server\"",
        ] {
            assert!(html.contains(attribute), "{attribute} in {html}");
        }
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn the_browser_usb_choice_is_a_keyboard_control_that_locks_while_printing() {
        fn row() -> Element {
            rsx! { BrowserUsbRow {
                name: "Test USB printer".to_string(),
                detail: "USB · Connected".to_string(),
                selected: true,
                disabled: true,
                on_select: |()| {},
            } }
        }
        let mut dom = VirtualDom::new(row);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("<label class=\"printer-main\">"), "{html}");
        assert!(
            html.contains("type=\"radio\"")
                && html.contains("checked")
                && html.contains("disabled"),
            "{html}"
        );
    }

    #[test]
    fn the_display_name_never_shows_the_encoding() {
        assert_eq!(printer_display(""), "Not chosen");
        assert_eq!(printer_display("sim"), "Simulator");
        assert!(!printer_display("n|usb:1").contains("n|"));
        assert!(!printer_display("b|ble:abc").contains("b|"));
        let encoded = format!(
            "b|ble-a{}ble{}addr{}generic-zpl-203",
            crate::printer_picker::FIELD,
            crate::printer_picker::FIELD,
            crate::printer_picker::FIELD
        );
        let shown = printer_display(&encoded);
        assert!(!shown.contains(crate::printer_picker::FIELD), "{shown}");
        assert!(!shown.contains('|'), "{shown}");
    }

    #[test]
    fn only_the_owning_scan_generation_publishes() {
        assert!(accept_scan(2, 2, false, false));
        // A Stop or a newer search changes the generation.
        assert!(!accept_scan(2, 3, false, false));
        // Stop pauses publication even if the generation happens to match.
        assert!(!accept_scan(2, 2, true, false));
        // A print in flight blocks discovery from publishing.
        assert!(!accept_scan(2, 2, false, true));
    }
}
