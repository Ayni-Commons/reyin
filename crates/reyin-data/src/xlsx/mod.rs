//! The XLSX reader (F1 section 4): our own strict reader on `zip` and
//! `quick-xml`; no spreadsheet library in any shipped build.
//!
//! One parser, one allowlist, one pass per part:
//!
//! * [`archive`]: the only user of `zip`; strict structure, raw names, counted
//!   inflation, CRC checked;
//! * [`xml`]: the only user of `quick-xml`; strict events, characters, line
//!   endings, entities, namespaces by URI;
//! * [`allow`] and [`walk`]: the allowlist table and the walker that turns XML
//!   events into allowed steps; everything else is an error, never a skip;
//! * [`package`]: content types, relationships, part names;
//! * [`workbook`], [`sst`], [`styles`], [`sheet`]: the parts that are read;
//! * [`cells`], [`numfmt`], [`text`], [`refs`]: pure value rules.
//!
//! No part is parsed twice or by anything but [`xml`]; the bytes that were
//! checked are the bytes that are read. Memory is bounded by constants and
//! limits, never by a number read from the file (F1-140); the documented peak
//! is 320 MiB (shared strings: 64 MiB of text and about 40 MiB of item
//! overhead; collected cells: 64 MiB of text and about 64 MiB of records at the
//! 1,000,000-cell extent; the final table moves its text; fixed buffers: 64 KiB
//! read buffer and a 2 MiB event bound; asserted by the counting-allocator
//! tests, V-F1-16). There is no `unsafe`, no recursion over document
//! depth, no `catch_unwind` and no randomness, clock or hash-map order in the
//! output (F1-141, F1-142).

mod allow;
mod archive;
mod cells;
mod numfmt;
mod package;
mod refs;
mod sheet;
mod sst;
mod styles;
mod text;
mod walk;
mod workbook;
mod xml;

use std::ops::Range;

use self::archive::{Archive, Guard};
use self::cells::Issue;
use self::package::{
    CT_RELS, ContentTypes, RelType, dir_of, is_ignored_part, is_macro_part, read_content_types,
    read_rels, rels_of, resolve,
};
use self::sheet::{Ctx, RowBuf, SheetData, Tally};
use self::workbook::{SheetEntry, State, Workbook};
use self::xml::XmlReader;
use crate::budget::BudgetClock;
use crate::charclass::{is_bidi, is_control};
use crate::chars::CharAudit;
use crate::error::{DataError, codes};
use crate::header;
use crate::limits::Limits;
use crate::options::ReadOptions;
use crate::preset::HiddenRows;
use crate::table::{
    Cell, Diagnostic, HeaderDecision, HeaderMode, HeaderReason, LimitKind, Severity, SourceInfo,
    Table, TableBuilder,
};

fn invalid(what: &'static str) -> DataError {
    DataError::format(codes::WORKBOOK_INVALID, what, None, None)
}

fn target(what: &'static str) -> DataError {
    DataError::format(codes::XLSX_TARGET, what, None, None)
}

fn warn(code: &str, count: u64, location: Option<String>) -> Diagnostic {
    let mut d = Diagnostic::new(code, Severity::Warning, None);
    d.count = count;
    d.location = location;
    d
}

/// A worksheet of the package.
struct SheetPart {
    entry: SheetEntry,
    path: String,
}

/// What the relationships and the workbook part say about the package.
struct Package {
    sheets: Vec<SheetPart>,
    sst: Option<String>,
    styles: Option<String>,
    date1904: bool,
    external: u64,
    external_first: Option<String>,
}

fn read_part<T>(
    archive: &mut Archive<'_>,
    path: &str,
    limits: &Limits,
    clock: &BudgetClock,
    f: impl FnOnce(&mut XmlReader<'_, Guard<'_, '_>>) -> Result<T, DataError>,
) -> Result<T, DataError> {
    let i = archive
        .find(path)
        .ok_or_else(|| target("a part the workbook names is missing"))?;
    let guard = archive.reader(i)?;
    let mut rd = XmlReader::new(guard, path, limits, clock);
    f(&mut rd)
}

fn expect_type(ct: &ContentTypes, path: &str, want: &[&str]) -> Result<(), DataError> {
    match ct.type_of(path) {
        Some(t) if want.contains(&t) => Ok(()),
        _ => Err(DataError::format(
            codes::XLSX_CONTENT_TYPE,
            "a part has a content type that does not match its role",
            Some(path),
            None,
        )),
    }
}

/// Resolve a followed relationship to an existing part.
fn followed(archive: &Archive<'_>, rel: &package::Rel, dir: &str) -> Result<String, DataError> {
    if rel.external {
        return Err(DataError::format(
            codes::XLSX_EXTERNAL_TARGET,
            "a relationship the reader follows points outside the package",
            None,
            None,
        ));
    }
    let path = resolve(dir, &rel.target)?;
    if archive.find(&path).is_none() {
        return Err(target("a relationship names a part that does not exist"));
    }
    Ok(path)
}

/// Read the package metadata and the workbook part; classify every entry (F1-111, F1-116, F1-117).
fn analyse(
    archive: &mut Archive<'_>,
    limits: &Limits,
    clock: &BudgetClock,
) -> Result<Package, DataError> {
    let max_meta = limits.max_zip_entries as usize * 2;
    if archive.find("[Content_Types].xml").is_none() {
        return Err(DataError::format(
            codes::FORMAT_MISMATCH,
            "the zip archive is not an Office Open XML package",
            None,
            None,
        ));
    }
    // A macro-enabled or binary part is refused before anything else is read.
    for e in &archive.entries {
        if is_macro_part(&e.name) {
            return Err(DataError::format(
                codes::FORMAT_UNSUPPORTED,
                "encrypted, legacy, binary and macro-enabled workbooks are not supported; save as XLSX or CSV",
                None,
                None,
            ));
        }
    }
    let ct = read_part(archive, "[Content_Types].xml", limits, clock, |rd| {
        read_content_types(rd, max_meta)
    })?;
    if archive.find("_rels/.rels").is_none() {
        return Err(invalid("the package relationships part is missing"));
    }
    expect_type(&ct, "_rels/.rels", &[CT_RELS])?;
    let pkg_rels = read_part(archive, "_rels/.rels", limits, clock, |rd| {
        read_rels(rd, max_meta)
    })?;

    let office: Vec<_> = pkg_rels
        .iter()
        .filter(|r| r.ty == RelType::OfficeDocument)
        .collect();
    let [office] = office.as_slice() else {
        return Err(target(
            "the package needs exactly one officeDocument relationship",
        ));
    };
    let wb_path = followed(archive, office, "")?;
    expect_type(&ct, &wb_path, &[package::CT_WORKBOOK])?;
    let wrels_path = rels_of(&wb_path);
    if archive.find(&wrels_path).is_none() {
        return Err(invalid("the workbook relationships part is missing"));
    }
    expect_type(&ct, &wrels_path, &[CT_RELS])?;
    let wrels = read_part(archive, &wrels_path, limits, clock, |rd| {
        read_rels(rd, max_meta)
    })?;
    let Workbook { date1904, sheets } = read_part(archive, &wb_path, limits, clock, |rd| {
        workbook::read(rd, limits)
    })?;
    let dir = dir_of(&wb_path).to_owned();

    // Worksheets, by the relationship each `sheet` names.
    let mut parts: Vec<SheetPart> = Vec::with_capacity(sheets.len());
    for s in sheets {
        let rel = wrels
            .iter()
            .find(|r| r.id == s.rid)
            .ok_or_else(|| target("a sheet names a relationship that does not exist"))?;
        if rel.ty != RelType::Worksheet {
            return Err(DataError::format(
                codes::XLSX_UNSUPPORTED_PART,
                "a sheet is not a worksheet (chart, dialog or macro sheets are not supported)",
                None,
                None,
            ));
        }
        let path = followed(archive, rel, &dir)?;
        expect_type(&ct, &path, &[package::CT_WORKSHEET])?;
        if parts.iter().any(|p| p.path == path) {
            return Err(target("two sheets name the same part"));
        }
        parts.push(SheetPart { entry: s, path });
    }

    let single = |ty: RelType, want: &str| -> Result<Option<String>, DataError> {
        let mut it = wrels.iter().filter(|r| r.ty == ty);
        let Some(rel) = it.next() else {
            return Ok(None);
        };
        if it.next().is_some() {
            return Err(target(
                "the workbook has two relationships of a kind that may appear once",
            ));
        }
        let path = followed(archive, rel, &dir)?;
        expect_type(&ct, &path, &[want])?;
        Ok(Some(path))
    };
    let sst = single(RelType::SharedStrings, package::CT_SST)?;
    let styles = single(RelType::Styles, package::CT_STYLES)?;

    // Worksheet relationships no `sheet` names are roles too (never opened).
    let mut roles: Vec<String> = vec![
        "[Content_Types].xml".into(),
        "_rels/.rels".into(),
        wb_path.clone(),
        wrels_path.clone(),
    ];
    for p in &parts {
        roles.push(p.path.clone());
    }
    roles.extend(sst.iter().cloned());
    roles.extend(styles.iter().cloned());
    let mut seen: Vec<String> = Vec::new();
    let mut external = 0u64;
    let mut external_first: Option<String> = None;
    for (rels, base) in [(&pkg_rels, ""), (&wrels, dir.as_str())] {
        for r in rels {
            if r.external {
                external += 1;
                external_first.get_or_insert_with(|| r.target.clone());
                continue;
            }
            let path = match resolve(base, &r.target) {
                Ok(p) => p,
                // A relationship the reader does not follow may name anything; it is never opened.
                Err(e) if r.ty == RelType::Other => {
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if r.ty == RelType::Worksheet && !parts.iter().any(|p| p.path == path) {
                // An orphan worksheet: allowed as a role, never opened.
                expect_type(&ct, &path, &[package::CT_WORKSHEET])?;
                roles.push(path.clone());
            }
            if seen.contains(&path) {
                return Err(target("a part is reached by two relationships"));
            }
            seen.push(path);
        }
    }
    for fixed in roles.iter().take(4) {
        // The metadata parts are named by nobody.
        if seen.contains(fixed) && fixed != &wb_path {
            return Err(target("a relationship names a package metadata part"));
        }
    }

    for e in &archive.entries {
        if e.name.starts_with("xl/externalLinks/") {
            external += 1;
            external_first.get_or_insert_with(|| e.name.clone());
        }
        if roles.contains(&e.name) || is_ignored_part(&e.name) {
            continue;
        }
        return Err(DataError::format(
            codes::XLSX_UNSUPPORTED_PART,
            "a package part outside the allowlist",
            Some(&e.name),
            None,
        ));
    }
    Ok(Package {
        sheets: parts,
        sst,
        styles,
        date1904,
        external,
        external_first,
    })
}

/// The sheet to read: the named one, else the first visible worksheet (F1-030).
fn choose_sheet(sheets: &[SheetPart], requested: Option<&str>) -> Result<Option<usize>, DataError> {
    let not_found = |text: Option<&str>| {
        DataError::format(codes::SHEET_NOT_FOUND, "sheet not found", text, None)
    };
    match requested {
        // Exact first, then the way Excel compares names (names are unique
        // case-insensitively, checked when the workbook is read).
        Some(name) => sheets
            .iter()
            .position(|s| s.entry.name == name)
            .or_else(|| {
                let lower = name.to_lowercase();
                sheets
                    .iter()
                    .position(|s| s.entry.name.to_lowercase() == lower)
            })
            .map(Some)
            .ok_or_else(|| not_found(Some(name))),
        None if sheets.is_empty() => Ok(None),
        None => sheets
            .iter()
            .position(|s| s.entry.state == State::Visible)
            .map(Some)
            .ok_or_else(|| not_found(None)),
    }
}

/// Read a workbook into a table.
pub(crate) fn read(
    bytes: &[u8],
    opts: &ReadOptions,
    limits: Limits,
    mut info: SourceInfo,
    clock: &BudgetClock,
) -> Result<Table, DataError> {
    let mut archive = Archive::open(bytes, &limits)?;
    clock.check()?;
    let pkg = analyse(&mut archive, &limits, clock)?;
    let mut notes: Vec<Diagnostic> = Vec::new();
    if pkg.external > 0 {
        // Never followed; reported so a dry run can show them.
        let mut d = warn(codes::W_EXTERNAL_LINK, pkg.external, None);
        // File text in a diagnostic carries no control or bidirectional character.
        d.text = pkg.external_first.as_deref().map(|t| {
            crate::table::clip_text(
                &t.chars()
                    .map(|c| {
                        if is_control(c) || is_bidi(c) {
                            '\u{FFFD}'
                        } else {
                            c
                        }
                    })
                    .collect::<String>(),
            )
        });
        notes.push(d);
    }
    let hidden_names: Vec<&str> = pkg
        .sheets
        .iter()
        .filter(|s| s.entry.state != State::Visible)
        .map(|s| s.entry.name.as_str())
        .collect();
    if !hidden_names.is_empty() {
        let mut d = warn(codes::W_SHEET_HIDDEN, hidden_names.len() as u64, None);
        d.text = Some(crate::table::clip_text(&hidden_names.join(", ")));
        notes.push(d);
    }
    let Some(idx) = choose_sheet(&pkg.sheets, opts.sheet.as_deref())? else {
        return Ok(finish_empty(info, limits, opts, notes));
    };
    let Some(chosen) = pkg.sheets.get(idx) else {
        return Err(invalid("the sheet list is inconsistent"));
    };
    let styles = match &pkg.styles {
        Some(p) => read_part(&mut archive, p, &limits, clock, |rd| {
            styles::read(rd, &limits)
        })?,
        None => styles::StyleTable::default(),
    };
    clock.check()?;
    let sst = match &pkg.sst {
        Some(p) => read_part(&mut archive, p, &limits, clock, |rd| sst::read(rd, &limits))?,
        None => sst::Sst::default(),
    };
    clock.check()?;
    let ctx = Ctx {
        is_1904: pkg.date1904,
        styles: &styles,
        sst: &sst,
        limits: &limits,
        skip_rows: opts.skip_rows,
        clock,
        stride: sheet::BUDGET_STRIDE,
    };
    let data = read_part(&mut archive, &chosen.path, &limits, clock, |rd| {
        sheet::read(rd, &ctx)
    })?;
    drop(sst);
    clock.check()?;
    info.sheet = Some(chosen.entry.name.clone());
    assemble(data, opts, limits, info, clock, notes)
}

fn finish_empty(
    info: SourceInfo,
    limits: Limits,
    opts: &ReadOptions,
    notes: Vec<Diagnostic>,
) -> Table {
    let mut builder = TableBuilder::new(info, limits);
    builder.header_decision(HeaderDecision {
        value: if opts.header == HeaderMode::Absent {
            HeaderMode::Absent
        } else {
            HeaderMode::Present
        },
        reason: HeaderReason::NoRows,
        needs_confirmation: false,
    });
    for d in notes {
        builder.diagnostic(d);
    }
    builder.finish()
}

fn issue_code(issue: Issue) -> &'static str {
    match issue {
        Issue::Error => codes::CELL_ERROR,
        Issue::NoValue => codes::CELL_FORMULA_NOVALUE,
        Issue::DateSerial => codes::DATE_SERIAL,
        Issue::DateFormat => codes::DATE_FORMAT,
        Issue::Value => codes::XLSX_CELL_VALUE,
    }
}

fn place(sheet: &str, row: u32, col: u32) -> String {
    format!(
        "sheet `{}`, row {}, column {}",
        crate::table::clip_text(sheet),
        row + 1,
        col + 1
    )
}

fn issue_diagnostic(issue: Issue, sheet: &str, row: u32, c: &sheet::StoredCell) -> Diagnostic {
    let text = matches!(issue, Issue::Error | Issue::DateSerial).then_some(c.text.as_str());
    let mut d = Diagnostic::new(issue_code(issue), Severity::Error, text);
    d.location = Some(place(sheet, row, c.col));
    d
}

fn texts(row: &RowBuf, width: usize) -> Vec<String> {
    let mut out = vec![String::new(); width];
    for s in &row.cells {
        if let Some(slot) = out.get_mut(s.col as usize) {
            slot.clone_from(&s.text);
        }
    }
    out
}

fn first_rows(rows: &[u32]) -> String {
    let shown: Vec<String> = rows.iter().take(5).map(|r| (r + 1).to_string()).collect();
    format!("sheet rows {}", shown.join(", "))
}

/// Is `row` inside one of the sorted, disjoint intervals?
fn in_intervals(intervals: &[(u32, u32)], row: u32) -> bool {
    let i = intervals.partition_point(|&(_, end)| end < row);
    intervals.get(i).is_some_and(|&(start, _)| start <= row)
}

/// The number of columns covered by the hidden ranges inside `0..=max_col`,
/// and the first one, by interval arithmetic (never a loop over the declared range).
fn hidden_columns(ranges: &[(u32, u32)], max_col: u32) -> (u64, Option<u32>) {
    let mut clipped: Vec<(u32, u32)> = ranges
        .iter()
        .filter(|&&(a, _)| a <= max_col)
        .map(|&(a, b)| (a, b.min(max_col)))
        .collect();
    clipped.sort_unstable();
    let mut total = 0u64;
    let mut current: Option<(u32, u32)> = None;
    for (a, b) in clipped {
        match current {
            Some((s, e)) if a <= e.saturating_add(1) => current = Some((s, e.max(b))),
            Some((s, e)) => {
                total += u64::from(e - s) + 1;
                current = Some((a, b));
            }
            None => current = Some((a, b)),
        }
    }
    if let Some((s, e)) = current {
        total += u64::from(e - s) + 1;
    }
    let first = ranges
        .iter()
        .filter(|&&(a, _)| a <= max_col)
        .map(|&(a, _)| a)
        .min();
    (total, first)
}

fn tally_note(t: &Tally, code: &'static str) -> Option<Diagnostic> {
    (t.count > 0).then(|| {
        warn(
            code,
            t.count,
            t.first.map(|p| format!("first at {}", refs::cell_name(p))),
        )
    })
}

#[allow(clippy::too_many_lines)]
fn assemble(
    data: SheetData,
    opts: &ReadOptions,
    limits: Limits,
    info: SourceInfo,
    clock: &BudgetClock,
    mut notes: Vec<Diagnostic>,
) -> Result<Table, DataError> {
    let mut data = data;
    let sheet_name = info.sheet.clone().unwrap_or_default();
    let n_rows = data.rows.len();
    if n_rows == 0 {
        return Ok(finish_empty(info, limits, opts, notes));
    }
    let width = data.max_col as usize + 1;
    let (min_row, max_row) = (data.min_row, data.max_row);

    // Merged ranges (F1-037): in the data region is an error, above the header
    // row a warning, elsewhere irrelevant. Interval arithmetic only.
    let mut above = 0u64;
    for &(first, last) in &data.merges {
        if last.0 < min_row {
            above += 1;
        } else if first.0 <= max_row && first.1 <= data.max_col {
            let text = format!("{}:{}", refs::cell_name(first), refs::cell_name(last));
            return Err(DataError::format(
                codes::MERGED_IN_DATA,
                "merged cells in the data region",
                Some(&text),
                None,
            ));
        }
    }
    if above > 0 {
        notes.push(warn(codes::W_MERGED_ABOVE, above, None));
    }

    let first_texts = data
        .rows
        .get(0)
        .map(|r| texts(r, width))
        .unwrap_or_default();
    let second_texts = data.rows.get(1).map(|r| texts(r, width));
    let (decision, has_header) = match opts.header {
        HeaderMode::Present => (
            HeaderDecision {
                value: HeaderMode::Present,
                reason: HeaderReason::Default,
                needs_confirmation: false,
            },
            true,
        ),
        HeaderMode::Absent => (
            HeaderDecision {
                value: HeaderMode::Absent,
                reason: HeaderReason::Requested,
                needs_confirmation: false,
            },
            false,
        ),
        _ => {
            let d = header::decide_auto(&first_texts, second_texts.as_deref(), &opts.header_hints);
            (d, d.value == HeaderMode::Present)
        }
    };

    let data_range: Range<usize> = if has_header { 1..n_rows } else { 0..n_rows };
    // Rows and total cells, checked before any row is allocated. Rows that
    // `hidden_rows=skip` drops cost no row (F1 section 6).
    let mut kept = 0u64;
    for i in data_range.clone() {
        let hidden = data
            .rows
            .get(i)
            .is_some_and(|r| in_intervals(&data.hidden_rows, r.row));
        if !(hidden && opts.hidden_rows == HiddenRows::Skip) {
            kept += 1;
        }
    }
    if kept > u64::from(limits.max_rows) {
        return Err(DataError::TooLarge {
            what: LimitKind::Rows,
            limit: u64::from(limits.max_rows),
            format: Some(crate::table::Format::Xlsx),
            row_no: None,
        });
    }
    if kept.saturating_mul(width as u64) > limits.max_cells {
        return Err(DataError::TooLarge {
            what: LimitKind::Cells,
            limit: limits.max_cells,
            format: Some(crate::table::Format::Xlsx),
            row_no: None,
        });
    }

    let mut builder = TableBuilder::new(info, limits);
    builder.header_decision(decision);
    let mut audit = CharAudit::with_unit("row");
    let mut dups = 0u64;
    if has_header {
        // A header cannot be a per-row error: the cell's own code and place.
        if let Some(first) = data.rows.get(0)
            && let Some((c, issue)) = first.cells.iter().find_map(|c| c.issue.map(|i| (c, i)))
        {
            return Err(DataError::format(
                issue_code(issue),
                "the header row holds an unusable cell",
                Some(&place(&sheet_name, first.row, c.col)),
                None,
            ));
        }
        let (names, d) = header::clean_names(&first_texts, clock)?;
        dups = d;
        for t in &first_texts {
            audit.scan(t, u64::from(min_row) + 1);
        }
        builder.headers(names)?;
    } else if opts.header == HeaderMode::Auto {
        builder.headers(header::generated(width))?;
    }

    let mut next_row = if has_header { min_row + 1 } else { min_row };
    // Blank rows above the header; rows the caller skipped are not "dropped".
    let leading = min_row.saturating_sub(opts.skip_rows);
    let mut dropped = u64::from(leading);
    let mut first_dropped = (leading > 0).then_some(opts.skip_rows);
    let mut hidden_list: Vec<u32> = Vec::new();
    let mut hidden_count = 0u64;
    let mut ticks = 0u32;
    for i in data_range {
        let Some(row) = data.rows.get_mut(i) else {
            continue;
        };
        let r = row.row;
        let gap = r.saturating_sub(next_row);
        for _ in 0..gap {
            builder.skip_row();
        }
        if gap > 0 {
            dropped += u64::from(gap);
            first_dropped.get_or_insert(next_row);
        }
        next_row = r + 1;
        let hidden = in_intervals(&data.hidden_rows, r);
        if hidden {
            hidden_count += 1;
            if hidden_list.len() < 5 {
                hidden_list.push(r);
            }
            if opts.hidden_rows == HiddenRows::Skip {
                builder.skip_row();
                continue;
            }
        }
        let mut row_cells: Vec<Cell> = Vec::with_capacity(width);
        let mut issues = Vec::new();
        for s in &mut row.cells {
            while row_cells.len() < s.col as usize {
                row_cells.push(Cell::empty());
            }
            audit.scan(&s.text, u64::from(r) + 1);
            if let Some(issue) = s.issue {
                issues.push(issue_diagnostic(issue, &sheet_name, r, s));
            }
            row_cells.push(Cell::typed(std::mem::take(&mut s.text), s.kind));
        }
        row_cells.resize_with(width, Cell::empty);
        ticks = ticks.wrapping_add(width as u32);
        if ticks >= sheet::BUDGET_STRIDE {
            ticks = 0;
            clock.check()?;
        }
        builder.push_row_with(u64::from(r) + 1, row_cells, hidden, issues)?;
    }

    for d in notes {
        builder.diagnostic(d);
    }
    if dups > 0 {
        builder.diagnostic(header::dup_warning(dups));
    }
    if dropped > 0 {
        builder.diagnostic(warn(
            codes::W_ROW_EMPTY_DROPPED,
            dropped,
            first_dropped.map(|r| format!("first at row {}", r + 1)),
        ));
    }
    if hidden_count > 0 {
        builder.diagnostic(warn(
            codes::W_ROW_HIDDEN,
            hidden_count,
            Some(first_rows(&hidden_list)),
        ));
    }
    let (n_hidden, first_hidden) = hidden_columns(&data.hidden_cols, data.max_col);
    if let Some(first) = first_hidden {
        builder.diagnostic(warn(
            codes::W_COLUMN_HIDDEN,
            n_hidden,
            Some(format!("first at column {}", refs::col_name(first))),
        ));
    }
    for (t, code) in [
        (&data.formulas, codes::W_CELL_FORMULA),
        (&data.zero_format, codes::W_CELL_ZERO_FORMAT),
        (&data.zero_skipped, codes::W_CELL_ZERO_FORMAT_SKIPPED),
        (&data.time_dropped, codes::W_CELL_TIME_DROPPED),
    ] {
        if let Some(d) = tally_note(t, code) {
            builder.diagnostic(d);
        }
    }
    for d in audit.into_diagnostics() {
        builder.diagnostic(d);
    }
    Ok(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTI: &[u8] = include_bytes!("../../tests/fixtures/xlsx/multi-sheet.xlsx");

    /// F1-133: every part is opened once, by the one reader; an unselected sheet is never opened.
    #[test]
    fn xlsx_streaming_single_pass() {
        archive::OPENED.with(|o| o.borrow_mut().clear());
        let o = ReadOptions::for_format(crate::table::Format::Xlsx);
        crate::read(crate::Source::Bytes(MULTI), &o).unwrap();
        let opened = archive::OPENED.with(|o| o.borrow().clone());
        let mut sorted = opened.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            opened.len(),
            "a part was opened twice: {opened:?}"
        );
        assert!(opened.contains(&"xl/worksheets/sheet1.xml".to_owned()));
        assert!(
            !opened.contains(&"xl/worksheets/sheet2.xml".to_owned()),
            "{opened:?}"
        );
        // Selecting the second sheet opens that one and not the first.
        archive::OPENED.with(|o| o.borrow_mut().clear());
        let mut o = ReadOptions::for_format(crate::table::Format::Xlsx);
        o.sheet = Some("Two".into());
        crate::read(crate::Source::Bytes(MULTI), &o).unwrap();
        let opened = archive::OPENED.with(|o| o.borrow().clone());
        assert!(opened.contains(&"xl/worksheets/sheet2.xml".to_owned()));
        assert!(!opened.contains(&"xl/worksheets/sheet1.xml".to_owned()));
    }

    #[test]
    fn intervals_and_hidden_columns() {
        let iv = [(2, 4), (9, 9), (20, 30)];
        for (r, want) in [
            (0, false),
            (2, true),
            (4, true),
            (5, false),
            (9, true),
            (10, false),
            (30, true),
            (31, false),
        ] {
            assert_eq!(in_intervals(&iv, r), want, "{r}");
        }
        assert_eq!(hidden_columns(&[(0, 16_383)], 9), (10, Some(0)));
        assert_eq!(hidden_columns(&[(3, 5), (4, 8), (20, 30)], 9), (6, Some(3)));
        assert_eq!(hidden_columns(&[(50, 60)], 9), (0, None));
        assert_eq!(hidden_columns(&[], 9), (0, None));
    }
}
