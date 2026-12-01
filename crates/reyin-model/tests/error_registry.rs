//! The error-code registry of the batch automation plans (architecture
//! section 7) matches `ErrorCode` (spec MODEL-1, test `limits::registry_matches_specs`).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;

use reyin_model::ErrorCode;

/// Codes that existed before the batch work (not listed in the registry).
const EXISTING: [ErrorCode; 23] = [
    ErrorCode::EMediaEmpty,
    ErrorCode::ECoverOpen,
    ErrorCode::ERibbonOut,
    ErrorCode::EPrinterOffline,
    ErrorCode::EPrinterNotFound,
    ErrorCode::EJobNotFound,
    ErrorCode::ETransportTimeout,
    ErrorCode::ETransportGone,
    ErrorCode::ETransportBusy,
    ErrorCode::ETransportPipe,
    ErrorCode::EPermissionRequired,
    ErrorCode::EUnsupportedOption,
    ErrorCode::EUnsupportedFormat,
    ErrorCode::EInvalidDocument,
    ErrorCode::EDocumentTooLarge,
    ErrorCode::EQrDoesNotFit,
    ErrorCode::EQrVerifyFailed,
    ErrorCode::EProfileNotFound,
    ErrorCode::EDriverNotFound,
    ErrorCode::EJournal,
    ErrorCode::ESync,
    ErrorCode::EAuth,
    ErrorCode::EInternal,
];

/// The codes MODEL-1 adds.
const ADDED: [ErrorCode; 15] = [
    ErrorCode::EBatchState,
    ErrorCode::EBatchNotFound,
    ErrorCode::EBatchPlanExpired,
    ErrorCode::EBatchIdempotencyConflict,
    ErrorCode::EHookRejected,
    ErrorCode::EHookDuplicate,
    ErrorCode::EFlowInvalid,
    ErrorCode::EFlowLimit,
    ErrorCode::EApiParams,
    ErrorCode::EApiNotAllowed,
    ErrorCode::EHookConfig,
    ErrorCode::EEgressDenied,
    ErrorCode::EUpstreamUnavailable,
    ErrorCode::EUpstreamRejected,
    ErrorCode::ESecret,
];

/// The code the channel policy adds (spec BND-6). It is not yet in architecture
/// section 7 of the plans in this tree; once the channel spec lands there, move it
/// into `ADDED`.
const CHANNEL: [ErrorCode; 1] = [ErrorCode::EInsecureChannel];

fn tokens(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut found = BTreeSet::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary && bytes[i] == b'E' && bytes[i + 1] == b'_' && bytes[i + 2].is_ascii_uppercase()
        {
            let end = bytes[i..]
                .iter()
                .position(|b| !(b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_'))
                .map_or(bytes.len(), |n| i + n);
            found.insert(text[i..end].trim_end_matches('_').to_owned());
            i = end;
        } else {
            i += 1;
        }
    }
    found
}

#[test]
fn registry_matches_specs() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/batch-automation");
    if !docs.is_dir() {
        // Built from a packaged crate: the plans are not part of the package.
        return;
    }
    let architecture = std::fs::read_to_string(docs.join("architecture.md")).unwrap();
    let start = architecture
        .find("## 7. Limits and error-code registry")
        .expect("architecture section 7");
    let end = architecture[start..]
        .find("\n## 8.")
        .map_or(architecture.len(), |n| start + n);
    let registry = tokens(&architecture[start..end]);

    // Every code MODEL-1 adds is in the registry, and the registry names no
    // code that is neither existing nor added.
    let existing: BTreeSet<&str> = EXISTING.iter().map(|c| c.as_str()).collect();
    let added: BTreeSet<&str> = ADDED.iter().map(|c| c.as_str()).collect();
    let channel: BTreeSet<&str> = CHANNEL.iter().map(|c| c.as_str()).collect();
    for code in &added {
        assert!(
            registry.contains(*code),
            "{code} missing from architecture section 7"
        );
    }
    for code in &registry {
        assert!(
            existing.contains(code.as_str())
                || added.contains(code.as_str())
                || channel.contains(code.as_str()),
            "architecture section 7 names unknown {code}"
        );
    }

    // Every E_ string in every plan is a real code; every new one is in the registry.
    let mut seen = BTreeSet::new();
    for entry in std::fs::read_dir(&docs).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "md") {
            seen.extend(tokens(&std::fs::read_to_string(&path).unwrap()));
        }
    }
    // The five format and protocol documents moved to docs/standards (F1 to F5).
    for name in [
        "tabular-input-formats.md",
        "mapping-preset-format.md",
        "flow-file-format.md",
        "webhook-delivery.md",
        "control-api.md",
    ] {
        let path = docs.join("../standards").join(name);
        seen.extend(tokens(&std::fs::read_to_string(&path).unwrap()));
    }
    assert!(!seen.is_empty());
    for code in &seen {
        assert!(
            existing.contains(code.as_str())
                || added.contains(code.as_str())
                || channel.contains(code.as_str()),
            "a plan names {code}, which is not an ErrorCode"
        );
        if added.contains(code.as_str()) {
            assert!(
                registry.contains(code),
                "{code} appears in a plan but not in architecture section 7"
            );
        }
    }
}
