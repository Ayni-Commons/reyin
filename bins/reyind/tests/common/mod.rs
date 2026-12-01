//! Shared by the automation test files: the approval step that follows an import.
//!
//! `flow.import` only holds a flow; `flow.approve_import` stores it. Tests that need
//! a stored flow call [`approve_import`] with the import reply instead of writing the call
//! out each time, so the hash and the revision always come from what the import showed.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use reyind::api::Dispatcher;
use serde_json::{Value, json};

/// `flow.approve_import` for the flow an import reply (`result`) describes, with the same
/// `bindings` the import was given and `confirm: true`. Returns the whole reply (a result or
/// an error), so a test can also assert a refusal.
pub async fn approve_import(
    d: &Dispatcher,
    imported: &Value,
    bindings: &Value,
    key: &str,
) -> Value {
    d.call(
        &json!(1),
        "flow.approve_import",
        &json!({
            "flow_id": imported["flow_id"],
            "revision": imported["revision"],
            "bindings": bindings,
            "summary_hash": imported["summary_hash"],
            "confirm": true,
            "idempotency_key": key,
        }),
    )
    .await
}

/// The key of the approval that follows the import made with `key`.
pub fn approval_key(key: &str) -> String {
    format!("{key}-approve")
}
