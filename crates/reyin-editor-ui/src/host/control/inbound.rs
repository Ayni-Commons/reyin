//! The Inbound endpoints area's call on the control API: `InboundApi` for
//! [`ControlAutomationApi`]. It makes one read, `hooks.deliveries`, and no mutating call (the scan
//! `tests/unconfirmed_calls.rs` would fail on a `.mutate(` here, and the test
//! `adapter_calls_no_mutating_method` records the method names of a whole screen run).
//! `hooks.purge` and `hooks.poll_now` change things and are not called.
//!
//! * The reply is parsed once, here: every text goes through `display_text` (bounded), the
//!   state word is matched to an enum (a word this version does not know keeps its text for a
//!   Details line only), the page is cut to the rows the request asked for, and a member this
//!   version does not know is never copied. A row has no body, header or dedupe key because the
//!   daemon sends none and the type has no place for one.
//! * The call works with the listener off (the daemon reads its delivery store), so a
//!   `-32070` is not expected here; any failure shows the fixed sentence of its kind.
//! * The name that goes back to the daemon stays in its opaque type and is never shown.

use super::ControlAutomationApi;
use super::hub::{array, list_params, next_cursor, num};
use super::session::Failure;
use async_trait::async_trait;
use reyin_editor_core::screens::automation::hub::ConnectionName;
use reyin_editor_core::screens::automation::inbound::{
    DeliveryFilter, DeliveryRow, InboundApi, RowParts,
};
use reyin_editor_core::screens::{ApiError, CONTROL_LIST_CAP, Cursor, Page, PageRequest};
use serde_json::Value;

/// One row of the reply; a row without an id is skipped (it could not be told from another).
fn parse_row(value: &Value) -> Option<DeliveryRow> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("");
    let id = text("delivery_id");
    if id.is_empty() {
        return None;
    }
    Some(DeliveryRow::from_parts(&RowParts {
        delivery_id: id,
        topic: text("topic"),
        received_at: num(value, "received_at").unwrap_or(0),
        state: text("state"),
        body_bytes: num(value, "body_bytes").unwrap_or(0),
        body_sha256: text("body_sha256"),
    }))
}

#[async_trait(?Send)]
impl InboundApi for ControlAutomationApi {
    async fn deliveries(
        &self,
        connection: &ConnectionName,
        filter: Option<DeliveryFilter>,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<DeliveryRow>, ApiError> {
        let mut params = list_params(page, after.as_ref());
        if let Some(object) = params.as_object_mut() {
            object.insert("connection".to_owned(), connection.as_str().into());
            if let Some(filter) = filter.filter(|f| !f.states.is_empty()) {
                let words: Vec<&str> = filter.states.iter().map(|s| s.word()).collect();
                object.insert("states".to_owned(), words.into());
            }
        }
        let reply = self
            .session
            .read("hooks.deliveries", params)
            .await
            .map_err(Failure::into_call_error)?;
        let rows = array(&reply, "deliveries")
            .iter()
            .take(CONTROL_LIST_CAP as usize)
            .filter_map(parse_row)
            .collect();
        Ok(Page::new(rows, page, next_cursor(&reply), None))
    }
}
