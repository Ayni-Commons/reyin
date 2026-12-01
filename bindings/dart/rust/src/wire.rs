//! Small wire helpers shared by the boundary and the method dispatcher.

use base64::Engine as _;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{GlueError, GlueResult};

/// Maximum decoded bytes accepted from one call argument.
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum bytes returned by one call (rasters and PNG exports).
pub const MAX_OUTPUT_BYTES: usize = 96 * 1024 * 1024;

/// Encode bytes as standard base64 with padding.
pub fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decode standard base64, bounding the result before allocation.
pub fn b64_decode(text: &str, what: &str) -> GlueResult<Vec<u8>> {
    let max_encoded = MAX_INPUT_BYTES.saturating_mul(4) / 3 + 4;
    if text.len() > max_encoded {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            format!("{what} exceeds the {MAX_INPUT_BYTES}-byte limit"),
        ));
    }
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| GlueError::invalid(what))
}

/// Serialize a value into JSON.
pub fn to_value<T: Serialize>(value: &T) -> GlueResult<Value> {
    serde_json::to_value(value).map_err(GlueError::from)
}

/// Deserialize a JSON value, reporting a fixed description on failure.
pub fn from_value<T: DeserializeOwned>(value: Value, what: &str) -> GlueResult<T> {
    serde_json::from_value(value).map_err(|_| GlueError::invalid(what))
}

/// The call arguments as a JSON object.
pub fn arguments(value: Option<Value>) -> GlueResult<Map<String, Value>> {
    match value {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(GlueError::invalid("arguments")),
    }
}

/// Hex-encode bytes (lowercase).
pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// RFC 3339 text for a timestamp.
pub fn rfc3339(value: time::OffsetDateTime) -> String {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}
