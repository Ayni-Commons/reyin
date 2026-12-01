//! Structured-label admission meter (contract revision 5).
//!
//! Pass 1 walks the descriptor JSON without building a serde_json Value tree:
//! it counts nodes/string bytes/depth, rejects the serde reserved-key prefix on
//! DECODED keys, and returns a lease the descriptor must charge before pass 2.
#![forbid(unsafe_code)]

use std::cell::Cell;
use std::fmt;
use std::mem::size_of;

use crate::budget::{Budget, Reservation};
use reyin_model::{Error, ErrorCode};
use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

/// Max input bytes for a structured label descriptor.
pub(crate) const MAX_INPUT: usize = 1024 * 1024;
/// Max JSON nodes (values plus object keys).
pub(crate) const MAX_NODES: u64 = 32_768;
/// Max decoded string bytes (values plus keys).
pub(crate) const MAX_STRINGS: u64 = 1024 * 1024;
/// Max nesting (model MAX_JSON_DEPTH 32 plus the envelope).
pub(crate) const MAX_DEPTH: u32 = 33;
/// serde_json private sentinel prefix; rejected on any decoded object key.
pub(crate) const RESERVED_PREFIX: &str = "$serde_json::private::";

/// Metered shape of a descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// JSON value nodes plus object keys.
    pub nodes: u64,
    /// Decoded byte length of all strings and keys.
    pub strings: u64,
    /// Deepest node visited (top level is 0).
    pub depth: u32,
}

impl Counts {
    fn node(depth: u32) -> Self {
        Self {
            nodes: 1,
            strings: 0,
            depth,
        }
    }
    fn string(depth: u32, len: usize) -> Self {
        Self {
            nodes: 1,
            strings: len as u64,
            depth,
        }
    }
}

/// Pass-1 rejection reason, mapped to a fixed ABI error below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeterError {
    /// A decoded object key starts with the reserved serde prefix.
    ReservedKey,
    /// Nesting exceeds MAX_DEPTH.
    TooDeep,
    /// Node count exceeds MAX_NODES.
    TooManyNodes,
    /// String bytes exceed MAX_STRINGS.
    TooManyStrings,
    /// Input exceeds MAX_INPUT.
    InputTooLarge,
    /// Input is not valid JSON or not a single JSON value.
    Invalid,
}

impl MeterError {
    /// Fixed error: no serde/label content is ever echoed.
    pub(crate) fn to_error(self) -> Error {
        match self {
            Self::TooManyNodes | Self::TooManyStrings | Self::TooDeep | Self::InputTooLarge => {
                Error::new(
                    ErrorCode::EDocumentTooLarge,
                    "structured label exceeds limits",
                )
            }
            _ => Error::new(
                ErrorCode::EInvalidDocument,
                "invalid structured label descriptor",
            ),
        }
    }
}

struct Meter<'a> {
    depth: u32,
    fail: &'a Cell<Option<MeterError>>,
}

fn fail<E: serde::de::Error>(cell: &Cell<Option<MeterError>>, err: MeterError) -> E {
    cell.set(Some(err));
    E::custom("reyin label meter limit")
}

impl<'a> Meter<'a> {
    fn child(&self) -> Meter<'a> {
        Meter {
            depth: self.depth + 1,
            fail: self.fail,
        }
    }
    fn merge(&self, mut acc: Counts, add: Counts) -> Result<Counts, MeterError> {
        acc.nodes += add.nodes;
        if acc.nodes > MAX_NODES {
            return Err(MeterError::TooManyNodes);
        }
        acc.strings += add.strings;
        if acc.strings > MAX_STRINGS {
            return Err(MeterError::TooManyStrings);
        }
        acc.depth = acc.depth.max(add.depth);
        Ok(acc)
    }
}

impl<'de, 'a> Visitor<'de> for Meter<'a> {
    type Value = Counts;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a structured label descriptor")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_i64<E>(self, _: i64) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_u64<E>(self, _: u64) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_f64<E>(self, _: f64) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_unit<E>(self) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_none<E>(self) -> Result<Counts, E> {
        Ok(Counts::node(self.depth))
    }
    fn visit_some<D>(self, de: D) -> Result<Counts, D::Error>
    where
        D: Deserializer<'de>,
    {
        de.deserialize_any(self)
    }
    fn visit_str<E>(self, s: &str) -> Result<Counts, E>
    where
        E: serde::de::Error,
    {
        if s.len() as u64 > MAX_STRINGS {
            return Err(fail(self.fail, MeterError::TooManyStrings));
        }
        Ok(Counts::string(self.depth, s.len()))
    }
    fn visit_borrowed_str<E>(self, s: &'de str) -> Result<Counts, E>
    where
        E: serde::de::Error,
    {
        if s.len() as u64 > MAX_STRINGS {
            return Err(fail(self.fail, MeterError::TooManyStrings));
        }
        Ok(Counts::string(self.depth, s.len()))
    }
    fn visit_string<E>(self, s: String) -> Result<Counts, E>
    where
        E: serde::de::Error,
    {
        if s.len() as u64 > MAX_STRINGS {
            return Err(fail(self.fail, MeterError::TooManyStrings));
        }
        Ok(Counts::string(self.depth, s.len()))
    }
    fn visit_bytes<E>(self, b: &[u8]) -> Result<Counts, E> {
        Ok(Counts::string(self.depth, b.len()))
    }
    fn visit_byte_buf<E>(self, b: Vec<u8>) -> Result<Counts, E> {
        Ok(Counts::string(self.depth, b.len()))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Counts, A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.depth + 1 > MAX_DEPTH {
            return Err(fail(self.fail, MeterError::TooDeep));
        }
        let mut acc = Counts::node(self.depth);
        while let Some(value) = seq.next_element_seed(self.child())? {
            match self.merge(acc, value) {
                Ok(merged) => acc = merged,
                Err(err) => return Err(fail(self.fail, err)),
            }
        }
        Ok(acc)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Counts, A::Error>
    where
        A: MapAccess<'de>,
    {
        if self.depth + 1 > MAX_DEPTH {
            return Err(fail(self.fail, MeterError::TooDeep));
        }
        let mut acc = Counts::node(self.depth);
        while let Some(key) = map.next_key::<String>()? {
            // The key is already decoded (visit_str/visit_string on serde's
            // side), so escaped sentinels are caught here too.
            if key.starts_with(RESERVED_PREFIX) {
                return Err(fail(self.fail, MeterError::ReservedKey));
            }
            match self.merge(acc, Counts::string(self.depth, key.len())) {
                Ok(merged) => acc = merged,
                Err(err) => return Err(fail(self.fail, err)),
            }
            let value = map.next_value_seed(self.child())?;
            match self.merge(acc, value) {
                Ok(merged) => acc = merged,
                Err(err) => return Err(fail(self.fail, err)),
            }
        }
        Ok(acc)
    }
}

impl<'de, 'a> DeserializeSeed<'de> for Meter<'a> {
    type Value = Counts;
    fn deserialize<D>(self, de: D) -> Result<Counts, D::Error>
    where
        D: Deserializer<'de>,
    {
        de.deserialize_any(self)
    }
}

/// Meter a descriptor without building a Value tree.
pub(crate) fn meter(input: &[u8]) -> Result<Counts, MeterError> {
    if input.len() > MAX_INPUT {
        return Err(MeterError::InputTooLarge);
    }
    let fail = Cell::new(None);
    let mut de = serde_json::Deserializer::from_slice(input);
    let result = Meter {
        depth: 0,
        fail: &fail,
    }
    .deserialize(&mut de);
    match result {
        Ok(counts) => {
            de.end().map_err(|_| MeterError::Invalid)?;
            Ok(counts)
        }
        Err(_) => Err(fail.get().unwrap_or(MeterError::Invalid)),
    }
}

/// The per-descriptor memory lease (bytes) charged before pass 2.
pub(crate) fn lease(counts: &Counts, input_len: usize) -> usize {
    let node_charge = 5 * size_of::<serde_json::Value>()
        + size_of::<reyin_model::label::Element>()
        + 3 * size_of::<usize>()
        + 96;
    counts.nodes as usize * (node_charge + 64) + 3 * counts.strings as usize + input_len + 64 * 1024
}

/// Max data-merge records (core MAX_LABELS).
pub(crate) const MAX_RECORDS: usize = 1000;
/// Core expansion headroom (8MiB serialization + 64MiB output + slack) held
/// across submit_with for a structured label.
pub(crate) const CORE_HEADROOM: usize = 80 * 1024 * 1024;

/// A descriptor admission: byte-format (existing path) or structured label.
pub(crate) enum Admission {
    Bytes {
        format: reyin_model::document::DocumentFormat,
    },
    Structured {
        document: Box<reyin_model::label::LabelDocument>,
        records: Vec<serde_json::Map<String, serde_json::Value>>,
        /// Pass-1 lease, reserved before the owned decode.
        _lease: Reservation,
        /// Core expansion headroom, held through submit_with.
        _headroom: Reservation,
    },
}

/// The descriptor envelope: exactly one of format / label.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    #[serde(default)]
    format: Option<reyin_model::document::DocumentFormat>,
    #[serde(default)]
    label: Option<Box<reyin_model::label::LabelDocument>>,
    #[serde(default)]
    records: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
}

fn invalid() -> Error {
    Error::new(
        ErrorCode::EInvalidDocument,
        "invalid structured label descriptor",
    )
}
fn too_large() -> Error {
    Error::new(
        ErrorCode::EDocumentTooLarge,
        "structured label exceeds limits",
    )
}
fn unsupported() -> Error {
    Error::new(
        ErrorCode::EUnsupportedOption,
        "secret label documents are not supported through the C ABI",
    )
}

fn busy() -> Error {
    Error::retryable(ErrorCode::ETransportBusy, "structured label admission busy")
}

/// Walk the decoded Value-bearing fragments and require their combined
/// node/string/depth counts not to exceed the pass-1 meter. A faithful decode
/// is a subset of the raw bytes, so any hidden expansion trips this aggregate
/// tripwire; it also rejects reserved decoded keys as defense in depth. It is
/// not a per-fragment detector: the reserved-key rejection in pass 1 is the
/// primary guard.
fn walk_value(value: &serde_json::Value, depth: u32, walked: &mut Counts) -> Result<(), Error> {
    if depth > MAX_DEPTH {
        return Err(invalid());
    }
    walked.depth = walked.depth.max(depth);
    walked.nodes += 1;
    if walked.nodes > MAX_NODES {
        return Err(too_large());
    }
    match value {
        serde_json::Value::String(text) => {
            walked.strings += text.len() as u64;
            if walked.strings > MAX_STRINGS {
                return Err(too_large());
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                walk_value(item, depth + 1, walked)?;
            }
        }
        serde_json::Value::Object(map) => {
            for (key, val) in map {
                if key.starts_with(RESERVED_PREFIX) {
                    return Err(invalid());
                }
                walked.nodes += 1;
                walked.strings += key.len() as u64;
                if walked.nodes > MAX_NODES || walked.strings > MAX_STRINGS {
                    return Err(too_large());
                }
                walk_value(val, depth + 1, walked)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn walk_element(
    element: &reyin_model::label::Element,
    depth: u32,
    walked: &mut Counts,
) -> Result<(), Error> {
    match element {
        reyin_model::label::Element::Qr(qr) => walk_value(&qr.payload, depth, walked),
        reyin_model::label::Element::Matrix2d(matrix) => {
            for (key, value) in &matrix.options {
                if key.starts_with(RESERVED_PREFIX) {
                    return Err(invalid());
                }
                walked.nodes += 1;
                walked.strings += key.len() as u64;
                if walked.nodes > MAX_NODES || walked.strings > MAX_STRINGS {
                    return Err(too_large());
                }
                walk_value(value, depth, walked)?;
            }
            Ok(())
        }
        reyin_model::label::Element::Group(group) => {
            for child in &group.children {
                walk_element(child, depth, walked)?;
            }
            Ok(())
        }
        // Known elements with no serde_json Value or Map field: there is no
        // fragment to walk. Listed by name so a new model variant lands in the
        // refusing arm below until someone classifies it here.
        reyin_model::label::Element::Text(_)
        | reyin_model::label::Element::Barcode(_)
        | reyin_model::label::Element::Image(_)
        | reyin_model::label::Element::Line(_)
        | reyin_model::label::Element::Rect(_)
        | reyin_model::label::Element::Ellipse(_)
        | reyin_model::label::Element::Date(_)
        | reyin_model::label::Element::Counter(_)
        | reyin_model::label::Element::Table(_)
        | reyin_model::label::Element::RawPassthrough(_) => Ok(()),
        // Element is non_exhaustive: an unknown element has unmetered fragments,
        // so refuse it instead of skipping the defense-in-depth pass.
        _ => Err(invalid()),
    }
}

/// Defense-in-depth tripwire over the decoded fragments (records, variable
/// defaults, QR payloads, matrix options). Not a prevention: the reserved-key
/// rejection in pass 1 is the primary guard.
pub(crate) fn verify_fragments(
    document: &reyin_model::label::LabelDocument,
    records: &[serde_json::Map<String, serde_json::Value>],
    metered: &Counts,
) -> Result<(), Error> {
    let mut walked = Counts::default();
    for variable in &document.variables {
        if let Some(default) = &variable.default {
            walk_value(default, 0, &mut walked)?;
        }
    }
    for element in &document.elements {
        walk_element(element, 0, &mut walked)?;
    }
    for record in records {
        for (key, value) in record {
            if key.starts_with(RESERVED_PREFIX) {
                return Err(invalid());
            }
            walked.nodes += 1;
            walked.strings += key.len() as u64;
            if walked.nodes > MAX_NODES || walked.strings > MAX_STRINGS {
                return Err(too_large());
            }
            walk_value(value, 0, &mut walked)?;
        }
    }
    if walked.nodes > metered.nodes
        || walked.strings > metered.strings
        || walked.depth > metered.depth
    {
        return Err(invalid());
    }
    Ok(())
}

/// Meter then decode a descriptor (pass 1 + pass 2 admission).
pub(crate) fn admit(input: &[u8], budget: &Budget) -> Result<Admission, Error> {
    let counts = meter(input).map_err(MeterError::to_error)?;
    let lease_bytes = lease(&counts, input.len());
    // Reserve the lease BEFORE the owned decode: a second concurrent caller must
    // not build an unaccounted label/records tree, and a failed reservation must
    // happen before any decode work.
    let lease = budget.reserve(lease_bytes).map_err(|_| busy())?;
    let env: Envelope = serde_json::from_slice(input).map_err(|_| invalid())?;
    match (env.format, env.label, env.records) {
        (Some(format), None, None) => {
            // The byte path charges its own parse_fixed reservation.
            drop(lease);
            Ok(Admission::Bytes { format })
        }
        (None, Some(document), records) => {
            let records = records.unwrap_or_default();
            if records.len() > MAX_RECORDS {
                return Err(too_large());
            }
            if document.has_secrets() {
                return Err(unsupported());
            }
            verify_fragments(&document, &records, &counts)?;
            let headroom = budget.reserve(CORE_HEADROOM).map_err(|_| busy())?;
            Ok(Admission::Structured {
                document,
                records,
                _lease: lease,
                _headroom: headroom,
            })
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn test_budget() -> crate::budget::Budget {
        crate::budget::Budget::new(crate::budget::Counter::new(1 << 30), 1 << 30)
    }

    #[test]
    fn reserved_key_is_rejected_raw_and_escaped() {
        assert_eq!(
            meter(br#"{"$serde_json::private::RawValue":"[]"}"#),
            Err(MeterError::ReservedKey)
        );
        // Escaped form decodes to the same key and must also be rejected.
        assert_eq!(
            meter(br#"{"$serde_json\u003a\u003aprivate\u003a\u003aRawValue":"[]"}"#),
            Err(MeterError::ReservedKey)
        );
        // A record-like value keyed by the sentinel is caught too.
        assert_eq!(
            meter(br#"{"label":{},"records":[{"$serde_json::private::Number":"1"}]}"#),
            Err(MeterError::ReservedKey)
        );
    }

    #[test]
    fn valid_label_counts_nodes_and_strings() {
        let counts = meter(br#"{"format":"label","options":{"copies":2}}"#).unwrap();
        assert!(counts.nodes >= 4);
        assert!(counts.strings >= 10);
        assert!(counts.depth >= 2);
        // The lease is positive and monotonic in node count.
        let l = lease(&counts, 64);
        assert!(l > 0);
        let bigger = Counts {
            nodes: counts.nodes + 10,
            ..counts
        };
        assert!(lease(&bigger, 64) > l);
    }

    #[test]
    fn depth_bound_is_enforced() {
        let mut doc = String::new();
        for _ in 0..(MAX_DEPTH as usize + 1) {
            doc.push('[');
        }
        for _ in 0..(MAX_DEPTH as usize + 1) {
            doc.push(']');
        }
        assert_eq!(meter(doc.as_bytes()), Err(MeterError::TooDeep));
    }

    #[test]
    fn node_and_string_caps_are_enforced() {
        let mut doc = String::from("[");
        for i in 0..(MAX_NODES as usize) {
            if i > 0 {
                doc.push(',');
            }
            doc.push('1');
        }
        doc.push(']');
        assert_eq!(meter(doc.as_bytes()), Err(MeterError::TooManyNodes));

        // A string larger than MAX_STRINGS also makes the input larger than
        // MAX_INPUT (the constants are equal), so the input cap fires first.
        let big = format!("[\"{}\"]", "a".repeat(MAX_STRINGS as usize));
        assert_eq!(meter(big.as_bytes()), Err(MeterError::InputTooLarge));
    }

    #[test]
    fn invalid_json_is_rejected() {
        assert_eq!(meter(br#"{"a":}"#), Err(MeterError::Invalid));
        assert_eq!(meter(b"1 2"), Err(MeterError::Invalid));
        assert_eq!(meter(b""), Err(MeterError::Invalid));
    }

    #[test]
    fn admit_accepts_byte_format_and_rejects_mixed_or_empty() {
        let budget = test_budget();
        let bytes = admit(br#"{"format":"png"}"#, &budget).unwrap();
        assert!(matches!(
            bytes,
            Admission::Bytes {
                format: reyin_model::document::DocumentFormat::Png
            }
        ));
        assert!(admit(br#"{}"#, &budget).is_err());
        assert!(admit(br#"{"format":"png","label":{}}"#, &budget).is_err());
        assert!(admit(br#"{"label":{}}"#, &budget).is_err());
    }

    /// A minimal label descriptor holding the given elements.
    fn descriptor(elements: &str) -> String {
        format!(
            r#"{{"label":{{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t","media":{{"size":{{"width":101600,"length":152400}},"kind":"die-cut","dpi":"use-printer"}},"margins":{{"top":0,"right":0,"bottom":0,"left":0}},"variables":[],"elements":[{elements}],"meta":{{"created":"2026-10-31T09:15:00Z","modified":"2026-10-31T09:15:00Z","tags":[],"template":false}}}},"records":[{{"a":"b"}}]}}"#
        )
    }

    /// Every element kind the model knows that carries no JSON fragment.
    const PLAIN_ELEMENTS: &[&str] = &[
        r#"{"type":"text","id":"e","frame":{"x":0,"y":0,"w":9000,"h":5000},"text":"Hi {{a}}"}"#,
        r#"{"type":"barcode","id":"e","frame":{"x":0,"y":0,"w":40000,"h":12000},"symbology":"code128","data":"ABC","moduleUm":330,"heightUm":12000,"humanReadable":"none"}"#,
        r#"{"type":"image","id":"e","frame":{"x":0,"y":0,"w":20000,"h":10000},"source":"sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824","fit":"contain","dither":{"threshold":{"level":128}}}"#,
        r#"{"type":"line","id":"e","frame":{"x":0,"y":0,"w":90000,"h":0},"x2":90000,"y2":0,"thicknessUm":200}"#,
        r#"{"type":"rect","id":"e","frame":{"x":0,"y":0,"w":40000,"h":20000},"strokeUm":150,"fill":"none","cornerRadiusUm":0}"#,
        r#"{"type":"ellipse","id":"e","frame":{"x":0,"y":0,"w":20000,"h":10000},"strokeUm":100,"fill":"black"}"#,
        r#"{"type":"date","id":"e","frame":{"x":0,"y":0,"w":30000,"h":5000},"format":"dd/MM/yyyy"}"#,
        r#"{"type":"counter","id":"e","frame":{"x":0,"y":0,"w":30000,"h":5000},"name":"serials","start":1,"step":1,"pad":5,"prefix":"","suffix":""}"#,
        r#"{"type":"table","id":"e","frame":{"x":0,"y":0,"w":90000,"h":30000},"columns":[90000],"rows":[[{"text":"Widget"}]],"borders":true}"#,
        r#"{"type":"raw-passthrough","id":"e","frame":{"x":0,"y":0,"w":0,"h":0},"language":"zpl","data":"^FO50,50^FDX^FS"}"#,
    ];

    #[test]
    fn admit_accepts_every_known_element_without_json_fragments() {
        // Regression: the fail-closed arm for unknown elements once refused
        // every known element except qr, matrix2d and group, so no ordinary
        // label (text, barcode, ...) could be submitted through the C ABI.
        let budget = test_budget();
        for element in PLAIN_ELEMENTS {
            // The fixture must be a document the model itself accepts.
            let parsed: Result<Envelope, _> = serde_json::from_str(&descriptor(element));
            assert!(parsed.is_ok(), "fixture does not parse: {element}");
            for wrapped in [
                (*element).to_owned(),
                format!(
                    r#"{{"type":"group","id":"g","frame":{{"x":0,"y":0,"w":90000,"h":90000}},"children":[{element}]}}"#
                ),
            ] {
                let admitted = admit(descriptor(&wrapped).as_bytes(), &budget);
                assert!(
                    matches!(admitted, Ok(Admission::Structured { .. })),
                    "refused: {wrapped}"
                );
            }
        }
    }

    #[test]
    fn admit_still_meters_fragments_beside_plain_elements() {
        // A qr payload next to a text element is still walked: the reserved
        // key is refused in pass 1 and by the fragment walk.
        let budget = test_budget();
        let qr = r#"{"type":"qr","id":"q","frame":{"x":0,"y":0,"w":20000,"h":20000},"payload":{"v":"url","url":"https://example.com"},"ecc":"M","minModuleUm":400}"#;
        let ok = descriptor(&format!("{},{qr}", PLAIN_ELEMENTS[0]));
        assert!(matches!(
            admit(ok.as_bytes(), &budget),
            Ok(Admission::Structured { .. })
        ));
        let document: Envelope = serde_json::from_str(&ok).unwrap();
        let document = document.label.unwrap();
        let zero = Counts::default();
        assert!(verify_fragments(&document, &[], &zero).is_err());
    }

    #[test]
    fn fragment_walk_counts_and_bounds() {
        let value: serde_json::Value = serde_json::from_str(r#"{"a":[1,"xy"]}"#).unwrap();
        let mut walked = Counts::default();
        walk_value(&value, 0, &mut walked).unwrap();
        // object + key "a" + array + number + string = 5 nodes; strings "a"+"xy" = 3.
        assert_eq!(walked.nodes, 5);
        assert_eq!(walked.strings, 3);

        // Depth bound is enforced by the walk too.
        let mut deep: serde_json::Value = serde_json::Value::Bool(true);
        for _ in 0..(MAX_DEPTH as usize + 2) {
            deep = serde_json::Value::Array(vec![deep]);
        }
        let mut walked = Counts::default();
        assert!(walk_value(&deep, 0, &mut walked).is_err());
    }
}
