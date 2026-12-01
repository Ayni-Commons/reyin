//! Web print round-trip: render the label to PNG and POST it to a
//! `reyin-server --serve` endpoint (web fetch side).

use dioxus::prelude::*;
use reyin_editor_core::{DataRecord, Editor};

/// Default print server address offered in the panel.
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:8632";

/// The `/print` endpoint for a server address. Accepts `http://host:port`, a bare
/// `host:port` (taken as http), and an address with `/print` already on the end;
/// trailing slashes are ignored. `None` for anything else.
pub fn print_endpoint(base: &str) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    // Drop one pasted "/print" (but never the "//print" of a host called "print").
    let base = match base.strip_suffix("/print") {
        Some(shorter) if !shorter.ends_with(['/', ':']) && !shorter.is_empty() => shorter,
        _ => base,
    };
    let base = base.trim_end_matches('/');
    let full = if base.starts_with("http://") || base.starts_with("https://") {
        base.to_string()
    } else if is_host_port(base) {
        format!("http://{base}")
    } else {
        return None;
    };
    let rest = full.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    if authority.is_empty()
        || authority.ends_with(':')
        || rest.contains(|c: char| c.is_whitespace() || matches!(c, '?' | '#' | '@' | '\\'))
    {
        return None;
    }
    let url = url::Url::parse(&full).ok()?;
    if !url.has_host() || url.port() == Some(0) {
        return None;
    }
    Some(format!("{full}/print"))
}

/// `host:port` with a plain host name or IPv4 address and a numeric port.
fn is_host_port(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// POST the PNG bytes to the endpoint; the body of a 2xx reply is the job state.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn post_png(endpoint: &str, png: &[u8]) -> Result<String, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("no window")?;
    let body = js_sys::Uint8Array::from(png);
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_body(&body);
    let request =
        web_sys::Request::new_with_str_and_init(endpoint, &init).map_err(|e| format!("{e:?}"))?;
    request
        .headers()
        .set("content-type", "image/png")
        .map_err(|e| format!("{e:?}"))?;
    let response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| {
            "cannot reach the print server (is it running, and does it allow this origin?)"
                .to_string()
        })?
        .dyn_into::<web_sys::Response>()
        .map_err(|_| "unexpected fetch result".to_string())?;
    // A successful status is the server's acceptance of the print. An unreadable response
    // body cannot undo it, so keep it as an optional detail instead of requesting a retry.
    let text = match response.text() {
        Ok(body) => JsFuture::from(body)
            .await
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    if response.ok() {
        Ok(text)
    } else {
        Err(format!("server replied {}: {text}", response.status()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn post_png(_endpoint: &str, _png: &[u8]) -> Result<String, String> {
    Err("web printing needs the browser build".to_string())
}

/// The physical device explicitly chosen or restored before a print run starts.
#[derive(Clone)]
pub(crate) struct UsbSelection {
    pub(crate) id: u64,
    pub(crate) printer: crate::web_usb::UsbPrinter,
}

impl UsbSelection {
    pub(crate) fn new(printer: crate::web_usb::UsbPrinter) -> Self {
        if let Some(selected) = selected_usb()
            && selected.printer.same_device(&printer)
        {
            return selected;
        }
        let id = NEXT_USB_SELECTION.with(|next| {
            let id = next.get().wrapping_add(1);
            next.set(id);
            id
        });
        Self { id, printer }
    }

    pub(crate) fn profile(&self) -> Option<&'static reyin_model::device::DeviceProfile> {
        profile_of_device(&self.printer)
    }
}

pub(crate) fn profile_of_device(
    printer: &crate::web_usb::UsbPrinter,
) -> Option<&'static reyin_model::device::DeviceProfile> {
    crate::raster_job::profile_for_usb(
        printer.vid,
        printer.pid,
        printer.product.as_deref(),
        printer.manufacturer.as_deref(),
    )
}

thread_local! {
    static SELECTED: std::cell::RefCell<Option<UsbSelection>> = const { std::cell::RefCell::new(None) };
    static NEXT_USB_SELECTION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Use this USB printer for the next prints.
pub(crate) fn select_printer(selection: UsbSelection) {
    SELECTED.with(|s| *s.borrow_mut() = Some(selection));
}

pub(crate) fn selected_usb() -> Option<UsbSelection> {
    SELECTED.with(|selected| selected.borrow().clone())
}

pub(crate) fn selected_usb_for(choice: &str) -> Option<UsbSelection> {
    let profile = crate::raster_job::profile_of_choice(choice)?;
    selected_usb().filter(|s| s.profile().is_some_and(|p| p.id == profile.id))
}

/// Resolve a queued job's stored profile once when its release starts. A still
/// selected device wins; otherwise the browser must know exactly one match.
pub(crate) async fn queued_usb_for(choice: &str) -> Result<Option<UsbSelection>, String> {
    let Some(profile) = crate::raster_job::profile_of_choice(choice) else {
        return Ok(None);
    };
    if let Some(selected) = selected_usb_for(choice) {
        return Ok(Some(selected));
    }
    let remembered = crate::web_usb::remembered(&crate::raster_job::usb_filters())
        .await
        .map_err(|error| error.message())?;
    let mut matching = remembered
        .into_iter()
        .filter(|printer| profile_of_device(printer).is_some_and(|found| found.id == profile.id));
    match (matching.next(), matching.next()) {
        (Some(printer), None) => Ok(Some(UsbSelection::new(printer))),
        _ => Err("Choose this USB printer before releasing the queue.".to_string()),
    }
}

/// Print one label on the physical USB device captured before the run.
/// The printer does not report back, so success means "sent".
pub(crate) async fn print_usb(
    selection: Option<&UsbSelection>,
    profile: &'static reyin_model::device::DeviceProfile,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: crate::print_tab::Adjust,
) -> Result<String, String> {
    let printer = selection
        .filter(|s| s.profile().is_some_and(|p| p.id == profile.id))
        .ok_or("Choose this USB printer before printing.")?;
    let bytes = crate::raster_job::encode_label(profile, png, width_um, length_um, adjust)?;
    crate::web_usb::write(&printer.printer, &bytes)
        .await
        .map_err(|e| e.message())?;
    Ok(sent_message(bytes.len()))
}

fn sent_message(len: usize) -> String {
    format!(
        "Sent to the printer ({len} bytes). The browser cannot ask the printer whether the label came out: check it."
    )
}

/// Print panel for the web build: server address + Print.
#[component]
pub fn WebPrintPanel(editor: Signal<Editor>) -> Element {
    let mut server = use_signal(|| DEFAULT_SERVER.to_string());
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);

    rsx! {
        div { class: "print-panel",
            h2 { "Print" }
            input {
                value: "{server}",
                oninput: move |e| server.set(e.value()),
                placeholder: "http://127.0.0.1:8632",
            }
            button {
                disabled: busy(),
                onclick: move |_| {
                    let Some(endpoint) = print_endpoint(&server.read()) else {
                        status.set("Enter an http(s) server address".to_string());
                        return;
                    };
                    let png = {
                        let ed = editor.read();
                        ed.resolve(&DataRecord::new()).ok().and_then(|r| crate::preview_png(&r).ok())
                    };
                    let Some(png) = png else {
                        status.set("Print failed: resolve/render failed".to_string());
                        return;
                    };
                    status.set("Sending to the print server…".to_string());
                    busy.set(true);
                    spawn(async move {
                        status.set(match post_png(&endpoint, &png).await {
                            Ok(state) => format!("The print server reported: {state}."),
                            Err(e) => format!("The print did not finish: {e}"),
                        });
                        busy.set(false);
                    });
                },
                "Print"
            }
            if !status().is_empty() {
                p { "{status}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::print_endpoint;

    #[test]
    fn endpoint_is_built_from_a_base_url() {
        assert_eq!(
            print_endpoint("http://127.0.0.1:8632").as_deref(),
            Some("http://127.0.0.1:8632/print")
        );
        assert_eq!(
            print_endpoint(" https://h.example/ ").as_deref(),
            Some("https://h.example/print")
        );
    }

    #[test]
    fn a_bare_host_and_port_or_a_pasted_endpoint_is_accepted() {
        for (typed, want) in [
            ("127.0.0.1:8632", "http://127.0.0.1:8632/print"),
            ("localhost:8632/print", "http://localhost:8632/print"),
            (
                "http://localhost:8632/print/",
                "http://localhost:8632/print",
            ),
            (
                " printer-pc.local:9000 ",
                "http://printer-pc.local:9000/print",
            ),
        ] {
            assert_eq!(print_endpoint(typed).as_deref(), Some(want), "{typed}");
        }
    }

    #[test]
    fn edge_cases_stay_as_decided() {
        // A host called "print" is not mistaken for a pasted endpoint.
        assert_eq!(
            print_endpoint("http://print").as_deref(),
            Some("http://print/print")
        );
        // Only one /print is dropped.
        assert_eq!(
            print_endpoint("http://h/print/print").as_deref(),
            Some("http://h/print/print")
        );
        // Ports must be real; uppercase schemes and bare IPv6 need the full http:// form.
        for bad in ["host:99999", "host:0", "HTTP://h", "[::1]:8632"] {
            assert_eq!(print_endpoint(bad), None, "{bad}");
        }
        assert_eq!(
            print_endpoint("http://[::1]:8632").as_deref(),
            Some("http://[::1]:8632/print")
        );
    }

    #[test]
    fn endpoint_rejects_non_http_and_empty() {
        for bad in [
            "",
            "ftp://x",
            "javascript:alert(1)",
            "http://",
            "http://a b",
            "localhost",
            "javascript:alert(1)x",
            "host:port",
            "a b:80",
            ":80",
            "http://u:p@h",
            "http://h/?q",
            "http://h#f",
            "https://printer.test:no",
            "https://printer.test:70000",
            "https://printer.test:0",
            "https://printer.test:",
            "https://:8632",
            "https:///printer.test",
            "https://[:::1]:8632",
        ] {
            assert_eq!(print_endpoint(bad), None, "{bad}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn selection_keeps_one_physical_device_when_a_same_model_device_is_chosen() {
        use super::{UsbSelection, select_printer, selected_usb_for};
        use crate::raster_job::usb_choice;
        use crate::web_usb::test_printer;

        let first = UsbSelection::new(test_printer("first"));
        let profile = first.profile().expect("known test printer");
        let target = usb_choice(profile);
        select_printer(first.clone());
        assert_eq!(UsbSelection::new(test_printer("first")).id, first.id);
        let in_flight = selected_usb_for(&target).expect("first device");
        let second = UsbSelection::new(test_printer("second"));
        assert_ne!(second.id, first.id);
        select_printer(second.clone());
        assert_eq!(
            selected_usb_for(&target).expect("second device").id,
            second.id
        );
        assert_eq!(in_flight.printer.serial.as_deref(), Some("first"));
        assert_eq!(in_flight.id, first.id);
    }
}
