//! The glue between the hooks and the flow engine (HK-P7, HK-E24, HK-E25).
//!
//! * [`FieldMap`]: the preset's `field_map` applied to a platform object. Webhook deliveries and
//!   poll items both go through it, so the same order gives the same business key and the same
//!   version whichever way it arrived (`webhook_and_poll_print_once`). Only the named outputs
//!   survive, and only as scalars: a string, an integer or a boolean. A string that is a strict
//!   RFC 3339 time becomes the integer seconds since 1970, because a flow version is an integer.
//! * [`EventShaper`]: tells the hand-off which kind a row becomes (a poll resource is a `poll`
//!   event, everything else a `webhook` event, with the topic of the flow), applies the map, and
//!   turns a hint row into a mark on the poller instead of an event (a hint carries no data to
//!   print, MD-20).
//!
//! The map is one per connection and applies to every topic of it: bind a connection only for
//! the topics whose bodies the map describes (orders), or use a preset whose map fits them all.
//!
//! * [`poll_section`]: a reconcile poll needs a preset with a `poll` section; without one it is
//!   unavailable and health says so.
//!
//! The preset's poll paths stay `unverified` here: nothing in this module reads or changes the
//! verification status.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use reyin_flow::{TriggerKind, parse_rfc3339_secs};
use serde_json::{Map, Value};

use crate::poll::{HintRouter, PollConfigError};
use crate::preset::{PlatformPreset, PollPreset};
use crate::types::{ConnectionId, Topic};

/// The longest string a mapped output may carry.
pub const MAX_MAPPED_STRING: usize = 4096;
/// The most connections a shaper knows.
pub const MAX_SHAPED_CONNECTIONS: usize = 256;

/// The `poll` section a reconcile poll runs on.
///
/// # Errors
///
/// [`PollConfigError::NoPoll`] when the preset has none: reconcile is unavailable for it.
pub fn poll_section(preset: &PlatformPreset) -> Result<&PollPreset, PollConfigError> {
    preset.poll().ok_or(PollConfigError::NoPoll)
}

/// The preset's named outputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMap {
    fields: Vec<(String, String)>,
}

impl FieldMap {
    /// The map of a preset, or `None` when it has no `field_map`.
    #[must_use]
    pub fn from_preset(preset: &PlatformPreset) -> Option<Self> {
        let fields: Vec<_> = preset
            .field_map()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        (!fields.is_empty()).then_some(Self { fields })
    }

    /// The normalised payload of a platform object, or `None` when the object is not a JSON
    /// object or none of the outputs is present (fail closed: no event without a mapped field).
    #[must_use]
    pub fn apply(&self, raw: &Value) -> Option<Value> {
        if !raw.is_object() {
            return None;
        }
        let mut out = Map::new();
        for (name, pointer) in &self.fields {
            if let Some(v) = raw
                .pointer(pointer)
                .and_then(|v| scalar(v, pointer.ends_with("_gmt")))
            {
                out.insert(name.clone(), v);
            }
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }
}

/// `gmt`: the field is UTC by its name (`*_gmt`, WooCommerce) and may come without an offset;
/// it is read as UTC, as the poll source does, so its version is an integer for the flow's
/// stale-version guard.
fn scalar(v: &Value, gmt: bool) -> Option<Value> {
    match v {
        Value::String(s) if s.len() <= MAX_MAPPED_STRING => {
            let secs = parse_rfc3339_secs(s)
                .or_else(|| gmt.then(|| parse_rfc3339_secs(&format!("{s}Z"))).flatten());
            Some(secs.map_or_else(|| v.clone(), Value::from))
        }
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(v.clone()),
        Value::Bool(_) => Some(v.clone()),
        _ => None,
    }
}

struct Shape {
    map: Option<FieldMap>,
    poll_topics: HashSet<String>,
}

/// What the hand-off needs to turn a row into an event.
pub struct EventShaper {
    shapes: Mutex<HashMap<ConnectionId, Shape>>,
    hints: std::sync::Arc<HintRouter>,
}

impl std::fmt::Debug for EventShaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventShaper")
    }
}

impl EventShaper {
    /// A shaper that routes hints to `hints`.
    #[must_use]
    pub fn new(hints: std::sync::Arc<HintRouter>) -> Self {
        Self {
            shapes: Mutex::new(HashMap::new()),
            hints,
        }
    }

    /// Declares how the rows of `connection` are shaped: its field map and the topics that are
    /// poll resources (a flow with a `poll` trigger).
    ///
    /// # Errors
    ///
    /// [`PollConfigError::TooMany`] past 256 connections.
    pub fn bind(
        &self,
        connection: &ConnectionId,
        map: Option<FieldMap>,
        poll_topics: impl IntoIterator<Item = Topic>,
    ) -> Result<(), PollConfigError> {
        let mut m = self.shapes.lock().unwrap_or_else(PoisonError::into_inner);
        if !m.contains_key(connection) && m.len() >= MAX_SHAPED_CONNECTIONS {
            return Err(PollConfigError::TooMany);
        }
        m.insert(
            connection.clone(),
            Shape {
                map,
                poll_topics: poll_topics
                    .into_iter()
                    .map(|t| t.as_str().to_owned())
                    .collect(),
            },
        );
        Ok(())
    }

    /// The hint router.
    #[must_use]
    pub fn hints(&self) -> &HintRouter {
        &self.hints
    }

    /// The kind and the payload of a row. `None` means the payload is unusable (the row is
    /// dropped as a bad payload).
    #[must_use]
    pub fn shape(
        &self,
        connection: &ConnectionId,
        topic: &Topic,
        payload: Value,
    ) -> Option<(TriggerKind, Value)> {
        let m = self.shapes.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(shape) = m.get(connection) else {
            return Some((TriggerKind::Webhook, payload));
        };
        let kind = if shape.poll_topics.contains(topic.as_str()) {
            TriggerKind::Poll
        } else {
            TriggerKind::Webhook
        };
        let payload = match &shape.map {
            Some(map) => map.apply(&payload)?,
            None => payload,
        };
        Some((kind, payload))
    }
}
