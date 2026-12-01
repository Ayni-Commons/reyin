//! The selected worksheet, streamed once (F1-031, F1-033, F1-037, F1-038,
//! F1-130, F1-131, F1-133, F1-136, F1-169, F1-170).
//!
//! Cells are converted as each `c` ends and stored compactly, per row, in row
//! chunks; merges, hidden rows and hidden columns are small interval lists
//! collected while streaming. The extent is checked as each cell arrives, so a
//! sparse distant cell fails before anything proportional to the extent is
//! allocated. `dimension` is syntax-checked and never trusted.

use std::io::Read;

use super::allow::Part;
use super::cells::{self, Converted, Issue};
use super::numfmt::NumClass;
use super::refs::{self, Pos, Span};
use super::sst::Sst;
use super::styles::{StyleTable, parse_u32};
use super::text::decode_xstring;
use super::walk::{Step, Walker};
use super::workbook::parse_bool;
use super::xml::XmlReader;
use crate::budget::BudgetClock;
use crate::error::{DataError, codes};
use crate::limits::Limits;
use crate::table::{Format, LimitKind, SourceKind};

/// Cells between budget checks (F1-143).
pub(super) const BUDGET_STRIDE: u32 = 4096;
const ROW_CHUNK: usize = 16_384;
/// Bytes of formula text accepted and dropped (F1-126).
const MAX_FORMULA: usize = 32_768;

/// One stored cell.
#[derive(Debug)]
pub(super) struct StoredCell {
    pub col: u32,
    pub kind: SourceKind,
    pub issue: Option<Issue>,
    pub text: String,
}

/// One sheet row that holds at least one value or formula.
#[derive(Debug)]
pub(super) struct RowBuf {
    pub row: u32,
    pub cells: Vec<StoredCell>,
}

/// Row storage in chunks, so no allocation is proportional to the row count.
#[derive(Debug, Default)]
pub(super) struct RowStore {
    chunks: Vec<Vec<RowBuf>>,
    len: usize,
}

impl RowStore {
    fn push(&mut self, r: RowBuf) {
        if self.chunks.last().is_none_or(|c| c.len() >= ROW_CHUNK) {
            self.chunks.push(Vec::new());
        }
        if let Some(c) = self.chunks.last_mut() {
            c.push(r);
        }
        self.len += 1;
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn get(&self, i: usize) -> Option<&RowBuf> {
        self.chunks
            .get(i / ROW_CHUNK)
            .and_then(|c| c.get(i % ROW_CHUNK))
    }

    pub(super) fn get_mut(&mut self, i: usize) -> Option<&mut RowBuf> {
        self.chunks
            .get_mut(i / ROW_CHUNK)
            .and_then(|c| c.get_mut(i % ROW_CHUNK))
    }
}

/// A count of events of one kind and where the first one was.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Tally {
    pub count: u64,
    pub first: Option<Pos>,
}

impl Tally {
    fn hit(&mut self, pos: Pos) {
        self.count += 1;
        self.first.get_or_insert(pos);
    }
}

/// What the sheet part holds.
#[derive(Debug, Default)]
pub(super) struct SheetData {
    pub rows: RowStore,
    pub min_row: u32,
    pub max_row: u32,
    pub max_col: u32,
    pub merges: Vec<Span>,
    /// Merged intervals of hidden rows (zero-based, inclusive).
    pub hidden_rows: Vec<(u32, u32)>,
    /// Hidden column ranges (zero-based, inclusive), as read.
    pub hidden_cols: Vec<(u32, u32)>,
    pub formulas: Tally,
    pub zero_format: Tally,
    pub zero_skipped: Tally,
    pub time_dropped: Tally,
}

/// What the caller gives the sheet reader.
pub(super) struct Ctx<'a> {
    pub is_1904: bool,
    pub styles: &'a StyleTable,
    pub sst: &'a Sst,
    pub limits: &'a Limits,
    pub skip_rows: u32,
    pub clock: &'a BudgetClock,
    pub stride: u32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum CellT {
    N,
    S,
    Str,
    Inline,
    B,
    E,
    D,
}

struct Cur {
    col: u32,
    t: CellT,
    class: NumClass,
    has_formula: bool,
    v: Option<String>,
    is_text: Option<String>,
}

fn invalid(what: &'static str) -> DataError {
    DataError::format(codes::WORKBOOK_INVALID, what, None, None)
}

fn code(code: &'static str, what: &'static str) -> DataError {
    DataError::format(code, what, None, None)
}

fn too_large(what: LimitKind, limit: u64) -> DataError {
    DataError::TooLarge {
        what,
        limit,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

/// The error literal of a `t="e"` cell: kept when it matches `#[A-Z0-9_/!?]{1,16}` (F1-033).
fn error_literal(v: &str) -> String {
    let ok = v.len() >= 2
        && v.len() <= 17
        && v.starts_with('#')
        && v[1..].bytes().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'/' | b'!' | b'?')
        });
    if ok {
        v.to_owned()
    } else {
        "#UNKNOWN".to_owned()
    }
}

fn decode_text(raw: &str) -> Converted {
    match decode_xstring(raw) {
        Ok(t) if t.is_empty() => Converted::ok(String::new(), SourceKind::Empty),
        Ok(t) => Converted::ok(t.into_owned(), SourceKind::Text),
        Err(()) => Converted::bad(String::new(), Issue::Value),
    }
}

/// Convert a finished cell by the matrix of F1-170. `None`: an empty cell.
fn convert(cur: &Cur, sst: &Sst, is_1904: bool) -> Result<Option<Converted>, DataError> {
    let v = cur.v.as_deref();
    let has_is = cur.is_text.is_some();
    let type_error = || {
        code(
            codes::XLSX_CELL_TYPE,
            "a cell type and its children do not agree",
        )
    };
    let no_value = |c: &Cur| {
        c.has_formula
            .then(|| Converted::bad(String::new(), Issue::NoValue))
    };
    let conv = match cur.t {
        CellT::N => {
            if has_is {
                return Err(type_error());
            }
            match v {
                Some(s) if !s.is_empty() => {
                    if cur.class == NumClass::Mixed {
                        return Err(code(
                            codes::XLSX_NUMFMT,
                            "a number format whose sections disagree about date, time or number is used; set one explicit format",
                        ));
                    }
                    if cur.class == NumClass::Ambiguous {
                        return Err(code(
                            codes::XLSX_NUMFMT,
                            "a built-in number format id that depends on the Excel locale is used; set an explicit format",
                        ));
                    }
                    Some(cells::number_cell(s, cur.class, is_1904))
                }
                _ => no_value(cur),
            }
        }
        CellT::S => {
            if has_is {
                return Err(type_error());
            }
            let Some(s) = v.filter(|s| !s.is_empty()) else {
                return Err(code(
                    codes::XLSX_SST_INDEX,
                    "a shared-string cell has no index",
                ));
            };
            let idx = parse_u32(s)
                .and_then(|i| sst.get(i as usize))
                .ok_or_else(|| {
                    code(
                        codes::XLSX_SST_INDEX,
                        "a shared-string index is outside the table",
                    )
                })?;
            match idx {
                Ok("") => None,
                Ok(t) => Some(Converted::ok(t.to_owned(), SourceKind::Text)),
                Err(()) => Some(Converted::bad(String::new(), Issue::Value)),
            }
        }
        CellT::Str => {
            if has_is {
                return Err(type_error());
            }
            match v {
                Some(s) => Some(decode_text(s)),
                None => no_value(cur),
            }
        }
        CellT::Inline => {
            if v.is_some() {
                return Err(type_error());
            }
            match cur.is_text.as_deref() {
                Some(s) => Some(decode_text(s)),
                None => no_value(cur),
            }
        }
        CellT::B => match v {
            Some("0") => Some(Converted::ok("false".into(), SourceKind::Bool)),
            Some("1") => Some(Converted::ok("true".into(), SourceKind::Bool)),
            Some(_) => Some(Converted::bad(String::new(), Issue::Value)),
            None => no_value(cur),
        },
        CellT::E => match v {
            Some(s) => Some(Converted::bad(error_literal(s), Issue::Error)),
            None if cur.has_formula => Some(Converted::bad(String::new(), Issue::NoValue)),
            None => Some(Converted::bad("#UNKNOWN".into(), Issue::Error)),
        },
        CellT::D => match v {
            Some(s) if !s.is_empty() => Some(cells::iso_date_cell(s)),
            _ => no_value(cur),
        },
    };
    // An empty text is an empty cell.
    Ok(conv.filter(|c| c.issue.is_some() || !c.text.is_empty()))
}

fn add_interval(list: &mut Vec<(u32, u32)>, a: u32, b: u32, max: usize) -> Result<(), DataError> {
    if let Some(last) = list.last_mut()
        && a <= last.1.saturating_add(1)
        && a >= last.0
    {
        last.1 = last.1.max(b);
        return Ok(());
    }
    if list.len() >= max {
        return Err(too_large(LimitKind::Intervals, max as u64));
    }
    list.push((a, b));
    Ok(())
}

/// Read the sheet part.
#[allow(clippy::too_many_lines)]
pub(super) fn read<R: Read>(
    rd: &mut XmlReader<'_, R>,
    ctx: &Ctx<'_>,
) -> Result<SheetData, DataError> {
    let limits = ctx.limits;
    let mut walk = Walker::new(Part::Sheet);
    let mut data = SheetData {
        min_row: u32::MAX,
        ..SheetData::default()
    };
    let (mut seen_data, mut seen_merges, mut seen_cols, mut seen_dim) =
        (false, false, false, false);
    let mut last_row: Option<u32> = None;
    let mut cur_row = 0u32;
    let mut row_cells: Vec<StoredCell> = Vec::new();
    let mut last_col: Option<u32> = None;
    let mut cur: Option<Cur> = None;
    let mut merge_count = 0usize;
    let mut col_count = 0usize;
    let mut cells_total = 0u64;
    let mut out_budget = 0u64;
    let mut ticks = 0u32;
    let mut in_is = false;
    let mut seen_f = false;
    let mut zero_height = false;

    loop {
        match walk.next(rd)? {
            Step::Done => break,
            Step::Open(spec) => match spec.name {
                "dimension" => {
                    if std::mem::replace(&mut seen_dim, true) {
                        return Err(invalid("dimension appears twice"));
                    }
                    let r = rd
                        .element()
                        .get("ref")
                        .ok_or_else(|| invalid("dimension needs ref"))?;
                    if refs::parse_range(r).is_none() {
                        return Err(code(codes::XLSX_REF, "a dimension reference is invalid"));
                    }
                }
                "sheetFormatPr" => {
                    if seen_data {
                        return Err(invalid("sheetFormatPr must come before sheetData"));
                    }
                    if let Some(v) = rd.element().get("zeroHeight") {
                        zero_height =
                            parse_bool(v).ok_or_else(|| invalid("zeroHeight is not a boolean"))?;
                    }
                }
                "sheetData" => {
                    if std::mem::replace(&mut seen_data, true) {
                        return Err(invalid("sheetData appears twice"));
                    }
                }
                "mergeCells" => {
                    if std::mem::replace(&mut seen_merges, true) {
                        return Err(invalid("mergeCells appears twice"));
                    }
                }
                "cols" => {
                    if std::mem::replace(&mut seen_cols, true) {
                        return Err(invalid("cols appears twice"));
                    }
                }
                "col" => {
                    col_count += 1;
                    if col_count > limits.max_cols as usize {
                        return Err(too_large(LimitKind::Cols, u64::from(limits.max_cols)));
                    }
                    let e = rd.element();
                    let (Some(min), Some(max)) = (
                        e.get("min").and_then(parse_u32),
                        e.get("max").and_then(parse_u32),
                    ) else {
                        return Err(code(codes::XLSX_REF, "a col needs numeric min and max"));
                    };
                    if min == 0 || max < min || max > refs::MAX_COL {
                        return Err(code(codes::XLSX_REF, "a col range is invalid"));
                    }
                    let width = match e.get("width") {
                        None => None,
                        Some(v) => Some(
                            cells::parse_number(v)
                                .ok_or_else(|| invalid("a col width is not a number"))?,
                        ),
                    };
                    // A column is hidden by `hidden` or by a width of zero.
                    let hidden = width == Some(0.0)
                        || match e.get("hidden") {
                            None => false,
                            Some(v) => parse_bool(v)
                                .ok_or_else(|| invalid("a col hidden value is not a boolean"))?,
                        };
                    if hidden {
                        data.hidden_cols.push((min - 1, max - 1));
                    }
                }
                "mergeCell" => {
                    merge_count += 1;
                    if merge_count > limits.max_merges as usize {
                        return Err(too_large(LimitKind::Merges, u64::from(limits.max_merges)));
                    }
                    let r = rd
                        .element()
                        .get("ref")
                        .ok_or_else(|| invalid("a mergeCell needs ref"))?;
                    let span = refs::parse_range(r).ok_or_else(|| {
                        code(codes::XLSX_REF, "a merge reference is invalid or reversed")
                    })?;
                    if span.0 != span.1 {
                        data.merges.push(span);
                    }
                }
                "row" => {
                    let e = rd.element();
                    let row = match e.get("r") {
                        Some(r) => refs::parse_row(r)
                            .ok_or_else(|| code(codes::XLSX_REF, "a row number is invalid"))?,
                        None => last_row.map_or(0, |l| l.saturating_add(1)),
                    };
                    if row >= refs::MAX_ROW || last_row.is_some_and(|l| row <= l) {
                        return Err(code(codes::XLSX_ORDER, "rows are out of order or repeated"));
                    }
                    // A row is hidden by `hidden`, by a height of zero, or (when the sheet hides rows by
                    // default, `zeroHeight`) when it names neither `hidden="0"` nor a positive height.
                    let height = match e.get("ht") {
                        None => None,
                        Some(v) => Some(
                            cells::parse_number(v)
                                .ok_or_else(|| invalid("a row height is not a number"))?,
                        ),
                    };
                    let explicit = match e.get("hidden") {
                        None => None,
                        Some(v) => Some(
                            parse_bool(v)
                                .ok_or_else(|| invalid("a row hidden value is not a boolean"))?,
                        ),
                    };
                    let hidden = height == Some(0.0)
                        || explicit.unwrap_or(zero_height && height.is_none_or(|h| h <= 0.0));
                    if hidden {
                        add_interval(
                            &mut data.hidden_rows,
                            row,
                            row,
                            limits.max_intervals as usize,
                        )?;
                    }
                    last_row = Some(row);
                    cur_row = row;
                    last_col = None;
                    row_cells.clear();
                }
                "c" => {
                    let e = rd.element();
                    let col = match e.get("r") {
                        Some(r) => {
                            let (row, col) = refs::parse_cell(r).ok_or_else(|| {
                                code(codes::XLSX_REF, "a cell reference is invalid")
                            })?;
                            if row != cur_row {
                                return Err(code(
                                    codes::XLSX_REF,
                                    "a cell reference disagrees with its row",
                                ));
                            }
                            col
                        }
                        None => last_col.map_or(0, |c| c.saturating_add(1)),
                    };
                    if col >= refs::MAX_COL {
                        return Err(code(codes::XLSX_REF, "a cell column is out of bounds"));
                    }
                    if last_col.is_some_and(|l| col <= l) {
                        return Err(code(
                            codes::XLSX_ORDER,
                            "cells are out of order or repeated",
                        ));
                    }
                    last_col = Some(col);
                    let t = match e.get("t") {
                        None | Some("n") => CellT::N,
                        Some("s") => CellT::S,
                        Some("str") => CellT::Str,
                        Some("inlineStr") => CellT::Inline,
                        Some("b") => CellT::B,
                        Some("e") => CellT::E,
                        Some("d") => CellT::D,
                        Some(_) => {
                            return Err(code(codes::XLSX_CELL_TYPE, "a cell type is not accepted"));
                        }
                    };
                    let s = match e.get("s") {
                        None => 0,
                        Some(v) => parse_u32(v).ok_or_else(|| {
                            code(codes::XLSX_STYLE_INDEX, "a style index is not a number")
                        })?,
                    };
                    let class = ctx.styles.class_of(s).ok_or_else(|| {
                        code(
                            codes::XLSX_STYLE_INDEX,
                            "a style index is outside the cellXfs table",
                        )
                    })?;
                    cur = Some(Cur {
                        col,
                        t,
                        class,
                        has_formula: false,
                        v: None,
                        is_text: None,
                    });
                    seen_f = false;
                }
                "f" => {
                    if let Some(c) = cur.as_mut() {
                        if std::mem::replace(&mut seen_f, true) {
                            return Err(invalid("a cell has two formulas"));
                        }
                        c.has_formula = true;
                    }
                }
                "v" => {
                    if let Some(c) = cur.as_mut() {
                        if c.v.is_some() {
                            return Err(invalid("a cell has two values"));
                        }
                        c.v = Some(String::new());
                    }
                }
                "is" => {
                    if let Some(c) = cur.as_mut() {
                        if c.is_text.is_some() {
                            return Err(invalid("a cell has two inline strings"));
                        }
                        c.is_text = Some(String::new());
                        in_is = true;
                    }
                }
                _ => {}
            },
            Step::Text => {
                let Some(top) = walk.top() else { continue };
                match top.name {
                    "f" => {
                        if rd.text().len() > MAX_FORMULA {
                            return Err(too_large(LimitKind::XmlText, MAX_FORMULA as u64));
                        }
                    }
                    "v" => {
                        if let Some(v) = cur.as_mut().and_then(|c| c.v.as_mut()) {
                            v.push_str(rd.text());
                        }
                    }
                    "t" if in_is => {
                        if let Some(s) = cur.as_mut().and_then(|c| c.is_text.as_mut()) {
                            if s.len().saturating_add(rd.text().len())
                                > (limits.max_cell_bytes as usize).saturating_mul(7)
                            {
                                return Err(too_large(
                                    LimitKind::Cell,
                                    u64::from(limits.max_cell_bytes),
                                ));
                            }
                            s.push_str(rd.text());
                        }
                    }
                    _ => {}
                }
            }
            Step::Close(spec) => match spec.name {
                "is" => in_is = false,
                "c" => {
                    ticks += 1;
                    if ticks.is_multiple_of(ctx.stride) {
                        ctx.clock.check()?;
                    }
                    let Some(c) = cur.take() else { continue };
                    if cur_row < ctx.skip_rows {
                        continue; // above the header the caller asked to skip: never converted
                    }
                    let converted = convert(&c, ctx.sst, ctx.is_1904)?;
                    let Some(conv) = converted else { continue };
                    let pos: Pos = (cur_row, c.col);
                    if c.col + 1 > limits.max_columns {
                        return Err(too_large(LimitKind::Columns, u64::from(limits.max_columns)));
                    }
                    if cells_total >= limits.max_cells {
                        return Err(too_large(LimitKind::Cells, limits.max_cells));
                    }
                    if conv.text.len() > limits.max_cell_bytes as usize {
                        return Err(too_large(LimitKind::Cell, u64::from(limits.max_cell_bytes)));
                    }
                    out_budget = out_budget.saturating_add(conv.text.len() as u64);
                    if out_budget > limits.max_decoded_bytes {
                        return Err(too_large(LimitKind::Decoded, limits.max_decoded_bytes));
                    }
                    data.min_row = data.min_row.min(cur_row);
                    data.max_row = data.max_row.max(cur_row);
                    data.max_col = data.max_col.max(c.col);
                    // The used range, before anything is allocated for it.
                    let rect = (u64::from(data.max_row - data.min_row) + 1)
                        * (u64::from(data.max_col) + 1);
                    if rect > limits.max_sheet_cells {
                        return Err(too_large(LimitKind::Cells, limits.max_sheet_cells));
                    }
                    cells_total += 1;
                    if c.has_formula && conv.issue != Some(Issue::NoValue) {
                        data.formulas.hit(pos);
                    }
                    if conv.notes.zero_format {
                        data.zero_format.hit(pos);
                    }
                    if conv.notes.zero_skipped {
                        data.zero_skipped.hit(pos);
                    }
                    if conv.notes.time_dropped {
                        data.time_dropped.hit(pos);
                    }
                    row_cells.push(StoredCell {
                        col: c.col,
                        kind: conv.kind,
                        issue: conv.issue,
                        text: conv.text,
                    });
                }
                "row" if !row_cells.is_empty() => {
                    data.rows.push(RowBuf {
                        row: cur_row,
                        cells: std::mem::take(&mut row_cells),
                    });
                }
                _ => {}
            },
        }
    }
    Ok(data)
}
