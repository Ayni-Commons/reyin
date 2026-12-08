//! The name of the printer a print server lists (`GET /printers`).
//!
//! The browser Print screen shows the first printer a print server lists instead of its bare
//! address. The names are untrusted text from whatever the address points at: they are cut down
//! here (count, length, characters) and shown as text only. This module owns the one fact "this
//! print server's first printer is called X" and the pure rules around it; the browser fetch is
//! `web_print::get_printers` and the trigger is the browser printer picker.
//!
//! Nothing here is saved. A failed or slow fetch leaves the address as the printer's name, and
//! printing never waits for it.

use std::cell::RefCell;

use dioxus::prelude::*;

/// The most printers read from a reply; the rest are ignored.
pub(crate) const MAX_PRINTERS: usize = 16;
/// The most characters kept of a printer name.
pub(crate) const MAX_NAME_CHARS: usize = 40;
/// The largest reply read, in bytes. A longer reply is treated as a failure.
pub(crate) const MAX_REPLY_BYTES: usize = 8 * 1024;
/// How long the server gets to answer, in milliseconds.
#[cfg_attr(not(any(target_arch = "wasm32", kind_mobile)), allow(dead_code))]
pub(crate) const TIMEOUT_MS: i32 = 3_000;
/// How long the address must stay unchanged before it is asked, in milliseconds, so typing an
/// address does not send a request for every half-typed port.
pub(crate) const SETTLE_MS: i32 = 600;

/// The `/printers` URL of a print server address, built from the same validated base as the
/// `/print` endpoint. `None` for an address that is not a valid print server address.
pub(crate) fn printers_endpoint(address: &str) -> Option<String> {
    let print = crate::web_print::print_endpoint(address)?;
    let base = print.strip_suffix("/print")?;
    Some(format!("{base}/printers"))
}

/// The printer names a reply lists, in order, cleaned and capped. A reply that is too long, not
/// JSON, not the expected shape or has no usable name gives an empty list: the caller falls
/// back to the address. Anything but the `name` of each entry is ignored.
pub(crate) fn parse_printers(reply: &str) -> Vec<String> {
    if reply.len() > MAX_REPLY_BYTES {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(reply) else {
        return Vec::new();
    };
    let Some(list) = value.get("printers").and_then(|list| list.as_array()) else {
        return Vec::new();
    };
    list.iter()
        .take(MAX_PRINTERS)
        .filter_map(|entry| entry.get("name")?.as_str())
        .map(|name| crate::print::prefs::clean_name(name, MAX_NAME_CHARS))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The name of the first printer a reply lists, when it lists one.
pub(crate) fn first_name(reply: &str) -> Option<String> {
    parse_printers(reply).into_iter().next()
}

/// What a print server's address was last found to list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    /// The `/print` endpoint of the address that was asked.
    endpoint: String,
    /// Its first printer's name, already cleaned.
    name: String,
}

thread_local! {
    static LISTED: RefCell<Option<Listed>> = const { RefCell::new(None) };
}

/// Remember the first printer of the server at `endpoint` (its `/print` URL).
pub(crate) fn publish(endpoint: &str, name: &str) {
    LISTED.with(|listed| {
        *listed.borrow_mut() = Some(Listed {
            endpoint: endpoint.to_string(),
            name: name.to_string(),
        });
    });
}

/// Forget what was found, so the address names the printer again.
pub(crate) fn clear() {
    LISTED.with(|listed| *listed.borrow_mut() = None);
}

/// The first printer's name for the print server a printer choice names, when the server at that
/// very address was found to list one.
pub(crate) fn name_for(choice: &str) -> Option<String> {
    let endpoint = crate::web_print::print_endpoint(choice)?;
    LISTED.with(|listed| {
        listed
            .borrow()
            .as_ref()
            .filter(|found| found.endpoint == endpoint)
            .map(|found| found.name.clone())
    })
}

/// Whether the server at `endpoint` (its `/print` URL) should be asked for its printer list now:
/// not when its printer is already known, and not when a request to it is already in flight (the
/// Print screen and the setup screen can both be mounted and both watch the address).
pub(crate) fn should_ask(endpoint: &str, known: bool, asking: Option<&str>) -> bool {
    !known && asking != Some(endpoint)
}

/// The one request for a printer list that is in flight, if any.
struct Asking {
    endpoint: String,
    token: u64,
    cancel: crate::web_print::Cancel,
}

thread_local! {
    static ASKING: RefCell<Option<Asking>> = const { RefCell::new(None) };
    static NEXT_TOKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The right to ask one server for its printer list. Dropping it (the answer arrived, or the
/// screen that was waiting went away) frees the slot for the next request.
pub(crate) struct Ticket {
    token: u64,
    /// The server's `/print` endpoint, which a found name is filed under.
    pub(crate) endpoint: String,
    /// The `/printers` URL to ask.
    pub(crate) list: String,
    /// Ends the request when the address changes.
    pub(crate) cancel: crate::web_print::Cancel,
}

impl Ticket {
    /// Whether this is still the request that was last started: another address was not typed
    /// since.
    pub(crate) fn is_current(&self) -> bool {
        ASKING.with(|asking| {
            asking
                .borrow()
                .as_ref()
                .is_some_and(|current| current.token == self.token)
        })
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.is_current() {
            ASKING.with(|asking| *asking.borrow_mut() = None);
        }
    }
}

/// The address typed in the server field changed (or a screen that shows it opened): end a request
/// that was for another address, and say whether this address should be asked now. Returns the
/// ticket to ask with, or `None` when the address is not valid, its printer is known, or it is
/// already being asked.
pub(crate) fn begin(typed: &str) -> Option<Ticket> {
    let endpoint = crate::web_print::print_endpoint(typed);
    ASKING.with(|asking| {
        let mut asking = asking.borrow_mut();
        // A request for any other address is ended at once, so a late answer cannot be filed.
        if asking
            .as_ref()
            .is_some_and(|current| endpoint.as_deref() != Some(current.endpoint.as_str()))
            && let Some(old) = asking.take()
        {
            old.cancel.abort();
        }
        let endpoint = endpoint?;
        let list = printers_endpoint(typed)?;
        if !should_ask(
            &endpoint,
            is_known(&endpoint),
            asking.as_ref().map(|current| current.endpoint.as_str()),
        ) {
            return None;
        }
        let token = NEXT_TOKEN.with(|next| {
            let token = next.get().wrapping_add(1);
            next.set(token);
            token
        });
        let cancel = crate::web_print::Cancel::new();
        *asking = Some(Asking {
            endpoint: endpoint.clone(),
            token,
            cancel: cancel.clone(),
        });
        Some(Ticket {
            token,
            endpoint,
            list,
            cancel,
        })
    })
}

/// File what the request found, when it is still the current one: the first printer's name, or
/// nothing (the address names the printer again). Returns whether anything was filed, so the
/// screens that show the name know to draw again.
pub(crate) fn finish(ticket: &Ticket, found: Option<&str>) -> bool {
    if !ticket.is_current() {
        return false;
    }
    match found {
        Some(name) => publish(&ticket.endpoint, name),
        None => clear(),
    }
    true
}

/// Counts the changes of what was found, so a screen that shows a printer name draws it again.
/// It holds no fact of its own; the found name is the one in [`publish`].
static REVISION: GlobalSignal<u32> = Signal::global(|| 0);

/// Tell the screens that show a printer name that what was found has changed.
pub(crate) fn changed() {
    *REVISION.write() += 1;
}

/// Read in a screen that shows a printer name, so it is drawn again when [`changed`] is called.
pub(crate) fn revision() -> u32 {
    REVISION()
}

/// Whether the server at this `/print` endpoint is the one already found.
pub(crate) fn is_known(endpoint: &str) -> bool {
    LISTED.with(|listed| {
        listed
            .borrow()
            .as_ref()
            .is_some_and(|found| found.endpoint == endpoint)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"{"printers":[{"name":"Zebra ZD421"},{"name":"Zebra GK420d"}]}"#;

    #[test]
    fn the_printers_endpoint_comes_from_the_validated_address() {
        for (typed, want) in [
            ("http://127.0.0.1:8632", "http://127.0.0.1:8632/printers"),
            ("127.0.0.1:8632", "http://127.0.0.1:8632/printers"),
            ("localhost:8632/print", "http://localhost:8632/printers"),
            (" https://h.example/ ", "https://h.example/printers"),
        ] {
            assert_eq!(printers_endpoint(typed).as_deref(), Some(want), "{typed}");
        }
        for bad in ["", "localhost", "http://u:p@h", "http://h/?q", "ftp://x"] {
            assert_eq!(printers_endpoint(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_first_name_is_the_first_printer_listed() {
        assert_eq!(first_name(ONE).as_deref(), Some("Zebra ZD421"));
        assert_eq!(parse_printers(ONE), ["Zebra ZD421", "Zebra GK420d"]);
    }

    #[test]
    fn a_reply_of_the_wrong_shape_lists_nothing() {
        for reply in [
            "",
            "not json",
            "null",
            "[]",
            r#"["Zebra ZD421"]"#,
            r#"{"printers":"Zebra"}"#,
            r#"{"printers":[]}"#,
            r#"{"printers":[{"label":"Zebra"}]}"#,
            r#"{"printers":[{"name":7},{"name":null},{"name":["a"]}]}"#,
            r#"{"printers":[{"name":""},{"name":"   "},{"name":"\u0000\u202e"}]}"#,
            r#"{"printers":[{"name":"x"}"#,
        ] {
            assert_eq!(first_name(reply), None, "{reply}");
        }
    }

    #[test]
    fn unusable_entries_are_skipped_not_fatal() {
        let reply = r#"{"printers":[{"name":7},{"name":"  "},{"name":"Zebra ZT411"}]}"#;
        assert_eq!(first_name(reply).as_deref(), Some("Zebra ZT411"));
    }

    #[test]
    fn a_name_is_cut_to_plain_text_of_bounded_length() {
        let long = "A".repeat(500);
        let reply = format!(r#"{{"printers":[{{"name":"{long}"}}]}}"#);
        let name = first_name(&reply).expect("a name");
        assert_eq!(name.chars().count(), MAX_NAME_CHARS);

        // Control characters become spaces, direction marks vanish, spaces collapse.
        let reply = r#"{"printers":[{"name":"  Zebra\n\t\u0007ZD\u202e421  "}]}"#;
        assert_eq!(first_name(reply).as_deref(), Some("Zebra ZD421"));

        // Markup stays text: the picture of the name is the caller's escaped text node.
        let reply = r#"{"printers":[{"name":"<img src=x onerror=alert(1)>"}]}"#;
        assert_eq!(
            first_name(reply).as_deref(),
            Some("<img src=x onerror=alert(1)>")
        );
    }

    #[test]
    fn at_most_a_fixed_number_of_printers_are_read() {
        let entries: Vec<String> = (0..MAX_PRINTERS + 40)
            .map(|n| format!(r#"{{"name":"P{n}"}}"#))
            .collect();
        let reply = format!(r#"{{"printers":[{}]}}"#, entries.join(","));
        assert!(
            reply.len() < MAX_REPLY_BYTES,
            "the count cap is the one tested"
        );
        let names = parse_printers(&reply);
        assert_eq!(names.len(), MAX_PRINTERS);
        assert_eq!(names[0], "P0");
        assert_eq!(names[MAX_PRINTERS - 1], format!("P{}", MAX_PRINTERS - 1));
    }

    #[test]
    fn an_oversized_reply_is_a_failure() {
        let padding = " ".repeat(MAX_REPLY_BYTES);
        let reply = format!(r#"{{"printers":[{{"name":"Zebra"}}]{padding}}}"#);
        assert!(reply.len() > MAX_REPLY_BYTES);
        assert_eq!(first_name(&reply), None);
    }

    #[test]
    fn a_found_name_belongs_to_its_address_only() {
        clear();
        assert_eq!(name_for("127.0.0.1:8632"), None);
        publish("http://127.0.0.1:8632/print", "Zebra ZD421");
        // Any spelling of the same address finds it.
        for same in [
            "127.0.0.1:8632",
            "http://127.0.0.1:8632",
            " http://127.0.0.1:8632/print/ ",
        ] {
            assert_eq!(name_for(same).as_deref(), Some("Zebra ZD421"), "{same}");
        }
        // Another address, a USB choice, a simulator choice and nothing never take it.
        for other in ["127.0.0.1:8633", "localhost:8632", "usb|x", "sim", ""] {
            assert_eq!(name_for(other), None, "{other}");
        }
        assert!(is_known("http://127.0.0.1:8632/print"));
        assert!(!is_known("http://127.0.0.1:8633/print"));
        clear();
        assert_eq!(name_for("127.0.0.1:8632"), None);
        assert!(!is_known("http://127.0.0.1:8632/print"));
    }

    #[test]
    fn a_server_is_asked_only_when_nothing_is_known_or_in_flight() {
        let e = "http://127.0.0.1:8632/print";
        assert!(should_ask(e, false, None));
        assert!(!should_ask(e, true, None), "already known");
        assert!(!should_ask(e, false, Some(e)), "already being asked");
        assert!(
            should_ask(e, false, Some("http://127.0.0.1:9/print")),
            "another address was being asked"
        );
    }

    #[test]
    fn one_request_at_a_time_and_a_changed_address_ends_the_old_one() {
        clear();
        // Not an address: nothing to ask.
        assert!(begin("").is_none());
        assert!(begin("localhost").is_none());

        let first = begin("127.0.0.1:8632").expect("asks");
        assert_eq!(first.endpoint, "http://127.0.0.1:8632/print");
        assert_eq!(first.list, "http://127.0.0.1:8632/printers");
        assert!(first.is_current());
        // The same address typed another way, from a second mounted screen: no second request.
        assert!(begin("http://127.0.0.1:8632").is_none());
        assert!(begin(" 127.0.0.1:8632/print ").is_none());
        assert!(!first.cancel.aborted());

        // Another address ends the first request and starts its own.
        let second = begin("127.0.0.1:9000").expect("asks");
        assert!(first.cancel.aborted(), "the old request is aborted");
        assert!(!first.is_current());
        assert!(second.is_current());
        // A late answer for the old address is not filed.
        assert!(!finish(&first, Some("Late printer")));
        assert_eq!(name_for("127.0.0.1:8632"), None);
        drop(first);
        assert!(
            second.is_current(),
            "dropping an old ticket frees nothing of the new one"
        );

        // An address that is not valid ends the request too, and asks nothing.
        assert!(begin("not an address").is_none());
        assert!(second.cancel.aborted());
        assert!(!second.is_current());
        drop(second);
        clear();
    }

    #[test]
    fn the_answer_is_filed_once_and_the_slot_is_freed_when_the_ticket_goes() {
        clear();
        let ticket = begin("127.0.0.1:8632").expect("asks");
        assert!(finish(&ticket, Some("Zebra ZD421")));
        assert_eq!(name_for("127.0.0.1:8632").as_deref(), Some("Zebra ZD421"));
        drop(ticket);
        // Known now: not asked again.
        assert!(begin("127.0.0.1:8632").is_none());

        // A failed answer clears the name, and the address can be asked again afterwards.
        clear();
        let ticket = begin("127.0.0.1:8632").expect("asks");
        assert!(finish(&ticket, None));
        assert_eq!(name_for("127.0.0.1:8632"), None);
        drop(ticket);
        let again = begin("127.0.0.1:8632").expect("asks again after a failure");
        // A screen that went away while waiting drops its ticket: the slot is free again.
        drop(again);
        let once_more = begin("127.0.0.1:8632").expect("asks after an abandoned request");
        drop(once_more);
        clear();
    }

    #[test]
    fn the_print_screen_names_the_printer_and_falls_back_to_the_address() {
        use crate::print::discovery::printer_display;
        clear();
        assert_eq!(
            printer_display("127.0.0.1:8632"),
            "Print server (127.0.0.1:8632)"
        );
        publish("http://127.0.0.1:8632/print", "Zebra ZD421");
        assert_eq!(
            printer_display("127.0.0.1:8632"),
            "Zebra ZD421 (print server)"
        );
        // Another address still shows its own address.
        assert_eq!(printer_display("127.0.0.1:9"), "Print server (127.0.0.1:9)");
        clear();
        assert_eq!(
            printer_display("127.0.0.1:8632"),
            "Print server (127.0.0.1:8632)"
        );
    }
}
