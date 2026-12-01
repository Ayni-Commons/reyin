//! The shared-strings part (F1-132, F1-171).
//!
//! `count` and `uniqueCount` are checked as digits and never used to size
//! anything; storage grows with the items actually read, in chunks of 16,384
//! so that no single allocation exceeds 4 MiB, under the item limit
//! (`E-LIMIT-SST`) and the shared-string text budget (`E-LIMIT-DECODED`).

use std::io::Read;

use super::allow::Part;
use super::text::decode_xstring;
use super::walk::{Step, Walker};
use super::xml::XmlReader;
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

const CHUNK_ITEMS: usize = 16_384;

fn too_large(what: LimitKind, limit: u64) -> DataError {
    DataError::TooLarge {
        what,
        limit,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

fn invalid(what: &'static str) -> DataError {
    DataError::format(codes::WORKBOOK_INVALID, what, None, None)
}

/// The shared strings.
#[derive(Debug, Default)]
pub(super) struct Sst {
    chunks: Vec<Vec<Box<str>>>,
    len: usize,
    /// Indices whose text holds an invalid `_xHHHH_` escape (NUL, lone surrogate): a per-row error when used.
    bad: Vec<u32>,
}

impl Sst {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// The text of item `i`: `None` outside the table, `Some(Err(()))` for an
    /// item with an invalid escape.
    pub(super) fn get(&self, i: usize) -> Option<Result<&str, ()>> {
        if i >= self.len {
            return None;
        }
        if self.bad.binary_search(&(i as u32)).is_ok() {
            return Some(Err(()));
        }
        self.chunks
            .get(i / CHUNK_ITEMS)
            .and_then(|c| c.get(i % CHUNK_ITEMS))
            .map(|s| Ok(&**s))
    }

    fn push(&mut self, text: Box<str>, bad: bool) {
        if self.chunks.last().is_none_or(|c| c.len() >= CHUNK_ITEMS) {
            self.chunks.push(Vec::new());
        }
        if let Some(c) = self.chunks.last_mut() {
            c.push(text);
        }
        if bad {
            self.bad.push(self.len as u32);
        }
        self.len += 1;
    }
}

/// Check a `count` or `uniqueCount` value: digits only, never used for sizing (F1-132).
fn check_count(s: &str) -> Result<(), DataError> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("a count attribute is not a number"));
    }
    Ok(())
}

/// Read the shared-strings part.
pub(super) fn read<R: Read>(rd: &mut XmlReader<'_, R>, limits: &Limits) -> Result<Sst, DataError> {
    let mut walk = Walker::new(Part::Sst);
    let mut sst = Sst::default();
    let mut budget = 0u64;
    let mut raw = String::new();
    let mut in_item = false;
    // `t` directly in `si`, or in a run `r` of it: the text counts; `rPh` is opaque, so never seen here.
    loop {
        match walk.next(rd)? {
            Step::Done => return Ok(sst),
            Step::Open(spec) => match spec.name {
                "sst" => {
                    for a in rd.element().attrs() {
                        check_count(&a.value)?;
                    }
                }
                "si" => {
                    if sst.len() >= limits.max_sst_items as usize {
                        return Err(too_large(LimitKind::Sst, u64::from(limits.max_sst_items)));
                    }
                    raw.clear();
                    in_item = true;
                }
                _ => {}
            },
            Step::Text => {
                if in_item {
                    // Escapes can make the decoded text shorter, never longer: seven bytes give one.
                    if raw.len().saturating_add(rd.text().len())
                        > (limits.max_cell_bytes as usize).saturating_mul(7)
                    {
                        return Err(too_large(LimitKind::Cell, u64::from(limits.max_cell_bytes)));
                    }
                    raw.push_str(rd.text());
                }
            }
            Step::Close(spec) if spec.name == "si" => {
                in_item = false;
                let (text, bad): (Box<str>, bool) = match decode_xstring(&raw) {
                    Ok(t) => (t.as_ref().into(), false),
                    Err(()) => (Box::from(""), true),
                };
                if text.len() > limits.max_cell_bytes as usize {
                    return Err(too_large(LimitKind::Cell, u64::from(limits.max_cell_bytes)));
                }
                budget = budget.saturating_add(text.len() as u64);
                if budget > limits.max_decoded_bytes {
                    return Err(too_large(LimitKind::Decoded, limits.max_decoded_bytes));
                }
                sst.push(text, bad);
            }
            Step::Close(_) => {}
        }
    }
}
