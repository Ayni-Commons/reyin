//! The Connections area's call on the control API: `ConnectionsApi` for
//! [`ControlAutomationApi`]. It makes one read, `connection.get`, and no mutating call (the scan
//! `tests/unconfirmed_calls.rs` would fail on a `.mutate(` here, and the test
//! `adapter_calls_no_mutating_method` records the method names of a whole screen run).
//!
//! * **Only booleans cross.** `secret_present` is read as an object of booleans, one per reference
//!   name, and nothing else of the reply is looked at for a secret: a value of any other type in
//!   that place is read as "not present" and dropped, so a daemon that wrongly sent a value could
//!   not put it on a screen, in a `Debug` output or in a log (test
//!   `secret_present_booleans_only_even_if_a_value_is_sent`). The reply's other members are read by
//!   name; a member this version does not know is never copied.
//! * Every text goes through `display_text` (bounded), the name that goes back to the daemon stays
//!   in its opaque type, and a failed call shows the fixed sentence of its kind.

use super::ControlAutomationApi;
use super::session::Failure;
use async_trait::async_trait;
use reyin_editor_core::screens::ApiError;
use reyin_editor_core::screens::automation::connections::{
    ConnectionDetail, ConnectionsApi, DetailParts, MAX_ITEMS,
};
use reyin_editor_core::screens::automation::hub::ConnectionName;
use serde_json::{Value, json};

/// The label of a secret when the service answers one yes or no (or something else) instead of one per name.
const SINGLE_SECRET_LABEL: &str = "Secret";

/// The strings of an array member (the daemon sends flow ids for `topics` and host names for
/// `egress_hosts`); any other item is skipped.
fn strings(reply: &Value, key: &str) -> Vec<String> {
    super::hub::array(reply, key)
        .iter()
        .take(MAX_ITEMS)
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// One yes or no per secret the connection refers to, and whether the service said anything at
/// all. Anything but a boolean is "not present".
fn credentials(reply: &Value) -> (Vec<(String, bool)>, bool) {
    let list = match reply.get("secret_present") {
        Some(Value::Object(map)) => map
            .iter()
            .take(MAX_ITEMS)
            .map(|(label, present)| (label.clone(), present.as_bool().unwrap_or(false)))
            .collect(),
        Some(Value::Bool(present)) => vec![(SINGLE_SECRET_LABEL.to_owned(), *present)],
        // Anything else that is there (a string, a number, an array) is a secret the screen cannot
        // call present: one missing credential, never "refers to no secret". The value is dropped.
        Some(Value::Null) | None => return (Vec::new(), true),
        Some(_) => vec![(SINGLE_SECRET_LABEL.to_owned(), false)],
    };
    (list, false)
}

/// The detail a `connection.get` reply stands for.
fn parse_detail(name: &ConnectionName, reply: &Value) -> ConnectionDetail {
    let text = |key: &str| {
        reply
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default()
    };
    let shown = Some(text("connection")).filter(|n| !n.is_empty());
    let topics = strings(reply, "topics");
    let topics: Vec<&str> = topics.iter().map(String::as_str).collect();
    let (credentials, unreported) = credentials(reply);
    let credentials: Vec<(&str, bool)> =
        credentials.iter().map(|(l, p)| (l.as_str(), *p)).collect();
    let hosts = strings(reply, "egress_hosts");
    let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
    ConnectionDetail::from_parts(
        name.clone(),
        &DetailParts {
            name: shown.as_deref().unwrap_or_else(|| name.as_str()),
            preset: &text("preset"),
            route: &text("route"),
            topics: &topics,
            credentials: &credentials,
            credentials_unreported: unreported,
            hosts: &hosts,
            quarantined: reply.get("quarantined").and_then(Value::as_bool),
        },
    )
}

#[async_trait(?Send)]
impl ConnectionsApi for ControlAutomationApi {
    async fn connection_detail(&self, name: &ConnectionName) -> Result<ConnectionDetail, ApiError> {
        let reply = self
            .session
            .read("connection.get", json!({ "connection": name.as_str() }))
            .await
            .map_err(Failure::into_call_error)?;
        Ok(parse_detail(name, &reply))
    }
}
