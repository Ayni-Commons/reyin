//! Exported ABI calls use explicit simulator configuration, never real providers.
#![cfg(all(feature = "runtime", feature = "sim"))]
#![allow(clippy::unwrap_used)]
use reyin_ffi::*;
use std::ffi::{CStr, CString, c_char};
unsafe fn take_json(pointer: *mut c_char) -> serde_json::Value {
    assert!(!pointer.is_null());
    // SAFETY: successful export returned immutable NUL-terminated owned storage.
    let value = serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    assert_eq!(reyin_string_free(pointer), 0);
    value
}
fn config(path: &std::path::Path) -> CString {
    CString::new(serde_json::json!({"data_dir":path,"mode":"simulator"}).to_string()).unwrap()
}
#[test]
fn exported_submit_copies_input_and_manager_free_invalidates_children() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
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
        assert_eq!(printers.as_array().unwrap().len(), 1);
        assert_eq!(printers[0]["profileId"], "zebra-zd421-203");
        let id = CString::new(printers[0]["id"].as_str().unwrap()).unwrap();
        let mut printer = std::ptr::null_mut();
        assert_eq!(
            reyin_manager_printer_n(manager, id.as_ptr(), id.as_bytes().len(), &mut printer),
            0
        );
        assert_eq!(reyin_printer_capabilities_json(printer, &mut json), 0);
        let caps: reyin::Capabilities = serde_json::from_value(take_json(json)).unwrap();
        assert!(caps.max_width.0 > 0);
        assert_eq!(reyin_job_free(printer.cast()), 14);
        let mut data = reyin_fixtures::input("gradient_400x300.png").to_vec();
        let mut job = std::ptr::null_mut();
        let descriptor = cr#"{"format":"png"}"#;
        let options = cr#"{"copies":3,"mediaSize":{"width":20000,"length":10000}}"#;
        assert_eq!(
            reyin_printer_submit_sync_n(
                printer,
                descriptor.as_ptr(),
                descriptor.to_bytes().len(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                options.to_bytes().len(),
                &mut job
            ),
            0
        );
        data.fill(0);
        drop(data);
        assert_eq!(reyin_job_wait_sync(job, &mut json), 0);
        let info = take_json(json);
        let job_id = info["id"].clone();
        assert_eq!(info["state"], "completed");
        assert_eq!(info["labelsConfirmed"], 3);
        assert!(info["created"].as_str().unwrap().contains('T'));
        assert_eq!(reyin_job_info_json(job, &mut json), 0);
        let original_json = json;
        let filter = cr#"{"limit":1,"states":["completed"]}"#;
        assert_eq!(
            reyin_manager_jobs_sync_n(manager, filter.as_ptr(), filter.to_bytes().len(), &mut json),
            0
        );
        let listed = take_json(json);
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["id"], job_id);
        let before =
            CString::new(serde_json::json!({"limit":256,"before":job_id}).to_string()).unwrap();
        assert_eq!(
            reyin_manager_jobs_sync(manager, before.as_ptr(), &mut json),
            0
        );
        assert!(take_json(json).as_array().unwrap().is_empty());
        json = std::ptr::without_provenance_mut(123);
        assert_eq!(
            reyin_manager_jobs_sync(manager, cr#"{"limit":0}"#.as_ptr(), &mut json),
            14
        );
        assert!(json.is_null());
        json = original_json;
        let mut found = std::ptr::null_mut();
        let raw_id = CString::new(job_id.as_str().unwrap()).unwrap();
        assert_eq!(
            reyin_manager_job_n(
                manager,
                raw_id.as_ptr(),
                raw_id.as_bytes().len(),
                &mut found
            ),
            0
        );
        assert_ne!(found, job);
        assert_eq!(reyin_job_info_json(found, &mut json), 0);
        assert_eq!(take_json(json)["id"], job_id);
        assert_eq!(reyin_job_free(found), 0);
        assert_eq!(
            reyin_manager_job(manager, c"00000000000000000000000000".as_ptr(), &mut found),
            6
        );
        assert!(found.is_null());
        assert_eq!(
            reyin_manager_job(manager, c"malformed-id".as_ptr(), &mut found),
            14
        );
        assert!(found.is_null());
        assert_eq!(
            reyin_job_resume_sync(job, cr#"{"from":"label","label":0}"#.as_ptr()),
            14
        );
        assert_eq!(
            reyin_job_resume_sync(job, cr#"{"from":"skip","unexpected":1}"#.as_ptr()),
            14
        );
        // No stored media yet: unresolved defaults are rejected by core.
        assert_eq!(
            reyin_printer_apply_settings_sync(printer, c"{}".as_ptr()),
            12
        );
        // Store concrete media, then an empty overlay inherits it.
        let settings = cr#"{"mediaSize":{"width":20000,"length":10000}}"#;
        assert_eq!(
            reyin_printer_apply_settings_sync_n(
                printer,
                settings.as_ptr(),
                settings.to_bytes().len()
            ),
            0
        );
        assert_eq!(
            reyin_printer_apply_settings_sync(printer, c"{}".as_ptr()),
            0
        );
        assert_eq!(reyin_printer_identify_sync(printer), 0);
        assert_eq!(
            reyin_printer_apply_settings_sync(printer, c"not-json".as_ptr()),
            14
        );
        json = original_json;
        // Keep an owned string past manager cleanup.
        assert_eq!(reyin_manager_free(manager), 0);
        let info = take_json(json);
        assert_eq!(info["id"], job_id);
        assert_eq!(info["labelsConfirmed"], 3);
        assert_eq!(reyin_printer_free(printer), 14);
        assert_eq!(reyin_job_free(job), 14);
        assert_eq!(reyin_manager_free(manager), 14);
    }
}
#[test]
fn malformed_arguments_clear_outputs_without_creating_a_manager() {
    let mut manager = std::ptr::without_provenance_mut(123);
    // SAFETY: valid literals/slots; null config is rejected without a read.
    unsafe {
        assert_eq!(reyin_manager_new(std::ptr::null(), &mut manager), 14);
        assert!(manager.is_null());
        assert_eq!(
            reyin_manager_new(
                c"{\"mode\":\"unknown\",\"data_dir\":\"ignored\"}".as_ptr(),
                &mut manager
            ),
            14
        );
        assert!(manager.is_null());
        assert_eq!(reyin_manager_new(c"{}".as_ptr(), std::ptr::null_mut()), 14);
        let mut output = std::ptr::without_provenance_mut(123);
        assert_eq!(
            reyin_printer_status_sync(std::ptr::without_provenance_mut(999), &mut output),
            14
        );
        assert!(output.is_null());
    }
}
#[test]
fn unknown_job_and_printer_tokens_do_not_dereference_caller_addresses() {
    assert_eq!(
        reyin_job_cancel_sync(std::ptr::without_provenance_mut(usize::MAX)),
        14
    );
    assert_eq!(reyin_printer_free(std::ptr::null_mut()), 14);
}
