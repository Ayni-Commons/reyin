//! Profile, type inference and locale fit (F1-070 to F1-076, C1-010 to C1-016).
//! The locale vectors read real CSV text, so they cover the reader and the typing together.
#![cfg(feature = "csv")]
#![allow(clippy::unwrap_used, clippy::field_reassign_with_default)]

mod common;

use proptest::prelude::*;
use reyin_data::{
    CancelToken, DataError, Format, InferOptions, InferredType, LocaleTag, ReadOptions, Source,
    Table, TypeTarget, Typed, TypingOptions, parse_cell, read, type_column,
};

fn csv(text: &str) -> Table {
    let mut o = ReadOptions::for_format(Format::Csv);
    o.delimiter = Some(b';');
    read(Source::Bytes(text.as_bytes()), &o).unwrap()
}

fn opts(l: Option<LocaleTag>) -> TypingOptions {
    let mut o = TypingOptions::default();
    o.locale = l;
    o
}

fn decimal(t: &Typed) -> String {
    match t {
        Typed::Decimal { canonical, .. } => canonical.clone(),
        Typed::Integer(i) => i.to_string(),
        other => panic!("{other:?}"),
    }
}

/// The same logical values in each locale's notation (F1 fixtures numbers-*.csv).
#[test]
fn numbers_identical_across_locales() {
    let files = [
        (LocaleTag::En, "n\n1234.5\n-0.5\n\"1,234,567.89\"\n0\n"),
        (
            LocaleTag::PtBr,
            "n\n\"1.234,5\"\n\"-0,5\"\n\"1.234.567,89\"\n0\n",
        ),
        (LocaleTag::De, "n\n1.234,5\n-0,5\n1.234.567,89\n0\n"),
        (
            LocaleTag::Fr,
            "n\n1\u{202F}234,5\n-0,5\n1\u{00A0}234\u{202F}567,89\n0\n",
        ),
        (LocaleTag::Es, "n\n1234,5\n-0,5\n1.234.567,89\n0\n"),
    ];
    for (l, text) in files {
        let t = csv(text);
        let c = type_column(&t, 0, TypeTarget::Number, &opts(Some(l))).unwrap();
        assert_eq!(c.issue_count, 0, "{l}");
        let got: Vec<String> = c
            .values
            .iter()
            .map(|v| decimal(v.as_ref().unwrap()))
            .collect();
        assert_eq!(got, ["1234.5", "-0.5", "1234567.89", "0"], "{l}");
    }
}

#[test]
fn decimal_comma_file_with_declared_pt_br() {
    let t = csv("sku;price\nA;12,50\nB;3,25\n");
    let c = type_column(&t, 1, TypeTarget::Number, &opts(Some(LocaleTag::PtBr))).unwrap();
    assert!(
        matches!(c.values[0].as_ref().unwrap(), Typed::Decimal { value, .. } if (*value - 12.5).abs() < 1e-12)
    );
    // Declared nothing: the column fails once, not per row (C1-071).
    let c = type_column(&t, 1, TypeTarget::Number, &opts(None)).unwrap();
    assert_eq!(c.locale_required.unwrap().cells, 2);
    assert!(c.issues.is_empty());
}

#[test]
fn ambiguous_numbers_error_without_locale_warn_in_auto_and_are_deterministic_when_declared() {
    let t = csv("n\n1,234\n1.234\n");
    let none = type_column(&t, 0, TypeTarget::Number, &opts(None)).unwrap();
    assert_eq!(none.locale_required.as_ref().unwrap().cells, 2);
    let auto = type_column(&t, 0, TypeTarget::Number, &opts(Some(LocaleTag::Auto))).unwrap();
    assert_eq!(auto.typed, 2);
    assert!(auto.issues.iter().all(|i| i.code == "W-NUM-AMBIGUOUS"));
    let expect = [
        (LocaleTag::En, ["1234", "1.234"]),
        (LocaleTag::PtBr, ["1.234", "1234"]),
        (LocaleTag::De, ["1.234", "1234"]),
        (LocaleTag::Es, ["1.234", "1234"]),
        (LocaleTag::Fr, ["1.234", "ERR"]),
    ];
    for (l, want) in expect {
        let c = type_column(&t, 0, TypeTarget::Number, &opts(Some(l))).unwrap();
        let got: Vec<String> = c
            .values
            .iter()
            .map(|v| v.as_ref().map_or("ERR".to_owned(), decimal))
            .collect();
        assert_eq!(got, want, "{l}");
    }
}

#[test]
fn dates_by_declared_locale() {
    let t = csv("d\n05/01/2026\n2026-01-05\n31/02/2026\n05/01/26\n");
    let en = type_column(&t, 0, TypeTarget::Date, &opts(Some(LocaleTag::En))).unwrap();
    assert_eq!(en.values[0], Some(Typed::Date("2026-05-01".into())));
    assert_eq!(en.values[1], Some(Typed::Date("2026-01-05".into())));
    assert_eq!(en.values[2], None); // month 31
    let codes: Vec<(&str, u64)> = en
        .issues
        .iter()
        .map(|i| (i.code.as_str(), i.row_no))
        .collect();
    assert_eq!(codes, [("E-DATE-FORMAT", 3), ("E-DATE-YEAR2", 4)]);
    for l in [LocaleTag::PtBr, LocaleTag::Fr, LocaleTag::Es] {
        let c = type_column(&t, 0, TypeTarget::Date, &opts(Some(l))).unwrap();
        assert_eq!(c.values[0], Some(Typed::Date("2026-01-05".into())), "{l}");
        // 31/02 is not a date in a day-first locale either.
        assert_eq!(c.values[2], None, "{l}");
    }
    let de = csv("d\n05.01.2026\n");
    let c = type_column(&de, 0, TypeTarget::Date, &opts(Some(LocaleTag::De))).unwrap();
    assert_eq!(c.values[0], Some(Typed::Date("2026-01-05".into())));
    let none = type_column(&t, 0, TypeTarget::Date, &opts(None)).unwrap();
    assert_eq!(none.values[1], Some(Typed::Date("2026-01-05".into())));
    assert_eq!(none.locale_required.as_ref().unwrap().cells, 2);
}

#[test]
fn date_row_identity_uses_row_no_and_source_line() {
    // Line 3 is blank and dropped; it still consumes row number 2.
    let t = csv("d\nnope\n\n2026-01-05\nbad\n");
    let c = type_column(&t, 0, TypeTarget::Date, &opts(None)).unwrap();
    let ids: Vec<(u64, u64)> = c.issues.iter().map(|i| (i.row_no, i.source_line)).collect();
    assert_eq!(ids, [(1, 2), (4, 5)]);
}

#[test]
fn bool_locale_words_need_a_declared_locale() {
    let t = csv("b\nsim\nnao\nja\nnein\noui\nnon\nsi\n");
    let none = type_column(&t, 0, TypeTarget::Boolean, &opts(None)).unwrap();
    assert_eq!(none.typed, 0);
    assert_eq!(none.issue_count, 7);
    let br = type_column(&t, 0, TypeTarget::Boolean, &opts(Some(LocaleTag::PtBr))).unwrap();
    assert_eq!(br.typed, 2);
    let auto = type_column(&t, 0, TypeTarget::Boolean, &opts(Some(LocaleTag::Auto))).unwrap();
    assert_eq!(auto.typed, 7);
}

#[test]
fn profile_of_a_mixed_file() {
    let t = csv("sku;name;qty;price;day;ok\n\
         001;Widget;4;12,50;05/01/2026;sim\n\
         002;Gadget;10;3,25;13/01/2026;nao\n\
         003;Thing;7;1.234,5;20/02/2026;sim\n");
    let p = t.profile(&InferOptions::default()).unwrap();
    let ty: Vec<InferredType> = p.columns.iter().map(|c| c.inferred).collect();
    assert_eq!(
        ty,
        [
            InferredType::Identifier,
            InferredType::Text,
            InferredType::Integer,
            InferredType::Decimal,
            InferredType::Date,
            InferredType::Boolean,
        ]
    );
    assert_eq!((p.rows, p.sampled), (3, 3));
    assert_eq!(p.header_decision, t.header_decision);
    // `ok` holds pt-BR words only: a Boolean that fits exactly one candidate.
    assert_eq!(p.columns[5].suggested_locale, Some(LocaleTag::PtBr));
    // Day-first dates: en reads only the first, pt-BR fr es fit, de fails (slash).
    let fit = |l| {
        p.columns[4]
            .locale_fit
            .iter()
            .find(|f| f.locale == l)
            .unwrap()
            .conformance
    };
    assert_eq!(fit(LocaleTag::En), 333); // only 05/01/2026 reads as month first
    assert_eq!(fit(LocaleTag::PtBr), 1000);
    assert_eq!(fit(LocaleTag::De), 0);
    assert_eq!(p.columns[4].suggested_locale, None);
}

#[test]
fn profile_snapshot_golden() {
    let t = csv("a;b\n1;x\n2;y\n");
    let p = t.profile(&InferOptions::default()).unwrap();
    let v = serde_json::to_value(&p.columns[0]).unwrap();
    let want = serde_json::json!({
        "index": 0, "header": "a", "inferred": "integer", "confidence": 1000,
        "nonEmpty": 2, "empty": 0, "distinct": 2, "minLen": 1, "maxLen": 1, "p95Len": 1,
        "hasNewline": false,
        "localeFit": [
            {"locale": "en", "conformance": 1000}, {"locale": "pt-BR", "conformance": 1000},
            {"locale": "de", "conformance": 1000}, {"locale": "fr", "conformance": 1000},
            {"locale": "es", "conformance": 1000}
        ],
        "suggestedLocale": null, "ambiguousLocales": [],
        "flags": {"control": 0, "bidi": 0, "zeroWidth": 0, "printer": 0, "leadingZero": 0, "whitespace": 0},
        "samples": ["1", "2"]
    });
    assert_eq!(v, want);
}

#[test]
fn large_table_profiles_within_budget_and_samples_deterministically() {
    let mut text = String::from("a;b;c;d;e;f;g;h\n");
    for i in 0..100_000u32 {
        text.push_str(&format!(
            "{i};x{i};{},{};2026-01-{:02};{};{};{};{}\n",
            i % 100,
            i % 10,
            i % 28 + 1,
            i % 2,
            i + 1,
            "word",
            i
        ));
    }
    let mut o = ReadOptions::for_format(Format::Csv);
    o.delimiter = Some(b';');
    let t = read(Source::Bytes(text.as_bytes()), &o).unwrap();
    let a = t.profile(&InferOptions::default()).unwrap();
    assert_eq!((a.rows, a.sampled), (100_000, 10_000));
    assert_eq!(a, t.profile(&InferOptions::default()).unwrap());
    assert_eq!(a.columns[0].inferred, InferredType::Integer);
    assert_eq!(a.columns[1].distinct, None);
    assert_eq!(a.columns[2].inferred, InferredType::Decimal);
    assert_eq!(a.columns[3].inferred, InferredType::Date);
    assert_eq!(a.columns[4].inferred, InferredType::Boolean);
}

#[test]
fn profile_cancel_and_timeout() {
    let t = csv("a\n1\n2\n");
    let tok = CancelToken::new();
    tok.cancel();
    let mut o = InferOptions::default();
    o.budget.cancel = Some(tok);
    assert!(matches!(t.profile(&o), Err(DataError::Cancelled)));
}

#[test]
fn typing_cancel_leaves_no_output() {
    let t = csv("a\n1\n");
    let tok = CancelToken::new();
    tok.cancel();
    let mut o = TypingOptions::default();
    o.budget.cancel = Some(tok);
    assert!(type_column(&t, 0, TypeTarget::Number, &o).is_err());
}

#[test]
fn ean_stays_text_but_plain_numbers_stay_numbers() {
    let t = csv("ean;qty\n5901234123457;3\n4006381333931;4\n");
    let p = t.profile(&InferOptions::default()).unwrap();
    assert_eq!(p.columns[0].inferred, InferredType::Identifier);
    assert_eq!(p.columns[1].inferred, InferredType::Integer);
}

fn hostile_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            4 => proptest::char::range('0', '9'),
            2 => prop::sample::select(vec![
                '.', ',', ' ', '/', '-', ':', 'e', 'E', '+', 'T', 'Z', 'A', 'M', '\u{202F}',
                '\u{A0}', '\'', '\u{0}', '\u{1B}', '\u{202E}', '\u{200B}', '\n', '\r', '\u{7F}',
            ]),
            1 => proptest::char::any(),
        ],
        0..40,
    )
    .prop_map(|v| v.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Hostile text never panics, and a typed value always satisfies its invariants.
    #[test]
    fn parse_cell_never_panics(s in hostile_text()) {
        let locales = [None, Some(LocaleTag::En), Some(LocaleTag::PtBr), Some(LocaleTag::De),
            Some(LocaleTag::Fr), Some(LocaleTag::Es), Some(LocaleTag::Auto)];
        for l in locales {
            let o = opts(l);
            for target in [TypeTarget::Boolean, TypeTarget::Integer, TypeTarget::Number,
                TypeTarget::Date, TypeTarget::DateTime, TypeTarget::Time] {
                if s.is_empty() { continue; }
                if let Ok(p) = parse_cell(&s, reyin_data::SourceKind::Text, target, &o) {
                    match p.value {
                        Typed::Decimal { value, ref canonical } => {
                            prop_assert!(value.is_finite());
                            prop_assert!(!canonical.is_empty());
                        }
                        Typed::Date(ref d) => prop_assert_eq!(d.len(), 10),
                        Typed::DateTime(ref d) => prop_assert!(d.len() >= 19 && d.as_bytes()[10] == b'T'),
                        Typed::Time(ref d) => prop_assert!(d.len() >= 8),
                        _ => {}
                    }
                }
            }
        }
    }

    /// Typing and profiling a table of hostile cells are total, and the profile
    /// is the same twice.
    #[test]
    fn profile_and_type_never_panic(cells in proptest::collection::vec(hostile_text(), 0..30)) {
        let mut b = reyin_data::TableBuilder::new(
            reyin_data::SourceInfo::new(Format::Csv), reyin_data::Limits::default());
        b.headers(["h"]).unwrap();
        for (i, c) in cells.iter().enumerate() {
            b.push_text_row(i as u64 + 2, [c.as_str()]).unwrap();
        }
        let t = b.finish();
        let p1 = t.profile(&InferOptions::default()).unwrap();
        let p2 = t.profile(&InferOptions::default()).unwrap();
        prop_assert_eq!(&p1, &p2);
        prop_assert!(p1.columns.iter().all(|c| c.confidence <= 1000));
        for target in [TypeTarget::Number, TypeTarget::Date, TypeTarget::Boolean] {
            for l in [None, Some(LocaleTag::De), Some(LocaleTag::Auto)] {
                let c = type_column(&t, 0, target, &opts(l)).unwrap();
                prop_assert_eq!(c.values.len(), t.rows.len());
                prop_assert!(c.issue_count as usize >= c.issues.len());
            }
        }
    }
}

#[test]
fn locale_required_for_dot_decimal() {
    // Conservative choice: `1.5` with no declared locale needs one,
    // even though only `en` reads it; the profile suggests the unique reading.
    let t = csv("n\n12.50\n3.25\n");
    let c = type_column(&t, 0, TypeTarget::Number, &opts(None)).unwrap();
    assert_eq!(c.locale_required.unwrap().cells, 2);
    let p = t.profile(&InferOptions::default()).unwrap();
    assert_eq!(p.columns[0].suggested_locale, Some(LocaleTag::En));
}

#[test]
fn q01_thousand_fold_error_needs_a_declared_locale() {
    let t = csv("kg\n\"1,250\"\n\"2,500\"\n");
    let p = t.profile(&InferOptions::default()).unwrap();
    assert_eq!(p.columns[0].suggested_locale, None);
    assert!(!p.columns[0].ambiguous_locales.is_empty());
    let none = type_column(&t, 0, TypeTarget::Number, &opts(None)).unwrap();
    assert!(none.values.iter().all(Option::is_none));
    let en = type_column(&t, 0, TypeTarget::Number, &opts(Some(LocaleTag::En))).unwrap();
    let pt = type_column(&t, 0, TypeTarget::Number, &opts(Some(LocaleTag::PtBr))).unwrap();
    assert_eq!(decimal(en.values[0].as_ref().unwrap()), "1250");
    assert_eq!(decimal(pt.values[0].as_ref().unwrap()), "1.250");
}
