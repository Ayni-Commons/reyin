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
use std::io::Read;
use std::panic::AssertUnwindSafe;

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
        let doc = load_doc(bytes)?;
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
        let doc = load_doc(bytes)?;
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
    ///
    /// On an error the document may be half-updated (a decoder panic can stop
    /// it midway), so the caller must discard it and reload the item from
    /// the store.
    pub(crate) fn apply(&mut self, incremental: &[u8]) -> Result<(), SyncError> {
        check_chunks("item changes", incremental)?;
        let doc = &mut self.doc;
        guard_decoder("item changes", || doc.load_incremental(incremental))?
            .map(|_| ())
            .map_err(|error| SyncError::InvalidData(format!("item changes: {error}")))
    }

    /// Apply incremental change bytes; `apply` for the fuzz targets only.
    #[cfg(feature = "fuzz")]
    pub fn fuzz_apply(&mut self, incremental: &[u8]) -> Result<(), SyncError> {
        self.apply(incremental)
    }

    /// Merge another document into this one.
    ///
    /// On an error this document may be half-merged, so the caller must
    /// discard it, as after a failed `apply`.
    pub fn merge(&mut self, other: &mut ItemDoc) -> Result<(), SyncError> {
        let (doc, other) = (&mut self.doc, &mut other.doc);
        guard_decoder("item merge", || doc.merge(other))?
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

/// The one way item document bytes from outside become a document.
fn load_doc(bytes: &[u8]) -> Result<AutoCommit, SyncError> {
    check_chunks("item document", bytes)?;
    guard_decoder("item document", || AutoCommit::load(bytes))?
        .map_err(|error| SyncError::InvalidData(format!("item document: {error}")))
}

/// The marker that starts every chunk of the Automerge storage format.
const CHUNK_MAGIC: [u8; 4] = [0x85, 0x6f, 0x4a, 0x83];

/// The chunk types Reyin writes: a whole document (`save`) and one change
/// (`save_incremental` and the change history). Any other type is refused,
/// since no Reyin device writes one.
const DOCUMENT_CHUNK: u8 = 0;
const CHANGE_CHUNK: u8 = 1;

/// The bit of a column specification that marks the column as compressed.
const DEFLATE_BIT: usize = 0b1000;

/// The most bytes the compressed columns of one item may inflate to, in total.
const MAX_INFLATED_BYTES: u64 = 64 * 1024 * 1024;

/// Refuse item bytes before the decoder sees them: over the item size limit,
/// not a clean sequence of chunks, holding a chunk type Reyin never writes, or
/// with compressed columns that inflate past `MAX_INFLATED_BYTES`.
///
/// This bounds what the decoder is given, not how it decodes: malformed sync
/// data of a type Reyin writes still goes through `guard_decoder`. Every
/// boundary this walk finds is one the decoder also uses (each chunk is its
/// header plus the length it states; columns follow their metadata in order),
/// so a refused type or an oversized column cannot hide where the walk skipped.
fn check_chunks(what: &str, bytes: &[u8]) -> Result<(), SyncError> {
    if bytes.len() > MAX_ITEM_BYTES {
        return Err(SyncError::InvalidData(format!(
            "{what} is {} bytes, limit {MAX_ITEM_BYTES}",
            bytes.len()
        )));
    }
    let mut reader = Reader(bytes);
    let mut inflate_budget = MAX_INFLATED_BYTES;
    while !reader.0.is_empty() {
        next_chunk(&mut reader, &mut inflate_budget).ok_or_else(|| {
            SyncError::InvalidData(format!("{what}: malformed sync data; the item is refused"))
        })?;
    }
    Ok(())
}

/// Read one chunk: magic (4 bytes), checksum (4), type (1), data length and
/// the data. `None` when the chunk is cut short, of a type Reyin never writes,
/// or over the inflate budget.
fn next_chunk(reader: &mut Reader, inflate_budget: &mut u64) -> Option<()> {
    let magic = reader.take(4)?;
    let _checksum = reader.take(4)?;
    let chunk_type = reader.take(1)?[0];
    let len = reader.uleb()?;
    let data = reader.take(len)?;
    if magic != CHUNK_MAGIC {
        return None;
    }
    match chunk_type {
        DOCUMENT_CHUNK => inflate_columns(data, inflate_budget),
        // The decoder refuses compressed columns in a change, so there is
        // nothing to inflate.
        CHANGE_CHUNK => Some(()),
        _ => None,
    }
}

/// Inflate the compressed columns of a whole-document chunk, discarding the
/// output, and take what they inflate to from `budget`. The chunk holds actor
/// ids, head hashes, the change and then the op column metadata (a
/// specification and a length per column), then the column data in metadata
/// order.
fn inflate_columns(data: &[u8], budget: &mut u64) -> Option<()> {
    let mut reader = Reader(data);
    reader.list(|actors| {
        let len = actors.uleb()?;
        actors.take(len).map(drop)
    })?;
    reader.list(|heads| heads.take(32).map(drop))?;
    let mut columns = Vec::new();
    for _change_then_op_columns in 0..2 {
        reader.list(|meta| {
            columns.push((meta.uleb()?, meta.uleb()?));
            Some(())
        })?;
    }
    for (spec, len) in columns {
        let column = reader.take(len)?;
        if spec & DEFLATE_BIT != 0 {
            let mut inflater = flate2::read::DeflateDecoder::new(column).take(*budget + 1);
            let inflated = std::io::copy(&mut inflater, &mut std::io::sink()).ok()?;
            *budget = budget.checked_sub(inflated)?;
        }
    }
    Some(())
}

/// A forward-only reader over item bytes; every read past the end is `None`.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    /// An unsigned LEB128 number of at most four bytes. Four bytes reach
    /// 256 MiB, past any length in an item, so a longer number is refused and
    /// the value cannot overflow.
    fn uleb(&mut self) -> Option<usize> {
        let mut value = 0;
        for shift in [0, 7, 14, 21] {
            let byte = self.take(1)?[0];
            value |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// A count, then that many entries read by `entry`.
    fn list(&mut self, mut entry: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        for _ in 0..self.uleb()? {
            entry(self)?;
        }
        Some(())
    }
}

/// Refuse decoder failures (errors or panics) as invalid item data.
///
/// Unwind safety: the closure's only state is the document being decoded,
/// and every caller drops that document on an error.
/// The catch relies on panics unwinding (`panic = "unwind"`, the default);
/// under `panic = "abort"` (and on wasm32) the process ends instead. The
/// default panic hook still prints the panic message to standard error.
fn guard_decoder<T>(what: &str, decode: impl FnOnce() -> T) -> Result<T, SyncError> {
    std::panic::catch_unwind(AssertUnwindSafe(decode)).map_err(|_| {
        SyncError::InvalidData(format!(
            "{what}: malformed bytes made the decoder fail; the item is refused"
        ))
    })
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
    fn decoder_panics_are_refused_as_invalid_data() {
        // `apply` and `merge` refuse through this guard; force the panic.
        let refused = guard_decoder::<()>("item changes", || panic!("forced decoder failure"));
        match refused {
            Err(SyncError::InvalidData(message)) => {
                assert!(message.contains("made the decoder fail"), "{message}");
            }
            other => panic!("expected the decoder guard's refusal, got {other:?}"),
        }
    }

    fn assert_malformed<T: std::fmt::Debug>(result: Result<T, SyncError>) {
        match result {
            Err(SyncError::InvalidData(message)) => {
                assert!(message.contains("malformed sync data"), "{message}");
            }
            other => panic!("expected the chunk check's refusal, got {other:?}"),
        }
    }

    fn uleb(mut value: usize, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push(u8::try_from(value & 0x7f).unwrap() | 0x80);
            value >>= 7;
        }
        out.push(u8::try_from(value).unwrap());
    }

    /// A chunk of `data`: magic, a checksum that does not matter here, the
    /// type and the length.
    fn chunk(chunk_type: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = CHUNK_MAGIC.to_vec();
        bytes.extend([0; 4]);
        bytes.push(chunk_type);
        uleb(data.len(), &mut bytes);
        bytes.extend(data);
        bytes
    }

    /// The body of a whole-document chunk with no actors, no heads, no change
    /// columns and one op column holding `column`.
    fn document_body(spec: usize, column: &[u8]) -> Vec<u8> {
        let mut body = vec![0, 0, 0, 1];
        uleb(spec, &mut body);
        uleb(column.len(), &mut body);
        body.extend(column);
        body
    }

    /// `len` zero bytes, deflated.
    fn deflated_zeros(len: usize) -> Vec<u8> {
        use std::io::Write;
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&vec![0; len]).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn compressed_columns_inflate_within_a_total_budget() {
        let column = deflated_zeros(40 * 1024 * 1024);
        let one = chunk(DOCUMENT_CHUNK, &document_body(DEFLATE_BIT, &column));
        check_chunks("item document", &one).unwrap();
        // Two such columns are each under the budget but not together.
        let two = [one.clone(), one].concat();
        assert_malformed(check_chunks("item document", &two));
        // The same bytes in a column not marked compressed are not inflated.
        let plain = chunk(DOCUMENT_CHUNK, &document_body(0, &column));
        check_chunks("item document", &[plain.clone(), plain].concat()).unwrap();
    }

    #[test]
    fn a_well_framed_document_with_a_bad_body_reaches_the_decoder() {
        let id = ItemId::random();
        let bytes = chunk(DOCUMENT_CHUNK, &document_body(0x10, &[1, 2, 3]));
        check_chunks("item document", &bytes).unwrap();
        match ItemDoc::load_any(id, &bytes) {
            Err(SyncError::InvalidData(message)) => {
                assert!(!message.contains("malformed sync data"), "{message}");
            }
            other => panic!("expected the decoder's refusal, got {other:?}"),
        }
    }

    #[test]
    fn reyin_documents_pass_the_chunk_check() {
        let id = ItemId::random();
        let mut doc = ItemDoc::new(id, ItemKind::Label, &label_value()).unwrap();
        let mut changes = doc.changes();
        // Many edits, so the saved document has history and long columns.
        for n in 0..500 {
            doc.put(&json!({"name": format!("Label {n}"), "note": "x".repeat(n % 50)}))
                .unwrap();
        }
        doc.put(&json!({"note": "long note ".repeat(2000)}))
            .unwrap();
        changes.extend(doc.changes());
        let saved = doc.save();
        check_chunks("item document", &saved).unwrap();
        // The saved document has compressed columns, and they inflate.
        let mut budget = MAX_INFLATED_BYTES;
        let mut reader = Reader(&saved);
        next_chunk(&mut reader, &mut budget).unwrap();
        assert!(budget < MAX_INFLATED_BYTES);
        check_chunks("item changes", &changes).unwrap();
        for change in doc.doc.get_changes(&[]) {
            check_chunks("item changes", change.raw_bytes()).unwrap();
        }
        let mut fresh = ItemDoc::empty(id);
        fresh.apply(&changes).unwrap();
        assert_eq!(fresh.json().unwrap(), doc.json().unwrap());
    }

    #[test]
    fn unwritten_chunk_types_are_refused_before_decoding() {
        let id = ItemId::random();
        let saved = ItemDoc::new(id, ItemKind::Label, &label_value())
            .unwrap()
            .save();
        for chunk_type in [2, 3, 4, 0xff] {
            // As the first chunk, and after a valid one.
            let mut retyped = saved.clone();
            retyped[8] = chunk_type;
            let mut appended = saved.clone();
            appended.extend(chunk(chunk_type, &[0]));
            for bytes in [retyped, appended] {
                assert_malformed(ItemDoc::load_any(id, &bytes));
                assert_malformed(ItemDoc::load(id, ItemKind::Label, &bytes));
                assert_malformed(ItemDoc::empty(id).apply(&bytes));
            }
        }
    }

    #[test]
    fn broken_chunk_framing_is_refused_before_decoding() {
        let mut bad_magic = chunk(1, &[0]);
        bad_magic[0] = 0;
        let mut long_length = chunk(1, &[]);
        long_length.pop();
        long_length.extend([0x80, 0x80, 0x80, 0x80, 0x01]);
        let mut cut_short = chunk(1, &[0, 0]);
        cut_short.pop();
        let header_only = &chunk(1, &[])[..8];
        for bytes in [&bad_magic[..], &long_length, &cut_short, header_only] {
            assert_malformed(check_chunks("item document", bytes));
        }
    }

    #[test]
    fn oversized_item_bytes_are_refused() {
        let id = ItemId::random();
        let oversized = vec![0; MAX_ITEM_BYTES + 1];
        for result in [
            ItemDoc::load_any(id, &oversized).map(|_| ()),
            ItemDoc::load(id, ItemKind::Label, &oversized).map(|_| ()),
            ItemDoc::empty(id).apply(&oversized),
        ] {
            match result {
                Err(SyncError::InvalidData(message)) => {
                    assert!(message.contains("limit"), "{message}");
                }
                other => panic!("expected the size refusal, got {other:?}"),
            }
        }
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
