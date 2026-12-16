//! JSON output, human error messages and the exit-code contract.

use std::io::Write as _;
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::Global;

/// Print one JSON document (the `--json` machine output).
pub(crate) fn json_document(value: &Value) {
    write_lines(&[serde_json::to_string(value).unwrap_or_default()]);
}

/// Write lines to stdout.
pub(crate) fn write_lines(lines: &[String]) {
    for line in lines {
        write_text(&format!("{line}\n"));
    }
}

/// The one place the CLI writes to stdout. A closed pipe (`| head`) ends the process at once with
/// status 0, so a follow or watch loop cannot keep running into nothing (`println!` would have
/// panicked). Any other write error is reported and exits with 1.
pub(crate) fn write_text(text: &str) {
    if let Err(e) = std::io::stdout().lock().write_all(text.as_bytes()) {
        let (code, message) = write_failure(&e);
        if let Some(message) = message {
            eprintln!("{message}");
        }
        std::process::exit(code);
    }
}

/// The exit status and message for a failed stdout write.
fn write_failure(e: &std::io::Error) -> (i32, Option<String>) {
    if e.kind() == std::io::ErrorKind::BrokenPipe {
        (0, None)
    } else {
        (1, Some(format!("reyin: cannot write the output: {e}")))
    }
}

/// `println!` for command output: goes through [`write_text`].
macro_rules! outln {
    ($($arg:tt)*) => { $crate::output::write_text(&format!("{}\n", format_args!($($arg)*))) };
}

/// `print!` for command output: goes through [`write_text`].
macro_rules! out {
    ($($arg:tt)*) => { $crate::output::write_text(&format!($($arg)*)) };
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
    fn a_closed_pipe_ends_quietly_and_any_other_write_error_exits_one() {
        let pipe = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        assert_eq!(write_failure(&pipe), (0, None));
        let full = std::io::Error::other("no space");
        let (code, message) = write_failure(&full);
        assert_eq!(code, 1);
        let message = message.unwrap_or_default();
        assert!(message.contains("cannot write the output: no space"));
    }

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
