//! WebUSB transport for the browser build: choose a printer in the browser's
//! device dialog, remember it, and write a job to its bulk OUT endpoint.
//!
//! The browser API is reached through a small piece of JavaScript (`inline_js`),
//! because the `web-sys` WebUSB bindings are unstable and need a build flag.
//! The JavaScript throws errors whose message is `<name>|<text>`; the pure
//! [`UsbError::from_js`] turns them into words for the user (and is tested on
//! the host). Only Chromium browsers (Chrome, Edge, Opera) have WebUSB, and only
//! on a secure page (https or localhost). Nothing here has been run against a
//! real browser or printer yet.
#![allow(
    dead_code,
    reason = "the Print screen starts using this in the next slice"
)]

/// Bytes per `transferOut` call.
const CHUNK: u32 = 16 * 1024;

/// Why a USB print step failed, in terms the user can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UsbError {
    /// The browser has no WebUSB (Safari, Firefox, older browsers).
    Unsupported,
    /// The page is not a secure context, so the browser hides WebUSB.
    Insecure,
    /// The user closed the device dialog without choosing a printer.
    Cancelled,
    /// The browser or the user refused access to the device.
    PermissionDenied,
    /// Another program holds the printer (open or claim failed).
    Busy,
    /// The printer was unplugged or switched off.
    Disconnected,
    /// The device has no interface with a bulk OUT endpoint to write to.
    NoEndpoint,
    /// A capture page never asks for, restores or uses a USB device.
    Capture,
    /// Anything else, with the browser's own text.
    Other(String),
}

impl UsbError {
    /// Read an error thrown by the JavaScript glue (`<name>|<text>`) or by the
    /// browser itself (a `DOMException` printed as text).
    pub(crate) fn from_js(raw: &str) -> UsbError {
        let (name, text) = raw.split_once('|').unwrap_or(("", raw));
        let name = name.trim_start_matches("Error: ").trim();
        match name {
            "NoApi" => UsbError::Unsupported,
            "Insecure" => UsbError::Insecure,
            "Busy" => UsbError::Busy,
            "NoEndpoint" => UsbError::NoEndpoint,
            // requestDevice() rejects with NotFoundError when the dialog is closed.
            "Cancelled" => UsbError::Cancelled,
            "NotFoundError" | "Disconnected" => UsbError::Disconnected,
            "SecurityError" | "NotAllowedError" => UsbError::PermissionDenied,
            _ => UsbError::Other(if text.is_empty() {
                raw.to_string()
            } else {
                text.to_string()
            }),
        }
    }

    /// The message shown to the user.
    pub(crate) fn message(&self) -> String {
        match self {
            UsbError::Unsupported if cfg!(kind_mobile) => "A phone or tablet cannot print to a USB printer. Print through a print server on your network instead.".to_string(),
            UsbError::Unsupported => "This browser cannot print directly to a USB printer. Use Chrome or Edge on a computer (Safari and Firefox do not support it).".to_string(),
            UsbError::Insecure => "Printing directly to USB needs a secure page: open this app over https:// or at localhost.".to_string(),
            UsbError::Cancelled => "No printer was chosen.".to_string(),
            UsbError::Capture => USB_REFUSED.to_string(),
            UsbError::PermissionDenied => "The browser did not give this page access to the printer. Choose the printer again and allow it. If it keeps happening, the system may be holding the printer: on Windows it needs a WinUSB driver instead of the printer driver, on Linux it needs a udev rule that lets your user open it.".to_string(),
            UsbError::Busy => "The printer is in use by another program or the system. Close other apps that use it; if it is added to the computer's printers, remove it there, then try again.".to_string(),
            UsbError::Disconnected => "The printer was disconnected. Check the cable and that it is switched on, then choose it again.".to_string(),
            UsbError::NoEndpoint => "This device has no USB output the browser can write to, so it cannot be used as a printer here.".to_string(),
            UsbError::Other(text) => format!("The USB printer reported an error: {text}"),
        }
    }
}

/// A printer the browser let this page use.
#[derive(Clone, Debug)]
pub(crate) struct UsbPrinter {
    handle: Handle,
    /// USB vendor id.
    pub(crate) vid: u16,
    /// USB product id.
    pub(crate) pid: u16,
    /// USB product string, when the device has one.
    pub(crate) product: Option<String>,
    /// USB manufacturer string, when the device has one.
    pub(crate) manufacturer: Option<String>,
    /// USB serial number, when the device has one.
    pub(crate) serial: Option<String>,
}

#[cfg(not(feature = "desktop"))]
impl UsbPrinter {
    pub(crate) fn same_device(&self, other: &Self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            js_sys::Object::is(&self.handle, &other.handle)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.vid == other.vid && self.pid == other.pid && self.serial == other.serial
        }
    }
}

#[cfg(all(test, not(feature = "desktop"), not(target_arch = "wasm32")))]
pub(crate) fn test_printer(serial: &str) -> UsbPrinter {
    UsbPrinter {
        handle: (),
        vid: 0x0416,
        pid: 0x5011,
        product: Some("POS Label Printer".to_string()),
        manufacturer: Some("Printer".to_string()),
        serial: Some(serial.to_string()),
    }
}

#[cfg(target_arch = "wasm32")]
type Handle = wasm_bindgen::JsValue;
#[cfg(not(target_arch = "wasm32"))]
type Handle = ();

/// The `filters` argument of `requestDevice`, as JSON, for these USB ids.
pub(crate) fn filters_json(ids: &[(u16, u16)]) -> String {
    let rows: Vec<serde_json::Value> = ids
        .iter()
        .map(|(vid, pid)| serde_json::json!({ "vendorId": vid, "productId": pid }))
        .collect();
    serde_json::Value::Array(rows).to_string()
}

#[cfg(target_arch = "wasm32")]
mod glue {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(inline_js = r#"
function fail(name, text) { return new Error(name + '|' + text); }
function named(e, stage) {
  const name = (e && e.name) || 'Error';
  const text = (e && e.message) || String(e);
  // Closing the dialog without choosing rejects with NotFoundError.
  if (stage === 'request' && name === 'NotFoundError') { return fail('Cancelled', text); }
  // Failing to open or claim a device that is plugged in means someone else has it.
  if ((stage === 'open' || stage === 'claim') && name === 'NetworkError') {
    return fail('Busy', text);
  }
  if (name === 'NetworkError') { return fail('Disconnected', text); }
  return fail(name, text);
}
export function support() {
  if (typeof navigator === 'undefined' || !navigator.usb) {
    return (typeof isSecureContext !== 'undefined' && !isSecureContext) ? 'insecure' : 'no-api';
  }
  return 'ok';
}
function check() {
  const s = support();
  if (s === 'insecure') { throw fail('Insecure', 'not a secure context'); }
  if (s !== 'ok') { throw fail('NoApi', 'WebUSB is not available'); }
}
function wanted(filters) {
  const list = JSON.parse(filters);
  return (d) => list.some((f) => f.vendorId === d.vendorId && f.productId === d.productId);
}
export async function request(filters) {
  check();
  try { return await navigator.usb.requestDevice({ filters: JSON.parse(filters) }); }
  catch (e) { throw named(e, 'request'); }
}
export async function remembered(filters) {
  check();
  try { return (await navigator.usb.getDevices()).filter(wanted(filters)); }
  catch (e) { throw named(e, 'list'); }
}
export function info(dev) {
  return JSON.stringify({
    vid: dev.vendorId, pid: dev.productId,
    product: dev.productName || null, manufacturer: dev.manufacturerName || null,
    serial: dev.serialNumber || null,
  });
}
// The interface to write to: printer class (7) first, else any with a bulk OUT endpoint.
function findOut(dev) {
  let best = null;
  for (const iface of dev.configuration.interfaces) {
    for (const alt of iface.alternates) {
      const ep = alt.endpoints.find((e) => e.direction === 'out' && e.type === 'bulk');
      if (!ep) { continue; }
      const pick = { iface: iface.interfaceNumber, alt: alt.alternateSetting, ep: ep.endpointNumber, printer: alt.interfaceClass === 7, current: iface.alternate ? iface.alternate.alternateSetting : 0 };
      if (pick.printer) { return pick; }
      if (!best) { best = pick; }
    }
  }
  return best;
}
const writing = new WeakSet();
export async function write(dev, view, chunk) {
  // `view` points into wasm memory, which can move while we wait: keep our own copy.
  const data = view.slice();
  if (writing.has(dev)) { throw fail('Busy', 'a print is already running on this printer'); }
  writing.add(dev);
  let claimed = null;
  let stage = 'open';
  try {
    check();
    if (!dev.opened) { await dev.open(); }
    if (dev.configuration === null) { await dev.selectConfiguration(dev.configurations[0].configurationValue); }
    const pick = findOut(dev);
    if (!pick) { throw fail('NoEndpoint', 'no bulk OUT endpoint'); }
    stage = 'claim';
    await dev.claimInterface(pick.iface);
    claimed = pick.iface;
    // Some devices stall SET_INTERFACE, so only ask when another setting is needed.
    if (pick.alt !== pick.current) { await dev.selectAlternateInterface(pick.iface, pick.alt); }
    stage = 'write';
    for (let i = 0; i < data.length; i += chunk) {
      const r = await dev.transferOut(pick.ep, data.subarray(i, i + chunk));
      if (r.status === 'stall') { await dev.clearHalt('out', pick.ep); }
      if (r.status !== 'ok') { throw fail('Other', 'the printer did not accept the data (' + r.status + ')'); }
    }
  } catch (e) {
    throw (e && typeof e.message === 'string' && e.message.includes('|') && e.name === 'Error') ? e : named(e, stage);
  } finally {
    try { if (claimed !== null) { await dev.releaseInterface(claimed); } } catch (_) {}
    try { await dev.close(); } catch (_) {}
    writing.delete(dev);
  }
}
"#)]
    extern "C" {
        pub fn support() -> String;
        #[wasm_bindgen(catch)]
        pub async fn request(filters: &str) -> Result<JsValue, JsValue>;
        #[wasm_bindgen(catch)]
        pub async fn remembered(filters: &str) -> Result<JsValue, JsValue>;
        pub fn info(dev: &JsValue) -> String;
        #[wasm_bindgen(catch)]
        pub async fn write(dev: &JsValue, data: &[u8], chunk: u32) -> Result<JsValue, JsValue>;
    }
}

#[cfg(target_arch = "wasm32")]
fn js_error(value: wasm_bindgen::JsValue) -> UsbError {
    let text = js_sys::Reflect::get(&value, &"message".into())
        .ok()
        .and_then(|m| m.as_string())
        .or_else(|| value.as_string())
        .unwrap_or_else(|| format!("{value:?}"));
    UsbError::from_js(&text)
}

#[cfg(target_arch = "wasm32")]
fn printer_from(handle: wasm_bindgen::JsValue) -> Result<UsbPrinter, UsbError> {
    let info: serde_json::Value =
        serde_json::from_str(&glue::info(&handle)).map_err(|e| UsbError::Other(e.to_string()))?;
    let id = |key: &str| {
        info[key]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| UsbError::Other(format!("the device reported no {key}")))
    };
    let text = |key: &str| info[key].as_str().map(str::to_string);
    Ok(UsbPrinter {
        vid: id("vid")?,
        pid: id("pid")?,
        product: text("product"),
        manufacturer: text("manufacturer"),
        serial: text("serial"),
        handle,
    })
}

/// What a capture page is told in place of any USB step.
pub(crate) const USB_REFUSED: &str = "In capture mode nothing is sent to a USB printer. Use a print server on this computer (localhost, 127.0.0.1 or [::1]).";

/// A capture page makes no WebUSB call at all: not the chooser, not the restore of a device the
/// browser remembers. The one check at the door of both, and of `check_support` (which hides
/// the picker's button and its restore).
#[cfg(not(feature = "desktop"))]
fn capture_gate() -> Result<(), UsbError> {
    crate::capture::check_usb().map_err(|_| UsbError::Capture)
}

/// The desktop build has no capture mode (and no WebUSB: this module is only tested there).
#[cfg(feature = "desktop")]
fn capture_gate() -> Result<(), UsbError> {
    Ok(())
}

/// Whether this page can use WebUSB: `Ok` or the reason it cannot.
pub(crate) fn check_support() -> Result<(), UsbError> {
    capture_gate()?;
    #[cfg(target_arch = "wasm32")]
    {
        match glue::support().as_str() {
            "ok" => Ok(()),
            "insecure" => Err(UsbError::Insecure),
            _ => Err(UsbError::Unsupported),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(UsbError::Unsupported)
    }
}

/// Open the browser's device dialog for printers with these USB ids. Must run
/// from a click (the browser requires a user gesture).
pub(crate) async fn choose(ids: &[(u16, u16)]) -> Result<UsbPrinter, UsbError> {
    capture_gate()?;
    #[cfg(target_arch = "wasm32")]
    {
        printer_from(glue::request(&filters_json(ids)).await.map_err(js_error)?)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = ids;
        Err(UsbError::Unsupported)
    }
}

/// Printers with these USB ids the user already allowed on this site (the
/// browser keeps the permission across reloads).
pub(crate) async fn remembered(ids: &[(u16, u16)]) -> Result<Vec<UsbPrinter>, UsbError> {
    capture_gate()?;
    #[cfg(target_arch = "wasm32")]
    {
        let list = glue::remembered(&filters_json(ids))
            .await
            .map_err(js_error)?;
        js_sys::Array::from(&list)
            .iter()
            .map(printer_from)
            .collect()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = ids;
        Err(UsbError::Unsupported)
    }
}

/// Write `bytes` to the printer: open it, claim the interface with a bulk OUT
/// endpoint, write in chunks, then release and close it.
pub(crate) async fn write(printer: &UsbPrinter, bytes: &[u8]) -> Result<(), UsbError> {
    #[cfg(target_arch = "wasm32")]
    {
        glue::write(&printer.handle, bytes, CHUNK)
            .await
            .map(|_| ())
            .map_err(js_error)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (printer, bytes, CHUNK);
        Err(UsbError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_errors_become_actionable_words() {
        for (raw, want) in [
            ("NoApi|WebUSB is not available", UsbError::Unsupported),
            ("Insecure|not a secure context", UsbError::Insecure),
            ("Cancelled|No device selected.", UsbError::Cancelled),
            (
                "Error: NotFoundError|The device was disconnected.",
                UsbError::Disconnected,
            ),
            ("SecurityError|Access denied.", UsbError::PermissionDenied),
            ("NotAllowedError|blocked", UsbError::PermissionDenied),
            ("Busy|Unable to claim interface.", UsbError::Busy),
            ("NoEndpoint|none", UsbError::NoEndpoint),
            (
                "Other|the printer did not accept the data (stall)",
                UsbError::Other("the printer did not accept the data (stall)".into()),
            ),
            ("plain text", UsbError::Other("plain text".into())),
        ] {
            assert_eq!(UsbError::from_js(raw), want, "{raw}");
        }
    }

    #[test]
    fn every_error_has_a_message_that_says_what_to_do() {
        let all = [
            UsbError::Unsupported,
            UsbError::Insecure,
            UsbError::Cancelled,
            UsbError::PermissionDenied,
            UsbError::Busy,
            UsbError::Disconnected,
            UsbError::NoEndpoint,
            UsbError::Capture,
            UsbError::Other("x".into()),
        ];
        let messages: Vec<String> = all.iter().map(UsbError::message).collect();
        if cfg!(kind_mobile) {
            assert!(messages[0].contains("print server"));
        } else {
            assert!(messages[0].contains("Chrome or Edge"));
        }
        assert!(messages[1].contains("https"));
        assert!(messages[3].contains("allow"));
        assert!(messages[4].contains("in use"));
        assert!(messages[7].contains("capture"));
        assert!(messages[8].contains('x'));
        let mut unique = messages.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), messages.len());
    }

    #[test]
    fn the_device_dialog_filters_are_the_profile_ids() {
        assert_eq!(filters_json(&[]), "[]");
        let json = filters_json(&[(0x0416, 0x5011)]);
        let back: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert_eq!(back[0]["vendorId"], 0x0416);
        assert_eq!(back[0]["productId"], 0x5011);
    }

    #[test]
    fn on_the_host_there_is_no_usb() {
        assert_eq!(check_support(), Err(UsbError::Unsupported));
    }

    /// On the host the glue never exists, so a call that reaches it answers `Unsupported`; a
    /// capture page must be refused before that point (on the web, before the browser's own call).
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_capture_page_makes_no_usb_call() {
        use crate::capture::{Capture, set_for_test};
        fn now<T>(future: impl std::future::Future<Output = T>) -> T {
            let mut future = std::pin::pin!(future);
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            match future.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(value) => value,
                std::task::Poll::Pending => panic!("the call waited"),
            }
        }
        assert_eq!(now(choose(&[])).err(), Some(UsbError::Unsupported));
        set_for_test(Some(Capture {
            demo: None,
            theme: None,
        }));
        assert_eq!(check_support(), Err(UsbError::Capture));
        assert_eq!(now(choose(&[(1, 2)])).err(), Some(UsbError::Capture));
        assert_eq!(now(remembered(&[(1, 2)])).err(), Some(UsbError::Capture));
        set_for_test(None);
    }
}
