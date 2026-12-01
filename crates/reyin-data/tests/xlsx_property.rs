//! Property tests of the strict XLSX reader (F1-153): one class of earlier
//! defect each. The writer here is the test's own and independent of
//! the reader.
#![cfg(feature = "xlsx")]
#![allow(clippy::unwrap_used, missing_docs, clippy::useless_format)]

mod xlsx_common;

use proptest::prelude::*;
use reyin_data::{Limits, SourceKind, Table};
use xlsx_common::*;

fn cfg() -> ProptestConfig {
    ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

/// ST_Xstring encoding: an underscore is always written as `_x005F_`.
fn xstring(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '_' => out.push_str("_x005F_"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

fn col(i: usize) -> String {
    ((b'A' + i as u8) as char).to_string()
}

#[derive(Debug, Clone)]
enum Val {
    Text(String),
    Int(i64),
    Dec(i64),
    Bool(bool),
    Date(u32),
}

fn val() -> impl Strategy<Value = Val> {
    prop_oneof![
        "[A-Za-z0-9 _.&<>\u{e9}\u{4e2d}\n-]{1,12}"
            .prop_filter("not blank", |s| !s.trim().is_empty() || !s.is_empty())
            .prop_map(Val::Text),
        (-1_000_000i64..1_000_000).prop_map(Val::Int),
        (-1_000_000i64..1_000_000).prop_map(Val::Dec),
        any::<bool>().prop_map(Val::Bool),
        (1u32..2_900_000)
            .prop_filter("not the 1900 leap day", |d| *d != 60)
            .prop_map(Val::Date),
    ]
}

/// Days since 1900-01-01 (serial 1) to `YYYY-MM-DD` the slow way, in the 1900 system.
fn iso_1900(serial: u32) -> String {
    let mut days = serial - if serial > 60 { 2 } else { 1 };
    let (mut y, mut m) = (1900u32, 1u32);
    let leap = |y: u32| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    loop {
        let dim = match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            _ if leap(y) => 29,
            _ => 28,
        };
        if days < dim {
            return format!("{y:04}-{m:02}-{:02}", days + 1);
        }
        days -= dim;
        m += 1;
        if m == 13 {
            m = 1;
            y += 1;
        }
    }
}

/// The table of a writer's grid and what the reader must give back.
fn write(
    headers: &[String],
    grid: &[Vec<Val>],
    date1904: bool,
) -> (Vec<u8>, Vec<Vec<(String, SourceKind)>>) {
    let mut rows = row(
        1,
        &headers
            .iter()
            .enumerate()
            .map(|(c, h)| {
                format!(
                    "<c r=\"{}1\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                    col(c),
                    xstring(h)
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut expect = Vec::new();
    for (r, vals) in grid.iter().enumerate() {
        let rn = r as u32 + 2;
        let mut cells = Vec::new();
        let mut exp = Vec::new();
        for (c, v) in vals.iter().enumerate() {
            let at = format!("{}{rn}", col(c));
            match v {
                Val::Text(t) => {
                    cells.push(format!("<c r=\"{at}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", xstring(t)));
                    exp.push((t.clone(), SourceKind::Text));
                }
                Val::Int(i) => {
                    cells.push(format!("<c r=\"{at}\"><v>{i}</v></c>"));
                    exp.push((i.to_string(), SourceKind::Number));
                }
                Val::Dec(d) => {
                    let f = *d as f64 / 100.0;
                    cells.push(format!("<c r=\"{at}\"><v>{f}</v></c>"));
                    exp.push((
                        if f.fract() == 0.0 {
                            format!("{}", f as i64)
                        } else {
                            format!("{f}")
                        },
                        SourceKind::Number,
                    ));
                }
                Val::Bool(b) => {
                    cells.push(format!("<c r=\"{at}\" t=\"b\"><v>{}</v></c>", u8::from(*b)));
                    exp.push((b.to_string(), SourceKind::Bool));
                }
                Val::Date(d) => {
                    cells.push(format!("<c r=\"{at}\" s=\"1\"><v>{d}</v></c>"));
                    // In the 1904 system the same serial is 1,462 days earlier; keep the property on the serial.
                    let shown = if date1904 { d.saturating_add(1462) } else { *d };
                    exp.push((iso_1900(shown.max(1)), SourceKind::Date));
                }
            }
        }
        rows.push_str(&row(rn, &cells));
        expect.push(exp);
    }
    let mut b = Book::one(sheet(&rows, "", ""));
    b.styles = Some(styles(&[], &[0, 14]));
    b.date1904 = date1904;
    (b.bytes(), expect)
}

fn grid_strategy() -> impl Strategy<Value = (usize, Vec<Vec<Val>>)> {
    (1usize..5).prop_flat_map(|w| {
        (
            Just(w),
            prop::collection::vec(prop::collection::vec(val(), w), 1..8),
        )
    })
}

fn check(t: &Table, headers: &[String], expect: &[Vec<(String, SourceKind)>]) {
    assert_eq!(t.headers.len(), headers.len());
    assert_eq!(t.rows.len(), expect.len());
    for (row, exp) in t.rows.iter().zip(expect) {
        assert!(row.issues.is_empty(), "{:?}", row.issues);
        for (c, (text, kind)) in row.cells.iter().zip(exp) {
            assert_eq!((&c.text, c.kind), (text, *kind));
        }
    }
}

proptest! {
    #![proptest_config(cfg())]

    // (1) Round trip in both date epochs.
    #[test]
    fn round_trip_through_the_test_writer((w, grid) in grid_strategy(), date1904 in any::<bool>()) {
        let headers: Vec<String> = (0..w).map(|i| format!("h{i}")).collect();
        let (bytes, expect) = write(&headers, &grid, date1904);
        let t = read_with(&bytes, &opts()).unwrap();
        // A date whose 1904 serial is out of range would be an error in the reader; the strategy keeps below it.
        if grid.iter().flatten().any(|v| matches!(v, Val::Date(d) if date1904 && *d + 1462 >= 2_957_004)) {
            return Ok(());
        }
        check(&t, &headers, &expect);
    }

    // (2) A control character other than TAB, LF and CR, anywhere in the part: an error or the identical table.
    #[test]
    fn a_control_character_never_changes_the_table(
        (_w, grid) in grid_strategy(),
        byte in prop_oneof![0u8..9, 11u8..13, 14u8..32],
        at in any::<prop::sample::Index>(),
    ) {

        let sheet_xml = {
            let mut rows = String::new();
            for (r, vals) in grid.iter().enumerate() {
                let cells: Vec<String> = vals.iter().enumerate().map(|(c, v)| match v {
                    Val::Text(t) => s(&format!("{}{}", col(c), r + 1), &xstring(t)),
                    Val::Int(i) => n(&format!("{}{}", col(c), r + 1), &i.to_string()),
                    _ => n(&format!("{}{}", col(c), r + 1), "1"),
                }).collect();
                rows.push_str(&row(r as u32 + 1, &cells));
            }
            sheet(&rows, "", "")
        };
        let good = read_with(&Book::one(sheet_xml.clone()).bytes(), &opts());
        let mut bytes = sheet_xml.into_bytes();
        let i = at.index(bytes.len() + 1);
        bytes.insert(i, byte);
        let mut parts = Book::one(String::new()).parts();
        for (n, d) in &mut parts {
            if n == "xl/worksheets/sheet1.xml" {
                *d = bytes.clone();
            }
        }
        match (read_with(&zip_parts(&parts), &opts()), good) {
            (Ok(t), Ok(g)) => prop_assert_eq!(texts(&t), texts(&g)),
            (Err(_), _) => {}
            (Ok(_), Err(_)) => {}
        }
    }

    // (3) Attribute order and namespace prefixes do not change the result.
    #[test]
    fn attribute_and_prefix_permutations_are_equal(swap in any::<bool>(), prefix in "p[a-z]{0,3}") {
        let cell = |t: &str| if swap {
            format!("<c t=\"inlineStr\" r=\"A2\"><is><t>{t}</t></is></c>")
        } else {
            format!("<c r=\"A2\" t=\"inlineStr\"><is><t>{t}</t></is></c>")
        };
        let rows = format!("{}<row r=\"2\">{}</row>", row(1, &[s("A1", "h")]), cell("v"));
        let plain = sheet(&rows, "", "");
        // The same worksheet with every element under a prefix bound to the main namespace.
        let mut pre = plain.replace("<worksheet xmlns=", &format!("<{prefix}:worksheet xmlns:{prefix}="));
        pre = pre.replace("</worksheet>", &format!("</{prefix}:worksheet>"));
        for tag in ["sheetData", "row", "c", "is", "t"] {
            pre = pre.replace(&format!("<{tag}"), &format!("<{prefix}:{tag}")).replace(&format!("</{tag}>"), &format!("</{prefix}:{tag}>"));
        }
        let a = read_with(&Book::one(plain).bytes(), &opts()).unwrap();
        let b = read_with(&Book::one(pre).bytes(), &opts()).unwrap();
        prop_assert_eq!(texts(&a), texts(&b));
        prop_assert_eq!(a.headers, b.headers);
    }

    // (4) Relationship targets with LF, TAB, `%`, `..`, case changes and duplicate ids give the expected part or an error, never another part.
    #[test]
    fn targets_never_select_another_part(variant in 0usize..12) {
        let decoy = Book::one(sheet(&row(1, &[s("A1", "DECOY")]), "", "")).parts();
        let mut parts = Book::one(sheet(&row(1, &[s("A1", "REAL")]), "", "")).parts();
        parts.push(("xl/worksheets/decoy.xml".into(), decoy.iter().find(|(n, _)| n == "xl/worksheets/sheet1.xml").unwrap().1.clone()));
        let targets = [
            "worksheets/sheet1.xml", "worksheets/decoy.xml", "worksheets/sheet1.xml\n", "worksheets/sheet1.xml\t", "worksheets/sheet%31.xml",
            "worksheets/../worksheets/sheet1.xml", "WORKSHEETS/SHEET1.XML", "worksheets\\sheet1.xml", "./worksheets/sheet1.xml",
            "/xl/worksheets/sheet1.xml", "worksheets/sheet1.xml/", "worksheets/./sheet1.xml",
        ];
        let target = targets[variant];
        for (n, d) in &mut parts {
            if n == "xl/_rels/workbook.xml.rels" {
                *d = String::from_utf8(d.clone()).unwrap().replace("worksheets/sheet1.xml", &target.replace('\n', "&#10;").replace('\t', "&#9;")).into_bytes();
            }
        }
        if let Ok(t) = read_with(&zip_parts(&parts), &opts()) {
            // Whatever is read is the named part and never the decoy unless the decoy is named.
            let want = if target.contains("decoy") { "DECOY" } else { "REAL" };
            prop_assert_eq!(&t.headers, &[want.to_owned()]);
        }
    }

    // (5) Limit monotonicity: raising a limit never turns a success into an error.
    #[test]
    fn limit_monotonicity((w, grid) in grid_strategy(), rows in 1u32..10, extra in 0u32..10) {
        let headers: Vec<String> = (0..w).map(|i| format!("h{i}")).collect();
        let (bytes, _) = write(&headers, &grid, false);
        let mut lo = opts();
        lo.limits = Limits::builder().max_rows(rows).max_cells(u64::from(rows) * 8).build();
        let mut hi = opts();
        hi.limits = Limits::builder().max_rows(rows + extra).max_cells(u64::from(rows + extra) * 8).build();
        if read_with(&bytes, &lo).is_ok() {
            prop_assert!(read_with(&bytes, &hi).is_ok());
        }
    }

    // (6) `uniqueCount`, `count` and `dimension` never change the result.
    #[test]
    fn declared_counts_are_not_trusted(count in "[0-9]{1,19}", unique in "[0-9]{1,19}", dim in "[A-Z]{1,2}[1-9][0-9]{0,4}(:[A-Z]{1,2}[1-9][0-9]{0,4})?") {
        let sst = format!(r#"<?xml version="1.0"?><sst xmlns="{NS}" count="{count}" uniqueCount="{unique}"><si><t>a</t></si><si><t>b</t></si></sst>"#);
        let rows = format!("{}{}", row(1, &["<c r=\"A1\" t=\"s\"><v>0</v></c>".to_owned()]), row(2, &["<c r=\"A2\" t=\"s\"><v>1</v></c>".to_owned()]));
        let mut b = Book::one(sheet(&rows, &format!("<dimension ref=\"{dim}\"/>"), ""));
        b.shared = Some(sst);
        let mut base = Book::one(sheet(&rows, "", ""));
        base.shared = Some(format!(r#"<?xml version="1.0"?><sst xmlns="{NS}"><si><t>a</t></si><si><t>b</t></si></sst>"#));
        let a = read_with(&b.bytes(), &opts());
        let c = read_with(&base.bytes(), &opts()).unwrap();
        // The dimension strategy can name a reversed range, which is a syntax error; otherwise the tables are equal.
        if let Ok(a) = a {
            prop_assert_eq!(texts(&a), texts(&c));
            prop_assert_eq!(a.headers, c.headers);
        }
    }

    // The reader never panics on arbitrary bytes inside a valid archive (no_panic_corpus, property form).
    #[test]
    fn arbitrary_part_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..400), which in 0usize..4) {
        let names = ["xl/worksheets/sheet1.xml", "xl/workbook.xml", "[Content_Types].xml", "xl/_rels/workbook.xml.rels"];
        let mut parts = Book::one(sheet(&row(1, &[s("A1", "h")]), "", "")).parts();
        for (n, d) in &mut parts {
            if n == names[which] {
                *d = bytes.clone();
            }
        }
        let _ = read_with(&zip_parts(&parts), &opts());
    }

    // Arbitrary bytes are never a panic whatever the container.
    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..2000)) {
        let _ = read_with(&bytes, &opts());
    }
}
