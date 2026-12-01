//! The CSV and TSV reader (F1 section 3).
//!
//! Decoding is done before this module (see `encoding`). The record
//! tokenizer is a small strict RFC 4180 state machine rather than the `csv`
//! crate, because the specification needs facts that crate does not expose:
//! a stray quote in an unquoted field and an unterminated quote are errors,
//! physical line numbers survive quoted line breaks, and every blank line
//! consumes a row number (RR-01). The `csv` crate is still used to sniff the
//! delimiter (F1-021) and, in the tests, as an oracle for the tokenizer.

use std::collections::VecDeque;

use crate::budget::BudgetClock;
use crate::chars::CharAudit;
use crate::error::{DataError, codes};
use crate::header;
use crate::limits::Limits;
use crate::options::{RaggedMode, ReadOptions};
use crate::table::{
    Cell, Diagnostic, Format, HeaderDecision, HeaderMode, HeaderReason, LimitKind, Severity,
    SourceInfo, Table, TableBuilder,
};

/// Delimiter candidates in tie-break order (F1-020, F1-021).
const CANDIDATES: [u8; 4] = *b",;\t|";
/// Records the sniffer looks at.
const SNIFF_RECORDS: usize = 8;
/// Bytes the sniffer looks at, so one huge line cannot cost more than this.
const SNIFF_BYTES: usize = 256 * 1024;
/// Cells (or blank lines) between budget checks (F1-089).
const BUDGET_STRIDE: u64 = 4096;

/// Why the tokenizer stopped.
enum TokErr {
    /// A quote inside an unquoted field, or text after a closing quote.
    Stray(u64),
    /// A quoted field that is never closed; the line it started on.
    Unterminated(u64),
    /// More cells in a record than the column limit.
    Columns,
    /// A cell above the cell limit.
    Cell,
}

enum Step {
    Eof,
    Blank,
    Record { line: u64 },
}

struct Tokenizer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    /// Physical line of `pos` (1-based, counting `\r\n`, `\r` and `\n` once each).
    line: u64,
    delim: u8,
    max_cols: usize,
    max_cell: usize,
}

fn count_breaks(chunk: &[u8]) -> u64 {
    let mut n = 0;
    for (i, &b) in chunk.iter().enumerate() {
        if b == b'\n' || (b == b'\r' && chunk.get(i + 1) != Some(&b'\n')) {
            n += 1;
        }
    }
    n
}

impl<'a> Tokenizer<'a> {
    fn new(text: &'a str, delim: u8, first_line: u64, limits: &Limits) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            line: first_line,
            delim,
            max_cols: limits.max_columns as usize,
            max_cell: limits.max_cell_bytes as usize,
        }
    }

    fn consume_terminator(&mut self) {
        if self.bytes.get(self.pos) == Some(&b'\r') {
            self.pos += 1;
            if self.bytes.get(self.pos) == Some(&b'\n') {
                self.pos += 1;
            }
        } else {
            self.pos += 1;
        }
        self.line += 1;
    }

    fn slice(&self, from: usize, to: usize) -> Result<&'a str, TokErr> {
        // Every boundary sits next to an ASCII byte, so this cannot fail; a
        // failure is reported as an error and never as a panic.
        self.text.get(from..to).ok_or(TokErr::Stray(self.line))
    }

    fn unquoted(&mut self) -> Result<String, TokErr> {
        let start = self.pos;
        let delim = self.delim;
        let end = self.bytes[start..]
            .iter()
            .position(|&b| b == delim || b == b'\n' || b == b'\r' || b == b'"')
            .map_or(self.bytes.len(), |r| start + r);
        if self.bytes.get(end) == Some(&b'"') {
            return Err(TokErr::Stray(self.line));
        }
        if end - start > self.max_cell {
            return Err(TokErr::Cell);
        }
        let s = self.slice(start, end)?.to_owned();
        self.pos = end;
        Ok(s)
    }

    fn quoted(&mut self) -> Result<String, TokErr> {
        let started = self.line;
        self.pos += 1; // opening quote
        let mut buf = String::new();
        loop {
            let Some(rel) = self.bytes[self.pos..].iter().position(|&b| b == b'"') else {
                return Err(TokErr::Unterminated(started));
            };
            let chunk_end = self.pos + rel;
            let chunk = self.slice(self.pos, chunk_end)?;
            if buf.len() + chunk.len() > self.max_cell {
                return Err(TokErr::Cell);
            }
            buf.push_str(chunk);
            self.line += count_breaks(chunk.as_bytes());
            self.pos = chunk_end + 1; // past the quote
            match self.bytes.get(self.pos) {
                Some(b'"') => {
                    if buf.len() + 1 > self.max_cell {
                        return Err(TokErr::Cell);
                    }
                    buf.push('"');
                    self.pos += 1;
                }
                Some(&b) if b == self.delim || b == b'\r' || b == b'\n' => return Ok(buf),
                None => return Ok(buf),
                Some(_) => return Err(TokErr::Stray(self.line)),
            }
        }
    }

    /// Read the next record into `fields`, or report a blank line or the end.
    fn step(&mut self, fields: &mut Vec<String>) -> Result<Step, TokErr> {
        let Some(&first) = self.bytes.get(self.pos) else {
            return Ok(Step::Eof);
        };
        if first == b'\n' || first == b'\r' {
            self.consume_terminator();
            return Ok(Step::Blank);
        }
        let line = self.line;
        fields.clear();
        loop {
            let field = if self.bytes.get(self.pos) == Some(&b'"') {
                self.quoted()?
            } else {
                self.unquoted()?
            };
            fields.push(field);
            if fields.len() > self.max_cols {
                return Err(TokErr::Columns);
            }
            match self.bytes.get(self.pos) {
                Some(&b) if b == self.delim => self.pos += 1,
                Some(b'\r' | b'\n') => {
                    self.consume_terminator();
                    break;
                }
                None => break,
                Some(_) => return Err(TokErr::Stray(self.line)),
            }
        }
        Ok(Step::Record { line })
    }
}

/// One non-blank record with the blank rows that came before it.
struct Pulled {
    line: u64,
    cells: Vec<String>,
    skipped_before: u64,
}

struct Rows<'a, 'c> {
    tk: Tokenizer<'a>,
    fields: Vec<String>,
    clock: &'c BudgetClock,
    format: Format,
    limits: Limits,
    events: u64,
    dropped: u64,
    first_dropped_line: Option<u64>,
    tail_skipped: u64,
}

impl Rows<'_, '_> {
    fn tick(&mut self, n: u64) -> Result<(), DataError> {
        self.events += n;
        if self.events >= BUDGET_STRIDE {
            self.events = 0;
            self.clock.check()?;
        }
        Ok(())
    }

    fn map_err(&self, e: TokErr, row_no: Option<u64>) -> DataError {
        match e {
            TokErr::Stray(line) => DataError::Format {
                code: codes::CSV_STRAY_QUOTE,
                message: format!("stray quote in a field (line {line})"),
                row_no,
            },
            TokErr::Unterminated(line) => DataError::Format {
                code: codes::CSV_UNTERMINATED,
                message: format!("quoted field starting on line {line} is not closed"),
                row_no,
            },
            TokErr::Columns => DataError::TooLarge {
                what: LimitKind::Columns,
                limit: u64::from(self.limits.max_columns),
                format: Some(self.format),
                row_no,
            },
            TokErr::Cell => DataError::TooLarge {
                what: LimitKind::Cell,
                limit: u64::from(self.limits.max_cell_bytes),
                format: Some(self.format),
                row_no,
            },
        }
    }

    /// The next record that is not blank; blank lines and records whose
    /// fields are all empty are dropped and counted (F1-027).
    fn pull(&mut self, row_no: Option<u64>) -> Result<Option<Pulled>, DataError> {
        let mut skipped = 0u64;
        loop {
            let at = self.tk.line;
            let step = self
                .tk
                .step(&mut self.fields)
                .map_err(|e| self.map_err(e, row_no.map(|n| n + skipped)))?;
            match step {
                Step::Eof => {
                    self.tail_skipped += skipped;
                    return Ok(None);
                }
                Step::Blank => {
                    self.tick(1)?;
                    skipped += 1;
                    self.dropped += 1;
                    self.first_dropped_line.get_or_insert(at);
                }
                Step::Record { line } => {
                    self.tick(self.fields.len() as u64)?;
                    if self.fields.iter().all(String::is_empty) {
                        skipped += 1;
                        self.dropped += 1;
                        self.first_dropped_line.get_or_insert(line);
                        continue;
                    }
                    return Ok(Some(Pulled {
                        line,
                        cells: std::mem::take(&mut self.fields),
                        skipped_before: skipped,
                    }));
                }
            }
        }
    }
}

/// Sample of `text` for sniffing: at most `SNIFF_BYTES`, cut at a character boundary.
fn sample(text: &str) -> (&str, bool) {
    if text.len() <= SNIFF_BYTES {
        return (text, false);
    }
    let mut end = SNIFF_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// The field count of the first records under `delim` when they all agree and
/// exceed one, else 1 (F1-021).
fn consistent_columns(sample: &str, truncated: bool, delim: u8) -> usize {
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(sample.as_bytes());
    let mut counts: Vec<usize> = Vec::with_capacity(SNIFF_RECORDS);
    for rec in rdr.byte_records().take(SNIFF_RECORDS) {
        match rec {
            Ok(r) => counts.push(r.len()),
            Err(_) => return 1,
        }
    }
    if truncated && counts.len() > 1 {
        counts.pop(); // the last record may be cut by the sample
    }
    match counts.split_first() {
        Some((&first, rest)) if first > 1 && rest.iter().all(|&c| c == first) => first,
        _ => 1,
    }
}

/// Sniff the delimiter (F1-021): the candidate with the highest consistent
/// count above one; ties break in the order `,` `;` TAB `|`; `None` when none wins.
fn sniff(text: &str) -> Option<u8> {
    let (s, truncated) = sample(text);
    let mut best: Option<(u8, usize)> = None;
    for cand in CANDIDATES {
        let cols = consistent_columns(s, truncated, cand);
        if cols > 1 && best.is_none_or(|(_, c)| cols > c) {
            best = Some((cand, cols));
        }
    }
    best.map(|(d, _)| d)
}

fn choose_delimiter(text: &str, format: Format, notes: &mut Vec<Diagnostic>) -> u8 {
    let found = sniff(text);
    match format {
        Format::Tsv => match found {
            // TAB is suggested by the format; another delimiter wins only when
            // TAB gives no consistent columns (warning).
            Some(d) if d != b'\t' => {
                let (s, t) = sample(text);
                if consistent_columns(s, t, b'\t') > 1 {
                    b'\t'
                } else {
                    notes.push(Diagnostic::new(
                        codes::W_DELIM_OVERRIDE,
                        Severity::Warning,
                        None,
                    ));
                    d
                }
            }
            _ => b'\t',
        },
        _ => found.unwrap_or(b','),
    }
}

/// `Some((delimiter, rest))` when the first physical line is exactly `sep=<c>` (F1-020).
fn split_sep_line(text: &str) -> Option<(u8, &str)> {
    let b = text.as_bytes();
    let c = *b.strip_prefix(b"sep=")?.first()?;
    if !CANDIDATES.contains(&c) || !matches!(b.get(5), None | Some(b'\r' | b'\n')) {
        return None;
    }
    Some((c, skip_line(text)))
}

/// The text after the first physical line.
fn skip_line(text: &str) -> &str {
    match text.find(['\r', '\n']) {
        None => "",
        Some(i) => {
            let rest = &text[i..];
            rest.strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix(['\r', '\n']))
                .unwrap_or("")
        }
    }
}

fn valid_explicit_delimiter(d: u8) -> bool {
    d.is_ascii() && d != b'"' && d != b'\r' && d != b'\n'
}

fn warn_count(code: &str, count: u64, first_line: Option<u64>) -> Diagnostic {
    let mut d = Diagnostic::new(code, Severity::Warning, None);
    d.count = count;
    d.location = first_line.map(|l| format!("first at line {l}"));
    d
}

/// Read decoded CSV or TSV text into a table.
pub(crate) fn read(
    text: &str,
    format: Format,
    opts: &ReadOptions,
    limits: Limits,
    source: SourceInfo,
    mut notes: Vec<Diagnostic>,
    clock: &BudgetClock,
) -> Result<Table, DataError> {
    if let Some(d) = opts.delimiter
        && !valid_explicit_delimiter(d)
    {
        return Err(DataError::format(
            codes::OPT_DELIMITER,
            "the delimiter must be an ASCII byte other than the quote and line breaks",
            None,
            None,
        ));
    }
    let mut text = text;
    let mut first_line = 1u64;
    let mut sep = None;
    if let Some((c, rest)) = split_sep_line(text) {
        sep = Some(c);
        text = rest;
        first_line += 1;
        notes.push(Diagnostic::new(codes::W_SEP_LINE, Severity::Warning, None));
    }
    for _ in 0..opts.skip_rows {
        if text.is_empty() {
            break;
        }
        text = skip_line(text);
        first_line += 1;
    }
    let delim = opts
        .delimiter
        .or(sep)
        .unwrap_or_else(|| choose_delimiter(text, format, &mut notes));

    let mut rows = Rows {
        tk: Tokenizer::new(text, delim, first_line, &limits),
        fields: Vec::new(),
        clock,
        format,
        limits,
        events: 0,
        dropped: 0,
        first_dropped_line: None,
        tail_skipped: 0,
    };
    let mut builder = TableBuilder::new(source, limits);
    let mut audit = CharAudit::default();

    let Some(first) = rows.pull(None)? else {
        let value = match opts.header {
            HeaderMode::Absent => HeaderMode::Absent,
            _ => HeaderMode::Present,
        };
        builder.header_decision(HeaderDecision {
            value,
            reason: HeaderReason::NoRows,
            needs_confirmation: false,
        });
        return Ok(finish(builder, notes, &rows, audit));
    };

    let mut pending: VecDeque<Pulled> = VecDeque::new();
    let decision = match opts.header {
        HeaderMode::Present => HeaderDecision {
            value: HeaderMode::Present,
            reason: HeaderReason::Default,
            needs_confirmation: false,
        },
        HeaderMode::Absent => HeaderDecision {
            value: HeaderMode::Absent,
            reason: HeaderReason::Requested,
            needs_confirmation: false,
        },
        _ => {
            let second = rows.pull(Some(1))?;
            let d = header::decide_auto(
                &first.cells,
                second.as_ref().map(|p| p.cells.as_slice()),
                &opts.header_hints,
            );
            pending.extend(second);
            d
        }
    };
    builder.header_decision(decision);

    let mut dups = 0u64;
    let width = if decision.value == HeaderMode::Present {
        let (names, d) = header::clean_names(&first.cells, clock)?;
        dups = d;
        for c in &first.cells {
            audit.scan(c, first.line);
        }
        let w = names.len();
        builder.headers(names)?;
        w
    } else {
        let w = first.cells.len();
        if opts.header == HeaderMode::Auto {
            builder.headers(header::generated(w))?;
        }
        // The first record is data; blank rows before it are dropped rows and
        // keep their numbers (RR-01).
        pending.push_front(first);
        w
    };

    let mut consumed = 0u64; // row numbers used so far (pushed or dropped)
    let mut padded = 0u64;
    let mut first_padded: Option<u64> = None;
    loop {
        let next = match pending.pop_front() {
            Some(p) => p,
            None => match rows.pull(Some(consumed + 1))? {
                Some(p) => p,
                None => break,
            },
        };
        for _ in 0..next.skipped_before {
            builder.skip_row();
        }
        consumed += next.skipped_before;
        consumed += 1;
        let row_no = consumed;
        let n = next.cells.len();
        let mut issues = Vec::new();
        let mut cells: Vec<Cell> = Vec::with_capacity(width.max(n));
        for c in &next.cells {
            audit.scan(c, next.line);
        }
        cells.extend(next.cells.into_iter().map(Cell::text));
        if n != width {
            if n < width && opts.ragged == RaggedMode::Pad {
                padded += 1;
                first_padded.get_or_insert(next.line);
            } else {
                let mut d = Diagnostic::new(codes::ROW_RAGGED, Severity::Error, None);
                d.location = Some(format!("row {row_no} (line {})", next.line));
                d.text = Some(format!("expected {width}, got {n}"));
                issues.push(d);
            }
            cells.resize_with(width, Cell::empty);
        }
        builder.push_row_with(next.line, cells, false, issues)?;
    }
    for _ in 0..rows.tail_skipped {
        builder.skip_row();
    }
    if dups > 0 {
        notes.push(header::dup_warning(dups));
    }
    if padded > 0 {
        notes.push(warn_count(codes::W_ROW_PADDED, padded, first_padded));
    }
    Ok(finish(builder, notes, &rows, audit))
}

fn finish(
    mut builder: TableBuilder,
    notes: Vec<Diagnostic>,
    rows: &Rows<'_, '_>,
    audit: CharAudit,
) -> Table {
    for d in notes {
        builder.diagnostic(d);
    }
    if rows.dropped > 0 {
        builder.diagnostic(warn_count(
            codes::W_ROW_EMPTY_DROPPED,
            rows.dropped,
            rows.first_dropped_line,
        ));
    }
    for d in audit.into_diagnostics() {
        builder.diagnostic(d);
    }
    builder.finish()
}
