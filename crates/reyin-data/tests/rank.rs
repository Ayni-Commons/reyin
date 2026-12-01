//! Template ranking (F2-050 to F2-058, C1-052): the R-07 vector,
//! ordering, omission below 500, preset caps, determinism and failure paths.
#![allow(clippy::unwrap_used, clippy::field_reassign_with_default)]

use proptest::prelude::*;
use reyin_data::{
    Band, Budget, CancelToken, ColumnBinding, ColumnMapping, ColumnRef, DataError, Format, Limits,
    MappingPreset, ProposalTarget, ProposeOptions, Reason, Signature, SourceInfo, Table,
    TableBuilder, TemplateCandidate, TemplateRef, rank_templates, variables_digest,
};
use reyin_model::label::{VariableDecl, VariableKind};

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

/// Template T1 of F2 section 10.4.
fn t1() -> Vec<VariableDecl> {
    vec![
        decl("sku", "SKU", text(), true),
        decl("name", "Name", text(), true),
        decl("price", "Price", number(), false),
    ]
}

/// A table of generic text, whose columns named in `numeric` hold numbers.
fn table(headers: &[&str], numeric: &[&str]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for i in 0..10 {
        let row: Vec<String> = headers
            .iter()
            .map(|h| {
                if numeric.contains(h) {
                    "10".to_owned()
                } else {
                    format!("x{i}")
                }
            })
            .collect();
        b.push_text_row(i as u64 + 2, row).unwrap();
    }
    b.finish()
}

fn cand(id: &str, decls: Vec<VariableDecl>) -> TemplateCandidate {
    TemplateCandidate::new(id, id, decls)
}

fn vectors() -> serde_json::Value {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/mapping-vectors.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn kind_of(s: &str) -> VariableKind {
    if s == "number" { number() } else { text() }
}

fn strs(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

fn opts() -> ProposeOptions {
    ProposeOptions::default()
}

/// A template that scores 920 on the table `sku, nome, preco`:
/// (3 * 900 `name` synonym + 950 + 950) / 5 where `code` and `cost` match the
/// headers through their labels in normalised form only.
fn t_920() -> Vec<VariableDecl> {
    vec![
        decl("name", "Name", text(), true),
        decl("code", "Sku", text(), false),
        decl("cost", "Preco", text(), false),
    ]
}

#[test]
fn rank_templates_ambiguous() {
    let tb = table(&["sku", "nome", "preco"], &["preco"]);
    let ranked = rank_templates(
        &tb,
        &[cand("t-920", t_920()), cand("product-price", t1())],
        &[],
        &opts(),
    )
    .unwrap();
    let scores: Vec<(&str, u16)> = ranked
        .iter()
        .map(|m| (m.template_id.as_str(), m.score))
        .collect();
    assert_eq!(scores, [("product-price", 942), ("t-920", 920)]);
    assert!(
        ranked[0].ambiguous && ranked[1].ambiguous,
        "difference 22 < 50"
    );
    assert_eq!(ranked[0].band, Band::Strong);
    assert_eq!(ranked[1].band, Band::Strong);
    assert_eq!(ranked[0].best.target, ProposalTarget::New);
    assert_eq!(ranked[0].best.score, ranked[0].score);
}

#[test]
fn clear_winner_is_not_ambiguous() {
    let tb = table(&["SKU", "Name", "Price"], &["Price"]);
    let ranked = rank_templates(
        &tb,
        &[
            cand(
                "half",
                vec![
                    decl("sku", "SKU", text(), true),
                    decl("zzz", "ZZZ", text(), true),
                ],
            ),
            cand("product-price", t1()),
        ],
        &[],
        &opts(),
    )
    .unwrap();
    assert_eq!(ranked[0].template_id, "product-price");
    assert_eq!((ranked[0].score, ranked[0].band), (1000, Band::Strong));
    // The second template scores far lower (3000 / 6 = 500).
    assert_eq!((ranked[1].score, ranked[1].band), (500, Band::Weak));
    assert!(ranked[0].score.abs_diff(ranked[1].score) >= 50);
    assert!(!ranked[0].ambiguous && !ranked[1].ambiguous);
}

#[test]
fn templates_below_500_are_omitted() {
    // R-16 shape: `Sku`, `Title`: sku resolves, name does not: 407, omitted.
    let tb = table(&["Sku", "Title"], &[]);
    let ranked = rank_templates(&tb, &[cand("product-price", t1())], &[], &opts()).unwrap();
    assert!(ranked.is_empty());
    assert!(rank_templates(&tb, &[], &[], &opts()).unwrap().is_empty());
}

#[test]
fn r03_missing_required_is_listed_in_the_best_proposal() {
    let tb = table(&["Name", "Price"], &["Price"]);
    let ranked = rank_templates(&tb, &[cand("p", t1())], &[], &opts()).unwrap();
    assert_eq!(ranked[0].score, 571);
    assert_eq!(ranked[0].band, Band::Weak);
    assert_eq!(ranked[0].best.missing_required, ["sku"]);
}

#[test]
fn tie_break_fewer_missing_required_then_more_columns_then_id() {
    // Equal scores 1000. a: one variable; b: same; c: two variables that both match.
    let tb = table(&["SKU", "Name"], &[]);
    let one = vec![decl("sku", "SKU", text(), true)];
    let two = vec![
        decl("sku", "SKU", text(), true),
        decl("name", "Name", text(), true),
    ];
    let ranked = rank_templates(
        &tb,
        &[cand("b", one.clone()), cand("c", two), cand("a", one)],
        &[],
        &opts(),
    )
    .unwrap();
    let ids: Vec<&str> = ranked.iter().map(|m| m.template_id.as_str()).collect();
    assert_eq!(
        ids,
        ["c", "a", "b"],
        "more columns covered first, then id bytes"
    );
    assert!(ranked[0].ambiguous && ranked[1].ambiguous);
}

#[test]
fn a_preset_lifts_its_own_template_and_is_capped_for_another() {
    let decls = t1();
    let digest = variables_digest(&decls);
    let mut p = MappingPreset::new("pr", "Saved");
    p.template = Some(TemplateRef::new("product-price", Some(digest)));
    p.signature = Some(Signature::from_headers(["item", "title", "cost"]));
    p.mapping = ColumnMapping::new(vec![
        ColumnBinding::new("sku", ColumnRef::ByHeader("Item".into())),
        ColumnBinding::new("name", ColumnRef::ByHeader("Title".into())),
        ColumnBinding::new("price", ColumnRef::ByHeader("Cost".into())),
    ]);
    let tb = table(&["Item", "Title", "Cost"], &["Cost"]);
    let ranked = rank_templates(
        &tb,
        &[
            cand("other-template", decls.clone()),
            cand("product-price", decls),
        ],
        &[p],
        &opts(),
    )
    .unwrap();
    assert_eq!(ranked[0].template_id, "product-price");
    assert_eq!((ranked[0].score, ranked[0].band), (1000, Band::Strong));
    assert_eq!(ranked[0].best.target, ProposalTarget::Preset("pr".into()));
    // For the other template the same preset is capped at 600 (F2-055).
    assert_eq!(ranked[1].template_id, "other-template");
    assert_eq!((ranked[1].score, ranked[1].band), (600, Band::Weak));
    assert!(ranked[1].best.reasons.contains(&Reason::OtherTemplate));
    assert!(!ranked[0].ambiguous);
}

#[test]
fn secret_and_counter_are_never_proposed_by_ranking() {
    let tb = table(&["Token", "N", "X"], &["N"]);
    let decls = vec![
        decl(
            "token",
            "Token",
            VariableKind::Secret { multiline: false },
            false,
        ),
        decl(
            "n",
            "N",
            VariableKind::Counter {
                start: 1,
                step: 1,
                pad: 0,
            },
            false,
        ),
        decl("x", "X", text(), false),
    ];
    let ranked = rank_templates(&tb, &[cand("t", decls)], &[], &opts()).unwrap();
    // Only `x` is bound: never the Secret, never the Counter.
    assert_eq!(ranked.len(), 1);
    let keys: Vec<&str> = ranked[0]
        .best
        .columns
        .iter()
        .map(|c| c.key.as_str())
        .collect();
    assert_eq!(keys, ["x"]);
}

#[test]
fn failure_paths() {
    let tb = table(&["SKU", "Name", "Price"], &["Price"]);
    // Duplicate candidate ids would make the result depend on input order.
    let e = rank_templates(&tb, &[cand("a", t1()), cand("a", t1())], &[], &opts()).unwrap_err();
    assert_eq!(e.code(), "E-MAP-DUPLICATE-KEY");
    // Too many candidates, and a candidate with too many declarations.
    let many: Vec<TemplateCandidate> = (0..257)
        .map(|i| cand(&format!("t{i}"), Vec::new()))
        .collect();
    assert_eq!(
        rank_templates(&tb, &many, &[], &opts()).unwrap_err().code(),
        "E-LIMIT-COLUMNS"
    );
    let wide: Vec<VariableDecl> = (0..513)
        .map(|i| decl(&format!("k{i}"), "K", text(), false))
        .collect();
    assert_eq!(
        rank_templates(&tb, &[cand("w", wide)], &[], &opts())
            .unwrap_err()
            .code(),
        "E-LIMIT-COLUMNS"
    );
    // Cancellation returns no partial result.
    let token = CancelToken::new();
    token.cancel();
    let mut o = opts();
    o.budget = Budget::default();
    o.budget.cancel = Some(token);
    assert!(matches!(
        rank_templates(&tb, &[cand("a", t1())], &[], &o),
        Err(DataError::Cancelled)
    ));
    // A table with no columns ranks nothing and does not fail.
    let empty = {
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.headers(Vec::<String>::new()).unwrap();
        b.finish()
    };
    assert!(
        rank_templates(&empty, &[cand("a", t1())], &[], &opts())
            .unwrap()
            .is_empty()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// F2-058: the result never depends on the order of candidates or presets.
    #[test]
    fn ranking_order_independent(
        seed in any::<u64>(),
        headers in proptest::sample::subsequence(vec!["SKU", "Name", "Price", "nome", "preco", "Notes", "Qty", "sku"], 1..=6),
    ) {
        let numeric = ["Price", "preco", "Qty"];
        let tb = table(&headers, &numeric);
        let cands = vec![
            cand("t-920", t_920()),
            cand("product-price", t1()),
            cand("only-sku", vec![decl("sku", "SKU", text(), true)]),
            cand("qty", vec![decl("qty", "Qty", number(), true)]),
        ];
        let presets: Vec<MappingPreset> = ["b", "a"].iter().map(|id| {
            let mut p = MappingPreset::new(*id, "P");
            p.template = Some(TemplateRef::new("product-price", None));
            p.mapping = ColumnMapping::new(vec![ColumnBinding::new("sku", ColumnRef::ByHeader("SKU".into()))]);
            p
        }).collect();
        let want = rank_templates(&tb, &cands, &presets, &opts()).unwrap();
        let mut c2 = cands.clone();
        let mut p2 = presets.clone();
        // A seeded rotation and reversal stand in for a shuffle.
        let k = (seed % 4) as usize;
        c2.rotate_left(k);
        if seed & 4 != 0 { c2.reverse(); }
        p2.reverse();
        let got = rank_templates(&tb, &c2, &p2, &opts()).unwrap();
        prop_assert_eq!(want, got);
    }
}

/// R-07 from the shared vectors file (C1-120).
#[test]
fn rank_templates_vectors_r07() {
    for v in vectors()["templateRanking"].as_array().unwrap() {
        let headers = strs(&v["headers"]);
        let hs: Vec<&str> = headers.iter().map(String::as_str).collect();
        let numeric = strs(&v["numeric"]);
        let ns: Vec<&str> = numeric.iter().map(String::as_str).collect();
        let tb = table(&hs, &ns);
        let cands: Vec<TemplateCandidate> = v["templates"]
            .as_array()
            .unwrap()
            .iter()
            .rev() // input order must not matter
            .map(|t| {
                let vars = t["vars"].as_array().unwrap().iter().map(|x| {
                    decl(
                        x["key"].as_str().unwrap(),
                        x["label"].as_str().unwrap(),
                        kind_of(x["kind"].as_str().unwrap()),
                        x["required"].as_bool().unwrap(),
                    )
                });
                cand(t["id"].as_str().unwrap(), vars.collect())
            })
            .collect();
        let got = rank_templates(&tb, &cands, &[], &opts()).unwrap();
        let want = v["expect"].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "{}", v["id"]);
        for (g, w) in got.iter().zip(want) {
            assert_eq!(g.template_id, w["id"].as_str().unwrap());
            assert_eq!(u64::from(g.score), w["score"].as_u64().unwrap());
            assert_eq!(g.ambiguous, w["ambiguous"].as_bool().unwrap());
        }
    }
}

/// The R-01..R-18 single-template vectors, run through `rank_templates`.
fn run_ranking_vectors(preset_sourced: bool) -> usize {
    let mut n = 0;
    for v in vectors()["ranking"].as_array().unwrap() {
        if (v["source"] == "PR1") != preset_sourced {
            continue;
        }
        n += 1;
        let id = v["id"].as_str().unwrap();
        let headers = strs(&v["headers"]);
        let hs: Vec<&str> = headers.iter().map(String::as_str).collect();
        let price = hs
            .iter()
            .copied()
            .find(|h| h.eq_ignore_ascii_case("price") || *h == "preco");
        // priceMode: "text" makes the price column non-numeric, "conf600" 40% text.
        let mode = v["priceMode"].as_str().unwrap_or("ok");
        let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
        b.headers(hs.iter().copied()).unwrap();
        for i in 0..10 {
            let row: Vec<String> = hs
                .iter()
                .map(|h| {
                    if Some(*h) != price {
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
        let tb = b.finish();
        let mut decls = t1();
        if v["template"] == "T2" {
            decls[0].default = Some(serde_json::json!("N/A"));
        }
        let tid = v["templateId"].as_str().unwrap_or("product-price");
        let digest = if v["digest"] == "other" {
            format!("sha256:{}", "0".repeat(64))
        } else {
            variables_digest(&decls)
        };
        let presets = if preset_sourced {
            let mut p = MappingPreset::new("pr1", "Preset 1");
            p.template = Some(TemplateRef::new("product-price", Some(digest)));
            p.signature = Some(Signature::from_headers(["sku", "name", "price"]));
            p.mapping = ColumnMapping::new(vec![
                ColumnBinding::new("sku", ColumnRef::ByHeader("SKU".into())),
                ColumnBinding::new("name", ColumnRef::ByHeader("Name".into())),
                ColumnBinding::new("price", ColumnRef::ByHeader("Price".into())),
            ]);
            vec![p]
        } else {
            Vec::new()
        };
        let ranked = rank_templates(&tb, &[cand(tid, decls.clone())], &presets, &opts()).unwrap();
        let exp = &v["expect"];
        // The template's score is its best proposal: a preset or `New`.
        // (`New` alone is ranked too, so the preset's own number can be
        // compared even when `New` scores higher.)
        let new_only = rank_templates(&tb, &[cand(tid, decls)], &[], &opts()).unwrap();
        let new_score = new_only.first().map_or(0, |m| u64::from(m.score));
        let preset_score = if exp["listed"] == serde_json::json!(false) {
            0
        } else {
            exp["score"].as_u64().unwrap()
        };
        let best = preset_score.max(new_score);
        if best < 500 {
            assert!(ranked.is_empty(), "{id}: below 500 is omitted");
            continue;
        }
        let m = ranked.first().unwrap_or_else(|| panic!("{id}: not ranked"));
        assert_eq!(u64::from(m.score), best, "{id}");
        if !preset_sourced || new_score > preset_score {
            if !preset_sourced {
                let band = match exp["band"].as_str().unwrap() {
                    "strong" => Band::Strong,
                    "likely" => Band::Likely,
                    _ => Band::Weak,
                };
                assert_eq!(m.band, band, "{id}");
            }
            continue;
        }
        let band = match exp["band"].as_str().unwrap() {
            "strong" => Band::Strong,
            "likely" => Band::Likely,
            _ => Band::Weak,
        };
        assert_eq!(m.band, band, "{id}");
    }
    n
}

#[test]
fn rank_templates_vectors_f2() {
    assert!(run_ranking_vectors(false) >= 6); // R-01 to R-06 and R-18-style new proposals
}

#[test]
fn preset_score_vectors() {
    assert!(run_ranking_vectors(true) >= 6); // R-10 to R-17
}

#[test]
fn preset_signature_exact_1000() {
    let decls = t1();
    let mut p = MappingPreset::new("pr1", "P");
    p.template = Some(TemplateRef::new(
        "product-price",
        Some(variables_digest(&decls)),
    ));
    p.signature = Some(Signature::from_headers(["sku", "name", "price"]));
    p.mapping = ColumnMapping::new(vec![
        ColumnBinding::new("sku", ColumnRef::ByHeader("SKU".into())),
        ColumnBinding::new("name", ColumnRef::ByHeader("Name".into())),
        ColumnBinding::new("price", ColumnRef::ByHeader("Price".into())),
    ]);
    let tb = table(&["SKU", "Name", "Price"], &["Price"]);
    let r = rank_templates(&tb, &[cand("product-price", decls)], &[p], &opts()).unwrap();
    assert_eq!(r[0].score, 1000);
    assert_eq!(r[0].best.target, ProposalTarget::Preset("pr1".into()));
    assert!(r[0].best.reasons.contains(&Reason::SignatureExact));
}

#[test]
fn weights() {
    // F2-050: a required variable without a default weighs 3, otherwise 1.
    // R-06: T2 (default on sku) on `Name, Price`: (0 + 3000 + 1000) / 5 = 800.
    let tb = table(&["Name", "Price"], &["Price"]);
    let mut t2 = t1();
    t2[0].default = Some(serde_json::json!("N/A"));
    let r = rank_templates(&tb, &[cand("t2", t2)], &[], &opts()).unwrap();
    assert_eq!((r[0].score, r[0].band), (800, Band::Likely));
    assert!(r[0].best.missing_required.is_empty());
    // And without the default: 4000 / 7 = 571.
    let r = rank_templates(&tb, &[cand("t1", t1())], &[], &opts()).unwrap();
    assert_eq!(r[0].score, 571);
}

#[test]
fn bands_and_ambiguity() {
    // F2-057: Strong 900..=1000, Likely 700..=899, Weak 500..=699.
    for (s, b) in [
        (1000, Band::Strong),
        (900, Band::Strong),
        (899, Band::Likely),
        (700, Band::Likely),
        (699, Band::Weak),
        (500, Band::Weak),
    ] {
        assert_eq!(Band::of(s), b, "{s}");
    }
    assert_eq!(reyin_data::AMBIGUITY_MARGIN, 50);
    // 49 apart is ambiguous, 50 apart is not: 3-weight sku templates against `SKU`.
    let tb = table(&["SKU", "Name", "Price"], &["Price"]);
    // 1000 vs 3000/6 = 500 differ by 500; the pair below differs by 0.
    let one = vec![decl("sku", "SKU", text(), true)];
    let r = rank_templates(&tb, &[cand("a", one.clone()), cand("b", one)], &[], &opts()).unwrap();
    assert!(r[0].ambiguous && r[1].ambiguous);
    let half = vec![
        decl("sku", "SKU", text(), true),
        decl("zzz", "ZZZ", text(), true),
    ];
    let r = rank_templates(&tb, &[cand("a", t1()), cand("b", half)], &[], &opts()).unwrap();
    assert!(!r[0].ambiguous && !r[1].ambiguous);
}

/// The first tie-break key of C1-052 (fewer missing required variables).
#[test]
fn tie_break_fewer_missing_required_comes_first() {
    let tb = table(&["SKU", "Name", "Price", "Extra"], &["Price"]);
    // `few`: two required matched (6) + one optional matched (1) + three optional
    // unbound (3): 7000 / 10 = 700; missing 0, columns 3.
    let few = vec![
        decl("sku", "SKU", text(), true),
        decl("name", "Name", text(), true),
        decl("price", "Price", number(), false),
        decl("z1", "Z1", text(), false),
        decl("z2", "Z2", text(), false),
        decl("z3", "Z3", text(), false),
    ];
    // `many`: four required matched (12) + one required unbound (3): 12000 / 15 = 800,
    // capped at 700 by the missing required variable (F2-055); missing 1, columns 4.
    let many = vec![
        decl("sku", "SKU", text(), true),
        decl("name", "Name", text(), true),
        decl("price", "Price", number(), true),
        decl("extra", "Extra", text(), true),
        decl("qqq", "QQQ", text(), true),
    ];
    for order in [
        [("few", &few), ("many", &many)],
        [("many", &many), ("few", &few)],
    ] {
        let cands: Vec<TemplateCandidate> =
            order.iter().map(|(i, d)| cand(i, (*d).clone())).collect();
        let r = rank_templates(&tb, &cands, &[], &opts()).unwrap();
        assert_eq!(
            r.iter().map(|m| m.score).collect::<Vec<_>>(),
            [700, 700],
            "equal scores"
        );
        assert_eq!(r[0].best.missing_required.len(), 0);
        assert_eq!(r[1].best.missing_required, ["qqq"]);
        // Fewer missing first although `many` covers more columns and its id sorts later.
        assert_eq!(r[0].template_id, "few");
        assert!(r[1].best.columns.len() > r[0].best.columns.len());
    }
}
