//! Integration tests for the Dart glue C ABI.
//!
//! These drive the exported functions exactly like the Dart package: create a
//! simulator manager with a callback, discover, print a PNG, exercise the pure
//! renderer/template/QR methods, start and stop the IPP server, and check the
//! lifecycle/error contracts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

type CallbackSink = std::sync::mpsc::Sender<(i32, i32, String)>;

static SINKS: LazyLock<Mutex<HashMap<u64, CallbackSink>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

unsafe extern "C" fn callback(
    _manager: i32,
    kind: i32,
    request: u64,
    status: i32,
    json: *const c_char,
) {
    if kind != reyin_dart::CALLBACK_RESULT {
        return;
    }
    let text = if json.is_null() {
        String::new()
    } else {
        // SAFETY: the library documents that the pointer is valid for this call.
        unsafe { CStr::from_ptr(json) }
            .to_string_lossy()
            .into_owned()
    };
    let sinks = SINKS.lock().unwrap();
    if let Some(sender) = sinks.get(&request) {
        let _ = sender.send((kind, status, text));
    }
}

fn last_error() -> String {
    // SAFETY: the returned pointer is a borrowed thread-local string.
    unsafe { CStr::from_ptr(reyin_dart::reyin_dart_last_error_json()) }
        .to_string_lossy()
        .into_owned()
}

struct TestManager {
    id: u64,
    /// Held so the data directory lives for the manager's lifetime.
    #[allow(dead_code)]
    dir: tempfile::TempDir,
}

impl TestManager {
    fn new() -> Self {
        Self::with_pdf_input(false)
    }

    fn with_pdf_input(pdf_input: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = json!({
            "dataDir": dir.path().to_string_lossy(),
            "mode": "simulator",
            "deviceName": "glue-test",
            "pdfInput": pdf_input,
        })
        .to_string();
        let config = CString::new(config).unwrap();
        let mut out = 0u64;
        let status = unsafe {
            reyin_dart::reyin_dart_manager_new(
                config.as_ptr(),
                config.as_bytes().len(),
                Some(callback),
                &mut out,
            )
        };
        assert_eq!(status, 0, "manager_new failed: {}", last_error());
        assert!(out > 0);
        Self { id: out, dir }
    }

    fn call(&self, method: &str, args: Value) -> Value {
        let method = CString::new(method).unwrap();
        let args = CString::new(args.to_string()).unwrap();
        let request = NEXT_REQUEST.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = std::sync::mpsc::channel();
        SINKS.lock().unwrap().insert(request, sender);
        let status = unsafe {
            reyin_dart::reyin_dart_call(
                self.id,
                method.as_ptr(),
                method.as_bytes().len(),
                args.as_ptr(),
                args.as_bytes().len(),
                request,
            )
        };
        assert_eq!(status, 0, "admission failed: {}", last_error());
        let (_kind, status, response) = receiver
            .recv_timeout(Duration::from_secs(120))
            .expect("async callback did not arrive");
        if status != 0 {
            panic!(
                "{method_str} failed: {response}",
                method_str = method.to_string_lossy()
            );
        }
        serde_json::from_str(&response).unwrap()
    }

    fn call_expect_error(&self, method: &str, args: Value) -> String {
        let method = CString::new(method).unwrap();
        let args = CString::new(args.to_string()).unwrap();
        let request = NEXT_REQUEST.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = std::sync::mpsc::channel();
        SINKS.lock().unwrap().insert(request, sender);
        let status = unsafe {
            reyin_dart::reyin_dart_call(
                self.id,
                method.as_ptr(),
                method.as_bytes().len(),
                args.as_ptr(),
                args.as_bytes().len(),
                request,
            )
        };
        assert_eq!(status, 0, "admission failed: {}", last_error());
        let (_kind, status, response) = receiver
            .recv_timeout(Duration::from_secs(120))
            .expect("async callback did not arrive");
        assert_ne!(status, 0, "expected an error, got {response}");
        response
    }

    fn call_sync(&self, method: &str, args: Value) -> Value {
        let method = CString::new(method).unwrap();
        let args = CString::new(args.to_string()).unwrap();
        let mut out: *mut c_char = std::ptr::null_mut();
        let status = unsafe {
            reyin_dart::reyin_dart_call_sync(
                self.id,
                method.as_ptr(),
                method.as_bytes().len(),
                args.as_ptr(),
                args.as_bytes().len(),
                &mut out,
            )
        };
        assert_eq!(status, 0, "sync call failed: {}", last_error());
        assert!(!out.is_null());
        // SAFETY: the library returned one owned string valid until string_free.
        let text = unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned();
        assert_eq!(unsafe { reyin_dart::reyin_dart_string_free(out) }, 0);
        serde_json::from_str(&text).unwrap()
    }

    fn call_sync_expect_error(&self, method: &str, args: Value) -> String {
        let method = CString::new(method).unwrap();
        let args = CString::new(args.to_string()).unwrap();
        let mut out: *mut c_char = std::ptr::null_mut();
        let status = unsafe {
            reyin_dart::reyin_dart_call_sync(
                self.id,
                method.as_ptr(),
                method.as_bytes().len(),
                args.as_ptr(),
                args.as_bytes().len(),
                &mut out,
            )
        };
        assert_ne!(status, 0, "expected a sync failure");
        last_error()
    }

    fn free(self) -> i32 {
        reyin_dart::reyin_dart_manager_free(self.id)
    }
}

fn png_fixture() -> String {
    format!(
        "{}/../../../tests/fixtures/inputs/gradient_400x300.png",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn media_json(width: u32, length: u32) -> Value {
    json!({
        "schemaVersion": 1,
        "id": "01J8PK3V00000000000000000A",
        "name": "test media",
        "kind": "die-cut",
        "size": {"width": width, "length": length},
        "labelsAcross": 1,
        "columnGap": 0,
        "cornerRadius": 0,
        "margins": {"top": 0, "right": 0, "bottom": 0, "left": 0},
        "dpi": "use-printer",
        "options": {},
    })
}

#[test]
fn simulator_discovers_and_prints_a_png() {
    let manager = TestManager::new();
    let printers = manager.call("discover", json!({"timeoutMs": 5_000}));
    let printers = printers.as_array().expect("discover array");
    assert!(!printers.is_empty(), "simulator must expose one printer");
    let printer = &printers[0];
    assert_eq!(printer["address"]["kind"], "sim");
    let id = printer["id"].as_str().unwrap().to_string();

    let resolved = manager.call("printer", json!({"id": id}));
    assert_eq!(resolved["info"]["id"], id);
    assert!(
        !resolved["capabilities"]["resolutions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let png = std::fs::read(png_fixture()).expect("PNG fixture");
    let encoded = reyin_dart::base64_public(&png);
    let submit = manager.call(
        "submit",
        json!({
            "printer": id,
            "document": {"format": "png", "data": encoded},
            "options": {"mediaSize": {"width": 50000, "length": 40000}},
        }),
    );
    let job = submit["jobId"].as_str().unwrap().to_string();
    let info = manager.call("jobWait", json!({"id": job}));
    assert_eq!(info["state"], "completed", "job info: {info}");
    assert_eq!(info["printer"], id);

    assert_eq!(manager.free(), 0);
}

/// PDF input is off by default: the app refuses a PDF unless the config sets
/// `pdfInput`; then hayro renders it.
#[test]
fn pdf_input_is_off_by_default_and_renders_when_turned_on() {
    let pdf = std::fs::read(format!(
        "{}/../../../tests/fixtures/inputs/vector_2x1in.pdf",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("PDF fixture");
    let submit = |manager: &TestManager| {
        let printers = manager.call("discover", json!({"timeoutMs": 5_000}));
        let id = printers[0]["id"].as_str().unwrap().to_string();
        json!({
            "printer": id,
            "document": {"format": "pdf", "data": reyin_dart::base64_public(&pdf)},
            "options": {"mediaSize": {"width": 51000, "length": 25000}},
        })
    };
    let off = TestManager::new();
    let error = off.call_expect_error("submit", submit(&off));
    assert!(error.contains("PDF input is off"), "{error}");
    assert_eq!(off.free(), 0);

    let on = TestManager::with_pdf_input(true);
    let job = on.call("submit", submit(&on))["jobId"]
        .as_str()
        .unwrap()
        .to_string();
    let info = on.call("jobWait", json!({"id": job}));
    assert_eq!(info["state"], "completed", "job info: {info}");
    assert_eq!(on.free(), 0);
}

#[test]
fn templates_and_qr_are_served() {
    let manager = TestManager::new();
    let builtins = manager.call_sync("templatesBuiltins", json!({}));
    let builtins = builtins.as_array().expect("builtin array");
    assert!(builtins.len() >= 4);
    assert!(
        builtins
            .iter()
            .any(|info| info["id"] == "builtin:shipping-4x6")
    );

    let template = manager.call_sync("templatesBuiltin", json!({"id": "builtin:shipping-4x6"}));
    let issues = manager.call_sync("templatesCheck", json!({"template": template}));
    assert!(issues.is_array());

    let form = manager.call_sync("templatesForm", json!({"template": template}));
    assert!(form["fields"].is_array());

    let svg = manager.call_sync(
        "qrSvg",
        json!({"payload": {"format": "text", "text": "hello"}, "ecc": "m"}),
    );
    assert!(svg.as_str().unwrap().starts_with("<svg"));

    let png = manager.call_sync(
        "qrPng",
        json!({"payload": {"format": "text", "text": "hello"}, "ecc": "m", "dpi": 300, "moduleMm": 1.0}),
    );
    let png = png["png"].as_str().unwrap();
    assert!(png.starts_with("iVBOR"));

    let validated = manager.call_sync(
        "qrValidate",
        json!({"payload": {"format": "url", "url": "https://example.com/labels"}}),
    );
    assert!(validated.is_array());

    let fit = manager.call_sync(
        "qrFit",
        json!({
            "payload": {"format": "text", "text": "hello"},
            "areaWidth": 400,
            "areaHeight": 400,
            "dpi": {"x": 203, "y": 203},
        }),
    );
    assert_eq!(fit["kind"], "fits");
    assert!(manager.free() == 0);
}

/// A minimal resolved label document (one text element) for renderer tests.
fn simple_label() -> Value {
    use reyin::label::{DocumentMeta, ElementCommon, LabelMedia, TextElement};
    use reyin::media::DpiChoice;
    use reyin::{
        DocumentId, Element, LabelDocument, LabelMode, MediaKind, MediaSize, PrintOptions,
        Rotation, Um,
    };
    let now = time::OffsetDateTime::now_utc();
    let document = LabelDocument {
        schema_version: 1,
        id: DocumentId::new(),
        name: "preview".to_string(),
        media: LabelMedia {
            size: MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(30)),
            },
            kind: MediaKind::DieCut,
            dpi: DpiChoice::UsePrinter,
        },
        orientation: Rotation::R0,
        margins: Default::default(),
        variables: Vec::new(),
        elements: vec![Element::Text(TextElement {
            common: ElementCommon {
                id: "title".to_string(),
                frame: reyin::Rect {
                    x: Um::from_mm(5),
                    y: Um::from_mm(5),
                    w: Um::from_mm(40),
                    h: Um::from_mm(10),
                },
                rotation: Rotation::R0,
                locked: false,
                hidden: false,
                print_if: None,
            },
            text: "Hello, label".to_string(),
            font: None,
            size_pt: 12.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: Default::default(),
            valign: Default::default(),
            line_spacing: 1.0,
            fit: Default::default(),
            invert: false,
            runs: Vec::new(),
        })],
        print_defaults: PrintOptions::default(),
        length_mode: Default::default(),
        repeat: None,
        meta: DocumentMeta {
            created: now,
            modified: now,
            tags: Vec::new(),
            template: false,
            paper: None,
            images: Default::default(),
        },
    };
    let _ = LabelMode::TearOff;
    serde_json::to_value(document).unwrap()
}

#[test]
fn layout_preview_returns_exact_raster() {
    let manager = TestManager::new();
    let preview = manager.call(
        "layoutPreview",
        json!({"document": simple_label(), "media": media_json(50_000, 30_000)}),
    );
    let raster = preview["raster"].as_str().unwrap();
    assert!(!raster.is_empty());
    assert!(preview["widthDots"].as_u64().unwrap() > 0);
    assert!(preview["heightDots"].as_u64().unwrap() > 0);
    assert!(preview["dpi"]["x"].as_u64().unwrap() >= 152);
    assert!(preview["warnings"].is_array());
    assert!(preview["elementBoxes"].is_array());
    assert!(manager.free() == 0);
}

#[test]
fn ipp_server_starts_and_stops() {
    let manager = TestManager::new();
    let started = manager.call(
        "ippStart",
        json!({"bind": ["127.0.0.1:0"], "hostname": "localhost", "webUi": false}),
    );
    let queues = started["queues"].as_array().expect("queues");
    assert!(!queues.is_empty());
    let listed = manager.call("ippQueues", json!({}));
    assert_eq!(listed["queues"].as_array().unwrap().len(), queues.len());
    let id = queues[0]["id"].as_str().unwrap().to_string();
    manager.call("ippSetShared", json!({"printerId": id, "shared": false}));
    manager.call("ippStop", json!({}));
    let error = manager.call_expect_error("ippQueues", json!({}));
    assert!(error.contains("no IPP server"));
    assert_eq!(manager.free(), 0);
}

#[test]
fn lifecycle_rejects_use_after_free_and_unknown_printers() {
    let manager = TestManager::new();
    let error = manager.call_expect_error("printer", json!({"id": "no-such-printer"}));
    assert!(error.contains("E_PRINTER_NOT_FOUND"), "error: {error}");

    let id = manager.id;
    assert_eq!(manager.free(), 0);
    assert_ne!(
        reyin_dart::reyin_dart_manager_free(id),
        0,
        "second free must fail"
    );

    let method = CString::new("discover").unwrap();
    let args = CString::new("{}").unwrap();
    let status = unsafe {
        reyin_dart::reyin_dart_call(
            id,
            method.as_ptr(),
            method.as_bytes().len(),
            args.as_ptr(),
            args.as_bytes().len(),
            9,
        )
    };
    assert_ne!(status, 0, "calls after free must be rejected");
    assert!(last_error().contains("E_INVALID_DOCUMENT"));
}

#[test]
fn string_ownership_and_stale_completions_are_checked() {
    let manager = TestManager::new();
    let mut out: *mut c_char = std::ptr::null_mut();
    let method = CString::new("templatesBuiltins").unwrap();
    let args = CString::new("{}").unwrap();
    let status = unsafe {
        reyin_dart::reyin_dart_call_sync(
            manager.id,
            method.as_ptr(),
            method.as_bytes().len(),
            args.as_ptr(),
            args.as_bytes().len(),
            &mut out,
        )
    };
    assert_eq!(status, 0);
    assert_eq!(unsafe { reyin_dart::reyin_dart_string_free(out) }, 0);
    assert_ne!(unsafe { reyin_dart::reyin_dart_string_free(out) }, 0);

    assert_ne!(
        unsafe { reyin_dart::reyin_dart_ble_complete(manager.id, 4_242, 0, std::ptr::null(), 0) },
        0,
        "stale host completions must be rejected"
    );
    assert_eq!(manager.free(), 0);
}

#[test]
fn h1_free_after_a_call_never_returns_busy() {
    // Regression for the callback/in-flight race: dispose issued right after an
    // async call completes must wait for the callback instead of returning busy.
    for attempt in 0..50 {
        let manager = TestManager::new();
        let method = CString::new("discover").unwrap();
        let args = CString::new("{\"timeoutMs\":1}").unwrap();
        let status = unsafe {
            reyin_dart::reyin_dart_call(
                manager.id,
                method.as_ptr(),
                method.as_bytes().len(),
                args.as_ptr(),
                args.as_bytes().len(),
                10_000 + attempt,
            )
        };
        assert_eq!(status, 0, "admission failed on iteration {attempt}");
        assert_eq!(
            manager.free(),
            0,
            "dispose returned busy on iteration {attempt}"
        );
    }
}

#[test]
fn zpl_documents_tables_media_and_raw_qr_are_served() {
    let manager = TestManager::new();
    let printers = manager.call("discover", json!({"timeoutMs": 5_000}));
    let id = printers[0]["id"].as_str().unwrap().to_string();

    // The editor contract's zpl byte format maps to raw ZPL commands.
    let zpl = b"^XA^FO10,10^A0N,30,30^FDHELLO^FS^XZ";
    let submit = manager.call(
        "submit",
        json!({
            "printer": id,
            "document": {"format": "zpl", "data": reyin_dart::base64_public(zpl)},
            "options": {"mediaSize": {"width": 50000, "length": 40000}},
        }),
    );
    let job = submit["jobId"].as_str().unwrap().to_string();
    let info = manager.call("jobWait", json!({"id": job}));
    assert_eq!(info["state"], "completed", "zpl job: {info}");

    // Table import (CSV path).
    let csv = reyin_dart::base64_public(b"name,address\nAda,12 Way\n");
    let table = manager.call(
        "templatesImportTable",
        json!({"fileName": "people.csv", "data": csv}),
    );
    assert_eq!(table["headers"][0], "name");
    assert_eq!(table["rows"][0][0], "Ada");

    // Synchronous activeMedia (editor contract) and setMedia.
    let media = media_json(50_000, 30_000);
    let before = manager.call_sync("printerActiveMedia", json!({"printer": id, "roll": "main"}));
    assert!(before.is_null());
    manager.call(
        "printerSetMedia",
        json!({"printer": id, "roll": "main", "media": media}),
    );
    let after = manager.call_sync("printerActiveMedia", json!({"printer": id, "roll": "main"}));
    assert!(!after.is_null(), "activeMedia after setMedia");

    // Fit from raw encoded bytes (the Dart contract passes EncodedPayload).
    let fit = manager.call_sync(
        "qrFit",
        json!({
            "data": reyin_dart::base64_public(b"hello"),
            "eciUtf8": false,
            "areaWidth": 400,
            "areaHeight": 400,
            "dpi": {"x": 203, "y": 203},
        }),
    );
    assert_eq!(fit["kind"], "fits");
    assert!(
        fit["symbol"]["modules"]
            .as_array()
            .is_some_and(|bits| !bits.is_empty())
    );

    // Host replies are capped at 64 KiB.
    let oversized = "x".repeat(70 * 1024);
    let status = unsafe {
        reyin_dart::reyin_dart_ble_complete(
            manager.id,
            77,
            0,
            oversized.as_ptr().cast(),
            oversized.len(),
        )
    };
    assert_ne!(status, 0, "oversized host replies must be rejected");

    assert_eq!(manager.free(), 0);
}

#[test]
fn sync_has_no_workspace_before_connect() {
    let manager = TestManager::new();
    assert!(
        manager
            .call_sync("syncVerificationCode", json!({}))
            .is_null()
    );
    let error = manager.call_sync_expect_error("syncItems", json!({}));
    assert!(error.contains("no workspace"), "error: {error}");
    assert_eq!(manager.free(), 0);
}

// ---- Channel policy ---------------------------------

/// A loopback listener that records whether anything ever connected to it, so a
/// refusal test can prove no socket call happened.
struct Tripwire {
    listener: std::net::TcpListener,
}

impl Tripwire {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener }
    }

    fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }

    fn assert_untouched(&self) {
        match self.listener.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("a connection reached the tripwire: {other:?}"),
        }
    }
}

fn assert_insecure_channel(error: &str, what: &str) {
    assert!(
        error.contains("E_INSECURE_CHANNEL"),
        "{what}: expected E_INSECURE_CHANNEL, got {error}"
    );
}

fn pairing_uri(hub: &str, fingerprint: Option<[u8; 32]>) -> String {
    reyin_sync::pairing::PairingOffer::create(
        reyin_sync::store::Store::now_secs(),
        Duration::from_secs(300),
    )
    .uri(hub, fingerprint)
}

fn check_sync_connect_ws_remote_refused() {
    let manager = TestManager::new();
    let tripwire = Tripwire::new();
    let port = tripwire.port();
    let urls = [
        "ws://example.com/sync".to_string(),
        format!("ws://localhost:{port}/sync"),
        format!("WS://localhost:{port}/sync"),
        format!("ws://127.0.0.1.example.test:{port}/sync"),
        format!("ws://user@127.0.0.1:{port}/sync"),
        format!("ws://127.0.0.1:{port}\\@example.com/sync"),
        "ws://[::ffff:10.0.0.1]:9/sync".to_string(),
        "ws://10.0.0.5:9/sync".to_string(),
        "http://example.com/sync".to_string(),
        "wss://user:secret@example.com/sync".to_string(),
        "reyin://hub".to_string(),
        "example.com".to_string(),
    ];
    for url in urls {
        let error = manager.call_expect_error("syncConnect", json!({"hub": url}));
        assert_insecure_channel(&error, &url);
    }
    tripwire.assert_untouched();
    assert_eq!(manager.free(), 0);
}

fn check_sync_pair_plain_uri_refused() {
    let manager = TestManager::new();
    let tripwire = Tripwire::new();
    let port = tripwire.port();
    let uris = [
        pairing_uri("ws://hub.example:8443", None),
        pairing_uri("ws://hub.example:8443", Some([7u8; 32])),
        pairing_uri(&format!("ws://localhost:{port}"), Some([7u8; 32])),
        // a pin never combines with a plaintext URL, not even at a loopback address
        pairing_uri(&format!("ws://127.0.0.1:{port}"), Some([7u8; 32])),
        pairing_uri(&format!("ws://localhost:{port}"), None),
    ];
    for uri in uris {
        let error = manager.call_expect_error("syncPair", json!({"pairingUri": uri}));
        assert_insecure_channel(&error, "pairing URI");
    }
    tripwire.assert_untouched();
    assert_eq!(manager.free(), 0);
}

fn check_ipp_start_non_loopback_refused() {
    let manager = TestManager::new();
    for bind in [
        "0.0.0.0:0",
        "10.0.0.1:631",
        "192.168.1.20:631",
        "[::]:0",
        "[fe80::1]:631",
        "[::ffff:10.0.0.1]:0",
        "[::ffff:0.0.0.0]:0",
    ] {
        let error = manager.call_expect_error("ippStart", json!({"bind": [bind]}));
        assert_insecure_channel(&error, bind);
    }
    // one bad entry refuses the whole list
    let error =
        manager.call_expect_error("ippStart", json!({"bind": ["127.0.0.1:0", "0.0.0.0:0"]}));
    assert_insecure_channel(&error, "mixed bind list");
    assert_eq!(manager.free(), 0);
}

/// `bindings::dart::refuses_plaintext_remote_endpoint`: the three endpoint-taking
/// functions of the Dart binding refuse before any socket call.
#[test]
fn refuses_plaintext_remote_endpoint() {
    check_sync_connect_ws_remote_refused();
    check_sync_pair_plain_uri_refused();
    check_ipp_start_non_loopback_refused();
}

#[test]
fn sync_connect_ws_remote_refused() {
    check_sync_connect_ws_remote_refused();
}

#[test]
fn sync_pair_plain_uri_refused() {
    check_sync_pair_plain_uri_refused();
}

#[test]
fn ipp_start_non_loopback_refused() {
    check_ipp_start_non_loopback_refused();
}

#[test]
fn ipp_start_wildcard_and_mapped_forms_refused() {
    let manager = TestManager::new();
    for bind in [
        "0.0.0.0:631",
        "[::]:631",
        "[::ffff:0.0.0.0]:631",
        "[::ffff:192.0.2.1]:631",
    ] {
        let error = manager.call_expect_error("ippStart", json!({"bind": [bind]}));
        assert_insecure_channel(&error, bind);
    }
    assert_eq!(manager.free(), 0);
}

/// A loopback IPP bind keeps working.
#[test]
fn ipp_start_loopback_bind_allowed() {
    let manager = TestManager::new();
    manager.call("ippStart", json!({"bind": ["127.0.0.1:0", "[::1]:0"]}));
    manager.call("ippStop", json!({}));
    assert_eq!(manager.free(), 0);
}
