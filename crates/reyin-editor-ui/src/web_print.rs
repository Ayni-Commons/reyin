//! Web print round-trip: render the label to PNG and POST it to a
//! `reyin-server --serve` endpoint (web fetch side).

use dioxus::prelude::*;
use reyin_editor_core::{DataRecord, Editor};

/// Default print server address offered in the panel.
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:8632";

/// What to show in the server field on a phone, where the print server is another computer.
const MOBILE_SERVER_EXAMPLE: &str = "http://192.168.1.20:8632";

/// The server field's starting text: the local example everywhere but on a phone or tablet, where
/// the app refuses a loopback address (outside the printer ports) and the field starts empty.
fn initial_server(mobile: bool) -> String {
    if mobile {
        String::new()
    } else {
        DEFAULT_SERVER.to_string()
    }
}

/// The server field's placeholder: an example address of the same kind as the starting text.
fn server_placeholder(mobile: bool) -> &'static str {
    if mobile {
        MOBILE_SERVER_EXAMPLE
    } else {
        DEFAULT_SERVER
    }
}

/// The example address of this build, for placeholders and messages.
pub(crate) fn server_example() -> &'static str {
    server_placeholder(cfg!(kind_mobile))
}

/// The address with its scheme and host (with port) in lower case, the rest as typed. A phone
/// keyboard may start the address with a capital ("Http://127.0.0.1:8632"); the scheme and the
/// host are not case sensitive, so they are written the one way every check compares.
fn lower_scheme_and_host(text: &str) -> String {
    let scheme = ["http://", "https://"]
        .into_iter()
        .find(|scheme| {
            text.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        })
        .unwrap_or("");
    let rest = &text[scheme.len()..];
    let end = rest.find('/').unwrap_or(rest.len());
    format!(
        "{scheme}{}{}",
        rest[..end].to_ascii_lowercase(),
        &rest[end..]
    )
}

/// An address as it is kept: with the scheme and host in lower case when it is a valid print
/// server address, otherwise exactly as typed (so half-typed text is not changed).
#[must_use]
pub(crate) fn normalized_address(typed: &str) -> String {
    if print_endpoint(typed).is_some() {
        lower_scheme_and_host(typed.trim())
    } else {
        typed.to_string()
    }
}

/// The `/print` endpoint for a server address. Accepts `http://host:port` (the scheme and host
/// in any letter case; the endpoint has them in lower case), a bare `host:port` (taken as
/// http), and an address with `/print` already on the end; trailing slashes are ignored.
/// `None` for anything else.
pub fn print_endpoint(base: &str) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    // Drop one pasted "/print" (but never the "//print" of a host called "print").
    let base = match base.strip_suffix("/print") {
        Some(shorter) if !shorter.ends_with(['/', ':']) && !shorter.is_empty() => shorter,
        _ => base,
    };
    let base = base.trim_end_matches('/');
    let lowered = lower_scheme_and_host(base);
    let base = lowered.as_str();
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

/// How long a print may take, end to end. The browser and the phone app share it, and the one
/// reply cap, `server_printer::MAX_REPLY_BYTES`.
#[cfg(any(target_arch = "wasm32", kind_mobile))]
const PRINT_TIMEOUT_SECS: u64 = 30;

/// A request to a print server, built one way for every call: no cookies, no referrer, no cache,
/// no redirect (a redirect, from a server on this computer say, would send the label somewhere
/// that was not typed), and ended when `cancel` is used.
#[cfg(target_arch = "wasm32")]
fn request_init(method: &str, cancel: &Cancel) -> web_sys::RequestInit {
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    init.set_mode(web_sys::RequestMode::Cors);
    init.set_credentials(web_sys::RequestCredentials::Omit);
    init.set_cache(web_sys::RequestCache::NoStore);
    init.set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer);
    init.set_redirect(web_sys::RequestRedirect::Error);
    if let Some(controller) = &cancel.0 {
        init.set_signal(Some(&controller.signal()));
    }
    init
}

/// Runs `work`, ending the request with `cancel` after `ms` milliseconds if it is not done. A
/// failure after our own abort says the server did not answer in time, not that it is unreachable.
#[cfg(target_arch = "wasm32")]
async fn within<T>(
    cancel: &Cancel,
    ms: i32,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let window = web_sys::window().ok_or("no window")?;
    let abort = cancel.clone();
    let timed_out = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = timed_out.clone();
    let on_timeout = wasm_bindgen::closure::Closure::once(move || {
        flag.set(true);
        abort.abort();
    });
    let timer = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            wasm_bindgen::JsCast::unchecked_ref(on_timeout.as_ref()),
            ms,
        )
        .map_err(|_| "no timer")?;
    let result = work.await;
    window.clear_timeout_with_handle(timer);
    drop(on_timeout);
    match result {
        Err(_) if timed_out.get() => Err(format!(
            "the print server did not answer in {} s",
            ms / 1000
        )),
        other => other,
    }
}

/// Adds `chunk` to `buf` unless that would pass `max` bytes; the check comes first, so a long
/// reply is never held.
#[cfg(any(target_arch = "wasm32", test))]
fn push_capped(buf: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<(), String> {
    if buf.len() + chunk.len() > max {
        return Err("reply too long".to_string());
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

/// The text of a reply, read up to `max` bytes; a longer reply is an error and is not kept.
#[cfg(target_arch = "wasm32")]
async fn read_capped(response: &web_sys::Response, max: usize) -> Result<String, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let body = response.body().ok_or("no reply body")?;
    let reader: web_sys::ReadableStreamDefaultReader = body.get_reader().unchecked_into();
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let chunk = JsFuture::from(reader.read())
            .await
            .map_err(|_| "reply interrupted".to_string())?;
        let done = js_sys::Reflect::get(&chunk, &"done".into())
            .ok()
            .and_then(|done| done.as_bool())
            .unwrap_or(true);
        if done {
            break;
        }
        let value = js_sys::Reflect::get(&chunk, &"value".into())
            .map_err(|_| "reply interrupted".to_string())?;
        let part = value
            .dyn_into::<js_sys::Uint8Array>()
            .map_err(|_| "unexpected reply".to_string())?;
        if let Err(why) = push_capped(&mut bytes, &part.to_vec(), max) {
            let _ = reader.cancel();
            return Err(why);
        }
    }
    String::from_utf8(bytes).map_err(|_| "reply is not text".to_string())
}

/// POST the PNG bytes to the endpoint; the body of a 2xx reply is the job state. The request is
/// one plain request (`request_init`), ended after `PRINT_TIMEOUT_SECS`, and a reply over
/// `MAX_REPLY_BYTES` is dropped, not shown.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn post_png(endpoint: &str, png: &[u8]) -> Result<String, String> {
    // A capture page sends only to a print server on this computer.
    crate::capture::check_server(endpoint)?;
    use crate::print::server_printer::MAX_REPLY_BYTES;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("no window")?;
    let cancel = Cancel::new();
    let init = request_init("POST", &cancel);
    init.set_body(&js_sys::Uint8Array::from(png));
    let request =
        web_sys::Request::new_with_str_and_init(endpoint, &init).map_err(|e| format!("{e:?}"))?;
    request
        .headers()
        .set("content-type", "image/png")
        .map_err(|e| format!("{e:?}"))?;
    let ms = i32::try_from(PRINT_TIMEOUT_SECS * 1000).unwrap_or(i32::MAX);
    within(&cancel, ms, async {
        let response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(|_| {
                "cannot reach the print server (is it running, and does it allow this origin?)"
                    .to_string()
            })?
            .dyn_into::<web_sys::Response>()
            .map_err(|_| "unexpected fetch result".to_string())?;
        // A successful status is the server's acceptance of the print. An unreadable or
        // over-long response body cannot undo it, so it is only an optional detail.
        let text = read_capped(&response, MAX_REPLY_BYTES)
            .await
            .unwrap_or_default();
        if response.ok() {
            Ok(text)
        } else {
            Err(format!("server replied {}: {text}", response.status()))
        }
    })
    .await
}

/// A way to end one request that is in flight (the browser's abort controller). Cloning gives
/// another handle to the same request.
#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub(crate) struct Cancel(Option<web_sys::AbortController>);

#[cfg(target_arch = "wasm32")]
impl Cancel {
    pub(crate) fn new() -> Self {
        Self(web_sys::AbortController::new().ok())
    }

    /// End the request. Its answer is an error.
    pub(crate) fn abort(&self) {
        if let Some(controller) = &self.0 {
            controller.abort();
        }
    }
}

/// The host build's handle on a request: it records that `abort` was called (for tests) and, in
/// the phone app, ends the request in flight.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
pub(crate) struct Cancel(std::rc::Rc<CancelState>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct CancelState {
    aborted: std::cell::Cell<bool>,
    waker: std::cell::RefCell<Option<std::task::Waker>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Cancel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn abort(&self) {
        self.0.aborted.set(true);
        if let Some(waker) = self.0.waker.borrow_mut().take() {
            waker.wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn aborted(&self) -> bool {
        self.0.aborted.get()
    }

    /// Ready once `abort` was called.
    #[cfg(kind_mobile)]
    async fn aborted_signal(&self) {
        std::future::poll_fn(|cx| {
            if self.0.aborted.get() {
                std::task::Poll::Ready(())
            } else {
                *self.0.waker.borrow_mut() = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await;
    }
}

/// Wait this many milliseconds (browser timer).
#[cfg(target_arch = "wasm32")]
pub(crate) async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

#[cfg(all(not(target_arch = "wasm32"), not(kind_mobile)))]
pub(crate) async fn sleep_ms(_ms: i32) {}

#[cfg(kind_mobile)]
pub(crate) async fn sleep_ms(ms: i32) {
    tokio::time::sleep(std::time::Duration::from_millis(
        u64::try_from(ms).unwrap_or(0),
    ))
    .await;
}

/// GET the print server's printer list (`print::server_printer::printers_endpoint`): one plain
/// request with no cookies, no referrer and no cache, answered within
/// `server_printer::TIMEOUT_MS` and read up to `server_printer::MAX_REPLY_BYTES`. A capture page
/// asks only a print server on this computer. The request ends when `cancel` is used, and a
/// redirect is an error. The reply is untrusted text for `server_printer::parse_printers`.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn get_printers(endpoint: &str, cancel: &Cancel) -> Result<String, String> {
    use crate::print::server_printer::{MAX_REPLY_BYTES, TIMEOUT_MS};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    crate::capture::check_server(endpoint)?;
    let window = web_sys::window().ok_or("no window")?;
    let request = web_sys::Request::new_with_str_and_init(endpoint, &request_init("GET", cancel))
        .map_err(|e| format!("{e:?}"))?;
    // The abort ends the request and the reading of its body alike.
    within(cancel, TIMEOUT_MS, async {
        let response = JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(|_| "cannot reach the print server".to_string())?
            .dyn_into::<web_sys::Response>()
            .map_err(|_| "unexpected fetch result".to_string())?;
        if !response.ok() {
            return Err(format!("server replied {}", response.status()));
        }
        read_capped(&response, MAX_REPLY_BYTES).await
    })
    .await
}

/// The phone app's request to a print server: plain http to a local address, no redirect, cookie
/// or credential, the browser build's time and size limits (`mobile_net`).
#[cfg(kind_mobile)]
pub(crate) async fn get_printers(endpoint: &str, cancel: &Cancel) -> Result<String, String> {
    use crate::print::server_printer::{MAX_REPLY_BYTES, TIMEOUT_MS};
    crate::capture::check_server(endpoint)?;
    let request = crate::mobile_net::http(
        hyper::Method::GET,
        endpoint,
        None,
        bytes::Bytes::new(),
        MAX_REPLY_BYTES,
        std::time::Duration::from_millis(u64::try_from(TIMEOUT_MS).unwrap_or(3_000)),
    );
    let reply = until_cancelled(request, cancel)
        .await
        .ok_or_else(|| "cancelled".to_string())??;
    if !(200..300).contains(&reply.status) {
        return Err(format!("server replied {}", reply.status));
    }
    String::from_utf8(reply.body).map_err(|_| "reply is not text".to_string())
}

/// Runs `work` until it finishes or `cancel` is used; `None` when it was cancelled.
#[cfg(kind_mobile)]
async fn until_cancelled<T>(
    work: impl std::future::Future<Output = T>,
    cancel: &Cancel,
) -> Option<T> {
    let mut work = std::pin::pin!(work);
    let mut stop = std::pin::pin!(cancel.aborted_signal());
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(value));
        }
        if stop.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await
}

#[cfg(kind_mobile)]
pub(crate) async fn post_png(endpoint: &str, png: &[u8]) -> Result<String, String> {
    crate::capture::check_server(endpoint)?;
    let reply = crate::mobile_net::http(
        hyper::Method::POST,
        endpoint,
        Some("image/png"),
        bytes::Bytes::copy_from_slice(png),
        crate::print::server_printer::MAX_REPLY_BYTES,
        std::time::Duration::from_secs(PRINT_TIMEOUT_SECS),
    )
    .await?;
    let text = String::from_utf8_lossy(&reply.body).into_owned();
    if (200..300).contains(&reply.status) {
        Ok(text)
    } else {
        Err(crate::mobile_net::failed_reply(reply.status, &text))
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(kind_mobile)))]
pub(crate) async fn get_printers(endpoint: &str, _cancel: &Cancel) -> Result<String, String> {
    crate::capture::check_server(endpoint)?;
    Err("web printing needs the browser build".to_string())
}

#[cfg(all(not(target_arch = "wasm32"), not(kind_mobile)))]
pub(crate) async fn post_png(endpoint: &str, _png: &[u8]) -> Result<String, String> {
    crate::capture::check_server(endpoint)?;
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
    // A Bluetooth printer is found again by its id, and a network printer is dialled at its
    // address, when the job is sent.
    if crate::raster_job::ble_id_of_choice(choice).is_some()
        || crate::raster_job::tcp_address_of_choice(choice).is_some()
    {
        return Ok(None);
    }
    crate::capture::check_usb()?;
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
    crate::capture::check_usb()?;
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
    let mut server = use_signal(|| initial_server(cfg!(kind_mobile)));
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);

    rsx! {
        div { class: "print-panel",
            h2 { "Print" }
            input {
                value: "{server}",
                oninput: move |e| server.set(e.value()),
                placeholder: server_example(),
                autocapitalize: "none",
                autocorrect: "off",
                spellcheck: "false",
                inputmode: "url",
            }
            if cfg!(kind_mobile) {
                p { class: "field-hint", "The address of the computer running the print server." }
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
    use super::{DEFAULT_SERVER, initial_server, print_endpoint, push_capped, server_placeholder};

    /// A phone starts with an empty field and a network example; the web and desktop keep the
    /// local default. The starting text is never a loopback address on a phone.
    #[test]
    fn the_server_field_starts_empty_on_a_phone() {
        assert_eq!(initial_server(true), "");
        assert_eq!(server_placeholder(true), "http://192.168.1.20:8632");
        assert_eq!(initial_server(false), DEFAULT_SERVER);
        assert_eq!(server_placeholder(false), DEFAULT_SERVER);
        assert!(print_endpoint(server_placeholder(true)).is_some());
    }

    /// The text of one function of this file, from its first signature to the closing brace.
    fn function(signature: &str) -> &'static str {
        let source = include_str!("web_print.rs");
        let from = source.find(signature).expect(signature);
        &source[from..from + source[from..].find("\n}\n").expect("end") + 3]
    }

    /// The browser's two requests to a print server are built one way and bounded the same
    /// way; the browser form cannot run on the host, so the source is what is pinned.
    #[test]
    fn the_browser_requests_have_one_set_of_limits() {
        let init = function("fn request_init(");
        for setting in [
            "set_credentials(web_sys::RequestCredentials::Omit)",
            "set_cache(web_sys::RequestCache::NoStore)",
            "set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer)",
            "RequestRedirect::Error",
            "set_signal(",
        ] {
            assert!(init.contains(setting), "{setting}");
        }
        let post = function("pub(crate) async fn post_png(endpoint: &str, png: &[u8])");
        assert!(post.contains("request_init(\"POST\", &cancel)"));
        assert!(post.contains("within(&cancel, ms,"), "a time limit");
        assert!(post.contains("read_capped(&response, MAX_REPLY_BYTES)"));
        let get = function("pub(crate) async fn get_printers(endpoint: &str, cancel: &Cancel)");
        assert!(get.contains("request_init(\"GET\", cancel)"));
        // The print's time limit is 30 s, and the reader is the one place a reply is kept.
        assert!(include_str!("web_print.rs").contains("const PRINT_TIMEOUT_SECS: u64 = 30;"));
        assert!(get.contains("read_capped(&response, MAX_REPLY_BYTES)"));
    }

    /// A reply is kept up to the cap exactly; the chunk that would pass it is refused before it
    /// is added.
    #[test]
    fn a_reply_over_the_cap_is_refused_before_it_is_kept() {
        let mut buf = Vec::new();
        assert!(push_capped(&mut buf, b"abc", 8).is_ok(), "under the cap");
        assert!(
            push_capped(&mut buf, b"defgh", 8).is_ok(),
            "exactly at the cap"
        );
        assert_eq!(buf, b"abcdefgh");
        assert!(push_capped(&mut buf, b"i", 8).is_err(), "one over");
        assert_eq!(buf, b"abcdefgh", "nothing of the refused chunk is kept");
        let mut big = vec![0u8; 5];
        assert!(
            push_capped(&mut big, &[1; 4], 8).is_err(),
            "a chunk crossing the cap"
        );
        assert_eq!(big.len(), 5);
    }

    /// A queued copy for a network printer is dialled at its saved address when the queue is
    /// released: there is no browser device to look up, so none is asked for (off the phone the
    /// lookup of remembered devices is unsupported and every queued copy would fail).
    #[tokio::test]
    async fn a_queued_copy_for_a_network_printer_needs_no_browser_device() {
        let profile = "generic-tspl-203-usb-0416-5011";
        for choice in [
            format!("tcp|{profile}|192.168.1.50:9100"),
            format!("ble|{profile}|AA:BB:CC:DD:EE:FF"),
        ] {
            assert!(
                matches!(super::queued_usb_for(&choice).await, Ok(None)),
                "{choice}"
            );
        }
    }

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
        // Ports must be real; a bare IPv6 address needs the full http:// form.
        for bad in ["host:99999", "host:0", "[::1]:8632"] {
            assert_eq!(print_endpoint(bad), None, "{bad}");
        }
        assert_eq!(
            print_endpoint("http://[::1]:8632").as_deref(),
            Some("http://[::1]:8632/print")
        );
    }

    #[test]
    fn the_scheme_and_host_may_be_typed_in_any_letter_case() {
        // Mobile Safari starts the field with a capital letter.
        for (typed, want) in [
            ("Http://127.0.0.1:8632", "http://127.0.0.1:8632/print"),
            ("HTTP://LOCALHOST:8632", "http://localhost:8632/print"),
            ("HTTPS://Printer.Test/", "https://printer.test/print"),
            ("LocalHost:8632", "http://localhost:8632/print"),
            (" Http://[::1]:8632 ", "http://[::1]:8632/print"),
            // Only the scheme and host change: the path keeps its letters.
            ("HTTP://H/Queue/print", "http://h/Queue/print"),
        ] {
            assert_eq!(print_endpoint(typed).as_deref(), Some(want), "{typed}");
        }
        assert_eq!(print_endpoint("HTTP://"), None);
        assert_eq!(print_endpoint("Ftp://x"), None);
    }

    #[test]
    fn a_valid_address_is_kept_with_a_lower_case_scheme_and_host() {
        for (typed, want) in [
            ("Http://127.0.0.1:8632", "http://127.0.0.1:8632"),
            ("HTTP://LOCALHOST:8632", "http://localhost:8632"),
            (" LocalHost:8632 ", "localhost:8632"),
            ("HTTP://H/Queue", "http://h/Queue"),
            // Not a valid address yet: left exactly as typed.
            ("Http://", "Http://"),
            ("Http://LOCALHOST:", "Http://LOCALHOST:"),
            ("", ""),
        ] {
            assert_eq!(super::normalized_address(typed), want, "{typed}");
        }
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
