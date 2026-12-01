//! Property tests of validation and conversion (spec C1 section 13 (c), (d),
//! C1-083): `map` and `validate` agree, counts reconcile, the output is a pure
//! function of the arguments, reports are bounded and never echo a value.
#![allow(clippy::unwrap_used)]

mod common;

use common::{by_header, decl, number, table, text};
use proptest::prelude::*;
use reyin_data::{LocaleTag, RecordStatus, ValidateOptions, map, validate};
use reyin_model::label::{VariableDecl, VariableKind};

fn decls() -> Vec<VariableDecl> {
    vec![
        decl("t", text(Some(8))),
        decl("m", VariableKind::Multiline { max_len: None }),
        decl("n", number()),
        decl("d", VariableKind::Date { rule: None }),
        decl("b", VariableKind::Boolean),
        decl(
            "c",
            VariableKind::Choice {
                options: vec!["Aa".into(), "bB".into()],
            },
        ),
        decl("i", VariableKind::Image),
        decl("s", VariableKind::Secret { multiline: false }),
    ]
}

const KEYS: [&str; 8] = ["t", "m", "n", "d", "b", "c", "i", "s"];

/// Controls other than TAB LF CR, and the bidirectional and invisible controls.
fn forbidden(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{8}'
            | '\u{B}'
            | '\u{C}'
            | '\u{E}'..='\u{1F}'
            | '\u{7F}'..='\u{9F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{FEFF}'
    )
}

fn cell() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "[ -~]{0,12}",
        2 => "\\PC{0,10}",
        2 => proptest::sample::select(vec![
            "", "1", "1,5", "1.5", "yes", "aa", " Bb ", "2026-02-30", "05/01/26", "a\nb",
            "\u{1B}[0m", "x\u{202E}y", "\u{0}", "^XA~", "sha256:abc", "\u{FEFF}",
            "9223372036854775808",
        ].into_iter().map(String::from).collect::<Vec<_>>()),
    ]
}

fn rows() -> impl Strategy<Value = Vec<Vec<String>>> {
    proptest::collection::vec(proptest::collection::vec(cell(), 8), 0..24)
}

fn options(
    untrusted: bool,
    locale: Option<LocaleTag>,
    per: usize,
    total: usize,
) -> ValidateOptions {
    let mut o = ValidateOptions::default();
    o.untrusted = untrusted;
    o.locale = locale;
    o.target_zpl = true;
    o.max_issues_per_record = per;
    o.max_issues_total = total;
    o.unique_keys = vec!["t".into()];
    o
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn map_and_validate_agree_and_counts_reconcile(
        data in rows(),
        untrusted in any::<bool>(),
        locale in prop_oneof![Just(None), Just(Some(LocaleTag::En)), Just(Some(LocaleTag::PtBr)), Just(Some(LocaleTag::Auto))],
        per in 1usize..6,
        total in 0usize..40,
    ) {
        let refs: Vec<Vec<&str>> = data.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&KEYS, &slices);
        let m = by_header(&KEYS);
        let o = options(untrusted, locale, per, total);
        let report = validate(&t, &m, &decls(), &o).unwrap();
        let out = map(&t, &m, &decls(), &o).unwrap();

        // The same engine: the same report (c).
        prop_assert_eq!(&out.report, &report);
        // Counts reconcile (d).
        prop_assert_eq!(report.rows, data.len() as u64);
        prop_assert_eq!(report.valid + report.with_warnings + report.with_errors, report.rows);
        // Every row is in exactly one of records or skipped, in input order (C1-084).
        prop_assert_eq!(out.records.len(), out.rows.len());
        prop_assert_eq!(out.records.len() as u64 + out.skipped.len() as u64, report.rows);
        prop_assert_eq!(out.skipped.len() as u64, report.with_errors);
        let mut seen: Vec<u64> = out.rows.iter().map(|o| o.row_no()).chain(out.skipped.iter().map(|s| s.row_no)).collect();
        seen.sort_unstable();
        prop_assert_eq!(seen, (1..=data.len() as u64).collect::<Vec<_>>());
        prop_assert!(out.rows.windows(2).all(|w| w[0].index < w[1].index));
        // A row is converted exactly when its status is not an error.
        for s in &out.skipped {
            prop_assert_eq!(s.status, RecordStatus::Error);
            prop_assert!(s.issues.iter().any(|i| i.severity == reyin_data::Severity::Error));
        }
        // Bounded listing.
        let listed: usize = report.records.iter().map(|r| r.issues.len()).sum();
        let error_rows = report.records.iter().filter(|r| r.status == RecordStatus::Error).count();
        prop_assert!(report.records.iter().all(|r| r.issues.len() <= per));
        prop_assert!(listed <= total + error_rows);
        // Purity (C1-083).
        let again = map(&t, &m, &decls(), &o).unwrap();
        prop_assert_eq!(&again.records, &out.records);
        prop_assert_eq!(&again.report, &out.report);
        prop_assert_eq!(&again.mapping_sha256, &out.mapping_sha256);
    }

    #[test]
    fn untrusted_output_obeys_the_policy(data in rows()) {
        let refs: Vec<Vec<&str>> = data.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&KEYS, &slices);
        let out = map(&t, &by_header(&KEYS), &decls(), &options(true, Some(LocaleTag::En), 20, 10_000)).unwrap();
        prop_assert!(out.untrusted_values);
        for r in &out.records {
            for key in ["t", "m", "s"] {
                if let Some(serde_json::Value::String(s)) = r.get(key) {
                    prop_assert!(s.chars().count() <= 256);
                    prop_assert!(!s.chars().any(forbidden));
                }
            }
            // A single-line value has no line break; an image is never converted
            // (no asset index was given).
            if let Some(serde_json::Value::String(s)) = r.get("t") {
                prop_assert!(!s.contains(['\n', '\r']));
            }
            prop_assert!(r.get("i").is_none_or(serde_json::Value::is_null));
        }
    }

    #[test]
    fn reports_never_echo_cell_text(data in rows()) {
        let refs: Vec<Vec<&str>> = data.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&KEYS, &slices);
        let report = validate(&t, &by_header(&KEYS), &decls(), &options(true, None, 20, 10_000)).unwrap();
        for i in report.records.iter().flat_map(|r| &r.issues) {
            if let Some(d) = &i.detail {
                prop_assert!(d.chars().count() <= 40);
                prop_assert!(d.chars().all(|c| c.is_ascii() && !c.is_ascii_control()), "{d:?}");
            }
            if i.key.as_deref() == Some("s") {
                prop_assert!(i.detail.is_none());
            }
        }
    }
}
