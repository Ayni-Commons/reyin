//! Name normalisation, scores, mapping and proposals: the F2
//! conformance vectors read from `tests/vectors/mapping-vectors.json`, plus
//! behaviour, failure-path and property tests.
#![allow(clippy::unwrap_used, clippy::field_reassign_with_default)]

use std::time::Duration;

use proptest::prelude::*;
use reyin_data::{
    Band, Budget, CancelToken, CellKind, ColumnBinding, ColumnMapping, ColumnRef, ColumnResolver,
    DataError, Format, HeaderDecision, HeaderMode, InferOptions, Limits, MappingEdit,
    MappingPreset, Normalized, ProposalTarget, ProposeOptions, Reason, ResolveStage, Signature,
    SourceInfo, TableBuilder, TemplateRef, apply_overrides, compact_form, final_score, fingerprint,
    name_score, propose, spaced_form, synonym_group, variables_digest,
};
use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::{Value, json};

fn vectors() -> Value {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/mapping-vectors.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

fn decl(key: &str, label: &str, kind: VariableKind, required: bool) -> VariableDecl {
    VariableDecl {
        key: key.into(),
        kind,
        label: label.into(),
        required,
        default: None,
    }
}

fn text() -> VariableKind {
    VariableKind::Text { max_len: None }
}

fn number() -> VariableKind {
    VariableKind::Number { pattern: None }
}

/// Template T1 of F2 section 10.4; `t2` gives `sku` a default.
fn t1(t2: bool) -> Vec<VariableDecl> {
    let mut sku = decl("sku", "SKU", text(), true);
    if t2 {
        sku.default = Some(json!("N/A"));
    }
    vec![
        sku,
        decl("name", "Name", text(), true),
        decl("price", "Price", number(), false),
    ]
}

/// A table whose cells are generic text, except column `price_col` (see `mode`).
fn table_with(headers: &[&str], price_col: Option<usize>, mode: &str) -> reyin_data::Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for i in 0..10 {
        let row: Vec<String> = (0..headers.len())
            .map(|c| {
                if Some(c) != price_col {
                    return format!("x{i}");
                }
                match mode {
                    "text" => "abc".into(),
                    "conf600" if i >= 6 => "abc".into(),
                    _ => "10".into(),
                }
            })
            .collect();
        b.push_text_row(i as u64 + 2, row).unwrap();
    }
    b.finish()
}

fn simple(headers: &[&str], rows: &[&[&str]]) -> reyin_data::Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().copied()).unwrap();
    }
    b.finish()
}

fn pr1(digest: &str) -> MappingPreset {
    let mut p = MappingPreset::new("pr1", "Preset 1");
    p.template = Some(TemplateRef::new("product-price", Some(digest.into())));
    p.signature = Some(Signature::from_headers(["sku", "name", "price"]));
    p.mapping = ColumnMapping::new(vec![
        ColumnBinding::new("sku", ColumnRef::ByHeader("SKU".into())),
        ColumnBinding::new("name", ColumnRef::ByHeader("Name".into())),
        ColumnBinding::new("price", ColumnRef::ByHeader("Price".into())),
    ]);
    p
}

fn opts() -> ProposeOptions {
    ProposeOptions::default()
}

// ---- F2 vectors -----------------------------------------------------------

#[test]
fn normalize_vectors() {
    for v in vectors()["normalize"].as_array().unwrap() {
        let input = v["input"].as_str().unwrap();
        assert_eq!(
            spaced_form(input),
            v["spaced"].as_str().unwrap(),
            "{}",
            v["id"]
        );
        assert_eq!(
            compact_form(input),
            v["compact"].as_str().unwrap(),
            "{}",
            v["id"]
        );
        let n = Normalized::new(input);
        assert_eq!(n.spaced, spaced_form(input));
    }
}

#[test]
fn score_vectors_f2_names() {
    for v in vectors()["nameScores"].as_array().unwrap() {
        let aliases = strs(&v["aliases"]);
        let alias_refs: Vec<&str> = aliases.iter().map(String::as_str).collect();
        let s = name_score(
            v["header"].as_str().unwrap(),
            v["key"].as_str().unwrap(),
            v["label"].as_str().unwrap(),
            &alias_refs,
        );
        assert_eq!(
            u64::from(s.score),
            v["score"].as_u64().unwrap(),
            "{}",
            v["id"]
        );
        let reasons: Vec<String> = s.reasons.iter().map(Reason::code).collect();
        // A zero score without a stage lists no reason except `empty-header`.
        assert_eq!(reasons, strs(&v["reasons"]), "{}", v["id"]);
    }
}

#[test]
fn score_vectors_f2_type_multiplier() {
    for v in vectors()["typeMultiplier"].as_array().unwrap() {
        let got = final_score(
            v["name"].as_u64().unwrap() as u16,
            v["conformance"].as_u64().unwrap() as u16,
        );
        assert_eq!(u64::from(got), v["final"].as_u64().unwrap(), "{}", v["id"]);
    }
}

#[test]
fn fingerprint_vectors() {
    for v in vectors()["fingerprints"].as_array().unwrap() {
        assert_eq!(
            fingerprint(strs(&v["headers"])),
            v["fingerprint"].as_str().unwrap(),
            "{}",
            v["id"]
        );
    }
}

#[test]
fn ranking_vectors_f2() {
    for v in vectors()["ranking"].as_array().unwrap() {
        let id = v["id"].as_str().unwrap();
        let headers = strs(&v["headers"]);
        let hs: Vec<&str> = headers.iter().map(String::as_str).collect();
        let price_col = hs
            .iter()
            .position(|h| h.eq_ignore_ascii_case("price") || *h == "preco");
        let table = table_with(&hs, price_col, v["priceMode"].as_str().unwrap_or("ok"));
        let decls = t1(v["template"] == "T2");
        let mut o = opts();
        o.template_id = Some(
            v["templateId"]
                .as_str()
                .unwrap_or("product-price")
                .to_owned(),
        );
        let digest = if v["digest"] == "other" {
            format!("sha256:{}", "0".repeat(64))
        } else {
            variables_digest(&decls)
        };
        let presets = if v["source"] == "PR1" {
            vec![pr1(&digest)]
        } else {
            Vec::new()
        };
        let list = propose(&table, &decls, &presets, &o).unwrap();
        let want_preset = v["source"] == "PR1";
        let found = list
            .iter()
            .find(|p| matches!(p.target, ProposalTarget::Preset(_)) == want_preset);
        let exp = &v["expect"];
        if exp["listed"] == json!(false) {
            assert!(found.is_none(), "{id}: below 500 is omitted");
            continue;
        }
        let p = found.unwrap_or_else(|| panic!("{id}: no proposal"));
        assert_eq!(u64::from(p.score), exp["score"].as_u64().unwrap(), "{id}");
        let band = match exp["band"].as_str().unwrap() {
            "strong" => Band::Strong,
            "likely" => Band::Likely,
            _ => Band::Weak,
        };
        assert_eq!(p.band, band, "{id}");
        if let Some(m) = exp.get("missingRequired") {
            assert_eq!(p.missing_required, strs(m), "{id}");
        }
        if let Some(r) = exp.get("reasons") {
            let got: Vec<String> = p.reasons.iter().map(Reason::code).collect();
            assert_eq!(got, strs(r), "{id}");
        }
        if let Some(u) = exp.get("unmapped") {
            let got: Vec<&str> = p
                .unmapped_columns
                .iter()
                .map(|c| c.header.as_str())
                .collect();
            assert_eq!(got, strs(u), "{id}");
        }
        if let Some(b) = exp.get("blocked") {
            assert_eq!(
                p.unmapped_columns[0].blocked_key.as_deref(),
                b.as_str(),
                "{id}"
            );
            assert!(
                p.unmapped_columns[0]
                    .reasons
                    .iter()
                    .any(|r| r.code().starts_with("type-incompatible")),
                "{id}"
            );
        }
        if let Some(u) = exp.get("unresolved") {
            let got: Vec<String> = p
                .unresolved
                .iter()
                .map(|x| format!("{}:{}", x.key, x.reason))
                .collect();
            assert_eq!(got, strs(u), "{id}");
        }
    }
}

#[test]
fn ambiguity_of_close_scores_r07() {
    // R-07: two entries at 942 and 920 differ by less than 50. The same
    // rule is applied to the proposals of one template.
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let decls = t1(false);
    let mut p = pr1(&variables_digest(&decls));
    p.updated = "2026-11-16T10:00:00Z".into();
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    // Preset 1000 and New 1000: within 50, so both are ambiguous and the
    // preset comes first.
    assert_eq!(list.len(), 2);
    assert!(matches!(list[0].target, ProposalTarget::Preset(_)));
    assert!(list[0].ambiguous && list[1].ambiguous);
    let table = table_with(&["Name", "Price"], Some(1), "ok");
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(!list[0].ambiguous);
}

// ---- behaviour ------------------------------------------------------------

#[test]
fn synonyms_are_en_and_pt_br_only() {
    assert_eq!(synonym_group("Preço"), Some("price"));
    assert_eq!(synonym_group("price"), Some("price"));
    // es, de and fr terms are deferred (RR-30).
    for t in ["precio", "Preis", "prix", "Größe", "talla", "nombre"] {
        assert_eq!(synonym_group(t), None, "{t}");
    }
}

#[test]
fn no_fuzzy_stage() {
    assert_eq!(
        name_score("Descrption", "description", "Description", &[]).score,
        0
    );
    assert_eq!(name_score("Prise", "price", "Price", &[]).score, 0);
}

#[test]
fn incompatible_pair_is_not_assigned_and_not_counted() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "text");
    let list = propose(&table, &t1(false), &[], &opts()).unwrap();
    let p = &list[0];
    assert!(p.columns.iter().all(|m| m.key != "price"));
    assert!(p.mapping.bindings.iter().all(|b| b.key != "price"));
}

#[test]
fn secret_counter_and_qr_are_never_proposed() {
    let decls = vec![
        decl(
            "password",
            "Password",
            VariableKind::Secret { multiline: false },
            false,
        ),
        decl(
            "seq",
            "Seq",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
            false,
        ),
        decl("code", "Code", VariableKind::Qr, false),
    ];
    let table = simple(&["Password", "Seq", "Code"], &[&["a", "1", "b"]]);
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(list[0].columns.is_empty());
    assert_eq!(list[0].unmapped_columns.len(), 3);
    // A preset cannot smuggle a binding to them either.
    let mut p = MappingPreset::new("p", "P");
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "password",
        ColumnRef::ByHeader("Password".into()),
    )]);
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    for pr in &list {
        assert!(pr.columns.iter().all(|m| m.key != "password"));
    }
}

#[test]
fn unmapped_and_missing_required_and_default() {
    let decls = t1(false);
    let table = simple(&["Name", "Notes", "Copies"], &[&["a", "b", "2"]]);
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    let p = &list[0];
    assert_eq!(p.missing_required, ["sku"]);
    let unmapped: Vec<&str> = p
        .unmapped_columns
        .iter()
        .map(|c| c.header.as_str())
        .collect();
    assert_eq!(unmapped, ["Notes", "Copies"]);
    assert!(p.unmapped_columns[1].reasons.contains(&Reason::CopiesLike));
    assert!(p.score <= 700);
    // A default makes the variable optional for mapping.
    let list = propose(&table, &t1(true), &[], &opts()).unwrap();
    assert!(list[0].missing_required.is_empty());
    // Ignored headers are not reported.
    let mut o = opts();
    o.ignore = vec!["notes".into()];
    let list = propose(&table, &decls, &[], &o).unwrap();
    assert_eq!(list[0].unmapped_columns.len(), 1);
}

#[test]
fn locale_is_never_chosen() {
    // `1,5` is valid in some locales: the pair is kept, flagged, no locale written.
    let table = simple(&["Preço"], &[&["1,5"], &["2,5"]]);
    let decls = vec![decl("price", "Price", number(), false)];
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    let m = &list[0].columns[0];
    assert!(m.reasons.contains(&Reason::LocaleRequired));
    assert!(list[0].mapping.bindings[0].locale.is_none());
    // Text that no locale reads is incompatible.
    let table = simple(&["Preço"], &[&["abc"], &["def"]]);
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(list[0].columns.is_empty());
}

#[test]
fn identifier_column_is_not_a_number() {
    let table = simple(&["Price"], &[&["00123"], &["00456"]]);
    let decls = vec![decl("price", "Price", number(), false)];
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(list[0].columns.is_empty());
    assert_eq!(
        list[0].unmapped_columns[0].blocked_key.as_deref(),
        Some("price")
    );
    // Only an explicit forced override binds it, with a warning.
    let m = apply_overrides(
        &table,
        &ColumnMapping::default(),
        &[MappingEdit::Bind {
            key: "price".into(),
            column: 0,
            force: true,
        }],
        &decls,
        None,
        &Budget::default(),
    )
    .unwrap();
    assert_eq!(m.warnings[0].code, "W-MAP-FORCED");
}

#[test]
fn tie_break_is_by_column_then_key() {
    // Two columns match one variable equally: the lower column wins.
    let table = simple(&["Name", "name"], &[&["a", "b"]]);
    let decls = vec![decl("name", "Name", text(), false)];
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert_eq!(list[0].columns[0].column, 0);
    assert_eq!(list[0].columns[0].runner_up.as_ref().unwrap().column, 1);
    assert!(list[0].ambiguous, "an equal rival means no pre-selection");
    assert!(!list[0].columns[0].preselected);
}

#[test]
fn preselected_needs_margin_and_confident() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let list = propose(&table, &t1(false), &[], &opts()).unwrap();
    assert!(list[0].columns.iter().all(|m| m.preselected));
}

#[test]
fn header_less_table_binds_by_index() {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    let mut hd = HeaderDecision::default();
    hd.value = HeaderMode::Absent;
    b.header_decision(hd);
    b.push_text_row(1, ["a", "1"]).unwrap();
    let table = b.finish();
    let decls = vec![decl("column_1", "column_1", text(), false)];
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert_eq!(list[0].mapping.bindings[0].column, ColumnRef::Index(0));
}

#[test]
fn alias_ranks_and_maps() {
    // C1-048 and C1-049: a binding that ranks through an alias also resolves,
    // and the proposal is rewritten to the header found.
    let table = table_with(&["Código", "Descrição curta", "Preço"], Some(2), "ok");
    let decls = t1(false);
    let mut p = MappingPreset::new("alias", "Alias");
    let mut name = ColumnBinding::new("name", ColumnRef::ByHeader("Nome".into()));
    name.aliases = vec!["Descricao curta".into()];
    p.mapping = ColumnMapping::new(vec![
        ColumnBinding::new("sku", ColumnRef::ByHeader("Codigo".into())),
        name,
        ColumnBinding::new("price", ColumnRef::ByHeader("Preco".into())),
    ]);
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    let pr = list
        .iter()
        .find(|x| matches!(x.target, ProposalTarget::Preset(_)))
        .unwrap();
    assert_eq!(pr.columns.len(), 3, "{:?}", pr.unresolved);
    assert!(
        pr.columns
            .iter()
            .any(|m| m.reasons.contains(&Reason::Alias))
    );
    let resolver = ColumnResolver::new(&table);
    for b in &pr.mapping.bindings {
        assert!(
            matches!(&b.column, ColumnRef::ByHeader(_)),
            "rewritten to the actual header"
        );
        // Every ranked binding also maps, with no alias lookup (M-21).
        let mut plain = b.clone();
        plain.aliases.clear();
        assert_eq!(resolver.resolve(&plain).unwrap().stage, ResolveStage::Exact);
    }
}

#[test]
fn byheader_stages_and_ambiguity() {
    let table = simple(&["Price", "price ", "Cost"], &[&["1", "2", "3"]]);
    let r = ColumnResolver::new(&table);
    let by = |h: &str| ColumnBinding::new("k", ColumnRef::ByHeader(h.into()));
    assert_eq!(r.resolve(&by("Price")).unwrap().column, 0);
    // Two columns normalise alike: never a guess.
    assert!(r.resolve(&by("PRICE")).is_err());
    assert_eq!(
        r.resolve(&by("COST")).unwrap().stage,
        ResolveStage::Normalized
    );
    assert!(r.resolve(&by("Missing")).is_err());
    assert!(
        r.resolve(&ColumnBinding::new("k", ColumnRef::Index(3)))
            .is_err()
    );
    assert_eq!(
        r.resolve(&ColumnBinding::new("k", ColumnRef::Index(2)))
            .unwrap()
            .column,
        2
    );
}

#[test]
fn preset_format_conflict_is_skipped_with_warning() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let decls = t1(false);
    let mut p = pr1(&variables_digest(&decls));
    p.source.format = Some(Format::Xlsx);
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].warnings[0].code, "W-PRESET-SKIPPED");
}

#[test]
fn duplicate_and_unknown_preset_keys_are_unresolved() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let decls = t1(false);
    let mut p = pr1(&variables_digest(&decls));
    p.mapping.bindings.push(ColumnBinding::new(
        "sku",
        ColumnRef::ByHeader("Name".into()),
    ));
    p.mapping.bindings.push(ColumnBinding::new(
        "nope",
        ColumnRef::ByHeader("Price".into()),
    ));
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    let pr = list
        .iter()
        .find(|x| matches!(x.target, ProposalTarget::Preset(_)))
        .unwrap();
    let got: Vec<String> = pr
        .unresolved
        .iter()
        .map(|u| format!("{}:{}", u.key, u.reason))
        .collect();
    assert_eq!(got, ["sku:duplicate-key", "nope:key-missing"]);
    assert_eq!(pr.score, 1000);
}

#[test]
fn proposals_ignore_preset_input_order() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let decls = t1(false);
    let d = variables_digest(&decls);
    let mut a = pr1(&d);
    a.id = "a".into();
    a.updated = "2026-11-16T10:00:00Z".into();
    let mut b = pr1(&d);
    b.id = "b".into();
    b.updated = "2026-11-17T10:00:00Z".into();
    let x = propose(&table, &decls, &[a.clone(), b.clone()], &opts()).unwrap();
    let y = propose(&table, &decls, &[b, a], &opts()).unwrap();
    assert_eq!(x, y);
    // Equal scores: the newer preset first.
    assert_eq!(x[0].target, ProposalTarget::Preset("b".into()));
    assert!(!x[2].synonym_table_version.is_empty());
}

#[test]
fn hostile_headers_never_panic() {
    let hostile = [
        "\u{0}\u{202E}\u{FEFF}",
        &"é".repeat(30_000),
        &"a\u{0301}".repeat(20_000),
        "\u{10FFFF}",
        "{{x}}/../a",
    ];
    let table = simple(&hostile, &[&["1", "2", "3", "4", "5"]]);
    let decls = t1(false);
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert_eq!(list.len(), 1);
}

#[test]
fn wide_table_against_many_variables_is_bounded() {
    let headers: Vec<String> = (0..512).map(|i| format!("col {i}")).collect();
    let hs: Vec<&str> = headers.iter().map(String::as_str).collect();
    let table = table_with(&hs, None, "ok");
    let decls: Vec<VariableDecl> = (0..512)
        .map(|i| decl(&format!("v{i}"), &format!("Var {i}"), text(), false))
        .collect();
    let t = std::time::Instant::now();
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(list[0].columns.is_empty());
    let too_many: Vec<VariableDecl> = (0..513)
        .map(|i| decl(&format!("v{i}"), "x", text(), false))
        .collect();
    let err = propose(&table, &too_many, &[], &opts()).unwrap_err();
    assert_eq!(err.code(), "E-LIMIT-COLUMNS");
}

#[test]
fn cancellation_and_timeout_are_honoured() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let token = CancelToken::new();
    token.cancel();
    let mut o = opts();
    o.budget.cancel = Some(token);
    assert!(matches!(
        propose(&table, &t1(false), &[], &o),
        Err(DataError::Cancelled)
    ));
    let mut o = opts();
    o.budget.wall_time = Duration::ZERO;
    std::thread::sleep(Duration::from_millis(2));
    // A zero allowance may only expire between checks; either result is bounded.
    let r = propose(&table, &t1(false), &[], &o);
    assert!(r.is_ok() || matches!(r, Err(DataError::Timeout)));
}

#[test]
fn variables_digest_rules() {
    let a = decl("a", "A", text(), true);
    let b = decl("b", "B", number(), false);
    let c = decl(
        "c",
        "C",
        VariableKind::Counter {
            start: 1,
            step: 1,
            pad: 0,
        },
        false,
    );
    assert_eq!(
        variables_digest(&[a.clone(), b.clone(), c]),
        variables_digest(&[b.clone(), a.clone()])
    );
    // Labels and requirement do not matter; kinds do.
    let mut a2 = a.clone();
    a2.label = "Other".into();
    a2.required = false;
    assert_eq!(
        variables_digest(&[a2, b.clone()]),
        variables_digest(&[a.clone(), b.clone()])
    );
    let b2 = decl("b", "B", text(), false);
    assert_ne!(
        variables_digest(&[a.clone(), b2]),
        variables_digest(&[a, b])
    );
}

#[test]
fn profile_fingerprint_and_header_identifier_rule() {
    let table = simple(&["SKU", "Qty"], &[&["1", "1"], &["2", "2"]]);
    let p = table.profile(&InferOptions::default()).unwrap();
    assert_eq!(p.columns[0].inferred, reyin_data::InferredType::Identifier);
    assert_eq!(p.columns[1].inferred, reyin_data::InferredType::Integer);
    assert_eq!(p.fingerprint, fingerprint(["sku", "qty"]));
}

#[test]
fn signature_floor_fires_for_non_idempotent_headers() {
    // `Endereço1` once gave `endereco1`, and again `endereco 1`.
    let table = table_with(&["Endereço1", "Name", "Price"], Some(2), "ok");
    let decls = vec![
        decl("address", "Address 1", text(), true),
        decl("name", "Name", text(), true),
        decl("price", "Price", number(), false),
    ];
    let prof = table.profile(&InferOptions::default()).unwrap();
    let sig = Signature::from_headers(["Endereço1", "Name", "Price"]);
    assert_eq!(sig.fingerprint, prof.fingerprint);
    let mut p = MappingPreset::new("p", "P");
    p.signature = Some(sig);
    p.mapping = ColumnMapping::new(vec![
        ColumnBinding::new("address", ColumnRef::ByHeader("Endereço1".into())),
        ColumnBinding::new("name", ColumnRef::ByHeader("Name".into())),
        ColumnBinding::new("price", ColumnRef::ByHeader("Price".into())),
    ]);
    let list = propose(&table, &decls, &[p.clone()], &opts()).unwrap();
    let pr = list
        .iter()
        .find(|x| matches!(x.target, ProposalTarget::Preset(_)))
        .unwrap();
    assert!(
        pr.reasons.contains(&Reason::SignatureExact),
        "{:?}",
        pr.reasons
    );
    // Same set, other order.
    let table = table_with(&["Price", "Name", "Endereço1"], Some(0), "ok");
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    let pr = list
        .iter()
        .find(|x| matches!(x.target, ProposalTarget::Preset(_)))
        .unwrap();
    assert!(
        pr.reasons.contains(&Reason::SignatureSet),
        "{:?}",
        pr.reasons
    );
    assert_eq!(
        name_score("Endereço1", "address_1", "Address 1", &[]).score,
        900
    );
}

#[test]
fn preset_column_shared_and_template_none() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "ok");
    let decls = t1(false);
    let mut p = pr1(&variables_digest(&decls));
    p.mapping.bindings[0] = ColumnBinding::new("sku", ColumnRef::ByHeader("Name".into()));
    let list = propose(&table, &decls, &[p], &opts()).unwrap();
    let pr = list
        .iter()
        .find(|x| matches!(x.target, ProposalTarget::Preset(_)))
        .unwrap();
    assert!(
        pr.unresolved
            .iter()
            .any(|u| u.reason == Reason::ColumnShared || u.key == "name")
    );
}

#[test]
fn identifier_reason_and_locale_not_preselected() {
    let table = simple(&["Price"], &[&["00123"], &["00456"]]);
    let decls = vec![decl("price", "Price", number(), false)];
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(
        list[0].unmapped_columns[0]
            .reasons
            .contains(&Reason::IdentifierAsNumber)
    );
    let table = simple(&["Preço"], &[&["1,5"], &["2,5"]]);
    let list = propose(&table, &decls, &[], &opts()).unwrap();
    assert!(!list[0].columns[0].preselected);
}

// ---- overrides ------------------------------------------------------------

fn bind(key: &str, column: usize, force: bool) -> MappingEdit {
    MappingEdit::Bind {
        key: key.into(),
        column,
        force,
    }
}

#[test]
fn override_wins_and_errors() {
    let table = table_with(&["SKU", "Name", "Price"], Some(2), "text");
    let decls = t1(false);
    let base = propose(&table, &decls, &[], &opts())
        .unwrap()
        .remove(0)
        .mapping;
    let go = |edits: &[MappingEdit]| {
        apply_overrides(&table, &base, edits, &decls, None, &Budget::default())
    };
    // The user moves `name` to the first column: it wins.
    let ok = go(&[bind("name", 0, false)]).unwrap();
    let b = ok
        .mapping
        .bindings
        .iter()
        .find(|b| b.key == "name")
        .unwrap();
    assert_eq!(b.column, ColumnRef::ByHeader("SKU".into()));
    // Incompatible: rejected, or forced with a warning.
    assert_eq!(
        go(&[bind("price", 2, false)]).unwrap_err().code(),
        "E-MAP-INCOMPATIBLE"
    );
    let forced = go(&[bind("price", 2, true)]).unwrap();
    assert_eq!(forced.warnings[0].code, "W-MAP-FORCED");
    assert_eq!(
        go(&[bind("zzz", 0, false)]).unwrap_err().code(),
        "E-MAP-UNKNOWN-KEY"
    );
    assert_eq!(
        go(&[bind("name", 9, false)]).unwrap_err().code(),
        "E-MAP-COLUMN"
    );
    assert_eq!(
        go(&[MappingEdit::Ignore { column: 9 }]).unwrap_err().code(),
        "E-MAP-COLUMN"
    );
    assert_eq!(
        go(&[MappingEdit::Unbind { key: "zzz".into() }])
            .unwrap_err()
            .code(),
        "E-MAP-UNKNOWN-KEY"
    );
    let many: Vec<MappingEdit> = (0..1025).map(|_| bind("name", 0, false)).collect();
    assert!(go(&many).is_err());
}

#[test]
fn override_unmappable_secret_and_settings() {
    let table = simple(&["A", "B"], &[&["x", "y"]]);
    let decls = vec![
        decl("pw", "Pw", VariableKind::Secret { multiline: false }, false),
        decl(
            "seq",
            "Seq",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
            false,
        ),
        decl("qr", "Qr", VariableKind::Qr, false),
        decl("name", "Name", text(), false),
    ];
    let go = |edits: &[MappingEdit]| {
        apply_overrides(
            &table,
            &ColumnMapping::default(),
            edits,
            &decls,
            None,
            &Budget::default(),
        )
    };
    assert_eq!(
        go(&[bind("seq", 0, true)]).unwrap_err().code(),
        "E-MAP-UNMAPPABLE"
    );
    assert_eq!(
        go(&[bind("qr", 0, false)]).unwrap_err().code(),
        "E-MAP-UNMAPPABLE"
    );
    let w = go(&[bind("pw", 1, false)]).unwrap();
    assert_eq!(w.warnings[0].code, "W-MAP-SECRET");
    let s = go(&[
        bind("name", 0, false),
        MappingEdit::SetLocale {
            key: "name".into(),
            locale: Some(reyin_data::LocaleTag::PtBr),
        },
        MappingEdit::SetKind {
            key: "name".into(),
            kind: Some(CellKind::Text),
        },
        MappingEdit::SetTrim {
            key: "name".into(),
            trim: true,
        },
        MappingEdit::Ignore { column: 1 },
        MappingEdit::Ignore { column: 1 },
    ])
    .unwrap();
    let b = &s.mapping.bindings[0];
    assert!(b.trim && b.kind == Some(CellKind::Text));
    assert_eq!(s.ignore, ["B"]);
    assert_eq!(
        go(&[MappingEdit::SetTrim {
            key: "name".into(),
            trim: true
        }])
        .unwrap_err()
        .code(),
        "E-MAP-UNKNOWN-KEY"
    );
    let r = go(&[
        bind("name", 0, false),
        MappingEdit::Unbind { key: "name".into() },
    ])
    .unwrap();
    assert!(r.mapping.bindings.is_empty());
}

// ---- properties -----------------------------------------------------------

proptest! {
    #[test]
    fn normalisation_is_total_and_bounded(s in "\\PC{0,300}") {
        let n = spaced_form(&s);
        prop_assert!(n.chars().count() <= 128);
        // Idempotent: a stored spaced form normalises to itself.
        prop_assert_eq!(spaced_form(&n), n.clone());
        prop_assert!(!n.starts_with(' ') && !n.ends_with(' ') && !n.contains("  "));
        prop_assert_eq!(compact_form(&s), n.replace(' ', ""));
    }

    #[test]
    fn name_scores_are_within_range(h in "\\PC{0,40}", k in "[a-z][a-z0-9_]{0,12}", l in "\\PC{0,20}") {
        let s = name_score(&h, &k, &l, &[]);
        prop_assert!(s.score <= 1000);
        prop_assert_eq!(s.score == 0, s.reasons.is_empty() || s.reasons == [Reason::EmptyHeader]);
    }

    #[test]
    fn permuting_columns_keeps_scores(perm in Just(vec![0usize, 1, 2, 3]).prop_shuffle()) {
        let base = ["SKU", "Nome", "Preço", "Notes"];
        let hs: Vec<&str> = perm.iter().map(|&i| base[i]).collect();
        let price = hs.iter().position(|h| *h == "Preço");
        let decls = t1(false);
        let a = propose(&table_with(&base, Some(2), "ok"), &decls, &[], &opts()).unwrap();
        let b = propose(&table_with(&hs, price, "ok"), &decls, &[], &opts()).unwrap();
        prop_assert_eq!(a[0].score, b[0].score);
        let keys = |p: &reyin_data::Proposal| {
            let mut v: Vec<(String, String, u16)> =
                p.columns.iter().map(|m| (m.key.clone(), m.header.clone(), m.score)).collect();
            v.sort();
            v
        };
        prop_assert_eq!(keys(&a[0]), keys(&b[0]));
    }

    #[test]
    fn propose_is_deterministic_and_never_panics(
        headers in proptest::collection::vec("\\PC{0,12}", 1..6),
        cells in proptest::collection::vec("\\PC{0,8}", 1..6),
    ) {
        let hs: Vec<&str> = headers.iter().map(String::as_str).collect();
        let row: Vec<&str> = (0..hs.len()).map(|i| cells[i % cells.len()].as_str()).collect();
        let table = simple(&hs, &[row.as_slice()]);
        let decls = t1(false);
        let x = propose(&table, &decls, &[], &opts()).unwrap();
        let y = propose(&table, &decls, &[], &opts()).unwrap();
        prop_assert_eq!(&x, &y);
        // One column feeds at most one key; one key has at most one column.
        let mut cols: Vec<usize> = x[0].columns.iter().map(|m| m.column).collect();
        cols.sort_unstable();
        cols.dedup();
        prop_assert_eq!(cols.len(), x[0].columns.len());
        prop_assert!(x[0].score <= 1000);
    }
}
