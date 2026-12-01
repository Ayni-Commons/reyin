//! Strict params schemas (CA-04): a JSON object, known members only, the right types
//! and ranges, at most [`MAX_ISSUES`] issues, no caller text in the answer.

use serde_json::{Map, Value};

use super::error::{ApiError, Issue, MAX_ISSUES, sanitize_name};
use super::input::InputRef;

/// The type and bounds of one member.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// A string of at most this many bytes.
    Str(usize),
    /// An integer in the inclusive range.
    Int(i64, i64),
    /// A boolean.
    Bool,
    /// An object (the handler decodes it with its own strict type).
    Object,
    /// An array of at most this many items.
    Array(usize),
    /// An input reference: exactly one of `path` or `inline` (CA-08, section 4).
    InputRef,
    /// An opaque id with this prefix and 26 characters of lowercase base32.
    Id(&'static str),
}

/// One allowed member.
#[derive(Debug, Clone, Copy)]
pub struct Field {
    /// Member name.
    pub name: &'static str,
    /// Type and bounds.
    pub kind: Kind,
    /// Whether the member must be present.
    pub required: bool,
}

impl Field {
    /// A required member.
    #[must_use]
    pub const fn required(name: &'static str, kind: Kind) -> Self {
        Self {
            name,
            kind,
            required: true,
        }
    }

    /// An optional member.
    #[must_use]
    pub const fn optional(name: &'static str, kind: Kind) -> Self {
        Self {
            name,
            kind,
            required: false,
        }
    }
}

/// Alphabet of the ids: lowercase base32 in sort order.
pub(crate) const ID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// True for `prefix` plus 26 characters of the id alphabet.
#[must_use]
pub fn is_id(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.len() == 26 && rest.bytes().all(|b| ID_ALPHABET.contains(&b)))
}

/// Validate `params` against `fields` and return the object. Unknown members, wrong
/// types and out-of-range values give `-32602`.
///
/// # Errors
/// An [`ApiError`] with up to 20 issues.
pub fn validate(params: &Value, fields: &[Field]) -> Result<Map<String, Value>, ApiError> {
    let empty = Map::new();
    let object = match params {
        Value::Null => &empty,
        Value::Object(map) => map,
        _ => {
            return Err(ApiError::param(
                "params",
                "not_an_object",
                "params must be a JSON object",
            ));
        }
    };
    let mut issues: Vec<Issue> = Vec::new();
    let mut push = |path: &str, code: &'static str, message: &'static str| {
        if issues.len() < MAX_ISSUES {
            issues.push(Issue {
                path: sanitize_name(path),
                code,
                message,
            });
        }
    };
    for name in object.keys() {
        if !fields.iter().any(|f| f.name == name) {
            // The member name is caller text and is never echoed.
            push("?", "unknown_member", "unknown member");
        }
    }
    for field in fields {
        match object.get(field.name) {
            None if field.required => push(field.name, "missing", "required member is missing"),
            None => {}
            Some(value) => {
                if let Some((code, message)) = check(field.kind, value) {
                    push(field.name, code, message);
                }
            }
        }
    }
    if issues.is_empty() {
        Ok(object.clone())
    } else {
        Err(ApiError::params(issues))
    }
}

fn check(kind: Kind, value: &Value) -> Option<(&'static str, &'static str)> {
    match kind {
        Kind::Str(max) => match value.as_str() {
            Some(s) if s.len() <= max => None,
            Some(_) => Some(("too_long", "string is too long")),
            None => Some(("wrong_type", "expected a string")),
        },
        Kind::Int(lo, hi) => match value.as_i64() {
            Some(n) if (lo..=hi).contains(&n) => None,
            Some(_) => Some(("out_of_range", "number is out of range")),
            None => Some(("wrong_type", "expected an integer")),
        },
        Kind::Bool => (!value.is_boolean()).then_some(("wrong_type", "expected a boolean")),
        Kind::Object => (!value.is_object()).then_some(("wrong_type", "expected an object")),
        Kind::Array(max) => match value.as_array() {
            Some(a) if a.len() <= max => None,
            Some(_) => Some(("too_long", "array has too many items")),
            None => Some(("wrong_type", "expected an array")),
        },
        Kind::InputRef => InputRef::parse(value).err().map(|_| {
            (
                "invalid_input_ref",
                "expected exactly one of path or inline, within the limits",
            )
        }),
        Kind::Id(prefix) => match value.as_str() {
            Some(s) if is_id(s, prefix) => None,
            Some(_) => Some(("invalid_id", "not a valid id")),
            None => Some(("wrong_type", "expected a string")),
        },
    }
}
