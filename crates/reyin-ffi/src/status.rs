//! Stable numeric ABI mapping and thread-local, borrowed error JSON.
#![forbid(unsafe_code)]
use crate::budget::{Budget, Reservation, global_bytes};
use reyin_model::{Error, ErrorCode};
use std::{
    cell::RefCell,
    ffi::{CString, c_char},
};
static FALLBACK: &std::ffi::CStr =
    c"{\"code\":\"E_INTERNAL\",\"message\":\"FFI error unavailable\",\"retryable\":false}";
enum Last {
    Empty,
    Unavailable,
    #[cfg(test)]
    Teardown(tests::TeardownProbe),
    Owned {
        text: CString,
        _bytes: Reservation,
    },
}
impl Last {
    fn text(&self) -> &std::ffi::CStr {
        match self {
            Self::Empty => c"{}",
            Self::Unavailable => FALLBACK,
            #[cfg(test)]
            Self::Teardown(probe) => {
                let _ = probe;
                FALLBACK
            }
            Self::Owned { text, .. } => text,
        }
    }
}
thread_local! {
    static LAST: RefCell<Last> = const { RefCell::new(Last::Empty) };
}
pub(crate) fn number(code: ErrorCode) -> i32 {
    match code {
        ErrorCode::EMediaEmpty => 1,
        ErrorCode::ECoverOpen => 2,
        ErrorCode::ERibbonOut => 3,
        ErrorCode::EPrinterOffline => 4,
        ErrorCode::EPrinterNotFound => 5,
        ErrorCode::EJobNotFound => 6,
        ErrorCode::ETransportTimeout => 7,
        ErrorCode::ETransportGone => 8,
        ErrorCode::ETransportBusy => 9,
        ErrorCode::ETransportPipe => 10,
        ErrorCode::EPermissionRequired => 11,
        ErrorCode::EUnsupportedOption => 12,
        ErrorCode::EUnsupportedFormat => 13,
        ErrorCode::EInvalidDocument => 14,
        ErrorCode::EDocumentTooLarge => 15,
        ErrorCode::EQrDoesNotFit => 16,
        ErrorCode::EQrVerifyFailed => 17,
        ErrorCode::EProfileNotFound => 18,
        ErrorCode::EDriverNotFound => 19,
        ErrorCode::EJournal => 20,
        ErrorCode::ESync => 21,
        ErrorCode::EAuth => 22,
        ErrorCode::EInternal => 23,
        // Additive ABI status (channel policy, BND-5/BND-6): a refused channel keeps its own
        // code instead of collapsing into the fallback.
        ErrorCode::EInsecureChannel => 24,
        _ => 23,
    }
}
pub(crate) fn clear() {
    let _ = LAST.try_with(|last| {
        if let Ok(mut value) = last.try_borrow_mut() {
            *value = Last::Empty;
        }
    });
}
pub(crate) fn set(error: &Error) -> i32 {
    // Reserve before JSON construction; escaped1024-byte message plus metadata
    // plus temporary serialization/C-string allocations fit16384 bytes.
    // Keep the final allocation charged.
    let reservation = Budget::new(global_bytes(), 16384).reserve(16384);
    let (replacement, result) = match reservation {
        Ok(mut bytes) => {
            let mut end = error.message.len().min(1024);
            while !error.message.is_char_boundary(end) {
                end -= 1;
            }
            let json = serde_json::json!({
                "code": if number(error.code) == 23 { "E_INTERNAL" } else { error.code.as_str() }, "message": &error.message[..end], "retryable": error.retryable,
            }).to_string();
            let text = CString::new(json).unwrap_or_else(|_| FALLBACK.to_owned());
            if bytes.shrink(text.as_bytes_with_nul().len()).is_err() {
                (Last::Unavailable, 23)
            } else {
                (
                    Last::Owned {
                        text,
                        _bytes: bytes,
                    },
                    number(error.code),
                )
            }
        }
        Err(_) => (Last::Unavailable, 23),
    };
    let stored = LAST
        .try_with(|last| {
            if let Ok(mut value) = last.try_borrow_mut() {
                *value = replacement;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if stored { result } else { 23 }
}
pub(crate) fn pointer() -> *const c_char {
    LAST.try_with(|last| {
        last.try_borrow()
            .map_or(FALLBACK.as_ptr(), |value| value.text().as_ptr())
    })
    .unwrap_or(FALLBACK.as_ptr())
}
/// Also contain destruction of opaque panic payloads. A payload's Drop may panic.
/// Only a SECOND payload from such a destructor is intentionally forgotten; its
/// unknown destructor cannot safely run here. Normal panic payloads are released.
pub(crate) fn contain<T>(operation: impl FnOnce() -> T) -> Result<T, ()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
        Ok(value) => Ok(value),
        Err(payload) => {
            if let Err(second) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
            {
                std::mem::forget(second);
            }
            Err(())
        }
    }
}
pub(crate) fn boundary(operation: impl FnOnce() -> Result<(), Error>) -> i32 {
    // Include TLS/error conversion: another TLS destructor may call an export.
    match contain(|| match operation() {
        Ok(()) => {
            clear();
            0
        }
        Err(error) => set(&error),
    }) {
        Ok(status) => status,
        Err(()) => {
            let _ = contain(|| set(&Error::new(ErrorCode::EInternal, "FFI operation panicked")));
            23
        }
    }
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    mod parity_page {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/parity_page.rs"
        ));
    }
    fn snapshot() -> serde_json::Value {
        LAST.with(|last| serde_json::from_slice(last.borrow().text().to_bytes()).unwrap())
    }
    #[test]
    fn errors_are_thread_local_and_success_clears_them() {
        assert_eq!(set(&Error::new(ErrorCode::EInvalidDocument, "main")), 14);
        let worker = std::thread::spawn(|| {
            assert_eq!(
                set(&Error::retryable(ErrorCode::ETransportBusy, "worker")),
                9
            );
            snapshot()
        })
        .join()
        .unwrap();
        assert_eq!(worker["message"], "worker");
        assert_eq!(worker["retryable"], true);
        assert_eq!(snapshot()["message"], "main");
        assert!(!pointer().is_null());
        assert_eq!(boundary(|| Ok(())), 0);
        assert_eq!(snapshot(), serde_json::json!({}));
    }
    #[test]
    fn insecure_channel_status_maps() {
        // Not the 23 fallback: the JSON keeps the canonical string (spec BND-5).
        assert_eq!(number(ErrorCode::EInsecureChannel), 24);
        assert_eq!(set(&Error::new(ErrorCode::EInsecureChannel, "refused")), 24);
        assert_eq!(snapshot()["code"], "E_INSECURE_CHANNEL");
        // every other fixed status stays where it was
        assert_eq!(number(ErrorCode::EAuth), 22);
        assert_eq!(number(ErrorCode::EInternal), 23);
    }
    /// Every registry code has a deliberate status: one of the documented values (1 to 22, 24) or
    /// the documented fallback 23 for codes added after the ABI was cut (batch, hook, flow, api,
    /// egress, upstream and secret codes). The fallback also reports `E_INTERNAL` in the JSON, so
    /// a host never sees a string the ABI did not define; every other code keeps its own string.
    /// A status above 24 never appears. A new registry code must be added to this table.
    #[test]
    fn every_error_code_has_a_status_and_keeps_its_string() {
        const TABLE: &[(ErrorCode, &str, i32)] = &[
            (ErrorCode::EMediaEmpty, "E_MEDIA_EMPTY", 1),
            (ErrorCode::ECoverOpen, "E_COVER_OPEN", 2),
            (ErrorCode::ERibbonOut, "E_RIBBON_OUT", 3),
            (ErrorCode::EPrinterOffline, "E_PRINTER_OFFLINE", 4),
            (ErrorCode::EPrinterNotFound, "E_PRINTER_NOT_FOUND", 5),
            (ErrorCode::EJobNotFound, "E_JOB_NOT_FOUND", 6),
            (ErrorCode::ETransportTimeout, "E_TRANSPORT_TIMEOUT", 7),
            (ErrorCode::ETransportGone, "E_TRANSPORT_GONE", 8),
            (ErrorCode::ETransportBusy, "E_TRANSPORT_BUSY", 9),
            (ErrorCode::ETransportPipe, "E_TRANSPORT_PIPE", 10),
            (ErrorCode::EPermissionRequired, "E_PERMISSION_REQUIRED", 11),
            (ErrorCode::EUnsupportedOption, "E_UNSUPPORTED_OPTION", 12),
            (ErrorCode::EUnsupportedFormat, "E_UNSUPPORTED_FORMAT", 13),
            (ErrorCode::EInvalidDocument, "E_INVALID_DOCUMENT", 14),
            (ErrorCode::EDocumentTooLarge, "E_DOCUMENT_TOO_LARGE", 15),
            (ErrorCode::EQrDoesNotFit, "E_QR_DOES_NOT_FIT", 16),
            (ErrorCode::EQrVerifyFailed, "E_QR_VERIFY_FAILED", 17),
            (ErrorCode::EProfileNotFound, "E_PROFILE_NOT_FOUND", 18),
            (ErrorCode::EDriverNotFound, "E_DRIVER_NOT_FOUND", 19),
            (ErrorCode::EJournal, "E_JOURNAL", 20),
            (ErrorCode::ESync, "E_SYNC", 21),
            (ErrorCode::EAuth, "E_AUTH", 22),
            (ErrorCode::EInternal, "E_INTERNAL", 23),
            (ErrorCode::EBatchState, "E_BATCH_STATE", 23),
            (ErrorCode::EBatchNotFound, "E_BATCH_NOT_FOUND", 23),
            (ErrorCode::EBatchPlanExpired, "E_BATCH_PLAN_EXPIRED", 23),
            (
                ErrorCode::EBatchIdempotencyConflict,
                "E_BATCH_IDEMPOTENCY_CONFLICT",
                23,
            ),
            (ErrorCode::EHookRejected, "E_HOOK_REJECTED", 23),
            (ErrorCode::EHookDuplicate, "E_HOOK_DUPLICATE", 23),
            (ErrorCode::EFlowInvalid, "E_FLOW_INVALID", 23),
            (ErrorCode::EFlowLimit, "E_FLOW_LIMIT", 23),
            (ErrorCode::EApiParams, "E_API_PARAMS", 23),
            (ErrorCode::EApiNotAllowed, "E_API_NOT_ALLOWED", 23),
            (ErrorCode::EHookConfig, "E_HOOK_CONFIG", 23),
            (ErrorCode::EEgressDenied, "E_EGRESS_DENIED", 23),
            (
                ErrorCode::EUpstreamUnavailable,
                "E_UPSTREAM_UNAVAILABLE",
                23,
            ),
            (ErrorCode::EUpstreamRejected, "E_UPSTREAM_REJECTED", 23),
            (ErrorCode::ESecret, "E_SECRET", 23),
            (ErrorCode::EInsecureChannel, "E_INSECURE_CHANNEL", 24),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for &(code, text, status) in TABLE {
            assert!(seen.insert(text), "{text} listed twice");
            assert_eq!(code.as_str(), text);
            assert_eq!(number(code), status, "{text}");
            assert!(
                (1..=24).contains(&status),
                "{text}: status {status} is outside 1..=24"
            );
            assert_eq!(set(&Error::new(code, "x")), status, "{text}");
            let expected = if status == 23 { "E_INTERNAL" } else { text };
            assert_eq!(snapshot()["code"], expected, "{text}");
        }
        // statuses 1..=22 and 24 are each used once; 23 is the fallback and E_INTERNAL itself
        let fixed: Vec<i32> = TABLE.iter().map(|row| row.2).filter(|s| *s != 23).collect();
        let distinct: std::collections::BTreeSet<i32> = fixed.iter().copied().collect();
        assert_eq!(
            fixed.len(),
            distinct.len(),
            "a fixed status is used by two codes"
        );
        assert_eq!(fixed.len(), 23);
        // completeness: every code string of the model registry is in the table
        let model = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../reyin-model/src/error.rs"),
        );
        let in_repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Cargo.lock")
            .is_file();
        match model {
            Ok(model) => {
                let mut declared = 0;
                for line in model.lines() {
                    let line = line.trim();
                    if let (true, Some(start)) = (line.starts_with("Self::"), line.find("=> \"E_"))
                    {
                        let text = line[start + 4..].trim_end_matches(',').trim_matches('"');
                        assert!(
                            seen.contains(text),
                            "registry code {text} has no row in the FFI status table: choose its status"
                        );
                        declared += 1;
                    }
                }
                assert_eq!(
                    declared,
                    TABLE.len(),
                    "the table and the registry differ in size"
                );
            }
            Err(error) => assert!(!in_repository, "cannot read the model registry: {error}"),
        }
    }

    /// The C status column of the binding parity page is this ABI's mapping, one row per status
    /// 1..=24; `tests/binding_parity.rs` checks the other bindings against the same rows.
    #[test]
    fn parity_page_lists_the_abi_statuses() {
        let Some(page) = parity_page::page() else {
            return;
        };
        let mut statuses = Vec::new();
        for row in parity_page::rows(&page, "## Error codes") {
            // A binding-level code (a closed handle) has no C status and no row here.
            if row[1] == "-" {
                continue;
            }
            let text = row[0].trim_matches('`');
            let code: ErrorCode = serde_json::from_value(serde_json::json!(text))
                .unwrap_or_else(|_| panic!("{text} is not a registry code"));
            let status: i32 = row[1].parse().expect("C status");
            assert_eq!(number(code), status, "{text}");
            statuses.push(status);
        }
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            (1..=24).collect::<Vec<_>>(),
            "one row per ABI status"
        );
    }

    #[test]
    fn bounded_utf8_json_and_panic_fallback_remain_valid() {
        set(&Error::new(ErrorCode::EInvalidDocument, "é".repeat(600)));
        assert_eq!(snapshot()["message"].as_str().unwrap().len(), 1024);
        assert_eq!(boundary(|| panic!("injected boundary panic")), 23);
        assert_eq!(snapshot()["code"], "E_INTERNAL");
        assert_eq!(snapshot()["message"], "FFI operation panicked");
        assert_eq!(
            boundary(|| Err(Error::new(ErrorCode::EMediaEmpty, "empty"))),
            1
        );
        assert_eq!(snapshot()["code"], "E_MEDIA_EMPTY");
    }
    pub(super) struct TeardownProbe {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        flags: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Drop for TeardownProbe {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let inaccessible = LAST.try_with(|_| ()).is_err();
            let result = boundary(|| panic!("injected teardown panic"));
            self.flags.store(
                usize::from(result == 23)
                    | (usize::from(inaccessible) << 1)
                    | (usize::from(pointer() == FALLBACK.as_ptr()) << 2),
                Ordering::SeqCst,
            );
        }
    }
    #[test]
    fn exports_during_tls_teardown_use_static_fallback() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let flags = Arc::new(AtomicUsize::new(0));
        let probe = TeardownProbe {
            calls: calls.clone(),
            flags: flags.clone(),
        };
        std::thread::spawn(move || {
            // The probe is destroyed as part of LAST itself: no assumption about
            // destructor ordering between distinct thread-local keys is needed.
            LAST.with(|last| *last.borrow_mut() = Last::Teardown(probe));
        })
        .join()
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            flags.load(Ordering::SeqCst),
            7,
            "status23=1, TLS inaccessible=2, canonical static fallback=4"
        );
    }
    #[test]
    fn panic_payload_destructor_cannot_escape_the_boundary() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Explosive;
        impl Drop for Explosive {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::SeqCst);
                std::panic::panic_any(Explosive);
            }
        }
        let result = std::panic::catch_unwind(|| boundary(|| std::panic::panic_any(Explosive)));
        assert_eq!(result.unwrap(), 23);
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
        assert_eq!(snapshot()["code"], "E_INTERNAL");
    }
}
