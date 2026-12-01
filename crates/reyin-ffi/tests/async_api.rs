//! Foreign callbacks use owned test state retained through manager quiescence.
#![cfg(all(feature = "runtime", feature = "sim"))]
#![allow(clippy::unwrap_used)]
use reyin_ffi::*;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::mpsc,
    time::Duration,
};
struct Sink {
    sender: mpsc::Sender<(i32, serde_json::Value, i32)>,
    manager: usize,
}
struct Session {
    manager: *mut ReyinManager,
    sink: Box<Sink>,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = reyin_manager_free(self.manager);
    }
}
unsafe extern "C" fn record(user: *mut c_void, number: i32, json: *const c_char) {
    // SAFETY: test retains boxed sink until external manager free joins callbacks.
    let sink = unsafe { &*user.cast::<Sink>() };
    let reentry = reyin_manager_free(std::ptr::without_provenance_mut(sink.manager));
    // SAFETY: callback JSON is still valid after reentrant TLS mutation.
    let value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes())
        .unwrap_or(serde_json::Value::Null);
    let _ = sink.sender.send((number, value, reentry));
}
#[test]
fn exported_callbacks_are_exact_once_and_reentry_preserves_borrowed_json() {
    let dir = tempfile::tempdir().unwrap();
    let config =
        CString::new(serde_json::json!({"data_dir":dir.path(),"mode":"simulator"}).to_string())
            .unwrap();
    let mut manager = std::ptr::null_mut();
    // SAFETY: all input and output storage lives through each synchronous call.
    unsafe {
        assert_eq!(reyin_manager_new(config.as_ptr(), &mut manager), 0);
        let (sender, receiver) = mpsc::channel();
        let mut session = Session {
            manager,
            sink: Box::new(Sink {
                sender,
                manager: manager.addr(),
            }),
        };
        let user = (&raw mut *session.sink).cast();
        assert_eq!(reyin_manager_discover(manager, 100, None, user), 14);
        assert_eq!(
            reyin_manager_discover(manager, 30001, Some(record), user),
            14
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert_eq!(reyin_manager_discover(manager, 100, Some(record), user), 0);
        let (status, printers, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((status, reentry), (0, 9));
        let id = CString::new(printers[0]["id"].as_str().unwrap()).unwrap();
        let mut printer = std::ptr::null_mut();
        assert_eq!(reyin_manager_printer(manager, id.as_ptr(), &mut printer), 0);
        assert_eq!(reyin_printer_status(printer, Some(record), user), 0);
        let (status, _, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((status, reentry), (0, 9));
        let mut data = reyin_fixtures::input("gradient_400x300.png").to_vec();
        let descriptor = cr#"{"format":"png"}"#;
        let options = cr#"{"copies":2,"mediaSize":{"width":20000,"length":10000}}"#;
        assert_eq!(
            reyin_printer_submit_n(
                printer,
                descriptor.as_ptr(),
                descriptor.to_bytes().len(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                options.to_bytes().len(),
                Some(record),
                user
            ),
            0
        );
        data.fill(0);
        drop(data);
        let (status, submitted, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((status, reentry), (0, 9));
        let id = CString::new(submitted["jobId"].as_str().unwrap()).unwrap();
        let mut job = std::ptr::null_mut();
        assert_eq!(reyin_manager_job(manager, id.as_ptr(), &mut job), 0);
        assert_eq!(reyin_job_wait(job, Some(record), user), 0);
        let (status, info, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((status, reentry), (0, 9));
        assert_eq!(info["labelsConfirmed"], 2);
        let mut filter = br#"{"limit":1,"states":["completed"]}"#.to_vec();
        assert_eq!(
            reyin_manager_jobs_n(
                manager,
                filter.as_ptr().cast(),
                filter.len(),
                Some(record),
                user
            ),
            0
        );
        filter.fill(0);
        drop(filter);
        let (status, jobs, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((status, reentry), (0, 9));
        assert_eq!(jobs.as_array().unwrap().len(), 1);
        assert_eq!(jobs[0]["id"], info["id"]);
        let settings = cr#"{"mediaSize":{"width":20000,"length":10000},"darknessPct":40}"#;
        assert_eq!(
            reyin_printer_apply_settings_n(
                printer,
                settings.as_ptr(),
                settings.to_bytes().len(),
                Some(record),
                user
            ),
            0
        );
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        assert_eq!(reyin_printer_identify(printer, Some(record), user), 0);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        let media = serde_json::json!({"roll":"main","media":{"schemaVersion":1,"id":"ffi-stock","name":"Test stock","kind":"die-cut","size":{"width":20000,"length":10000},"gapOrMark":3000,"labelsAcross":1,"columnGap":0,"cornerRadius":0,"margins":reyin::geometry::Margins::default(),"dpi":"use-printer","options":{},"pinnedPrinter":null,"vendorCode":null}});
        let request = CString::new(media.to_string()).unwrap();
        assert_eq!(
            reyin_printer_set_media_sync_n(printer, request.as_ptr(), request.as_bytes().len()),
            0
        );
        assert_eq!(
            reyin_printer_set_media(printer, request.as_ptr(), Some(record), user),
            0
        );
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        let mut invalid = media;
        invalid["media"]["labelsAcross"] = serde_json::json!(0);
        let invalid = CString::new(invalid.to_string()).unwrap();
        assert_eq!(reyin_printer_set_media_sync(printer, invalid.as_ptr()), 14);
        let mut json = std::ptr::null_mut();
        let descriptor = cr#"{"format":"png"}"#;
        let options = cr#"{"mediaSize":{"width":20000,"length":10000}}"#;
        let data = reyin_fixtures::input("gradient_400x300.png");
        assert_eq!(
            reyin_printer_print_sync_n(
                printer,
                descriptor.as_ptr(),
                descriptor.to_bytes().len(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                options.to_bytes().len(),
                &mut json
            ),
            0
        );
        assert_eq!(owned_json(json)["labelsConfirmed"], 1);
        assert_eq!(
            reyin_printer_print(
                printer,
                descriptor.as_ptr(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                Some(record),
                user
            ),
            0
        );
        let (number, printed, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((number, reentry), (0, 9));
        assert_eq!(printed["labelsConfirmed"], 1);
        assert_eq!(reyin_printer_calibrate_sync(printer, &mut json), 0);
        assert!(owned_json(json).get("measuredLength").is_some());
        assert_eq!(reyin_printer_calibrate(printer, Some(record), user), 0);
        let (number, calibrated, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((number, reentry), (0, 9));
        assert!(calibrated.get("measuredLength").is_some());

        assert_eq!(reyin_manager_free(manager), 0);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        // Successful free establishes that no callback can still access this box.
        drop(session);
    }
}

unsafe fn owned_json(pointer: *mut c_char) -> serde_json::Value {
    // SAFETY: a successful sync export owns valid immutable NUL-terminated JSON.
    let value = serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes()).unwrap();
    assert_eq!(reyin_string_free(pointer), 0);
    value
}
#[test]
fn exported_metadata_preserves_hold_origin_and_secret_retention() {
    let dir = tempfile::tempdir().unwrap();
    let config =
        CString::new(serde_json::json!({"data_dir":dir.path(),"mode":"simulator"}).to_string())
            .unwrap();
    let mut manager = std::ptr::null_mut();
    // SAFETY: test retains all native storage and callback sink through quiescence.
    unsafe {
        assert_eq!(reyin_manager_new(config.as_ptr(), &mut manager), 0);
        let (sender, receiver) = mpsc::channel();
        let mut session = Session {
            manager,
            sink: Box::new(Sink {
                sender,
                manager: manager.addr(),
            }),
        };
        let user = (&raw mut *session.sink).cast();
        let mut json = std::ptr::null_mut();
        assert_eq!(reyin_manager_discover_sync(manager, 100, &mut json), 0);
        let printers = owned_json(json);
        let id = CString::new(printers[0]["id"].as_str().unwrap()).unwrap();
        let mut printer = std::ptr::null_mut();
        assert_eq!(reyin_manager_printer(manager, id.as_ptr(), &mut printer), 0);
        let descriptor = cr#"{"format":"png"}"#;
        let options = cr#"{"mediaSize":{"width":20000,"length":10000}}"#;
        let data = reyin_fixtures::input("gradient_400x300.png");
        let mut job = std::ptr::without_provenance_mut(123);
        assert_eq!(
            reyin_printer_submit_with_sync(
                printer,
                descriptor.as_ptr(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                cr#"{"renderTime":"invalid-date"}"#.as_ptr(),
                &mut job
            ),
            14
        );
        assert!(job.is_null());
        assert_eq!(
            reyin_printer_submit_with_sync(
                printer,
                descriptor.as_ptr(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                cr#"{"hold":true,"unknown":1}"#.as_ptr(),
                &mut job
            ),
            14
        );
        assert!(job.is_null());
        assert_eq!(
            reyin_printer_submit_with_sync(
                printer,
                descriptor.as_ptr(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                cr#"{"origin":{"kind":"api","unexpected":[null,null]}}"#.as_ptr(),
                &mut job
            ),
            14
        );
        assert!(job.is_null());
        assert_eq!(
            reyin_manager_jobs_sync(manager, cr#"{"limit":256}"#.as_ptr(), &mut json),
            0
        );
        assert!(owned_json(json).as_array().unwrap().is_empty());
        let metadata=cr#"{"title":"FFI metadata fixture","origin":{"kind":"sync","device":"fixture-peer"},"hold":true,"containsSecrets":true,"reprintSafe":true,"renderTime":"2026-11-04T00:00:00Z"}"#;
        assert_eq!(
            reyin_printer_submit_with_sync_n(
                printer,
                descriptor.as_ptr(),
                descriptor.to_bytes().len(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                options.to_bytes().len(),
                metadata.as_ptr(),
                metadata.to_bytes().len(),
                &mut job
            ),
            0
        );
        assert_eq!(reyin_job_info_json(job, &mut json), 0);
        let info = owned_json(json);
        assert_eq!(info["state"], "held");
        assert_eq!(info["title"], "FFI metadata fixture");
        assert_eq!(info["origin"]["device"], "fixture-peer");
        assert!(
            !dir.path()
                .join("spool")
                .join(info["id"].as_str().unwrap())
                .exists()
        );
        assert_eq!(reyin_job_release(job, Some(record), user), 0);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0, 0);
        assert_eq!(reyin_job_wait_sync(job, &mut json), 0);
        assert_eq!(owned_json(json)["labelsConfirmed"], 1);
        assert_eq!(
            reyin_printer_submit_with(
                printer,
                descriptor.as_ptr(),
                data.as_ptr(),
                data.len(),
                options.as_ptr(),
                metadata.as_ptr(),
                Some(record),
                user
            ),
            0
        );
        let (number, submitted, reentry) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((number, reentry), (0, 9));
        let id = CString::new(submitted["jobId"].as_str().unwrap()).unwrap();
        assert_eq!(reyin_manager_job(manager, id.as_ptr(), &mut job), 0);
        assert_eq!(reyin_job_info_json(job, &mut json), 0);
        assert_eq!(owned_json(json)["state"], "held");
        assert_eq!(reyin_job_cancel_sync(job), 0);
        assert_eq!(reyin_manager_free(manager), 0);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(session);
    }
}
