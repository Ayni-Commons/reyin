//! Run-time encoding of values that become part of a request address, and the re-check of
//! the final address.
//!
//! A value interpolated into `http_request.path` is percent-encoded as one path segment, and
//! a value in `query` as one query value. Only the unreserved characters (letters, digits,
//! `-`, `.`, `_`, `~`) stay as they are; every other byte, including `/`, `?`, `#`, `@`,
//! `%`, `;`, `\`, space and all non-ASCII bytes, becomes `%XX`. The path rules of the file
//! format then run again on the final text ([`check_final_path`]); they refuse a `..` or `.`
//! segment, an empty segment, a double-encoded `%25` and the escapes `%2e`, `%2f`, `%5c`,
//! `%00`, `%23`, `%3f`, `%40`. So a hostile value (`../x?y#z`, `%2e%2e`, `a/b`, `@h`) either
//! stays inside its own segment as harmless text or is refused as [`EvalError::Policy`]: it
//! never changes which endpoint is called. Encoded slashes are refused, not passed on,
//! because some servers decode `%2f` before they resolve dots.
//!
//! The host's own address check (`check_url`: allow-list, address class) still runs on the
//! final URL afterwards; this module cannot know the host.

use serde_json::{Map, Value};

use super::error::EvalError;
use super::interpolate::{Budget, Mode, render};
use crate::limits;
use crate::validate::path_text_ok;

/// Percent-encodes `text` as one URL component: everything except letters, digits and
/// `-` `.` `_` `~` becomes `%XX` per UTF-8 byte (uppercase hex).
///
/// ```
/// assert_eq!(reyin_flow::lang::percent_encode("../x?y#z"), "..%2Fx%3Fy%23z");
/// assert_eq!(reyin_flow::lang::percent_encode("a b"), "a%20b");
/// ```
#[must_use]
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(encoded_len(text));
    push_encoded(&mut out, text);
    out
}

/// The length of [`percent_encode`]`(text)`, without building it.
#[must_use]
pub fn encoded_len(text: &str) -> usize {
    text.bytes()
        .map(|b| if is_unreserved(b) { 1 } else { 3 })
        .sum()
}

pub(crate) fn push_encoded(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in text.bytes() {
        if is_unreserved(b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 15)]));
        }
    }
}

const fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Whether a value that is about to enter an address holds a character that has no place
/// there: a control character, a bidirectional or zero-width mark, or a byte order mark.
pub(crate) fn has_unsafe_char(text: &str) -> bool {
    text.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{00AD}' | '\u{FEFF}')
            || ('\u{E0000}'..='\u{E007F}').contains(&c)
    })
}

/// The path rules of the file format, run on the final path text: it starts with one `/`,
/// holds only RFC 3986 path characters and `%XX` escapes, and has no `//`, no `..`, no
/// `.` segment, no `://`, no `%25` and none of the escapes `%2e` `%2f` `%5c` `%00` `%23`
/// `%3f` `%40` in any case.
///
/// # Errors
///
/// [`EvalError::Policy`].
pub fn check_final_path(path: &str) -> Result<(), EvalError> {
    let lower = path.to_ascii_lowercase();
    let bad = path.len() > limits::MAX_PARAM_STRING_BYTES
        || !path.starts_with('/')
        || path.contains("//")
        || path.contains("..")
        || path.contains("://")
        || path.split('/').any(|s| s == ".")
        || !path_text_ok(path, true)
        || ["%2e", "%2f", "%5c", "%00", "%23", "%3f", "%40"]
            .iter()
            .any(|e| lower.contains(e));
    if bad { Err(EvalError::Policy) } else { Ok(()) }
}

/// The final query text must be made of unreserved characters, `%XX` escapes, `=` and `&`
/// only (what [`percent_encode`] and the joiner produce), so nothing can end the query or
/// start a fragment.
fn check_final_query(q: &str) -> Result<(), EvalError> {
    let b = q.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let ok = matches!((b.get(i + 1), b.get(i + 2)),
                    (Some(h), Some(l)) if h.is_ascii_hexdigit() && l.is_ascii_hexdigit());
                if !ok {
                    return Err(EvalError::Policy);
                }
                i += 3;
            }
            c if is_unreserved(c) || c == b'=' || c == b'&' => i += 1,
            _ => return Err(EvalError::Policy),
        }
    }
    Ok(())
}

/// The request address of an `http_request` step after interpolation: an encoded path and
/// encoded query pairs. Both have passed the final re-check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestTarget {
    path: String,
    query: Vec<(String, String)>,
}

impl RequestTarget {
    /// The path, starting with `/`, already percent-encoded. Do not encode it again.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The query pairs, key and value both already percent-encoded.
    #[must_use]
    pub fn query(&self) -> &[(String, String)] {
        &self.query
    }

    /// The query text `k=v&k=v` (empty when there is no query), already encoded.
    #[must_use]
    pub fn query_string(&self) -> String {
        let mut s = String::new();
        for (i, (k, v)) in self.query.iter().enumerate() {
            if i > 0 {
                s.push('&');
            }
            s.push_str(k);
            s.push('=');
            s.push_str(v);
        }
        s
    }
}

/// Renders `path` and `query` of an `http_request` step: placeholder values (and `??`
/// defaults, which count as values) go into the path as one encoded segment each and into
/// query values as encoded text; literal path text is kept as written. Then
/// [`check_final_path`] and the query check run on the result.
///
/// # Errors
///
/// [`EvalError::MissingValue`], [`EvalError::NotScalar`], [`EvalError::TooLarge`],
/// [`EvalError::BadTemplate`] and [`EvalError::Policy`]. Not retryable.
pub fn render_target(
    path_template: &str,
    query: Option<&Map<String, Value>>,
    cx: &dyn super::Context,
) -> Result<RequestTarget, EvalError> {
    let mut budget = Budget::step();
    render_target_with(path_template, query, cx, &mut budget)
}

pub(crate) fn render_target_with(
    path_template: &str,
    query: Option<&Map<String, Value>>,
    cx: &dyn super::Context,
    budget: &mut Budget,
) -> Result<RequestTarget, EvalError> {
    let path = match render(path_template, cx, Mode::Segment, budget)? {
        Value::String(s) => s,
        _ => return Err(EvalError::BadTemplate),
    };
    check_final_path(&path)?;
    let mut pairs = Vec::new();
    for (k, v) in query.into_iter().flatten() {
        let text = match v {
            Value::String(t) => match render(t, cx, Mode::Text, budget)? {
                Value::String(s) => s,
                _ => return Err(EvalError::BadTemplate),
            },
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => return Err(EvalError::NotScalar),
        };
        if has_unsafe_char(&text) {
            return Err(EvalError::Policy);
        }
        budget.take(encoded_len(&text).saturating_add(encoded_len(k)))?;
        pairs.push((percent_encode(k), percent_encode(&text)));
    }
    let target = RequestTarget { path, query: pairs };
    check_final_query(&target.query_string())?;
    Ok(target)
}
