//! Capture mode of the web editor: the same picture on every run, for screenshots and visual
//! tests.
//!
//! The page address is untrusted input. [`parse_capture`] turns the query string into a small
//! typed value and nothing else leaves it: no part of the address reaches the page as text, a
//! storage key or value, a request, a path, a script or a log line. The result is read once, in
//! `launch_web`, before any storage-backed global is first read, and kept in memory only.
//!
//! This module is compiled for the web build only (the desktop build has no page address).

// The page entry (`launch_web`) exists only for the browser target, so on the host the parser,
// the stores and the signals are reached by the tests alone.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use crate::ui::tokens::ThemeChoice;

/// The longest query string read, in bytes, measured before decoding.
pub(crate) const MAX_QUERY_BYTES: usize = 256;
/// The longest name or raw value read, in bytes, measured before decoding.
pub(crate) const MAX_FIELD_BYTES: usize = 32;

/// A bundled demo document. Parsed and validated here; [`demo::editor`] opens it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DemoId {
    Shipping,
    Price,
    Qr,
}

impl DemoId {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "shipping" => Some(Self::Shipping),
            "price" => Some(Self::Price),
            "qr" => Some(Self::Qr),
            _ => None,
        }
    }

    /// The key of this demo in the fixed table of `reyin_templates::demo`.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Shipping => "shipping",
            Self::Price => "price",
            Self::Qr => "qr",
        }
    }
}

/// What a valid capture address asks for. Only enum values: never text from the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capture {
    /// The demo document to open.
    pub(crate) demo: Option<DemoId>,
    /// `Light` or `Dark`, never `System`; `None` leaves the theme to the browser.
    pub(crate) theme: Option<ThemeChoice>,
}

/// One value as the parser saw it.
enum Value {
    Text(String),
    /// Longer than [`MAX_FIELD_BYTES`] before decoding: counts as a value no name accepts.
    TooLong,
}

/// Decode `%XX` escapes; `+` stays a literal `+`. `None` for a bad escape or non-UTF-8 bytes.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex(*bytes.get(i + 1)?)?;
            let lo = hex(*bytes.get(i + 2)?)?;
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Read the capture parameters from a query string (without the leading `?`).
///
/// `None` unless `capture=1` is in force; then `demo` and `theme` are read, each from its first
/// occurrence only. Rules, in order: an empty query or one over 256 bytes is `None`; parts are
/// split at `&` and at their first `=` (a part without `=` is skipped); a name or raw value over
/// 32 bytes is checked before decoding (a long name is skipped, a long value is an unaccepted
/// occurrence); a pair whose decoding fails or is not UTF-8 is skipped and does not count as an
/// occurrence; names and values are compared byte for byte, case-sensitively; an unaccepted first
/// occurrence leaves the name unset even if a later repeat is valid; a repeated `capture` that
/// differs from the first turns capture mode off.
#[must_use]
pub(crate) fn parse_capture(query: &str) -> Option<Capture> {
    if query.is_empty() || query.len() > MAX_QUERY_BYTES {
        return None;
    }
    // `Some(true)`: the first `capture` was `1`.
    let mut capture_first: Option<bool> = None;
    let mut capture_agrees = true;
    let mut demo: Option<Option<DemoId>> = None;
    let mut theme: Option<Option<ThemeChoice>> = None;
    for part in query.split('&') {
        let Some((raw_name, raw_value)) = part.split_once('=') else {
            continue;
        };
        if raw_name.len() > MAX_FIELD_BYTES {
            continue;
        }
        let Some(name) = percent_decode(raw_name) else {
            continue;
        };
        let value = if raw_value.len() > MAX_FIELD_BYTES {
            Value::TooLong
        } else {
            match percent_decode(raw_value) {
                Some(text) => Value::Text(text),
                None => continue,
            }
        };
        match name.as_str() {
            "capture" => {
                let is_one = matches!(&value, Value::Text(text) if text == "1");
                match capture_first {
                    None => capture_first = Some(is_one),
                    Some(_) if !is_one => capture_agrees = false,
                    Some(_) => {}
                }
            }
            "demo" if demo.is_none() => {
                demo = Some(match &value {
                    Value::Text(text) => DemoId::parse(text),
                    Value::TooLong => None,
                });
            }
            "theme" if theme.is_none() => {
                theme = Some(match &value {
                    Value::Text(text) if text == "light" => Some(ThemeChoice::Light),
                    Value::Text(text) if text == "dark" => Some(ThemeChoice::Dark),
                    _ => None,
                });
            }
            _ => {}
        }
    }
    (capture_first == Some(true) && capture_agrees).then(|| Capture {
        demo: demo.flatten(),
        theme: theme.flatten(),
    })
}

thread_local! {
    /// The result of the one parse at start-up. Memory only.
    static CAPTURE: Cell<Option<Capture>> = const { Cell::new(None) };
}

/// Read the page's `search` (with its leading `?`) once and keep the result. Called first in
/// `launch_web`, before anything reads storage.
pub(crate) fn init(search: &str) -> Option<Capture> {
    let parsed = parse_capture(search.strip_prefix('?').unwrap_or(search));
    CAPTURE.with(|slot| slot.set(parsed));
    parsed
}

/// The capture request of this page, if any.
pub(crate) fn current() -> Option<Capture> {
    CAPTURE.with(Cell::get)
}

/// Whether this page is in capture mode.
pub(crate) fn active() -> bool {
    current().is_some()
}

/// Host tests set (or clear) the capture request of the test's own thread.
#[cfg(test)]
pub(crate) fn set_for_test(capture: Option<Capture>) {
    CAPTURE.with(|slot| slot.set(capture));
}

// ---- Storage ------------------------------------------------------------------------------------

/// A storage operation that the backend refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused;

/// The three operations the editor uses on browser storage. The browser's `Storage` implements
/// it (wasm only), the in-memory stand-in is [`Backend::Memory`], and host tests implement it with
/// a counting fake to prove a capture page makes no call.
pub(crate) trait RawStore {
    fn get_item(&self, key: &str) -> Result<Option<String>, Refused>;
    fn set_item(&self, key: &str, value: &str) -> Result<(), Refused>;
    #[allow(dead_code)]
    fn remove_item(&self, key: &str) -> Result<(), Refused>;
}

thread_local! {
    /// What a capture page "stores": empty at start, gone when the page unloads.
    static MEMORY: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
}

/// What `storage::local_storage()` hands out: the browser's storage, or in capture mode an
/// in-memory stand-in with the same operations that never reaches the browser.
pub(crate) enum Backend<B> {
    Browser(B),
    Memory,
}

impl<B: RawStore> RawStore for Backend<B> {
    fn get_item(&self, key: &str) -> Result<Option<String>, Refused> {
        match self {
            Self::Browser(browser) => browser.get_item(key),
            Self::Memory => Ok(MEMORY.with(|map| map.borrow().get(key).cloned())),
        }
    }

    fn set_item(&self, key: &str, value: &str) -> Result<(), Refused> {
        match self {
            Self::Browser(browser) => browser.set_item(key, value),
            Self::Memory => {
                MEMORY.with(|map| map.borrow_mut().insert(key.to_string(), value.to_string()));
                Ok(())
            }
        }
    }

    fn remove_item(&self, key: &str) -> Result<(), Refused> {
        match self {
            Self::Browser(browser) => browser.remove_item(key),
            Self::Memory => {
                MEMORY.with(|map| map.borrow_mut().remove(key));
                Ok(())
            }
        }
    }
}

/// The single choice between the browser's storage and the stand-in. In capture mode the
/// `browser` closure is never called, so the page never touches `Storage` and no error (and so
/// no "this browser does not allow saving" notice) can arise.
pub(crate) fn open_store<B: RawStore>(
    capture: bool,
    browser: impl FnOnce() -> Option<B>,
) -> Option<Backend<B>> {
    if capture {
        Some(Backend::Memory)
    } else {
        browser().map(Backend::Browser)
    }
}

#[cfg(target_arch = "wasm32")]
impl RawStore for web_sys::Storage {
    fn get_item(&self, key: &str) -> Result<Option<String>, Refused> {
        web_sys::Storage::get_item(self, key).map_err(|_| Refused)
    }

    fn set_item(&self, key: &str, value: &str) -> Result<(), Refused> {
        web_sys::Storage::set_item(self, key, value).map_err(|_| Refused)
    }

    fn remove_item(&self, key: &str) -> Result<(), Refused> {
        web_sys::Storage::remove_item(self, key).map_err(|_| Refused)
    }
}

// ---- The demo marker -----------------------------------------------------------------------------

/// What the marker says.
pub(crate) const MARKER_TEXT: &str = "Demo \u{2013} changes are not saved";

/// Whether a capture page on `host` shows the marker: everywhere except exactly `localhost`,
/// `127.0.0.1` and `[::1]` (no subdomains, no other loopback forms).
#[must_use]
pub(crate) fn marker_shown(host: &str) -> bool {
    !matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// The host of this page. A build with no page (host tests) has none and shows the marker.
fn page_host() -> String {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.location().hostname().ok())
            .unwrap_or_default()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        String::new()
    }
}

/// The fixed marker of a capture page that is not on a loopback origin.
#[dioxus::prelude::component]
pub(crate) fn DemoMarker() -> dioxus::prelude::Element {
    use dioxus::prelude::*;
    if !active() || !marker_shown(&page_host()) {
        return rsx! {};
    }
    rsx! {
        div { class: "capture-marker", role: "note", "data-testid": "demo-marker", "{MARKER_TEXT}" }
    }
}

// ---- Sending -------------------------------------------------------------------------------------

/// What a capture page says when asked to send over USB.
pub(crate) const USB_REFUSED: &str = "In capture mode nothing is sent to a USB printer. Use a print server on this computer (localhost, 127.0.0.1 or [::1]).";

/// What a capture page says when asked to send to any other server.
pub(crate) const SERVER_REFUSED: &str = "In capture mode labels are sent only to a print server on this computer (localhost, 127.0.0.1 or [::1]).";

/// Whether a capture page may send to this print endpoint: only when the URL's host is exactly
/// `localhost`, `127.0.0.1` or `[::1]` (the same hosts as the marker rule; no subdomains). The
/// host is read from the parsed URL, so what is checked is where the request would really go.
#[must_use]
pub(crate) fn server_allowed(endpoint: &str) -> bool {
    url::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(|host| !marker_shown(host)))
        .unwrap_or(false)
}

/// A capture page sends to a print server only on this computer. The one check for every path
/// that posts a label (`web_print::post_png`); always `Ok` outside capture mode.
pub(crate) fn check_server(endpoint: &str) -> Result<(), String> {
    if active() && !server_allowed(endpoint) {
        return Err(SERVER_REFUSED.to_string());
    }
    Ok(())
}

/// A capture page never sends over USB (nor asks the browser for a USB device to send to). The
/// check for every USB send path (`web_print::print_usb`, `web_print::queued_usb_for`).
pub(crate) fn check_usb() -> Result<(), String> {
    if active() {
        return Err(USB_REFUSED.to_string());
    }
    Ok(())
}

// ---- Ready and idle signals ----------------------------------------------------------------------

/// The state behind `data-reyin-ready`, `data-reyin-idle` and `data-reyin-epoch`: a pending
/// counter and three facts about it. Pure, so the rules are tested on the host; the browser
/// glue below only feeds it events and mirrors it to the attributes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Signals {
    pending: u32,
    ready: bool,
    idle: bool,
    epoch: u32,
    /// Raised by every event and every increment, so a frame scheduled earlier can tell that
    /// something happened in between.
    generation: u64,
}

/// What the attributes show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) ready: bool,
    pub(crate) idle: bool,
    pub(crate) epoch: u32,
}

impl Signals {
    /// What the three attributes show right now.
    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            ready: self.ready,
            idle: self.idle,
            epoch: self.epoch,
        }
    }

    #[cfg(test)]
    pub(crate) fn pending(&self) -> u32 {
        self.pending
    }

    /// Something happened: remove idle (raising the epoch) and invalidate scheduled frames.
    fn bump(&mut self) {
        self.generation += 1;
        if self.idle {
            self.idle = false;
            self.epoch += 1;
        }
    }

    /// The token a frame check must hold, if one is due now (the counter is zero).
    fn check_due(&self) -> Option<u64> {
        (self.pending == 0).then_some(self.generation)
    }

    /// One piece of work starts.
    pub(crate) fn begin(&mut self) {
        self.pending += 1;
        self.bump();
    }

    /// One piece of work ends (a stray extra end is ignored). Returns the frame-check token when
    /// the counter reaches zero.
    pub(crate) fn end(&mut self) -> Option<u64> {
        if self.pending == 0 {
            return None;
        }
        self.pending -= 1;
        self.check_due()
    }

    /// The first render of the shell is committed (and any demo has opened): ready, once, with
    /// epoch 0. Returns the frame-check token of the first idle check.
    pub(crate) fn mark_ready(&mut self) -> Option<u64> {
        if self.ready {
            return None;
        }
        self.ready = true;
        self.epoch = 0;
        self.idle = false;
        self.generation += 1;
        self.check_due()
    }

    /// One animation frame after the token was handed out: idle again if nothing happened since.
    pub(crate) fn frame(&mut self, token: u64) {
        if self.ready && !self.idle && self.pending == 0 && token == self.generation {
            self.idle = true;
        }
    }
}

thread_local! {
    static SIGNALS: RefCell<Signals> = RefCell::new(Signals::default());
}

/// Run `change` on the signals and mirror the result to the page.
fn with_signals<T>(change: impl FnOnce(&mut Signals) -> T) -> T {
    let (result, snapshot) = SIGNALS.with(|signals| {
        let mut signals = signals.borrow_mut();
        let result = change(&mut signals);
        (result, signals.snapshot())
    });
    glue::mirror(snapshot);
    result
}

fn schedule_check(token: Option<u64>) {
    if let Some(token) = token {
        glue::next_frame(move || with_signals(|signals| signals.frame(token)));
    }
}

/// The pending counter and the signal state of this thread, for host tests.
#[cfg(test)]
pub(crate) fn signals_for_test() -> Signals {
    SIGNALS.with(|signals| signals.borrow().clone())
}

/// Reset the signals of the test's own thread.
#[cfg(test)]
pub(crate) fn reset_signals_for_test() {
    SIGNALS.with(|signals| *signals.borrow_mut() = Signals::default());
}

/// A piece of pending work; the counter drops one animation frame after this does, so the render
/// the work caused is committed first. Does nothing outside capture mode.
#[must_use = "the counter drops as soon as the guard is dropped"]
pub(crate) struct Pending {
    counted: bool,
}

/// Count one piece of work (a document load, a layout pass, a preview render) until the guard is
/// dropped and the frame that shows its result has been committed.
pub(crate) fn pending_through_frame() -> Pending {
    let counted = active();
    if counted {
        with_signals(Signals::begin);
    }
    Pending { counted }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.counted {
            glue::next_frame(|| schedule_check(with_signals(Signals::end)));
        }
    }
}

/// How long an event counts as pending work, in animation frames. Work the event causes can
/// start in the framework's own next frame (a render, a layout report); two frames cover it.
const EVENT_HOLD_FRAMES: u32 = 2;

/// A pointer, key, input, change or resize event: idle goes at once (the epoch rises) and the
/// event itself counts as pending work for [`EVENT_HOLD_FRAMES`] animation frames, so idle cannot
/// come back before the work the event started has had the chance to count itself.
pub(crate) fn event() {
    with_signals(Signals::begin);
    hold(EVENT_HOLD_FRAMES);
}

fn hold(frames_left: u32) {
    if frames_left == 0 {
        schedule_check(with_signals(Signals::end));
    } else {
        glue::next_frame(move || hold(frames_left - 1));
    }
}

/// The first render of the shell is committed: the page is ready.
pub(crate) fn shell_committed() {
    if active() {
        schedule_check(with_signals(Signals::mark_ready));
    }
}

/// Install the page listeners and the font watch, once, in capture mode.
pub(crate) fn install() {
    if active() {
        glue::install();
    }
}

#[cfg(target_arch = "wasm32")]
mod glue {
    //! The browser side: attributes on the document element, the page listeners, animation
    //! frames and the font watch. Nothing here reads the address.

    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use wasm_bindgen::{JsCast, JsValue, closure::Closure};

    use super::Snapshot;

    /// A callback that exactly one of the animation frame and the fallback takes and runs.
    type Slot = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
        static FONTS_LOADING: Cell<bool> = const { Cell::new(false) };
    }

    fn root() -> Option<web_sys::Element> {
        web_sys::window()?.document()?.document_element()
    }

    /// Write the three attributes. `ready` is set once and never cleared.
    pub(super) fn mirror(snapshot: Snapshot) {
        let Some(root) = root() else { return };
        if snapshot.ready {
            let _ = root.set_attribute("data-reyin-ready", "1");
            let _ = root.set_attribute("data-reyin-epoch", &snapshot.epoch.to_string());
            if snapshot.idle {
                let _ = root.set_attribute("data-reyin-idle", "1");
            } else {
                let _ = root.remove_attribute("data-reyin-idle");
            }
        }
    }

    /// Run `run` one animation frame from now. With no window, or when the browser refuses the
    /// frame, nothing would ever run it and a pending count would stay up for good, so it runs at
    /// once instead.
    pub(super) fn next_frame(run: impl FnOnce() + 'static) {
        let slot: Slot = Rc::new(RefCell::new(Some(Box::new(run))));
        let scheduled = web_sys::window().is_some_and(|window| {
            let waiting = Slot::clone(&slot);
            let callback = Closure::once_into_js(move || {
                if let Some(run) = waiting.borrow_mut().take() {
                    run();
                }
            });
            window
                .request_animation_frame(callback.unchecked_ref())
                .is_ok()
        });
        if !scheduled && let Some(run) = slot.borrow_mut().take() {
            run();
        }
    }

    pub(super) fn install() {
        if INSTALLED.replace(true) {
            return;
        }
        let Some(window) = web_sys::window() else {
            return;
        };
        for kind in ["pointerdown", "keydown", "input", "change", "resize"] {
            let callback = Closure::<dyn FnMut()>::new(super::event);
            // Capture phase, so idle goes before any handler of the page can start work.
            let _ = window.add_event_listener_with_callback_and_bool(
                kind,
                callback.as_ref().unchecked_ref(),
                true,
            );
            callback.forget();
        }
        watch_fonts(&window);
    }

    /// `document.fonts` loading counts as pending work. The typed binding is unstable in
    /// web-sys, so it goes through reflection.
    fn watch_fonts(window: &web_sys::Window) {
        use js_sys::Reflect;
        let Some(fonts) = window
            .document()
            .and_then(|document| Reflect::get(&document, &JsValue::from_str("fonts")).ok())
            .filter(|fonts| fonts.is_object())
        else {
            return;
        };
        let Some(target) = fonts.dyn_ref::<web_sys::EventTarget>() else {
            return;
        };
        let start = Closure::<dyn FnMut()>::new(|| {
            if !FONTS_LOADING.replace(true) {
                super::with_signals(super::Signals::begin);
            }
        });
        let finish = Closure::<dyn FnMut()>::new(|| {
            if FONTS_LOADING.replace(false) {
                super::schedule_check(super::with_signals(super::Signals::end));
            }
        });
        let _ =
            target.add_event_listener_with_callback("loadingstart", start.as_ref().unchecked_ref());
        for kind in ["loadingdone", "loadingerror"] {
            let _ = target.add_event_listener_with_callback(kind, finish.as_ref().unchecked_ref());
        }
        start.forget();
        finish.forget();
        // Fonts already loading when the listeners go in.
        let loading = Reflect::get(&fonts, &JsValue::from_str("status"))
            .ok()
            .and_then(|status| status.as_string())
            .is_some_and(|status| status == "loading");
        if loading && !FONTS_LOADING.replace(true) {
            super::with_signals(super::Signals::begin);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod glue {
    //! The host build has no page: nothing to mirror or listen to. Animation frames are queued
    //! and a test runs them with [`run_frames`], so the order of events is under its control.

    use std::cell::RefCell;

    use super::Snapshot;

    type Frame = Box<dyn FnOnce()>;

    thread_local! {
        static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn mirror(_snapshot: Snapshot) {}

    pub(super) fn next_frame(run: impl FnOnce() + 'static) {
        FRAMES.with(|frames| frames.borrow_mut().push(Box::new(run)));
    }

    pub(super) fn install() {}

    /// Run the frames queued so far (one animation frame); work they queue waits for the next.
    #[cfg(test)]
    pub(super) fn run_frames() {
        let due = FRAMES.with(|frames| std::mem::take(&mut *frames.borrow_mut()));
        for run in due {
            run();
        }
    }
}

pub(crate) mod demo;

#[cfg(test)]
mod tests;
