//! Item documents: library items mapped onto Automerge CRDTs.
//!
//! Each item is one Automerge document with a root map `{kind, value}`.
//! Map fields are registers (Automerge resolves concurrent writes
//! deterministically), list elements are maps with a stable `id` so
//! concurrent edits to different elements merge, and the text field names below
//! are stored as Automerge `Text` so concurrent character edits merge.
//!
//! `ItemDoc::apply` loads another device's incremental change bytes and
//! `ItemDoc::merge` folds two documents together; both are deterministic
//! Automerge merges.

use automerge::transaction::Transactable;
use automerge::{AutoCommit, ObjId, ObjType, ROOT, ReadDoc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::error::SyncError;
use crate::ids::ItemId;

/// Maximum size of one serialized item document.
pub const MAX_ITEM_BYTES: usize = 4 * 1024 * 1024;

/// Fields stored as Automerge `Text` for character-level merging.
const TEXT_FIELDS: [&str; 5] = ["name", "title", "description", "note", "text"];

/// The kind of a library item. The kind lives inside the encrypted payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    /// A label design.
    Label,
    /// A template that produces labels from data.
    Template,
    /// A media profile.
    Media,
    /// Printer settings for one printer.
    PrinterSettings,
    /// A device (printer model) profile.
    DeviceProfile,
    /// A folder.
    Folder,
}

impl ItemKind {
    /// The wire keyword.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::Template => "template",
            Self::Media => "media",
            Self::PrinterSettings => "printer-settings",
            Self::DeviceProfile => "device-profile",
            Self::Folder => "folder",
        }
    }

    /// Parse the wire keyword.
    pub fn parse(text: &str) -> Result<Self, SyncError> {
        match text {
            "label" => Ok(Self::Label),
            "template" => Ok(Self::Template),
            "media" => Ok(Self::Media),
            "printer-settings" => Ok(Self::PrinterSettings),
            "device-profile" => Ok(Self::DeviceProfile),
            "folder" => Ok(Self::Folder),
            other => Err(SyncError::InvalidData(format!(
                "unknown item kind: {other}"
            ))),
        }
    }
}

/// Lightweight item description used by `items()` and the hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemMeta {
    /// The item id.
    pub id: ItemId,
    /// The item kind.
    pub kind: ItemKind,
}

/// One revision of an item (one Automerge change).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// Client sequence number (1-based).
    pub seq: u64,
    /// Hex-encoded change hash.
    pub hash: String,
    /// Unix seconds when the change was created.
    pub at: i64,
}

/// A typed item that can be stored in a sync document.
pub trait SyncItem: Serialize + DeserializeOwned + Sized {
    /// The item kind this type maps to.
    fn kind() -> ItemKind;
}

impl SyncItem for reyin_model::label::LabelDocument {
    fn kind() -> ItemKind {
        ItemKind::Label
    }
}

impl SyncItem for reyin_model::media::MediaProfile {
    fn kind() -> ItemKind {
        ItemKind::Media
    }
}

impl SyncItem for reyin_model::device::DeviceProfile {
    fn kind() -> ItemKind {
        ItemKind::DeviceProfile
    }
}

/// Printer settings for one printer, synced as a flat map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PrinterSettings {
    /// Printer id the settings belong to.
    pub printer: String,
    /// Default media profile id.
    pub media: Option<String>,
    /// Default darkness percent.
    pub darkness: Option<u8>,
    /// Default print speed in inches per second.
    pub speed_ips: Option<u16>,
    /// Whether the printer is shared on the LAN.
    pub shared: bool,
}

impl SyncItem for PrinterSettings {
    fn kind() -> ItemKind {
        ItemKind::PrinterSettings
    }
}

/// A library folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    /// Display name.
    pub name: String,
    /// Parent folder id, if any.
    pub parent: Option<ItemId>,
    /// Fractional index string for ordering.
    pub order: String,
}

impl SyncItem for Folder {
    fn kind() -> ItemKind {
        ItemKind::Folder
    }
}

/// One item document.
pub struct ItemDoc {
    id: ItemId,
    kind: ItemKind,
    doc: AutoCommit,
}

impl std::fmt::Debug for ItemDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ItemDoc({}, {})", self.id, self.kind.as_str())
    }
}

impl ItemDoc {
    /// An empty item document (used when a remote change creates an item).
    pub fn empty(id: ItemId) -> Self {
        Self {
            id,
            kind: ItemKind::Folder,
            doc: AutoCommit::new(),
        }
    }

    /// Load an item document without knowing its kind in advance.
    pub fn load_any(id: ItemId, bytes: &[u8]) -> Result<Self, SyncError> {
        if bytes.is_empty() {
            return Ok(Self::empty(id));
        }
        let doc = AutoCommit::load(bytes)
            .map_err(|error| SyncError::InvalidData(format!("item document: {error}")))?;
        let mut item = Self {
            id,
            kind: ItemKind::Folder,
            doc,
        };
        item.refresh_kind()?;
        Ok(item)
    }

    /// Re-read the item kind from the document root.
    pub fn refresh_kind(&mut self) -> Result<(), SyncError> {
        let kind = self
            .doc
            .get(ROOT, "kind")
            .map_err(automerge_error)?
            .and_then(|(value, _)| scalar_string(&value))
            .ok_or_else(|| SyncError::InvalidData("item document has no kind".to_string()))?;
        self.kind = ItemKind::parse(&kind)?;
        Ok(())
    }

    /// Create a new item document from JSON.
    pub fn new(id: ItemId, kind: ItemKind, value: &Json) -> Result<Self, SyncError> {
        let mut doc = AutoCommit::new();
        doc.put(ROOT, "kind", kind.as_str())
            .map_err(automerge_error)?;
        let root = doc
            .put_object(ROOT, "value", ObjType::Map)
            .map_err(automerge_error)?;
        sync_json(&mut doc, &root, value)?;
        Ok(Self { id, kind, doc })
    }

    /// Load a saved item document, checking its kind.
    pub fn load(id: ItemId, expected: ItemKind, bytes: &[u8]) -> Result<Self, SyncError> {
        if bytes.len() > MAX_ITEM_BYTES {
            return Err(SyncError::InvalidData(format!(
                "item document is {} bytes, limit {MAX_ITEM_BYTES}",
                bytes.len()
            )));
        }
        let doc = AutoCommit::load(bytes)
            .map_err(|error| SyncError::InvalidData(format!("item document: {error}")))?;
        let kind = doc
            .get(ROOT, "kind")
            .map_err(automerge_error)?
            .and_then(|(value, _)| scalar_string(&value))
            .ok_or_else(|| SyncError::InvalidData("item document has no kind".to_string()))?;
        let kind = ItemKind::parse(&kind)?;
        if kind != expected {
            return Err(SyncError::InvalidData(format!(
                "item kind {kind:?} does not match expected {expected:?}"
            )));
        }
        Ok(Self { id, kind, doc })
    }

    /// The item id.
    pub fn id(&self) -> ItemId {
        self.id
    }

    /// The item kind.
    pub fn kind(&self) -> ItemKind {
        self.kind
    }

    /// Serialize the document (snapshot bytes).
    pub fn save(&mut self) -> Vec<u8> {
        self.doc.save()
    }

    /// The current item value as JSON.
    pub fn json(&mut self) -> Result<Json, SyncError> {
        let value = serde_json::to_value(automerge::AutoSerde::from(&self.doc))
            .map_err(|error| SyncError::Store(format!("item JSON: {error}")))?;
        Ok(value.get("value").cloned().unwrap_or(Json::Null))
    }

    /// Apply one item value to the document (maps merge by key, lists by id).
    pub fn put(&mut self, value: &Json) -> Result<(), SyncError> {
        let root = self
            .doc
            .get(ROOT, "value")
            .map_err(automerge_error)?
            .map(|(_, object)| object);
        match root {
            Some(root) => sync_json(&mut self.doc, &root, value),
            None => {
                let root = self
                    .doc
                    .put_object(ROOT, "value", ObjType::Map)
                    .map_err(automerge_error)?;
                sync_json(&mut self.doc, &root, value)
            }
        }
    }

    /// Incremental change bytes produced since the previous call.
    pub fn changes(&mut self) -> Vec<u8> {
        self.doc.save_incremental()
    }

    /// Apply incremental change bytes from another device.
    pub fn apply(&mut self, incremental: &[u8]) -> Result<(), SyncError> {
        if incremental.len() > MAX_ITEM_BYTES {
            return Err(SyncError::InvalidData(
                "incremental changes exceed the item limit".to_string(),
            ));
        }
        self.doc
            .load_incremental(incremental)
            .map(|_| ())
            .map_err(|error| SyncError::InvalidData(format!("item changes: {error}")))
    }

    /// Merge another document into this one.
    pub fn merge(&mut self, other: &mut ItemDoc) -> Result<(), SyncError> {
        self.doc
            .merge(&mut other.doc)
            .map(|_| ())
            .map_err(|error| SyncError::InvalidData(format!("item merge: {error}")))
    }

    /// The change hashes on the current heads.
    pub fn heads(&mut self) -> Vec<String> {
        self.doc
            .get_heads()
            .into_iter()
            .map(|hash| hex(hash.as_ref()))
            .collect()
    }

    /// All revisions in sequence order.
    pub fn history(&mut self) -> Vec<Revision> {
        self.doc
            .get_changes(&[])
            .iter()
            .map(|change| Revision {
                seq: change.seq(),
                hash: hex(change.hash().as_ref()),
                at: change.timestamp(),
            })
            .collect()
    }

    /// Restore the document to the state after revision `seq` by replaying the
    /// changes up to that sequence number into a fresh document.
    pub fn restore(&mut self, seq: u64) -> Result<(), SyncError> {
        let bytes: Vec<Vec<u8>> = self
            .doc
            .get_changes(&[])
            .iter()
            .filter(|change| change.seq() <= seq)
            .map(|change| change.raw_bytes().to_vec())
            .collect();
        if bytes.is_empty() {
            return Err(SyncError::InvalidData(format!("no revision {seq}")));
        }
        let mut restored = AutoCommit::new();
        for change in bytes {
            restored
                .load_incremental(&change)
                .map_err(|error| SyncError::InvalidData(format!("restore: {error}")))?;
        }
        self.doc = restored;
        Ok(())
    }
}

fn automerge_error(error: automerge::AutomergeError) -> SyncError {
    SyncError::Store(format!("item document: {error}"))
}

fn sync_json(doc: &mut AutoCommit, object: &ObjId, value: &Json) -> Result<(), SyncError> {
    match value {
        Json::Object(map) => {
            for (key, value) in map {
                sync_field(doc, object, key, value)?;
            }
        }
        Json::Array(items) => sync_list(doc, object, items)?,
        _ => {}
    }
    Ok(())
}

fn sync_field(
    doc: &mut AutoCommit,
    object: &ObjId,
    key: &str,
    value: &Json,
) -> Result<(), SyncError> {
    let existing = doc.get(object, key).map_err(automerge_error)?;
    let is_text = TEXT_FIELDS.contains(&key);
    match (existing, value) {
        (Some((automerge::Value::Object(ObjType::Map), child)), Json::Object(_)) => {
            sync_json(doc, &child, value)
        }
        (Some((automerge::Value::Object(ObjType::List), child)), Json::Array(items)) => {
            sync_list(doc, &child, items)
        }
        (Some((automerge::Value::Object(ObjType::Text), child)), Json::String(text)) if is_text => {
            let current = doc.text(&child).map_err(automerge_error)?;
            if &current != text {
                let length = current.chars().count() as isize;
                doc.splice_text(&child, 0, length, text)
                    .map_err(automerge_error)?;
            }
            Ok(())
        }
        (_, Json::String(text)) if is_text => {
            let child = doc
                .put_object(object, key, ObjType::Text)
                .map_err(automerge_error)?;
            doc.splice_text(&child, 0, 0, text)
                .map_err(automerge_error)?;
            Ok(())
        }
        (_, Json::Object(_)) => {
            let child = doc
                .put_object(object, key, ObjType::Map)
                .map_err(automerge_error)?;
            sync_json(doc, &child, value)
        }
        (_, Json::Array(items)) => {
            let child = doc
                .put_object(object, key, ObjType::List)
                .map_err(automerge_error)?;
            sync_list(doc, &child, items)
        }
        (_, scalar) => doc
            .put(object, key, scalar_to_value(scalar)?)
            .map_err(automerge_error),
    }
}

fn sync_list(doc: &mut AutoCommit, object: &ObjId, items: &[Json]) -> Result<(), SyncError> {
    for (index, item) in items.iter().enumerate() {
        if let Some(position) = item
            .get("id")
            .and_then(Json::as_str)
            .and_then(|id| find_element(doc, object, id))
        {
            if let Some((automerge::Value::Object(ObjType::Map), child)) =
                doc.get(object, position).map_err(automerge_error)?
            {
                sync_json(doc, &child, item)?;
            }
            continue;
        }
        let length = doc.length(object);
        if index > length {
            return Err(SyncError::InvalidData(
                "list element order is inconsistent".to_string(),
            ));
        }
        let child = doc
            .insert_object(object, index.min(length), ObjType::Map)
            .map_err(automerge_error)?;
        sync_json(doc, &child, item)?;
    }
    let mut index = doc.length(object);
    while index > 0 {
        index -= 1;
        let keep = element_id(doc, object, index)
            .map(|id| {
                items
                    .iter()
                    .any(|item| item.get("id").and_then(Json::as_str) == Some(id.as_str()))
            })
            .unwrap_or(false);
        if !keep {
            doc.delete(object, index).map_err(automerge_error)?;
        }
    }
    Ok(())
}

fn element_id(doc: &AutoCommit, object: &ObjId, index: usize) -> Option<String> {
    let (value, child) = doc.get(object, index).ok().flatten()?;
    if !matches!(value, automerge::Value::Object(ObjType::Map)) {
        return None;
    }
    let (id, _) = doc.get(&child, "id").ok().flatten()?;
    scalar_string(&id)
}

fn find_element(doc: &AutoCommit, object: &ObjId, id: &str) -> Option<usize> {
    (0..doc.length(object)).find(|index| element_id(doc, object, *index).as_deref() == Some(id))
}

fn scalar_string(value: &automerge::Value<'_>) -> Option<String> {
    match value {
        automerge::Value::Scalar(scalar) => match scalar.as_ref() {
            automerge::ScalarValue::Str(text) => Some(text.to_string()),
            automerge::ScalarValue::Int(number) => Some(number.to_string()),
            automerge::ScalarValue::Uint(number) => Some(number.to_string()),
            _ => None,
        },
        automerge::Value::Object(_) => None,
    }
}

fn scalar_to_value(value: &Json) -> Result<automerge::ScalarValue, SyncError> {
    match value {
        Json::Null => Ok(automerge::ScalarValue::Null),
        Json::Bool(value) => Ok(automerge::ScalarValue::Boolean(*value)),
        Json::Number(number) => {
            if let Some(value) = number.as_i64() {
                Ok(automerge::ScalarValue::Int(value))
            } else if let Some(value) = number.as_u64() {
                Ok(automerge::ScalarValue::Uint(value))
            } else if let Some(value) = number.as_f64() {
                Ok(automerge::ScalarValue::F64(value))
            } else {
                Err(SyncError::InvalidData("unsupported number".to_string()))
            }
        }
        Json::String(value) => Ok(automerge::ScalarValue::Str(value.as_str().into())),
        _ => Err(SyncError::InvalidData("expected a scalar".to_string())),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use serde_json::json;

    fn label_value() -> Json {
        json!({
            "schema_version": 1,
            "name": "Shipping label",
            "media": {"width_um": 102000, "length_um": 152000},
            "elements": [
                {"id": "a", "kind": "text", "text": "Hello"},
                {"id": "b", "kind": "barcode", "value": "123"}
            ]
        })
    }

    #[test]
    fn create_and_read_json_round_trips() {
        let id = ItemId::random();
        let mut doc = ItemDoc::new(id, ItemKind::Label, &label_value()).unwrap();
        assert_eq!(doc.id(), id);
        assert_eq!(doc.kind(), ItemKind::Label);
        assert_eq!(doc.json().unwrap(), label_value());
    }

    #[test]
    fn save_and_load_check_the_kind() {
        let id = ItemId::random();
        let mut doc = ItemDoc::new(id, ItemKind::Label, &label_value()).unwrap();
        let bytes = doc.save();
        let loaded = ItemDoc::load(id, ItemKind::Label, &bytes).unwrap();
        assert_eq!(loaded.kind(), ItemKind::Label);
        assert!(ItemDoc::load(id, ItemKind::Media, &bytes).is_err());
        assert!(ItemDoc::load(id, ItemKind::Label, &bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn concurrent_edits_to_different_fields_converge() {
        let id = ItemId::random();
        let mut base = ItemDoc::new(id, ItemKind::Label, &label_value()).unwrap();
        let mut left = ItemDoc::load(id, ItemKind::Label, &base.save()).unwrap();
        let mut right = ItemDoc::load(id, ItemKind::Label, &base.save()).unwrap();

        let mut left_value = label_value();
        left_value["name"] = Json::String("Left name".to_string());
        left.put(&left_value).unwrap();
        let left_changes = left.changes();

        let mut right_value = label_value();
        right_value["schema_version"] = json!(2);
        right.put(&right_value).unwrap();
        let right_changes = right.changes();

        left.apply(&right_changes).unwrap();
        right.apply(&left_changes).unwrap();
        assert_eq!(left.json().unwrap(), right.json().unwrap());
        assert_eq!(left.json().unwrap()["schema_version"], json!(2));
        assert_eq!(left.json().unwrap()["name"], json!("Left name"));
    }

    #[test]
    fn text_fields_merge_concurrent_character_edits() {
        let id = ItemId::random();
        let mut base = ItemDoc::new(
            id,
            ItemKind::Label,
            &json!({"name": "hello world", "other": 1}),
        )
        .unwrap();
        let bytes = base.save();
        let mut left = ItemDoc::load(id, ItemKind::Label, &bytes).unwrap();
        let mut right = ItemDoc::load(id, ItemKind::Label, &bytes).unwrap();

        left.put(&json!({"name": "hello brave world", "other": 1}))
            .unwrap();
        right
            .put(&json!({"name": "hello world", "other": 2}))
            .unwrap();
        let left_changes = left.changes();
        let right_changes = right.changes();
        left.apply(&right_changes).unwrap();
        right.apply(&left_changes).unwrap();
        assert_eq!(left.json().unwrap(), right.json().unwrap());
        let name = left.json().unwrap()["name"].as_str().unwrap().to_string();
        assert!(name.contains("brave"), "merged text: {name}");
    }

    #[test]
    fn list_elements_are_matched_by_stable_id() {
        let id = ItemId::random();
        let mut doc = ItemDoc::new(id, ItemKind::Label, &label_value()).unwrap();
        doc.put(&json!({
            "schema_version": 1,
            "name": "Shipping label",
            "media": {"width_um": 102000, "length_um": 152000},
            "elements": [
                {"id": "a", "kind": "text", "text": "Hello there"},
                {"id": "c", "kind": "text", "text": "new"}
            ]
        }))
        .unwrap();
        let value = doc.json().unwrap();
        let elements = value["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0]["id"], json!("a"));
        assert_eq!(elements[0]["text"], json!("Hello there"));
        assert_eq!(elements[1]["id"], json!("c"));
    }

    #[test]
    fn history_lists_revisions_and_restore_replays_them() {
        let id = ItemId::random();
        let mut doc = ItemDoc::new(id, ItemKind::Folder, &json!({"name": "one"})).unwrap();
        doc.save();
        doc.put(&json!({"name": "two"})).unwrap();
        doc.save();
        doc.put(&json!({"name": "three"})).unwrap();
        doc.save();
        let history = doc.history();
        assert!(history.len() >= 2);
        assert!(history.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert!(history.iter().all(|revision| revision.hash.len() == 64));

        doc.restore(1).unwrap();
        assert_eq!(doc.json().unwrap()["name"], json!("one"));
        assert!(doc.restore(99).is_ok());
    }

    #[test]
    fn merge_folds_two_documents() {
        let id = ItemId::random();
        let mut left = ItemDoc::new(id, ItemKind::Media, &json!({"name": "left", "x": 1})).unwrap();
        let mut right =
            ItemDoc::new(id, ItemKind::Media, &json!({"name": "right", "x": 1})).unwrap();
        left.merge(&mut right).unwrap();
        let value = left.json().unwrap();
        assert!(value.get("name").is_some());
        assert_eq!(value["x"], json!(1));
    }

    #[test]
    fn item_kinds_round_trip() {
        for kind in [
            ItemKind::Label,
            ItemKind::Template,
            ItemKind::Media,
            ItemKind::PrinterSettings,
            ItemKind::DeviceProfile,
            ItemKind::Folder,
        ] {
            assert_eq!(ItemKind::parse(kind.as_str()).unwrap(), kind);
        }
        assert!(ItemKind::parse("unknown").is_err());
    }
}
