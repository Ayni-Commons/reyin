//! Differential test against a reference reader (F1-150).
//!
//! `calamine` is used here and **only** here, as a dev-dependency test oracle: it
//! is never a normal or build dependency of any crate (the gate
//! `scripts/check-no-calamine.sh` enforces it). Each input of the corpus is
//! read by our reader and by the oracle; the outcomes are
//!
//! * A: both accept with equal cells;
//! * B: both accept with different cells (fails the test: a bug in one, decided and recorded);
//! * C: we accept and the oracle fails (recorded);
//! * D: we reject and the oracle accepts (allowed only for the codes of `tests/oracle/expected-strict.toml`).
//!
//! The oracle runs each input in a **child process** (this test binary
//! re-invoked with `REYIN_XLSX_ORACLE=<file>`) with a timeout, and on Linux
//! under `ulimit -v`, so an oracle abort or hang is a recorded outcome and
//! not a test crash. The oracle never receives an input that we reject for
//! hostile structure (`E-ZIP-*`, `E-XML-*`, `E-LIMIT-*`, `E-XLSX-UNSUPPORTED-*`
//! is not hostile: it is listed strict). The **gating run** is in a Linux
//! container on the local machine, because the address-space limit is not
//! available on macOS (F1-172):
//!
//! ```text
//! docker run --rm -v "$PWD":/w -w /w -e CARGO_TARGET_DIR=/tmp/t rust:1.99-slim \
//!     cargo test -p reyin-data --features xlsx --test xlsx_oracle
//! ```
//!
//! A macOS run (timeout only) is allowed for development and does not count
//! for F1-049(b).
#![cfg(feature = "xlsx")]
#![allow(
    clippy::unwrap_used,
    missing_docs,
    clippy::print_stdout,
    clippy::useless_format
)]

mod xlsx_common;

use std::io::{Cursor, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use calamine::{Data, Reader, SheetVisible, Xlsx};
use reyin_data::{HeaderMode, SourceKind};
use xlsx_common::*;

// ---- the oracle child ---------------------------------------------------------------

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

/// Print the first visible sheet of the workbook at `path` as `row TAB col TAB kind TAB text` lines.
fn oracle_child(path: &str) -> ! {
    let bytes = std::fs::read(path).unwrap();
    let mut xl: Xlsx<_> = match Xlsx::new(Cursor::new(bytes)) {
        Ok(x) => x,
        Err(e) => {
            println!("ERR\t{}", esc(&e.to_string()));
            std::process::exit(0);
        }
    };
    let name = xl
        .sheets_metadata()
        .iter()
        .find(|s| matches!(s.visible, SheetVisible::Visible))
        .map(|s| s.name.clone());
    let Some(name) = name else {
        println!("OK");
        std::process::exit(0);
    };
    let range = match xl.worksheet_range(&name) {
        Ok(r) => r,
        Err(e) => {
            println!("ERR\t{}", esc(&e.to_string()));
            std::process::exit(0);
        }
    };
    println!("OK");
    let (r0, c0) = range.start().unwrap_or((0, 0));
    for (r, c, d) in range.cells() {
        let (kind, text) = match d {
            Data::Empty => continue,
            Data::String(s) if s.is_empty() => continue,
            Data::String(s) => ("S", s.clone()),
            Data::Int(i) => ("N", i.to_string()),
            Data::Float(f) => ("N", format!("{f}")),
            Data::Bool(b) => ("B", b.to_string()),
            Data::Error(e) => ("E", e.to_string()),
            Data::DateTime(dt) if dt.is_duration() => ("D", format!("{}", dt.as_f64())),
            Data::DateTime(dt) => {
                let (y, mo, d2, h, mi, s, ms) = dt.to_ymd_hms_milli();
                (
                    "T",
                    format!("{y:04}-{mo:02}-{d2:02}T{h:02}:{mi:02}:{s:02}.{ms:03}"),
                )
            }
            Data::DateTimeIso(s) => ("I", s.clone()),
            Data::DurationIso(s) => ("D", s.clone()),
        };
        println!(
            "{}\t{}\t{kind}\t{}",
            r0 + r as u32,
            c0 + c as u32,
            esc(&text)
        );
    }
    std::process::exit(0);
}

enum Oracle {
    Cells(Vec<(u32, u32, String, String)>),
    Failed(String),
    Aborted(String),
}

fn run_oracle(bytes: &[u8], tag: &str) -> Oracle {
    let dir = std::env::temp_dir().join(format!("reyin-oracle-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{tag}.xlsx"));
    std::fs::write(&file, bytes).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut cmd = if cfg!(target_os = "linux") {
        // The address-space limit of F1-150 (2 GB).
        let mut c = Command::new("sh");
        c.args([
            "-c",
            "ulimit -v 2000000; exec \"$0\"",
            exe.to_str().unwrap(),
        ]);
        c
    } else {
        Command::new(&exe)
    };
    let mut child = cmd
        .env("REYIN_XLSX_ORACLE", &file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break Some(s);
        }
        if started.elapsed() > Duration::from_secs(20) {
            child.kill().ok();
            child.wait().ok();
            break None;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).ok();
    let mut errtext = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut errtext)
        .ok();
    std::fs::remove_file(&file).ok();
    let Some(status) = status else {
        return Oracle::Aborted("timeout".into());
    };
    if !status.success() {
        return Oracle::Aborted(format!(
            "{status}: {}",
            errtext.lines().next().unwrap_or("")
        ));
    }
    let mut lines = out.lines();
    match lines.next() {
        Some("OK") => {
            let cells = lines
                .map(|l| {
                    let p: Vec<&str> = l.splitn(4, '\t').collect();
                    (
                        p[0].parse().unwrap(),
                        p[1].parse().unwrap(),
                        p[2].to_owned(),
                        p[3].to_owned(),
                    )
                })
                .collect();
            Oracle::Cells(cells)
        }
        Some(l) if l.starts_with("ERR") => Oracle::Failed(l.to_owned()),
        other => Oracle::Aborted(format!("unreadable oracle output {other:?}")),
    }
}

// ---- comparing ----------------------------------------------------------------------------

/// Our cells as `(row, col, kind, text)` with the oracle's kind letters; `None` when we reject.
fn ours(bytes: &[u8]) -> Result<Vec<(u32, u32, String, String)>, reyin_data::DataError> {
    let mut o = opts();
    o.header = HeaderMode::Absent;
    let t = read_with(bytes, &o)?;
    let mut out = Vec::new();
    for row in &t.rows {
        for (c, cell) in row.cells.iter().enumerate() {
            let kind = match cell.kind {
                SourceKind::Empty => continue,
                SourceKind::Text => "S",
                SourceKind::Number => "N",
                SourceKind::Bool => "B",
                SourceKind::Date | SourceKind::DateTime | SourceKind::Time => "T",
                SourceKind::Duration => "D",
                _ => "?",
            };
            let issue = row.issues.iter().any(|i| {
                i.location
                    .as_deref()
                    .is_some_and(|l| l.ends_with(&format!("column {}", c + 1)))
            });
            let kind = if issue && kind == "S" { "E" } else { kind };
            out.push((
                row.origin.line as u32 - 1,
                c as u32,
                kind.to_owned(),
                cell.text.clone(),
            ));
        }
    }
    Ok(out)
}

/// The documented decisions that make two accepted cells differ on purpose (outcome B, recorded).
const DECISIONS: [(&str, &str); 4] = [
    (
        "F1-035",
        "the cell's number format decides the kind: a date-only format drops the time of a fractional serial (W-CELL-TIME-DROPPED)",
    ),
    ("F1-036", "a text format (@) keeps a number as text"),
    (
        "F1-034",
        "xml:space is accepted and never trims, where the oracle trims runs without xml:space=preserve",
    ),
    (
        "F1-032",
        "a formula with no cached value is a per-row error, where the oracle yields an empty cell",
    ),
];

fn is_day_zero(date: &str) -> bool {
    matches!(
        date,
        "1899-12-31" | "1899-12-30" | "1900-01-00" | "1900-01-01" | "1904-01-01"
    )
}

/// Compare one cell; `Ok(Some(i))` equal under the documented decision `DECISIONS[i]`, `Ok(None)` equal outright.
fn equal(
    a: &(u32, u32, String, String),
    b: &(u32, u32, String, String),
) -> Result<Option<usize>, ()> {
    if (a.0, a.1) != (b.0, b.1) {
        return Err(());
    }
    let num = |t: &str| t.parse::<f64>().ok();
    match (a.2.as_str(), b.2.as_str()) {
        ("N", "N") if num(&a.3).is_some() && num(&a.3) == num(&b.3) => Ok(None),
        ("S", "N") if num(&a.3).is_some() && num(&a.3) == num(&b.3) => Ok(Some(1)),
        ("T", "T") => {
            // Ours: `D`, `DTHH:MM:SS[.mmm]` or `HH:MM:SS[.mmm]`; the oracle: full `D T HH:MM:SS.mmm`.
            let (od, ot) = b.3.split_once('T').ok_or(())?;
            let full = |t: &str| {
                if t.contains('.') {
                    t.to_owned()
                } else {
                    format!("{t}.000")
                }
            };
            match a.3.split_once('T') {
                Some((d, t)) if d == od && full(t) == ot => Ok(None),
                // A time-only text equals the oracle's value only when the oracle's day is day zero: a
                // serial of a day or more under a time format is a decision (F1-035), not a match.
                None if a.3.contains(':') && full(&a.3) == ot && is_day_zero(od) => Ok(None),
                None if a.3.contains(':') && full(&a.3) == ot => Ok(Some(0)),
                None if a.3 == od && ot == "00:00:00.000" => Ok(None),
                // A date-only format on a fractional serial: the time is dropped by decision.
                None if a.3 == od => Ok(Some(0)),
                _ => Err(()),
            }
        }
        ("D", "D") if (num(&a.3).is_some() && num(&a.3) == num(&b.3)) || a.3 == b.3 => Ok(None),
        ("S", "S") if a.3 == b.3 => Ok(None),
        ("S", "S") if a.3.replace(' ', "") == b.3.replace(' ', "") => Ok(Some(2)),
        (x, y) if x == y && a.3 == b.3 => Ok(None),
        _ => Err(()),
    }
}

fn strict_codes() -> Vec<String> {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle/expected-strict.toml"),
    )
    .unwrap();
    let v: toml::Value = toml::from_str(&text).unwrap();
    v["strict"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert!(!e["reason"].as_str().unwrap().is_empty());
            e["code"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[derive(Default)]
struct Tally {
    a: usize,
    decided: [usize; 4],
    b: Vec<String>,
    c: Vec<String>,
    d_allowed: usize,
    d_codes: std::collections::BTreeMap<String, usize>,
    over_strict: Vec<String>,
    d_bad: Vec<String>,
    aborted: Vec<String>,
}

/// Our rejection codes that name a hostile structure. A **valid** corpus input must never get one: that is an
/// over-strict rejection, listed with its reason and failing the test (F1-150 allows outcome D only for the
/// documented strict codes, which are content rules, not structure).
fn hostile(code: &str) -> bool {
    code.starts_with("E-ZIP-")
        || code.starts_with("E-XML-")
        || (code.starts_with("E-LIMIT-") && code != "E-LIMIT-COLUMNS" && code != "E-LIMIT-CELLS")
        || code == "E-FORMAT-MISMATCH"
}

fn judge(name: &str, bytes: &[u8], tally: &mut Tally, strict: &[String]) {
    let mine = ours(bytes);
    if let Err(e) = &mine
        && hostile(e.code())
    {
        tally
            .over_strict
            .push(format!("{name}: {} (reason: {e})", e.code()));
        return;
    }
    let tag = name.replace(['/', ' '], "_");
    match (mine, run_oracle(bytes, &tag)) {
        (Ok(m), Oracle::Cells(o)) => {
            // A formula without a cached value is a per-row error of ours (F1-032): the oracle has no such cell.
            let (novalue, m): (Vec<_>, Vec<_>) =
                m.into_iter().partition(|c| c.2 == "E" && c.3.is_empty());
            tally.decided[3] += novalue.len();
            let o: Vec<_> = o
                .into_iter()
                .filter(|c| !novalue.iter().any(|n| (n.0, n.1) == (c.0, c.1)))
                .collect();
            let mut used = Vec::new();
            let same = m.len() == o.len()
                && m.iter().zip(&o).all(|(a, b)| match equal(a, b) {
                    Ok(Some(i)) => {
                        used.push(i);
                        true
                    }
                    Ok(None) => true,
                    Err(()) => false,
                });
            if same {
                tally.a += 1;
                for i in used {
                    tally.decided[i] += 1;
                }
            } else {
                tally.b.push(format!("{name}: ours {m:?} oracle {o:?}"));
            }
        }
        (Ok(_), Oracle::Failed(e)) => tally.c.push(format!("{name}: oracle failed: {e}")),
        (Ok(_), Oracle::Aborted(e)) => tally.aborted.push(format!("{name}: {e}")),
        (Err(e), Oracle::Cells(_)) => {
            if strict.iter().any(|c| c == e.code()) {
                tally.d_allowed += 1;
                *tally.d_codes.entry(e.code().to_owned()).or_default() += 1;
            } else {
                tally.d_bad.push(format!(
                    "{name}: we reject {} but the oracle accepts",
                    e.code()
                ));
            }
        }
        (Err(_), Oracle::Failed(_) | Oracle::Aborted(_)) => tally.a += 1,
    }
}

// ---- the corpus ---------------------------------------------------------------------------------

fn corpus() -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for f in ["basic", "dates", "empty", "error-cell"] {
        out.push((format!("fixture-{f}"), fixture(&format!("{f}.xlsx"))));
    }
    let one = |rows: String| Book::one(sheet(&rows, "", "")).bytes();
    // Strings, numbers, booleans, errors, formulas with and without cached values.
    out.push((
        "types".into(),
        one(format!(
            "{}{}{}",
            row(1, &[s("A1", "name"), s("B1", "value")]),
            row(2, &[s("A2", "text"), n("B2", "12.5")]),
            row(
                3,
                &[
                    "<c r=\"A3\" t=\"b\"><v>1</v></c>".to_owned(),
                    e("B3", "#N/A")
                ]
            )
        )),
    ));
    out.push((
        "formulas".into(),
        one(format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(
                2,
                &[
                    f("A2", "1+1", Some("2")),
                    f("B2", "SUM(A2)", None),
                    s("C2", "x")
                ]
            )
        )),
    ));
    out.push((
        "offset-region".into(),
        one(format!(
            "{}{}",
            row(4, &[s("C4", "sku"), s("D4", "qty")]),
            row(5, &[s("C5", "A-1"), n("D5", "4")])
        )),
    ));
    out.push((
        "sparse-rows".into(),
        one(format!(
            "{}{}{}",
            row(1, &[s("A1", "h")]),
            row(5, &[s("A5", "x")]),
            row(9, &[n("B9", "1")])
        )),
    ));
    out.push((
        "hidden-rows".into(),
        one(format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row_attrs(2, "hidden=\"1\"", &[s("A2", "x")])
        )),
    ));
    // Dates in both epochs and every class, on seconds-aligned values.
    for (i, (date1904, serial, fmt)) in [
        (false, "45292", 14u32),
        (false, "45292.5", 22),
        (false, "0.25", 20),
        (false, "35981", 14),
        (true, "34519", 14),
        (true, "1", 14),
        (false, "61", 14),
        (false, "1", 14),
        (false, "2958465", 14),
    ]
    .into_iter()
    .enumerate()
    {
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "d")]),
                row(2, &[ns("A2", serial, 1)])
            ),
            "",
            "",
        ));
        b.styles = Some(styles(&[], &[0, fmt]));
        b.date1904 = date1904;
        out.push((format!("date-{i}"), b.bytes()));
    }
    // Number-format classification: the oracle's date detection against ours, over many codes.
    let codes = [
        "yyyy-mm-dd",
        "m/d/yyyy",
        "d-mmm-yy",
        "mmmm d, yyyy",
        "dd/mm/yyyy hh:mm",
        "h:mm",
        "h:mm:ss",
        "hh:mm:ss.000",
        "mm:ss",
        "[h]:mm:ss",
        "[$-409]yyyy-mm-dd",
        "[$-F800]dddd, mmmm dd, yyyy",
        "h:mm AM/PM",
        "yyyy\\-mm\\-dd",
        "0.00",
        "#,##0",
        "0%",
        "0.00E+00",
        "General",
        "00000",
        "@",
        "\"d\"0",
        "0 \"days\"",
        "[Red]0.00",
        "yyyy\"年\"m\"月\"d\"日\"",
        "m",
        "d",
        "yy",
        "ss",
        "[mm]:ss",
        "mmm-yy",
        "dddd",
        "000-00",
        "#,##0.00_);(#,##0.00)",
        "_(* #,##0_);_(* (#,##0);_(* \"-\"_);_(@_)",
        "hh:mm:ss;@",
        "yyyy-mm-dd;@",
        "[<=9999999]###-####;(###) ###-####",
    ];
    for (i, code) in codes.iter().enumerate() {
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "d")]),
                row(2, &[ns("A2", "45292.75", 1)])
            ),
            "",
            "",
        ));
        b.styles = Some(styles(
            &[(164, &code.replace('<', "&lt;").replace('"', "&quot;"))],
            &[0, 164],
        ));
        out.push((format!("numfmt-{i}"), b.bytes()));
    }
    // Shared and inline strings, rich text.
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &["<c r=\"A1\" t=\"s\"><v>0</v></c>".to_owned()]),
            row(2, &["<c r=\"A2\" t=\"s\"><v>1</v></c>".to_owned()])
        ),
        "",
        "",
    ));
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\"><si><t>head</t></si><si><r><t>Rich </t></r><r><t>Text</t></r></si></sst>"
    ));
    out.push(("shared-rich".into(), b.bytes()));
    // Number formats with several sections: disagreeing ones are refused by us (never masked by the
    // comparator: they are outcome D on E-XLSX-NUMFMT and asserted below), agreeing ones equal the oracle.
    for (i, code) in [
        "[<1]h:mm;yyyy-mm-dd",
        "[<1]h:mm;[>=1]yyyy-mm-dd hh:mm",
        "yyyy-mm-dd;0",
    ]
    .iter()
    .enumerate()
    {
        for (j, serial) in ["45292.5", "0.5"].iter().enumerate() {
            let mut b = Book::one(sheet(
                &format!(
                    "{}{}",
                    row(1, &[s("A1", "d")]),
                    row(2, &[ns("A2", serial, 1)])
                ),
                "",
                "",
            ));
            b.styles = Some(styles(
                &[(164, &code.replace('<', "&lt;").replace('>', "&gt;"))],
                &[0, 164],
            ));
            out.push((format!("mixed-format-{i}-{j}"), b.bytes()));
        }
    }
    for (i, code) in [
        "[Red]yyyy-mm-dd;[Blue]yyyy-mm-dd",
        "yyyy-mm-dd;@",
        "h:mm AM/PM;[Red]h:mm AM/PM;;@",
        "[Red]0.00;[Blue]-0.00;0;@",
    ]
    .iter()
    .enumerate()
    {
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "d")]),
                row(2, &[ns("A2", "45292.75", 1)])
            ),
            "",
            "",
        ));
        b.styles = Some(styles(&[(164, code)], &[0, 164]));
        out.push((format!("agreeing-format-{i}"), b.bytes()));
    }
    // Every East Asian built-in id on a fractional serial: the comparator no longer masks a class.
    for id in (27u32..=36).chain(50..=58) {
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "d")]),
                row(2, &[ns("A2", "45292.75", 1)])
            ),
            "",
            "",
        ));
        b.styles = Some(styles(&[], &[0, id]));
        out.push((format!("builtin-id-{id}"), b.bytes()));
    }
    // One input per code of expected-strict.toml: valid for the oracle, refused by our content rules.
    let sheet_of = |rows: String, before: &str, after: &str| Book::one(sheet(&rows, before, after));
    let base = format!(
        "{}{}",
        row(1, &[s("A1", "h"), s("B1", "k")]),
        row(2, &[s("A2", "x"), n("B2", "1")])
    );
    let mut strict_inputs: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut b = sheet_of(
        format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[ns("A2", "5", 1)])),
        "",
        "",
    );
    b.styles = Some(styles(&[], &[0, 200]));
    strict_inputs.push(("E-XLSX-NUMFMT", b.bytes()));
    let mut b = sheet_of(
        format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[ns("A2", "5", 9)])),
        "",
        "",
    );
    b.styles = Some(styles(&[], &[0]));
    strict_inputs.push(("E-XLSX-STYLE-INDEX", b.bytes()));
    let mut b = sheet_of(
        format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(2, &["<c r=\"A2\" t=\"s\"><v>5</v></c>".to_owned()])
        ),
        "",
        "",
    );
    b.shared = Some(format!(
        "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\"><si><t>a</t></si></sst>"
    ));
    strict_inputs.push(("E-XLSX-SST-INDEX", b.bytes()));
    strict_inputs.push((
        "E-XLSX-CELL-TYPE",
        sheet_of(
            format!(
                "{}{}",
                row(1, &[s("A1", "h")]),
                row(2, &["<c r=\"A2\" t=\"n\"><is><t>x</t></is></c>".to_owned()])
            ),
            "",
            "",
        )
        .bytes(),
    ));
    strict_inputs.push((
        "E-XLSX-ORDER",
        sheet_of(
            format!("{}{}", row(3, &[s("A3", "h")]), row(2, &[s("A2", "x")])),
            "",
            "",
        )
        .bytes(),
    ));
    strict_inputs.push((
        "E-XLSX-REF",
        sheet_of(
            format!(
                "{}{}",
                row(1, &[s("A1", "h")]),
                "<row r=\"2\"><c r=\"A3\"><v>1</v></c></row>"
            ),
            "",
            "",
        )
        .bytes(),
    ));
    strict_inputs.push((
        "E-MERGED-IN-DATA",
        sheet_of(
            base.clone(),
            "",
            "<mergeCells><mergeCell ref=\"A2:B2\"/></mergeCells>",
        )
        .bytes(),
    ));
    let mut b = sheet_of(base.clone(), "", "");
    b.extra.push((
        "xl/pivotCache/pivotCacheDefinition1.xml".into(),
        b"<x/>".to_vec(),
    ));
    strict_inputs.push(("E-XLSX-UNSUPPORTED-PART", b.bytes()));
    strict_inputs.push((
        "E-XLSX-UNSUPPORTED-ELEMENT",
        sheet_of(base.clone(), "", "<oleObjects/>").bytes(),
    ));
    strict_inputs.push((
        "E-XLSX-UNSUPPORTED-ATTRIBUTE",
        sheet_of(
            format!(
                "{}<row r=\"2\" foo=\"1\"><c r=\"A2\"><v>1</v></c></row>",
                row(1, &[s("A1", "h")])
            ),
            "",
            "",
        )
        .bytes(),
    ));
    strict_inputs.push((
        "E-WORKBOOK-INVALID",
        sheet_of(base.clone(), "", "<mergeCells/><mergeCells/>").bytes(),
    ));
    strict_inputs.push((
        "E-SHEET-NOT-FOUND",
        Book::new(vec![Sheet::new("A", sheet(&base, "", "")).state("hidden")]).bytes(),
    ));
    let wide: Vec<String> = (0..513)
        .map(|i| n(&format!("{}1", col_name(i)), "1"))
        .collect();
    strict_inputs.push(("E-LIMIT-COLUMNS", sheet_of(row(1, &wide), "", "").bytes()));
    strict_inputs.push((
        "E-LIMIT-CELLS",
        sheet_of(
            format!(
                "{}<row r=\"1048576\"><c r=\"A1048576\"><v>1</v></c></row>",
                row(1, &[n("A1", "1")])
            ),
            "",
            "",
        )
        .bytes(),
    ));
    strict_inputs.push((
        "E-XLSX-CELL-VALUE",
        sheet_of(
            format!("{}{}", row(1, &[s("A1", "h")]), row(2, &[n("A2", "abc")])),
            "",
            "",
        )
        .bytes(),
    ));
    for (code, bytes) in strict_inputs {
        out.push((format!("strict-{code}"), bytes));
    }
    // Seeded random grids.
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for g in 0..150 {
        let w = 1 + (next() % 5) as usize;
        let h = 1 + (next() % 8) as u32;
        let mut rows = String::new();
        for r in 1..=h {
            let mut cells = Vec::new();
            for c in 0..w {
                let at = format!("{}{r}", (b'A' + c as u8) as char);
                match next() % 6 {
                    0 => cells.push(s(&at, &format!("t{}_{}", next() % 100, c))),
                    1 => cells.push(n(&at, &format!("{}", (next() % 2000) as i64 - 1000))),
                    2 => cells.push(n(&at, &format!("{}.{}", next() % 100, next() % 100))),
                    3 => cells.push(format!("<c r=\"{at}\" t=\"b\"><v>{}</v></c>", next() % 2)),
                    4 => cells.push(f(&at, "A1", Some(&format!("{}", next() % 50)))),
                    _ => {}
                }
            }
            if !cells.is_empty() {
                rows.push_str(&row(r, &cells));
            }
        }
        out.push((format!("random-{g}"), one(rows)));
    }
    out
}

fn col_name(i: u32) -> String {
    let mut n = i + 1;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

fn main() {
    if let Ok(path) = std::env::var("REYIN_XLSX_ORACLE") {
        oracle_child(&path);
    }
    let strict = strict_codes();
    let mut t = Tally::default();
    let corpus = corpus();
    let total = corpus.len();
    for (name, bytes) in &corpus {
        judge(name, bytes, &mut t, &strict);
    }
    // The committed hostile fixtures: refused by us, never given to the oracle (named, not detected by our own code).
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/xlsx");
    let mut hostile_named = 0usize;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with("hostile-") || name.starts_with("incident-") {
            let bytes = std::fs::read(&path).unwrap();
            // An incident file that is a valid workbook (the huge uniqueCount one) is read; the rest must be refused.
            if ours(&bytes).is_ok() && !name.contains("unique-count") {
                t.b.push(format!("{name}: a hostile fixture was accepted"));
            }
            hostile_named += 1;
        }
    }
    println!(
        "xlsx_differential_corpus: {total} inputs; A (equal) {}; B (different) {}; C (oracle failed) {}; D allowed {}; D unlisted {}; over-strict rejections {}; hostile fixtures refused {hostile_named}; oracle aborted {}",
        t.a,
        t.b.len(),
        t.c.len(),
        t.d_allowed,
        t.d_bad.len(),
        t.over_strict.len(),
        t.aborted.len()
    );
    for (code, n) in &t.d_codes {
        println!("strict {code} x{n}");
    }
    for (i, (id, why)) in DECISIONS.iter().enumerate() {
        println!("decided {id} x{}: {why}", t.decided[i]);
    }
    for l in t.b.iter().chain(&t.d_bad).chain(&t.over_strict) {
        println!("FAIL {l}");
    }
    for l in t.c.iter().chain(&t.aborted) {
        println!("recorded {l}");
    }
    assert!(
        t.b.is_empty(),
        "outcome B: both accept with different cells"
    );
    assert!(
        t.d_bad.is_empty(),
        "outcome D outside tests/oracle/expected-strict.toml"
    );
    assert!(
        t.over_strict.is_empty(),
        "a valid corpus input was refused for a hostile-structure reason"
    );
    for (name, bytes) in corpus
        .iter()
        .filter(|(n, _)| n.starts_with("mixed-format-"))
    {
        assert_eq!(
            ours(bytes).err().map(|e| e.code().to_owned()).as_deref(),
            Some("E-XLSX-NUMFMT"),
            "{name} must be refused"
        );
    }
    for c in &strict {
        assert!(
            t.d_codes.contains_key(c),
            "{c} is listed in expected-strict.toml but no corpus input exercises it"
        );
    }
    assert!(t.a > total / 2, "the corpus must mostly agree");
    println!("test xlsx_differential_corpus ... ok");
}
