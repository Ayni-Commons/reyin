//! JSON output, human error messages and the exit-code contract.

use std::process::ExitCode;

use serde_json::{Value, json};

use crate::Global;

/// Print one JSON document (the `--json` machine output).
pub(crate) fn json_document(value: &Value) {
    println!("{}", serde_json::to_string(value).unwrap_or_default());
}

/// The JSON shape of an error: `{"error": {"code": <exit code>, "kind": ..., "message": ...}}`.
pub(crate) fn error_value(error: &reyin::Error) -> Value {
    json!({
        "error": {
            "code": code_for(&error.code),
            "kind": format!("{:?}", error.code),
            "message": error.message,
        }
    })
}

/// Report an error from a command: JSON for `--json`, one line on stderr otherwise.
pub(crate) fn report(global: &Global, error: &reyin::Error) -> ExitCode {
    if global.json {
        json_document(&error_value(error));
    } else {
        eprintln!("reyin: {}", error.message);
    }
    ExitCode::from(code_for(&error.code))
}

/// A usage error (exit 1): a bad argument or an unsupported request.
pub(crate) fn usage(json: bool, message: &str) -> ExitCode {
    cli_error(json, message, 1)
}

/// No printer or job matched (exit 2).
pub(crate) fn not_found(json: bool) -> ExitCode {
    cli_error(json, "printer or job not found", 2)
}

/// A CLI-level error that is not a `reyin::Error`.
pub(crate) fn cli_error(json: bool, message: &str, code: u8) -> ExitCode {
    if json {
        json_document(&json!({
            "error": {"code": code, "kind": "CLI", "message": message}
        }));
    } else {
        eprintln!("reyin: {message}");
    }
    ExitCode::from(code)
}

/// Map a typed error code to the documented process exit code.
pub(crate) fn code_for(code: &reyin::ErrorCode) -> u8 {
    use reyin::ErrorCode::*;
    match code {
        EMediaEmpty => 4,
        EPrinterOffline | ETransportTimeout | ETransportGone | ETransportBusy | ETransportPipe
        | EPermissionRequired => 5,
        EQrDoesNotFit | EQrVerifyFailed => 6,
        EPrinterNotFound | EJobNotFound | EBatchNotFound => 2,
        EUnsupportedOption
        | EUnsupportedFormat
        | EInvalidDocument
        | EDocumentTooLarge
        | EBatchState
        | EBatchIdempotencyConflict
        | EBatchPlanExpired => 1,
        _ => 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_exit_class_is_mapped() {
        use reyin::ErrorCode::*;
        assert_eq!(code_for(&EMediaEmpty), 4);
        for code in [
            EPrinterOffline,
            ETransportTimeout,
            ETransportGone,
            ETransportBusy,
            ETransportPipe,
            EPermissionRequired,
        ] {
            assert_eq!(code_for(&code), 5, "{code:?}");
        }
        assert_eq!(code_for(&EQrDoesNotFit), 6);
        assert_eq!(code_for(&EQrVerifyFailed), 6);
        assert_eq!(code_for(&EPrinterNotFound), 2);
        assert_eq!(code_for(&EJobNotFound), 2);
        for code in [
            EUnsupportedOption,
            EUnsupportedFormat,
            EInvalidDocument,
            EDocumentTooLarge,
        ] {
            assert_eq!(code_for(&code), 1, "{code:?}");
        }
        assert_eq!(code_for(&EInternal), 10);
    }
}
