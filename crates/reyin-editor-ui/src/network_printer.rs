//! "Printer not listed? Set it up by hand" on the desktop: a network printer typed in by its
//! number address and port. The model is chosen afterwards with the same setup step as any
//! unlisted printer, so nothing here guesses a profile.
//!
//! A typed address must be a number (IPv4 or IPv6) that the workspace's one local-destination
//! check allows: this computer or the person's own network. A name is refused, not resolved, so
//! there is no name lookup that could answer differently later. The check is made here, when the
//! address is typed; the network transport does not repeat it when it connects (a separate card).

use crate::printer_picker::PrinterEntry;
use dioxus::prelude::*;
use reyin_channel::destination::{
    LOOPBACK_PRINTER_PORTS, LocalKind, classify_local, is_local_destination,
};
use reyin_model::transport::{DeviceAddress, DeviceIds, TransportKind};
use std::net::IpAddr;

/// The port most network label printers listen on (raw printing).
pub(crate) const DEFAULT_PORT: &str = "9100";

/// Why an address was not used: a name, a typo, or a place outside the person's network.
pub(crate) const NOT_A_NUMBER: &str = "Enter the printer's number address, such as 192.168.1.50. It is on the printer's display or its settings page.";
pub(crate) const NOT_LOCAL: &str = "Reyin only prints to a printer on this computer or your own network. That address is somewhere else, so it was not used.";
pub(crate) const LINK_LOCAL: &str = "That address only works with a network name attached, which Reyin does not take. Use the printer's IPv4 address (such as 192.168.1.50) instead.";
pub(crate) const LOOPBACK_PORT: &str =
    "On this computer only printer ports are accepted: 9100 to 9109, 515 or 631.";
/// The ports a printer on this computer (a simulator) may use.
pub(crate) const BAD_PORT: &str = "The port is a number from 1 to 65535. Most printers use 9100.";

/// The row for a network printer typed in by hand, with the model still to be chosen.
pub(crate) fn hand_entry(address: &str, port: &str) -> Result<PrinterEntry, &'static str> {
    let typed = address.trim();
    let typed = typed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(typed);
    let ip: IpAddr = typed.parse().map_err(|_| NOT_A_NUMBER)?;
    if !is_local_destination(ip) {
        return Err(NOT_LOCAL);
    }
    let port: u16 = port
        .trim()
        .parse()
        .ok()
        .filter(|p| *p != 0)
        .ok_or(BAD_PORT)?;
    // Without a zone id a link-local IPv6 address cannot connect, so it is refused plainly.
    if matches!(ip, IpAddr::V6(v6) if v6.segments()[0] & 0xffc0 == 0xfe80) {
        return Err(LINK_LOCAL);
    }
    // A service on this computer that is not a printer (a database, a local admin page) must not
    // be reachable by typing 127.0.0.1 and its port.
    if classify_local(ip) == Some(LocalKind::Loopback) && !LOOPBACK_PRINTER_PORTS.contains(&port) {
        return Err(LOOPBACK_PORT);
    }
    // `host:port`, an IPv6 host in brackets: the form the network transport reads.
    let host = match ip {
        IpAddr::V4(v4) => format!("{v4}:{port}"),
        IpAddr::V6(v6) => format!("[{v6}]:{port}"),
    };
    Ok(PrinterEntry {
        id: format!("tcp:{host}"),
        scan_bluetooth: false,
        name: format!("Network printer {host}"),
        address: host.clone(),
        needs_setup: true,
        profile_id: String::new(),
        device: DeviceAddress {
            kind: TransportKind::Tcp,
            address: host,
        },
        ids: DeviceIds::default(),
        candidates: Vec::new(),
    })
}

/// The hand setup: address and port, then the model step. `on_add` gets the row to set up.
#[component]
pub(crate) fn NetworkPrinterForm(
    id_prefix: String,
    disabled: bool,
    on_add: EventHandler<PrinterEntry>,
) -> Element {
    let mut address = use_signal(String::new);
    let mut port = use_signal(|| DEFAULT_PORT.to_string());
    let mut error = use_signal(String::new);
    let error_id = format!("{id_prefix}-hand-error");
    rsx! {
        details { class: "printer-advanced", "data-testid": "printer-by-hand",
            summary { "Printer not listed? Set it up by hand" }
            p { class: "hint", "For a network printer. Enter its number address and port; you choose the model next. Only a printer on this computer or your own network is accepted." }
            label { class: "hint", r#for: "{id_prefix}-hand-address", "Printer address" }
            input {
                id: "{id_prefix}-hand-address",
                r#type: "text",
                placeholder: "192.168.1.50",
                value: "{address}",
                disabled,
                autocapitalize: "none",
                spellcheck: "false",
                "aria-invalid": !error.read().is_empty(),
                "aria-describedby": (!error.read().is_empty()).then(|| error_id.clone()),
                oninput: move |e| { address.set(e.value()); error.set(String::new()); },
            }
            label { class: "hint", r#for: "{id_prefix}-hand-port", "Port" }
            input {
                id: "{id_prefix}-hand-port",
                r#type: "text",
                inputmode: "numeric",
                value: "{port}",
                disabled,
                oninput: move |e| { port.set(e.value()); error.set(String::new()); },
            }
            if !error.read().is_empty() {
                p { id: "{error_id}", class: "notice warn", role: "alert", "{error}" }
            }
            button {
                id: "{id_prefix}-hand-next",
                r#type: "button",
                disabled,
                onclick: move |_| match hand_entry(&address.read(), &port.read()) {
                    Ok(entry) => on_add.call(entry),
                    Err(why) => error.set(why.to_string()),
                },
                "Next: choose the model"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_number_address_becomes_an_unresolved_network_row() {
        let row = hand_entry(" 192.168.1.50 ", "9100").expect("local");
        assert_eq!(row.id, "tcp:192.168.1.50:9100");
        assert_eq!(row.device.kind, TransportKind::Tcp);
        assert_eq!(row.device.address, "192.168.1.50:9100");
        assert!(row.needs_setup && row.profile_id.is_empty());
        let v6 = hand_entry("[fd00::1]", "9101").expect("unique local");
        assert_eq!(v6.device.address, "[fd00::1]:9101");
        assert!(hand_entry("127.0.0.1", "9100").is_ok(), "this computer");
    }

    #[test]
    fn places_outside_the_network_and_names_are_refused() {
        for far in [
            "8.8.8.8",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "224.0.0.1",
            "64:ff9b::a00:1",
            "2606:4700::1",
        ] {
            assert_eq!(hand_entry(far, "9100").err(), Some(NOT_LOCAL), "{far}");
        }
        // Names are never resolved, so a name that later points elsewhere cannot be used.
        for name in [
            "printer.local",
            "localhost",
            "http://192.168.1.5",
            "192.168.1.5:9100",
            "",
            "fe80::1%en0",
        ] {
            assert_eq!(hand_entry(name, "9100").err(), Some(NOT_A_NUMBER), "{name}");
        }
    }

    #[test]
    fn a_link_local_ipv6_address_is_refused_in_plain_words() {
        for ll in ["fe80::1", "[febf::1]", "[fe80::1234:5678]"] {
            assert_eq!(hand_entry(ll, "9100").err(), Some(LINK_LOCAL), "{ll}");
        }
        assert!(hand_entry("fec0::1", "9100").is_err());
    }

    #[test]
    fn this_computer_takes_printer_ports_only() {
        for port in ["9100", "9109", "515", "631"] {
            assert!(hand_entry("127.0.0.1", port).is_ok(), "{port}");
        }
        for port in ["22", "5432", "8080", "9110", "65535"] {
            assert_eq!(
                hand_entry("127.0.0.1", port).err(),
                Some(LOOPBACK_PORT),
                "{port}"
            );
        }
        assert_eq!(hand_entry("[::1]", "5432").err(), Some(LOOPBACK_PORT));
        assert!(
            hand_entry("192.168.1.5", "8080").is_ok(),
            "the network keeps any port"
        );
    }

    #[test]
    fn the_port_is_a_number_from_1_to_65535() {
        for bad in ["", "0", "65536", "-1", "91 00", "abc"] {
            assert_eq!(hand_entry("10.0.0.5", bad).err(), Some(BAD_PORT), "{bad}");
        }
        assert!(hand_entry("10.0.0.5", "65535").is_ok());
    }
}
