//! Overwriting record values before they are freed (secret batches).
//!
//! This is best effort and says so: it clears the string buffers this crate owns. It cannot
//! reach copies the allocator moved earlier (a `String` that grew), copies a caller made, or
//! pages the operating system swapped out.

use reyin_data::Record;
use serde_json::Value;
use zeroize::Zeroize as _;

/// Overwrite every string in `value` with zeros, then empty it.
pub(crate) fn wipe_value(value: &mut Value) {
    match value {
        Value::String(s) => s.zeroize(),
        // A number cannot be overwritten in place; replacing it drops the stored value.
        Value::Number(_) | Value::Bool(_) => *value = Value::Null,
        Value::Array(items) => items.iter_mut().for_each(wipe_value),
        Value::Object(map) => map.values_mut().for_each(wipe_value),
        _ => {}
    }
}

/// Overwrite every value of `record`.
pub(crate) fn wipe_record(record: &mut Record) {
    record.values_mut().for_each(wipe_value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wipes_nested_strings() {
        let mut r = Record::new();
        r.insert("a".into(), Value::String("hunter2".into()));
        r.insert("b".into(), serde_json::json!(["x", {"c": "y"}, 3]));
        wipe_record(&mut r);
        assert_eq!(r["a"], Value::String(String::new()));
        assert_eq!(r["b"], serde_json::json!(["", {"c": ""}, null]));
    }
}
