//! The error map: a daemon error code becomes a facade error class, and text that came from
//! the daemon is cut and cleaned before it reaches a caller.
//!
//! Nothing here ever holds the token, a params value or a result body.

#![cfg_attr(not(unix), allow(dead_code))]

use reyin_model::{Error, ErrorCode};
use serde_json::Value;

/// The most characters of a daemon-supplied message that are kept.
pub(crate) const MAX_MESSAGE_CHARS: usize = 240;

/// The most validation findings of a daemon error that are kept.
const MAX_ISSUES_SHOWN: usize = 3;

/// A usage-class error: the request or the setup is not acceptable.
pub(crate) fn usage(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EUnsupportedOption, message)
}

/// A transport-class error: link, socket or permission problems.
pub(crate) fn transport(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::ETransportPipe, message)
}

/// An internal-class error: something that should have worked did not.
pub(crate) fn internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EInternal, message)
}

fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Make untrusted text safe to show on one line: controls and invisible format characters
/// are written as `\u{..}` and the result is cut to `max_chars` characters.
pub(crate) fn clean(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars * 2));
    let mut shown = 0;
    for c in text.chars() {
        let piece = if c.is_control() || invisible(c) {
            format!("\\u{{{:x}}}", u32::from(c))
        } else {
            c.to_string()
        };
        let width = piece.chars().count();
        if shown + width > max_chars {
            out.push_str("...");
            break;
        }
        shown += width;
        out.push_str(&piece);
    }
    out
}

/// Turn the `error` member of a reply into an [`Error`].
///
/// Not found shares the class of an unknown printer; a rejected request or a state conflict
/// is a usage-class answer; a busy or unavailable daemon is a transport-busy answer; the
/// rest is internal. The daemon's text is cleaned and cut: the socket is local, but its
/// answer is still input.
pub(crate) fn map_error(error: &Value) -> Error {
    let code = error["code"].as_i64().unwrap_or(0);
    let message = error["message"].as_str().unwrap_or("daemon error");
    let data = error.get("data");
    let mut text = format!("daemon: {message}");
    if let Some(detail) = data
        .and_then(|d| d["detail"].as_str())
        .filter(|d| !d.is_empty())
    {
        text.push_str(&format!(" ({detail})"));
    }
    if let Some(issues) = data.and_then(|d| d["issues"].as_array()) {
        let shown: Vec<String> = issues
            .iter()
            .take(MAX_ISSUES_SHOWN)
            .map(|i| {
                format!(
                    "{}: {}",
                    i["path"].as_str().unwrap_or("?"),
                    i["message"].as_str().unwrap_or("?")
                )
            })
            .collect();
        if !shown.is_empty() {
            text.push_str(&format!(" [{}]", shown.join("; ")));
        }
    }
    if let Some(ms) = data.and_then(|d| d["retry_after_ms"].as_u64()) {
        text.push_str(&format!("; retry in {ms} ms"));
    }
    let text = clean(&text, MAX_MESSAGE_CHARS);
    match code {
        -32001 => Error::new(ErrorCode::EPermissionRequired, text),
        -32002 | -32010 => Error::new(ErrorCode::EPrinterNotFound, text),
        -32601 | -32004 | -32602 | -32600 | -32700 | -32011 | -32013 | -32014 | -32050 | -32052
        | -32053 | -32054 | -32030 | -32031 | -32032 | -32033 | -32071 => usage(text),
        -32012 | -32015 | -32016 | -32017 | -32051 | -32070 => {
            Error::new(ErrorCode::ETransportBusy, text)
        }
        _ => Error::new(ErrorCode::EInternal, text),
    }
}

/// A refusal for a platform without Unix sockets.
#[cfg(not(unix))]
pub(crate) fn unsupported() -> Error {
    usage("needs a Unix control socket; named pipes are not implemented")
}
