//! Deterministic CBOR and strict decoding for signed connector messages.

use ciborium::Value;

/// Encoding or decoding failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// Value could not be encoded.
    #[error("CBOR encode: {0}")]
    Encode(String),
    /// Value could not be decoded.
    #[error("CBOR decode: {0}")]
    Decode(String),
    /// Duplicate map key.
    #[error("duplicate map key")]
    DuplicateKey,
    /// Input was not canonical deterministic CBOR.
    #[error("non-canonical CBOR")]
    NonCanonical,
    /// A decoded structure was well-formed CBOR but not convertible.
    #[error("not convertible: {0}")]
    NotConvertible(String),
}

/// Encode a value with deterministic map ordering.
///
/// Duplicate map keys are refused at any depth, keys included.
pub fn encode(value: &Value) -> Result<Vec<u8>, CodecError> {
    write(&normalize(value)?)
}

/// Plain CBOR serialization, no reordering.
fn write(value: &Value) -> Result<Vec<u8>, CodecError> {
    let mut bytes = Vec::new();
    ciborium::ser::into_writer(value, &mut bytes)
        .map_err(|error| CodecError::Encode(error.to_string()))?;
    Ok(bytes)
}

/// Decode bytes, reject duplicates and anything that does not re-encode identically.
pub fn decode_strict(bytes: &[u8]) -> Result<Value, CodecError> {
    let value: Value =
        ciborium::de::from_reader(bytes).map_err(|error| CodecError::Decode(error.to_string()))?;
    if encode(&value)?.as_slice() != bytes {
        return Err(CodecError::NonCanonical);
    }
    Ok(value)
}

/// Canonical signed bytes for a label and value: deterministic CBOR of [label, value].
pub fn canonical(label: &str, value: Value) -> Result<Vec<u8>, CodecError> {
    encode(&Value::Array(vec![Value::Text(label.to_string()), value]))
}

/// Convert a JSON value from a serde-serialized model type to CBOR.
///
/// Only the JSON data model is accepted; floating point numbers are rejected
/// because the wire format carries integers only.
pub fn json_to_value(json: &serde_json::Value) -> Result<Value, CodecError> {
    Ok(match json {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(flag) => Value::Bool(*flag),
        serde_json::Value::String(text) => Value::Text(text.clone()),
        serde_json::Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Value::Integer(value.into())
            } else if let Some(value) = number.as_u64() {
                Value::Integer(value.into())
            } else {
                return Err(CodecError::NotConvertible(
                    "floating point JSON number".into(),
                ));
            }
        }
        serde_json::Value::Array(items) => {
            let mut converted = Vec::with_capacity(items.len());
            for item in items {
                converted.push(json_to_value(item)?);
            }
            Value::Array(converted)
        }
        serde_json::Value::Object(map) => {
            let mut converted = Vec::with_capacity(map.len());
            for (key, item) in map {
                converted.push((Value::Text(key.clone()), json_to_value(item)?));
            }
            Value::Map(converted)
        }
    })
}

/// The entries of a CBOR map, or None when the value is not a map.
pub fn map_entries(value: &Value) -> Option<&[(Value, Value)]> {
    match value {
        Value::Map(entries) => Some(entries),
        _ => None,
    }
}

/// One field of a CBOR map by text key.
pub fn field<'a>(map: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    map.iter()
        .find(|(candidate, _)| matches!(candidate, Value::Text(text) if text == key))
        .map(|(_, value)| value)
}

/// A text value.
pub fn as_text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text) => Some(text),
        _ => None,
    }
}

/// A text value with a byte-length bound for untrusted input.
pub fn bounded_text(value: &Value, max: usize) -> Option<String> {
    let text = as_text(value)?;
    if text.len() > max {
        return None;
    }
    Some(text.to_string())
}

/// A byte string value.
pub fn as_bytes(value: &Value) -> Option<&[u8]> {
    match value {
        Value::Bytes(bytes) => Some(bytes),
        _ => None,
    }
}

/// A byte string of a fixed length.
pub fn fixed_bytes<const N: usize>(value: &Value) -> Option<[u8; N]> {
    let bytes = as_bytes(value)?;
    if bytes.len() != N {
        return None;
    }
    bytes.try_into().ok()
}

/// A non-negative integer value.
pub fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Integer(integer) => u64::try_from(*integer).ok(),
        _ => None,
    }
}

/// A small non-negative integer value.
pub fn as_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Integer(integer) => u32::try_from(*integer).ok(),
        _ => None,
    }
}

/// A signed integer value.
pub fn as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Integer(integer) => i64::try_from(*integer).ok(),
        _ => None,
    }
}

/// A boolean value.
pub fn as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        _ => None,
    }
}

/// An array value.
pub fn as_array(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        _ => None,
    }
}

/// Copy of `value` with every map sorted by the encoded bytes of its keys.
///
/// Each key is normalized and encoded once, before the sort (fuzz F-1: encoding
/// inside the comparator re-encoded nested key maps on every comparison, which
/// grew exponentially with nesting). The work is now the size of the value
/// times its nesting depth, and the decoder's recursion limit bounds the depth.
/// Equal encoded keys are adjacent after the sort, so duplicates are refused here.
fn normalize(value: &Value) -> Result<Value, CodecError> {
    Ok(match value {
        Value::Map(entries) => {
            let mut keyed = entries
                .iter()
                .map(|(key, value)| {
                    let key = normalize(key)?;
                    Ok((write(&key)?, key, normalize(value)?))
                })
                .collect::<Result<Vec<_>, CodecError>>()?;
            keyed.sort_by(|left, right| left.0.cmp(&right.0));
            if keyed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return Err(CodecError::DuplicateKey);
            }
            Value::Map(
                keyed
                    .into_iter()
                    .map(|(_, key, value)| (key, value))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect::<Result<_, _>>()?),
        Value::Tag(tag, inner) => Value::Tag(*tag, Box::new(normalize(inner)?)),
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn canonical_map_order_is_independent_of_insertion_order() {
        let a = Value::Map(vec![
            (Value::Text("b".into()), Value::Integer(2.into())),
            (Value::Text("a".into()), Value::Integer(1.into())),
        ]);
        let b = Value::Map(vec![
            (Value::Text("a".into()), Value::Integer(1.into())),
            (Value::Text("b".into()), Value::Integer(2.into())),
        ]);
        assert_eq!(encode(&a).unwrap(), encode(&b).unwrap());
    }

    #[test]
    fn strict_decode_rejects_trailing_duplicates_and_noncanonical() {
        let encoded = canonical(
            "reyin connect cert v1",
            Value::Map(vec![(
                Value::Text("role".into()),
                Value::Text("signing".into()),
            )]),
        )
        .unwrap();
        assert!(decode_strict(&encoded).is_ok());

        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_strict(&trailing).is_err());

        let duplicate = Value::Map(vec![
            (Value::Text("a".into()), Value::Integer(1.into())),
            (Value::Text("a".into()), Value::Integer(2.into())),
        ]);
        let mut raw = Vec::new();
        ciborium::ser::into_writer(&duplicate, &mut raw).unwrap();
        assert_eq!(decode_strict(&raw), Err(CodecError::DuplicateKey));
    }

    #[test]
    fn nested_map_keys_encode_without_exponential_work() {
        // Each level is a map keyed by the previous level and by an integer:
        // re-encoding keys inside the sort comparator doubled the work per level.
        let mut value = Value::Integer(0.into());
        for level in 1..=100 {
            value = Value::Map(vec![
                (value, Value::Null),
                (Value::Integer(level.into()), Value::Null),
            ]);
        }
        let started = std::time::Instant::now();
        let encoded = encode(&value).unwrap();
        assert_eq!(encode(&decode_strict(&encoded).unwrap()).unwrap(), encoded);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn encode_refuses_duplicate_keys_inside_a_key() {
        let inner = Value::Map(vec![
            (Value::Text("a".into()), Value::Null),
            (Value::Text("a".into()), Value::Null),
        ]);
        let outer = Value::Map(vec![(inner, Value::Null)]);
        assert_eq!(encode(&outer), Err(CodecError::DuplicateKey));
    }

    #[test]
    fn json_conversion_keeps_integer_object_shape_and_rejects_floats() {
        let json = serde_json::json!({
            "state": "idle",
            "labels": 3u64,
            "nested": [true, null, {"x": -2}],
        });
        let value = json_to_value(&json).unwrap();
        let round_trip: serde_json::Value =
            ciborium::de::from_reader(encode(&value).unwrap().as_slice()).unwrap();
        assert_eq!(round_trip["state"], serde_json::json!("idle"));
        assert_eq!(round_trip["labels"], serde_json::json!(3));
        assert_eq!(
            round_trip["nested"],
            serde_json::json!([true, null, {"x": -2}])
        );
        let float = serde_json::json!({"f": 1.5});
        assert!(matches!(
            json_to_value(&float),
            Err(CodecError::NotConvertible(_))
        ));
    }

    #[test]
    fn accessors_reject_wrong_types_and_bound_text() {
        let value = Value::Map(vec![
            (Value::Text("id".into()), Value::Text("abc".into())),
            (Value::Text("n".into()), Value::Integer(7.into())),
            (Value::Text("flag".into()), Value::Bool(true)),
        ]);
        let entries = map_entries(&value).unwrap();
        assert_eq!(field(entries, "id").and_then(as_text), Some("abc"));
        assert_eq!(field(entries, "n").and_then(as_u64), Some(7));
        assert_eq!(field(entries, "flag").and_then(as_bool), Some(true));
        assert_eq!(field(entries, "n").and_then(as_text), None);
        assert_eq!(bounded_text(&Value::Text("abc".into()), 2), None);
        assert_eq!(fixed_bytes::<2>(&Value::Bytes(vec![1, 2, 3])), None);
    }
}
