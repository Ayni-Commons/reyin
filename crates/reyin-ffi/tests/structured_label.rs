//! Structured-label descriptors print through the simulator with no byte input.
#![cfg(all(feature = "runtime", feature = "sim"))]
#![allow(clippy::unwrap_used)]
use reyin_ffi::*;
use std::ffi::{CStr, CString, c_char};

unsafe fn take_json(pointer: *mut c_char) -> serde_json::Value {
    assert!(!pointer.is_null());
    // SAFETY: a successful export returned immutable NUL-terminated owned storage.
    let value = serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    assert_eq!(reyin_string_free(pointer), 0);
    value
}

struct Rig {
    manager: *mut ReyinManager,
    printer: *mut ReyinPrinter,
}
impl Rig {
    fn new(dir: &std::path::Path) -> Self {
        let config =
            CString::new(serde_json::json!({"data_dir":dir,"mode":"simulator"}).to_string())
                .unwrap();
        let mut manager = std::ptr::null_mut();
        // SAFETY: test-owned immutable config and aligned writable output slots.
        unsafe {
            assert_eq!(
                reyin_manager_new_n(config.as_ptr(), config.as_bytes().len(), &mut manager),
                0
            );
            let mut json = std::ptr::null_mut();
            assert_eq!(reyin_manager_discover_sync(manager, 100, &mut json), 0);
            let printers = take_json(json);
            let id = CString::new(printers[0]["id"].as_str().unwrap()).unwrap();
            let mut printer = std::ptr::null_mut();
            assert_eq!(
                reyin_manager_printer_n(manager, id.as_ptr(), id.as_bytes().len(), &mut printer),
                0
            );
            Self { manager, printer }
        }
    }
    fn submit(&self, descriptor: &str, data: &[u8]) -> (i32, *mut ReyinJob) {
        let descriptor = CString::new(descriptor).unwrap();
        let options = CString::new(r#"{"copies":1}"#).unwrap();
        let mut job = std::ptr::null_mut();
        // SAFETY: descriptor/options are NUL-terminated; data lives through the call.
        let code = unsafe {
            reyin_printer_submit_sync_n(
                self.printer,
                descriptor.as_ptr(),
                descriptor.as_bytes().len(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                options.as_bytes().len(),
                &mut job,
            )
        };
        (code, job)
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        // External manager free joins workers and invalidates the printer.
        let _ = reyin_manager_free(self.manager);
    }
}

fn label_descriptor(document: &reyin::label::LabelDocument, records: serde_json::Value) -> String {
    // Serialize the document directly. The known feature-unification hazard is on
    // the admission meter's DESERIALIZATION side (arbitrary_precision turns
    // numbers into Number sentinels); this keeps the payload independent of
    // serde_json Value/json! behavior.
    let label = serde_json::to_string(document).unwrap();
    let records = serde_json::to_string(&records).unwrap();
    format!("{{\"label\":{label},\"records\":{records}}}")
}

#[test]
fn structured_label_descriptor_prints_with_records() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path());
    let document = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let record = reyin::templates::builtin::sample("builtin:asset-tag").unwrap();
    let descriptor = label_descriptor(&document, serde_json::json!([record]));
    let (code, job) = rig.submit(&descriptor, &[]);
    assert_eq!(code, 0);
    let mut json = std::ptr::null_mut();
    // SAFETY: job belongs to the live manager; json is an aligned output slot.
    unsafe {
        assert_eq!(reyin_job_wait_sync(job, &mut json), 0);
        let info = take_json(json);
        assert_eq!(info["state"], "completed");
        assert_eq!(info["labelsConfirmed"], 1);
    }
}

#[test]
fn structured_label_rejections_use_fixed_codes() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(dir.path());
    let document = reyin::templates::builtin::get("builtin:asset-tag").unwrap();

    // Separately-supplied bytes are never accepted for a structured descriptor.
    let descriptor = label_descriptor(&document, serde_json::json!([{}]));
    assert_eq!(rig.submit(&descriptor, b"extra").0, 14);

    // More than 1000 data-merge records exceeds the core label limit.
    let many = serde_json::json!((0..1001).map(|_| serde_json::json!({})).collect::<Vec<_>>());
    let descriptor = label_descriptor(&document, many);
    assert_eq!(rig.submit(&descriptor, &[]).0, 15);

    // A secret variable cannot cross the structured C path.
    let mut secret = document.clone();
    secret.variables.push(reyin::label::VariableDecl {
        key: "pin".into(),
        kind: reyin::label::VariableKind::Secret { multiline: false },
        label: "PIN".into(),
        required: false,
        default: None,
    });
    let descriptor = label_descriptor(&secret, serde_json::json!([{}]));
    assert_eq!(rig.submit(&descriptor, &[]).0, 12);

    // A malformed label document is rejected without echoing content.
    assert_eq!(rig.submit(r#"{"label":{}}"#, &[]).0, 14);
}
