//! The styles part, read for number-format and date detection only (F1-134).
//!
//! `numFmts/numFmt` and `cellXfs/xf` are read; fonts, fills, borders and the
//! rest are opaque subtrees that are never copied. The table holds one small
//! class per `xf`, never a clone of a font, fill, border or format string.

use std::io::Read;

use super::allow::Part;
use super::numfmt::{NumClass, builtin, classify_code};
use super::walk::{Step, Walker};
use super::xml::XmlReader;
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

fn styles_limit(limit: u64) -> DataError {
    DataError::TooLarge {
        what: LimitKind::Styles,
        limit,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

fn numfmt_error(what: &'static str) -> DataError {
    DataError::format(codes::XLSX_NUMFMT, what, None, None)
}

fn invalid(what: &'static str) -> DataError {
    DataError::format(codes::WORKBOOK_INVALID, what, None, None)
}

/// Parse an unsigned decimal of 1 to 10 digits.
pub(super) fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The classes of the `cellXfs` records, in order.
#[derive(Debug, Default)]
pub(super) struct StyleTable {
    classes: Vec<NumClass>,
}

impl StyleTable {
    /// The class of style index `s`; `None` when outside the table (F1-134).
    /// An absent styles part accepts only index 0 (General).
    pub(super) fn class_of(&self, s: u32) -> Option<NumClass> {
        if self.classes.is_empty() && s == 0 {
            return Some(NumClass::Plain);
        }
        self.classes.get(s as usize).copied()
    }
}

/// Read the styles part.
pub(super) fn read<R: Read>(
    rd: &mut XmlReader<'_, R>,
    limits: &Limits,
) -> Result<StyleTable, DataError> {
    let mut walk = Walker::new(Part::Styles);
    let mut defined: Vec<(u32, NumClass)> = Vec::new();
    let mut xf_ids: Vec<u32> = Vec::new();
    let mut seen_numfmts = false;
    let mut seen_xfs = false;
    loop {
        match walk.next(rd)? {
            Step::Done => break,
            Step::Open(spec) => match spec.name {
                "numFmts" => {
                    if std::mem::replace(&mut seen_numfmts, true) {
                        return Err(invalid("numFmts appears twice"));
                    }
                }
                "cellXfs" => {
                    if std::mem::replace(&mut seen_xfs, true) {
                        return Err(invalid("cellXfs appears twice"));
                    }
                }
                "numFmt" => {
                    let e = rd.element();
                    let (Some(id), Some(code)) = (e.get("numFmtId"), e.get("formatCode")) else {
                        return Err(invalid("a numFmt needs numFmtId and formatCode"));
                    };
                    let id = parse_u32(id).ok_or_else(|| invalid("a numFmtId is not a number"))?;
                    if code.chars().count() > 255 || code.len() > 1_024 {
                        return Err(styles_limit(255));
                    }
                    if defined.len() >= limits.max_numfmts as usize {
                        return Err(styles_limit(u64::from(limits.max_numfmts)));
                    }
                    let class = classify_code(code);
                    // A producer writes locale currency and number codes under built-in ids (5 to 8,
                    // 41 to 44). That is accepted when both the built-in and the code are plain numbers;
                    // a date, time or text id is never redefined.
                    if id < 164
                        && !(builtin(id) == Some(NumClass::Plain) && class == NumClass::Plain)
                    {
                        return Err(numfmt_error("a built-in number format id is redefined"));
                    }
                    if defined.iter().any(|(d, _)| *d == id) {
                        return Err(numfmt_error("a number format id is defined twice"));
                    }
                    defined.push((id, class));
                }
                "xf" => {
                    // Only the `cellXfs` records count: an `xf` elsewhere is not allowed by the table.
                    if xf_ids.len() >= limits.max_styles as usize {
                        return Err(styles_limit(u64::from(limits.max_styles)));
                    }
                    let id = match rd.element().get("numFmtId") {
                        None => 0,
                        Some(v) => {
                            parse_u32(v).ok_or_else(|| invalid("a numFmtId is not a number"))?
                        }
                    };
                    xf_ids.push(id);
                }
                _ => {}
            },
            Step::Close(_) | Step::Text => {}
        }
    }
    let mut classes = Vec::with_capacity(xf_ids.len());
    for id in xf_ids {
        let class = if let Some((_, c)) = defined.iter().find(|(d, _)| *d == id) {
            *c
        } else {
            builtin(id)
                .ok_or_else(|| numfmt_error("an xf names a number format that is not defined"))?
        };
        classes.push(class);
    }
    Ok(StyleTable { classes })
}
