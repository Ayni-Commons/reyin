//! The workbook part (F1-030, F1-035, F1-112): the epoch and the sheet list.

use std::io::Read;

use super::allow::Part;
use super::styles::parse_u32;
use super::walk::{Step, Walker};
use super::xml::XmlReader;
use crate::charclass::{is_bidi, is_control};
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind};

fn invalid(what: &'static str) -> DataError {
    DataError::format(codes::WORKBOOK_INVALID, what, None, None)
}

/// A sheet's visibility.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum State {
    Visible,
    Hidden,
    VeryHidden,
}

/// One `sheet` element.
#[derive(Debug, Clone)]
pub(super) struct SheetEntry {
    pub name: String,
    pub rid: String,
    pub state: State,
}

/// What the workbook part says.
#[derive(Debug, Default)]
pub(super) struct Workbook {
    pub date1904: bool,
    pub sheets: Vec<SheetEntry>,
}

/// `0`, `1`, `true` and `false` (the xsd boolean values the format uses).
pub(super) fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// Read the workbook part.
pub(super) fn read<R: Read>(
    rd: &mut XmlReader<'_, R>,
    limits: &Limits,
) -> Result<Workbook, DataError> {
    let mut walk = Walker::new(Part::Workbook);
    let mut wb = Workbook::default();
    let mut seen_pr = false;
    let mut seen_sheets = false;
    let mut ids: Vec<u32> = Vec::new();
    loop {
        match walk.next(rd)? {
            Step::Done => return Ok(wb),
            Step::Open(spec) => match spec.name {
                "workbookPr" => {
                    if std::mem::replace(&mut seen_pr, true) {
                        return Err(invalid("workbookPr appears twice"));
                    }
                    if let Some(v) = rd.element().get("date1904") {
                        wb.date1904 =
                            parse_bool(v).ok_or_else(|| invalid("date1904 is not a boolean"))?;
                    }
                }
                "sheets" => {
                    if std::mem::replace(&mut seen_sheets, true) {
                        return Err(invalid("sheets appears twice"));
                    }
                }
                "sheet" => {
                    if wb.sheets.len() >= limits.max_sheets as usize {
                        return Err(DataError::TooLarge {
                            what: LimitKind::Sheets,
                            limit: u64::from(limits.max_sheets),
                            format: Some(Format::Xlsx),
                            row_no: None,
                        });
                    }
                    let e = rd.element();
                    let (Some(name), Some(id), Some(rid)) =
                        (e.get("name"), e.get("sheetId"), e.get_r("id"))
                    else {
                        return Err(invalid("a sheet needs name, sheetId and r:id"));
                    };
                    if name.chars().any(|c| is_control(c) || is_bidi(c)) {
                        return Err(invalid(
                            "a sheet name holds a control or bidirectional character",
                        ));
                    }
                    if name.is_empty() || name.len() > 255 {
                        return Err(invalid("a sheet name is empty or too long"));
                    }
                    let id = parse_u32(id).ok_or_else(|| invalid("a sheetId is not a number"))?;
                    if ids.contains(&id) {
                        return Err(invalid("two sheets have the same sheetId"));
                    }
                    let lower = name.to_lowercase();
                    if wb.sheets.iter().any(|s| s.name.to_lowercase() == lower) {
                        return Err(invalid("two sheets have the same name"));
                    }
                    let state = match e.get("state") {
                        None | Some("visible") => State::Visible,
                        Some("hidden") => State::Hidden,
                        Some("veryHidden") => State::VeryHidden,
                        Some(_) => {
                            return Err(invalid(
                                "a sheet state is not visible, hidden or veryHidden",
                            ));
                        }
                    };
                    ids.push(id);
                    wb.sheets.push(SheetEntry {
                        name: name.to_owned(),
                        rid: rid.to_owned(),
                        state,
                    });
                }
                _ => {}
            },
            Step::Close(_) | Step::Text => {}
        }
    }
}
