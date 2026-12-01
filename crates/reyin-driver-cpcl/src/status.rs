//! SGD (`! U1 getvar "name"`) quoted-string reply parsers for status and probe.

use reyin_model::Error;
use reyin_model::driver::{Identity, StatusParse};
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};

/// Extract the value of a quoted SGD reply: the bytes between the first `"`
/// and the next `"`. Trailing bytes after the closing quote (CR LF) are
/// ignored. Returns `None` when no complete quoted value is present; callers
/// map that to [`StatusParse::NeedMore`] (status) or "not this device" (probe).
fn quoted_value(reply: &[u8]) -> Option<&[u8]> {
    let open = reply.iter().position(|b| *b == b'"')?;
    let rest = &reply[open + 1..];
    let close = rest.iter().position(|b| *b == b'"')?;
    Some(&rest[..close])
}

/// Parse an SGD `getvar` reply for the driver's status query
/// (`! U1 getvar "device.status"`). The same parser accepts the
/// model-appropriate keys `head.latch` and `media.status`, so a profile
/// that documents different SGD names can still use it; the value mapping is:
///
/// - `""` (key unsupported by the firmware) and `ok` / `ready` / `0`: idle;
/// - `out` (media status): stopped, [`StateReason::MediaEmpty`] + `MediaNeeded`;
/// - `open` (head latch): stopped, [`StateReason::CoverOpen`];
/// - anything else: stopped, [`StateReason::Other`] with the raw value, so an
///   unrecognised fault never reports a healthy printer.
pub(crate) fn parse_status(reply: &[u8]) -> Result<StatusParse, Error> {
    let Some(value) = quoted_value(reply) else {
        return if reply.is_empty() {
            Ok(StatusParse::NeedMore)
        } else {
            Err(Error::new(
                reyin_model::ErrorCode::ETransportPipe,
                "cpcl status reply is not a quoted SGD value",
            ))
        };
    };
    let value = String::from_utf8_lossy(value);
    let value = value.trim();
    let mut status = PrinterStatus::idle();
    match value.to_ascii_lowercase().as_str() {
        "" | "ok" | "ready" | "0" => {}
        "out" => {
            status.state = PrinterState::Stopped;
            status.reasons.insert(StateReason::MediaEmpty);
            status.reasons.insert(StateReason::MediaNeeded);
        }
        "open" => {
            status.state = PrinterState::Stopped;
            status.reasons.insert(StateReason::CoverOpen);
        }
        other => {
            status.state = PrinterState::Stopped;
            status
                .reasons
                .insert(StateReason::Other(format!("cpcl-status-{other}")));
        }
    }
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

/// Parse an SGD `getvar` reply for the probe query
/// (`! U1 getvar "device.languages"`). The printer speaks CPCL when the
/// value contains `cpcl` or `line_print` (case-insensitive, as firmware
/// replies vary in case). Returns `None` for anything else so a random byte
/// stream (or a non-CPCL device) is never misidentified; the model name is
/// deliberately left to the profile because the single-probe contract sends
/// only the languages query.
pub(crate) fn parse_probe(reply: &[u8]) -> Option<Identity> {
    let value = quoted_value(reply)?;
    let value = String::from_utf8_lossy(value).to_ascii_lowercase();
    if value.contains("cpcl") || value.contains("line_print") {
        Some(Identity {
            model: None,
            firmware: None,
            serial: None,
            dpi: None,
        })
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn complete(reply: &[u8]) -> PrinterStatus {
        match parse_status(reply) {
            Ok(StatusParse::Complete(s)) => s,
            other => panic!("expected a complete status, got {other:?}"),
        }
    }

    #[test]
    fn empty_and_unquoted_replies_need_more_or_error() {
        assert_eq!(parse_status(b"").ok(), Some(StatusParse::NeedMore));
        assert!(parse_status(b"\r\n").is_err());
        assert!(parse_status(b"ok\r\n").is_err());
    }

    #[test]
    fn open_quote_without_close_needs_more_or_errors() {
        // A lone quote is an unfinished quoted value; treated as an error
        // only when nothing else is present, otherwise NeedMore is wrong —
        // the framing layer never delivers this, but the parser stays total.
        assert!(parse_status(b"\"").is_err());
    }

    #[test]
    fn supported_key_with_empty_value_is_idle() {
        // Firmware without `device.status` answers `""`; not a fault.
        let s = complete(b"\"\"\r\n");
        assert_eq!(s.state, PrinterState::Idle);
        assert!(s.reasons.is_empty());
        assert!(s.raw.is_some());
    }

    #[test]
    fn ok_ready_and_zero_are_idle() {
        for reply in [
            b"\"ok\"\r\n".as_slice(),
            b"\"ready\"\r\n",
            b"\"0\"\r\n",
            b"\"OK\"\r\n",
        ] {
            let s = complete(reply);
            assert_eq!(s.state, PrinterState::Idle, "{reply:?}");
            assert!(s.reasons.is_empty(), "{reply:?}");
        }
    }

    #[test]
    fn media_out_stops_with_media_reasons() {
        let s = complete(b"\"out\"\r\n");
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
        assert!(s.reasons.contains(&StateReason::MediaNeeded));
    }

    #[test]
    fn head_open_stops_with_cover_open() {
        let s = complete(b"\"open\"\r\n");
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::CoverOpen));
    }

    #[test]
    fn unknown_values_stop_with_the_raw_keyword() {
        let s = complete(b"\"ribbon-out\"\r\n");
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(
            s.reasons
                .contains(&StateReason::Other("cpcl-status-ribbon-out".into()))
        );
    }

    #[test]
    fn trailing_bytes_after_the_quote_are_ignored() {
        let s = complete(b"\"ok\"\r\n\"second\"\r\n");
        assert_eq!(s.state, PrinterState::Idle);
    }

    #[test]
    fn probe_accepts_cpcl_and_line_print_languages() {
        for reply in [
            b"\"CPCL\"\r\n".as_slice(),
            b"\"line_print,cpcl\"\r\n",
            b"\"CPCL,ZPL\"\r\n",
            b"\"Line_Print\"\r\n",
        ] {
            let id = parse_probe(reply).unwrap_or_else(|| panic!("{reply:?}"));
            assert_eq!(id.model, None);
            assert_eq!(id.firmware, None);
            assert_eq!(id.serial, None);
            assert_eq!(id.dpi, None);
        }
    }

    #[test]
    fn probe_rejects_garbage() {
        assert_eq!(parse_probe(b""), None);
        assert_eq!(parse_probe(b"\"\"\r\n"), None);
        assert_eq!(parse_probe(b"\"zpl\"\r\n"), None);
        assert_eq!(parse_probe(b"CPCL\r\n"), None);
        assert_eq!(parse_probe(b"\"\xFF\xFE\"\r\n"), None);
    }
}
