//! The JSON and NDJSON readers (F1 section 9).
//!
//! JSON is a top-level array of flat objects or `{ "records": [...] }`.
//! Records are read one by one through serde's streaming visitors, number
//! literals are kept as written (`RawValue`), duplicate keys and nested values
//! are per-record errors, and values inside a record are skipped without
//! recursion, so nesting depth costs no stack.

use std::collections::HashSet;
use std::fmt;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::budget::BudgetClock;
use crate::chars::CharAudit;
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{
    Cell, Diagnostic, Format, HeaderDecision, HeaderMode, HeaderReason, LimitKind, Severity,
    SourceInfo, SourceKind, Table, TableBuilder,
};

/// A problem with one record (the rest of the file is still read).
struct RecordIssue {
    code: &'static str,
    text: Option<String>,
}

/// One element of the array, or one NDJSON line.
enum Elem {
    /// `key -> cell`, in source order, without duplicates.
    Record(Vec<(String, Cell)>),
    /// A bad record.
    Bad(RecordIssue),
    /// A value that is not an object (the first array element decides the shape).
    NotObject,
}

/// Limits the element visitor needs.
#[derive(Clone, Copy)]
struct ElemSeed {
    max_keys: usize,
    max_cell: usize,
}

impl<'de> DeserializeSeed<'de> for ElemSeed {
    type Value = Elem;

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Elem, D::Error> {
        d.deserialize_any(ElemVisitor { seed: self })
    }
}

struct ElemVisitor {
    seed: ElemSeed,
}

fn classify(raw: &str) -> Result<Cell, RecordIssue> {
    match raw.as_bytes().first() {
        Some(b'"') => {
            let s: String = serde_json::from_str(raw).map_err(|_| RecordIssue {
                code: codes::JSON_SYNTAX,
                text: None,
            })?;
            if s.contains('\0') {
                return Err(RecordIssue {
                    code: codes::NUL,
                    text: None,
                });
            }
            Ok(Cell::text(s))
        }
        Some(b't' | b'f') => Ok(Cell::typed(raw, SourceKind::Bool)),
        Some(b'n') => Ok(Cell::empty()),
        Some(b'{' | b'[') => Err(RecordIssue {
            code: codes::JSON_NESTED,
            text: None,
        }),
        _ => Ok(Cell::typed(raw, SourceKind::Number)),
    }
}

impl<'de> Visitor<'de> for ElemVisitor {
    type Value = Elem;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Elem, A::Error> {
        let mut pairs: Vec<(String, Cell)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut issue: Option<RecordIssue> = None;
        let mut keys = 0usize;
        while let Some(key) = map.next_key::<String>()? {
            let raw: Box<RawValue> = map.next_value()?;
            keys += 1;
            if issue.is_some() {
                continue; // keep consuming the object
            }
            // Bound the work on huge keys and strings before decoding them
            // again (a JSON escape is at most six bytes per decoded byte).
            if key.len() > self.seed.max_cell
                || (raw.get().len() > self.seed.max_cell * 6 + 2
                    && !raw.get().starts_with(['{', '[']))
            {
                issue = Some(RecordIssue {
                    code: LimitKind::Cell.code(),
                    text: None,
                });
                continue;
            }
            if key.contains('\0') {
                issue = Some(RecordIssue {
                    code: codes::NUL,
                    text: Some(crate::table::clip_text(&key.replace('\0', "?"))),
                });
                continue;
            }
            if keys > self.seed.max_keys {
                issue = Some(RecordIssue {
                    code: LimitKind::Columns.code(),
                    text: None,
                });
                continue;
            }
            if !seen.insert(key.clone()) {
                issue = Some(RecordIssue {
                    code: codes::JSON_DUPLICATE_KEY,
                    text: Some(crate::table::clip_text(&key)),
                });
                continue;
            }
            match classify(raw.get()) {
                Ok(cell) => pairs.push((key, cell)),
                Err(mut i) => {
                    if i.text.is_none() {
                        i.text = Some(crate::table::clip_text(&key));
                    }
                    issue = Some(i);
                }
            }
        }
        Ok(match issue {
            Some(i) => Elem::Bad(i),
            None => Elem::Record(pairs),
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Elem, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Elem::NotObject)
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
    fn visit_unit<E: de::Error>(self) -> Result<Elem, E> {
        Ok(Elem::NotObject)
    }
}

/// Shared reading state: the table under construction and the column union.
struct State<'c> {
    builder: TableBuilder,
    clock: &'c BudgetClock,
    format: Format,
    limits: Limits,
    keys: Vec<String>,
    key_index: std::collections::HashMap<String, usize>,
    audit: CharAudit,
    consumed: u64,
    events: u64,
    dropped: u64,
    first_dropped_line: Option<u64>,
    bad_records: u64,
    /// A file-level error stored while a visitor unwinds.
    err: Option<DataError>,
}

const BUDGET_STRIDE: u64 = 4096;

impl State<'_> {
    fn too_large(&self, what: LimitKind, limit: u64, row_no: Option<u64>) -> DataError {
        DataError::TooLarge {
            what,
            limit,
            format: Some(self.format),
            row_no,
        }
    }

    fn tick(&mut self, n: u64) -> Result<(), DataError> {
        self.events += n;
        if self.events >= BUDGET_STRIDE {
            self.events = 0;
            self.clock.check()?;
        }
        Ok(())
    }

    /// Add one element as the next data row. `line` is the display line
    /// (record number for arrays, line number for NDJSON).
    fn add(&mut self, elem: Elem, line: u64) -> Result<(), DataError> {
        self.consumed += 1;
        let row_no = self.consumed;
        match elem {
            Elem::Record(pairs) => {
                self.tick(pairs.len() as u64 + 1)?;
                let mut cells: Vec<Cell> = vec![Cell::empty(); self.keys.len()];
                for (k, cell) in pairs {
                    let idx = match self.key_index.get(&k) {
                        Some(&i) => i,
                        None => {
                            let i = self.keys.len();
                            if i >= self.limits.max_columns as usize {
                                return Err(self.too_large(
                                    LimitKind::Columns,
                                    u64::from(self.limits.max_columns),
                                    Some(row_no),
                                ));
                            }
                            self.audit.scan(&k, line);
                            self.key_index.insert(k.clone(), i);
                            self.keys.push(k);
                            cells.push(Cell::empty());
                            i
                        }
                    };
                    self.audit.scan(&cell.text, line);
                    if let Some(slot) = cells.get_mut(idx) {
                        *slot = cell;
                    }
                }
                self.builder.push_row(line, cells)?;
            }
            Elem::Bad(issue) => {
                if issue.code == LimitKind::Columns.code() {
                    return Err(self.too_large(
                        LimitKind::Columns,
                        u64::from(self.limits.max_columns),
                        Some(row_no),
                    ));
                }
                if issue.code == LimitKind::Cell.code() {
                    return Err(self.too_large(
                        LimitKind::Cell,
                        u64::from(self.limits.max_cell_bytes),
                        Some(row_no),
                    ));
                }
                self.bad_records += 1;
                let mut d = Diagnostic::new(issue.code, Severity::Error, issue.text.as_deref());
                d.location = Some(format!("row {row_no} (line {line})"));
                let cells = vec![Cell::empty(); self.keys.len()];
                self.builder.push_row_with(line, cells, false, vec![d])?;
            }
            Elem::NotObject => {
                self.bad_records += 1;
                let mut d = Diagnostic::new(codes::JSON_NESTED, Severity::Error, None);
                d.location = Some(format!("row {row_no} (line {line})"));
                let cells = vec![Cell::empty(); self.keys.len()];
                self.builder.push_row_with(line, cells, false, vec![d])?;
            }
        }
        Ok(())
    }

    fn skip_blank(&mut self, line: u64) -> Result<(), DataError> {
        self.tick(1)?;
        self.consumed += 1;
        self.builder.skip_row();
        self.dropped += 1;
        self.first_dropped_line.get_or_insert(line);
        Ok(())
    }

    fn finish(mut self, decision: HeaderDecision) -> Result<Table, DataError> {
        let width = self.keys.len();
        self.builder.headers(std::mem::take(&mut self.keys))?;
        self.builder.pad_rows_to(width)?;
        self.builder.header_decision(decision);
        if self.dropped > 0 {
            let mut d = Diagnostic::new(codes::W_ROW_EMPTY_DROPPED, Severity::Warning, None);
            d.count = self.dropped;
            d.location = self
                .first_dropped_line
                .map(|l| format!("first at line {l}"));
            self.builder.diagnostic(d);
        }
        for d in self.audit.into_diagnostics() {
            self.builder.diagnostic(d);
        }
        Ok(self.builder.finish())
    }
}

fn decision(rows: u64) -> HeaderDecision {
    HeaderDecision {
        value: HeaderMode::Present,
        reason: if rows == 0 {
            HeaderReason::NoRows
        } else {
            HeaderReason::Default
        },
        needs_confirmation: false,
    }
}

/// What a serde_json error means for us.
enum SynErr {
    /// serde_json's recursion limit (a depth bomb).
    Depth,
    /// Malformed JSON at a position.
    Syntax { line: usize, column: usize },
}

fn syn(e: &serde_json::Error) -> SynErr {
    if e.to_string().contains("recursion limit") {
        SynErr::Depth
    } else {
        SynErr::Syntax {
            line: e.line(),
            column: e.column(),
        }
    }
}

/// The file-level error for a serde_json error (JSON documents).
fn file_error(e: &serde_json::Error, limits: &Limits, format: Format) -> DataError {
    match syn(e) {
        SynErr::Depth => DataError::TooLarge {
            what: LimitKind::JsonDepth,
            limit: u64::from(limits.max_json_depth),
            format: Some(format),
            row_no: None,
        },
        SynErr::Syntax { line, column } => DataError::Format {
            code: codes::JSON_SYNTAX,
            message: format!("invalid JSON at line {line} column {column}"),
            row_no: None,
        },
    }
}

/// Visitor for the top level: the array, or the `records` wrapper.
struct TopVisitor<'a, 'c> {
    st: &'a mut State<'c>,
    /// Visiting the value of `records`: only an array is acceptable there.
    in_records: bool,
}

struct ArraySeed<'a, 'c> {
    st: &'a mut State<'c>,
}

impl<'de> DeserializeSeed<'de> for ArraySeed<'_, '_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(TopVisitor {
            st: self.st,
            in_records: true,
        })
    }
}

impl<'de> Visitor<'de> for TopVisitor<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of objects")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let seed = ElemSeed {
            max_keys: self.st.limits.max_columns as usize,
            max_cell: self.st.limits.max_cell_bytes as usize,
        };
        let mut n = 0u64;
        while let Some(elem) = seq.next_element_seed(seed)? {
            n += 1;
            let outcome = if n == 1 && matches!(elem, Elem::NotObject) {
                Err(DataError::Format {
                    code: codes::JSON_SHAPE,
                    message: "the top-level array must hold objects".into(),
                    row_no: Some(1),
                })
            } else {
                self.st.add(elem, n)
            };
            if let Err(e) = outcome {
                self.st.err = Some(e);
                return Err(de::Error::custom("reader stopped"));
            }
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        if self.in_records {
            return self.shape();
        }
        let mut found = false;
        while let Some(key) = map.next_key::<String>()? {
            if key == "records" {
                if found {
                    self.st.err = Some(DataError::Format {
                        code: codes::JSON_DUPLICATE_KEY,
                        message: "the key records appears twice".into(),
                        row_no: None,
                    });
                    return Err(de::Error::custom("reader stopped"));
                }
                found = true;
                map.next_value_seed(ArraySeed { st: &mut *self.st })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        if !found {
            self.st.err = Some(DataError::Format {
                code: codes::JSON_SHAPE,
                message: "the top-level object has no records array".into(),
                row_no: None,
            });
            return Err(de::Error::custom("reader stopped"));
        }
        Ok(())
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        self.shape()
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        self.shape()
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        self.shape()
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        self.shape()
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        self.shape()
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.shape()
    }
}

impl TopVisitor<'_, '_> {
    fn shape<E: de::Error>(self) -> Result<(), E> {
        self.st.err = Some(DataError::Format {
            code: codes::JSON_SHAPE,
            message: "the top-level value must be an array or an object with records".into(),
            row_no: None,
        });
        Err(de::Error::custom("reader stopped"))
    }
}

fn new_state<'c>(
    format: Format,
    limits: Limits,
    source: SourceInfo,
    clock: &'c BudgetClock,
) -> Result<State<'c>, DataError> {
    if limits.max_json_depth < 2 {
        // An array of flat objects needs two levels.
        return Err(DataError::TooLarge {
            what: LimitKind::JsonDepth,
            limit: u64::from(limits.max_json_depth),
            format: Some(format),
            row_no: None,
        });
    }
    Ok(State {
        builder: TableBuilder::new(source, limits),
        clock,
        format,
        limits,
        keys: Vec::new(),
        key_index: std::collections::HashMap::new(),
        audit: CharAudit::default(),
        consumed: 0,
        events: 0,
        dropped: 0,
        first_dropped_line: None,
        bad_records: 0,
        err: None,
    })
}

/// Read a JSON document (an array of flat objects, or `{"records": [...]}`).
pub(crate) fn read_json(
    text: &str,
    limits: Limits,
    source: SourceInfo,
    clock: &BudgetClock,
) -> Result<Table, DataError> {
    let mut st = new_state(Format::Json, limits, source, clock)?;
    let result = {
        let mut de = serde_json::Deserializer::from_str(text);
        let r = serde::Deserializer::deserialize_any(
            &mut de,
            TopVisitor {
                st: &mut st,
                in_records: false,
            },
        );
        r.and_then(|()| de.end())
    };
    if let Some(e) = st.err.take() {
        return Err(e);
    }
    if let Err(e) = result {
        return Err(file_error(&e, &limits, Format::Json));
    }
    let rows = st.consumed;
    st.finish(decision(rows))
}

/// Read NDJSON: one JSON object per LF-terminated line.
pub(crate) fn read_ndjson(
    text: &str,
    limits: Limits,
    source: SourceInfo,
    clock: &BudgetClock,
) -> Result<Table, DataError> {
    let mut st = new_state(Format::Ndjson, limits, source, clock)?;
    let seed = ElemSeed {
        max_keys: limits.max_columns as usize,
        max_cell: limits.max_cell_bytes as usize,
    };
    let mut rest = text;
    let mut line_no = 0u64;
    while !rest.is_empty() {
        line_no += 1;
        let (line, next) = match rest.find('\n') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        rest = next;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.len() > limits.max_line_bytes as usize {
            return Err(DataError::TooLarge {
                what: LimitKind::Line,
                limit: u64::from(limits.max_line_bytes),
                format: Some(Format::Ndjson),
                row_no: Some(st.consumed + 1),
            });
        }
        if line.trim_matches([' ', '\t', '\r']).is_empty() {
            st.skip_blank(line_no)?;
            continue;
        }
        let parsed = {
            let mut de = serde_json::Deserializer::from_str(line);
            let r = DeserializeSeed::deserialize(seed, &mut de);
            r.and_then(|e| de.end().map(|()| e))
        };
        let elem = match parsed {
            Ok(e) => e,
            Err(e) => match syn(&e) {
                SynErr::Depth => Elem::Bad(RecordIssue {
                    code: codes::JSON_NESTED,
                    text: None,
                }),
                // The position only: never echo the line (F1-088).
                SynErr::Syntax { column, .. } => Elem::Bad(RecordIssue {
                    code: codes::JSON_SYNTAX,
                    text: Some(format!("column {column}")),
                }),
            },
        };
        st.add(elem, line_no)?;
    }
    let rows = st.consumed;
    st.finish(decision(rows))
}
