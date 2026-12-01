//! Grouping, expansion and ranking of label packs (LP1 sections 4 and 6):
//! the conformance vectors LP-V1, V5 to V7, V9, V10, V13 to V16 and LP-R1 to R4.
#![allow(clippy::unwrap_used)]

mod pack_support;

use pack_support::*;
use reyin_data::pack::{
    CopiesRule, DataSpec, InstanceState, IssueKind, LabelPack, MemberInput, PackCandidate,
    RowRange, Shape, SkipReason, expand, group_rows, rank_packs,
};
use reyin_data::{Band, Budget, ColumnRef, ProposeOptions, ValidateOptions};
use serde_json::json;

fn run(
    pack: &LabelPack,
    table: &reyin_data::Table,
) -> Result<reyin_data::pack::Expansion, reyin_data::pack::PackError> {
    let (s, r, p) = (shipping_decls(), return_decls(), product_decls());
    let inputs = order_inputs(pack, &s, &r, &p);
    let g = group_rows(table, &pack.data, RowRange::ALL, &Budget::default())?;
    expand(
        table,
        &g,
        pack,
        &inputs,
        &ValidateOptions::default(),
        &Budget::default(),
    )
}

fn states(e: &reyin_data::pack::Expansion, member: usize) -> Vec<InstanceState> {
    e.members[member]
        .instances
        .iter()
        .map(|i| i.state)
        .collect()
}

fn product_issue_codes(e: &reyin_data::pack::Expansion, m: usize, i: usize) -> Vec<String> {
    e.members[m].instances[i]
        .issues
        .iter()
        .map(|x| x.code.clone())
        .collect()
}

fn with_qty(qty: [&str; 3]) -> reyin_data::Table {
    let names = ["Blue mug", "Tea towel", "Gift tag"];
    let rows: Vec<Vec<&str>> = (0..3)
        .map(|i| {
            vec![
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                ["SKU-1", "SKU-2", "SKU-3"][i],
                names[i],
                qty[i],
            ]
        })
        .collect();
    let refs: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
    table(&ORDER_HEADERS, &refs)
}

fn no_include(pack: &mut LabelPack) {
    pack.members[2].include = None;
}

mod pack {
    use super::*;

    #[test]
    fn vector_order_pack_three_lines() {
        // LP-V1 (records only): 5 entries, 8 prints, nothing invalid or skipped.
        let e = run(&order_pack(), &d1()).unwrap();
        assert_eq!(e.entries, 5);
        assert_eq!(e.prints, 8);
        let shipping = &e.members[0].instances[0];
        assert_eq!(shipping.state, InstanceState::Ready);
        assert_eq!(
            serde_json::Value::Object(shipping.record.clone().unwrap()),
            json!({"order_no": "1001", "customer": "Ana Souza", "address": "Rua A 10", "postcode": "01000-000"})
        );
        assert_eq!(shipping.sources.rows, [1, 2, 3]);
        assert_eq!(shipping.sources.count, 3);
        let ret = &e.members[1].instances[0];
        assert_eq!(ret.state, InstanceState::Ready);
        assert_eq!(
            ret.record.as_ref().unwrap()["sender"],
            "Example Shop, 1 Sample Street"
        );
        let copies: Vec<u32> = e.members[2].instances.iter().map(|i| i.copies).collect();
        assert_eq!(copies, [2, 1, 3]);
        let e3 = e.members[2].instances[0].record.clone().unwrap();
        assert_eq!(
            serde_json::Value::Object(e3),
            json!({"order_no": "1001", "sku": "SKU-1", "product": "Blue mug", "qty": 2})
        );
    }

    #[test]
    fn vector_group_conflict() {
        // LP-V5: customer differs in row 2.
        let mut t = d1();
        t.rows[1].cells[1].text = "Ana S.".into();
        let e = run(&order_pack(), &t).unwrap();
        let ship = &e.members[0].instances[0];
        assert_eq!(ship.state, InstanceState::Invalid);
        let issue = &ship.issues[0];
        assert_eq!(issue.code, "pack-group-conflict");
        assert_eq!(issue.kind, IssueKind::Group);
        assert_eq!(issue.key.as_deref(), Some("customer"));
        assert_eq!(issue.rows, [1, 2]);
        // No cell text anywhere in the issues or in the Debug output.
        let shown = format!("{e:?}");
        assert!(
            !shown.contains("Ana S.") && !shown.contains("Ana Souza"),
            "{shown}"
        );
        // The return label does not bind customer: unaffected.
        assert_eq!(e.members[1].instances[0].state, InstanceState::Ready);
    }

    #[test]
    fn group_conflict_reported_not_guessed() {
        let mut t = d1();
        t.rows[2].cells[3].text = "99999-999".into();
        let e = run(&order_pack(), &t).unwrap();
        // postcode is group scope in shipping and in return: both conflict.
        assert_eq!(states(&e, 0), [InstanceState::Invalid]);
        assert_eq!(states(&e, 1), [InstanceState::Invalid]);
        assert_eq!(e.members[0].instances[0].issues[0].rows, [1, 3]);
    }

    #[test]
    fn vector_conflict_ignored_when_include_false() {
        // LP-V13: the return include is replaced by an equality that is false.
        let mut pack = order_pack();
        pack.members[1].include = Some(reyin_data::pack::PackCondition::Compare {
            op: reyin_data::pack::CmpOp::Eq,
            key: "order_no".into(),
            operand: reyin_data::pack::Operand::Scalar(reyin_data::pack::Scalar::Text(
                "9999".into(),
            )),
        });
        let mut t = d1();
        t.rows[1].cells[1].text = "Ana S.".into();
        t.rows[1].cells[3].text = "02000-000".into(); // a postcode conflict, bound in return too
        let e = run(&pack, &t).unwrap();
        let ret = &e.members[1].instances[0];
        assert_eq!(
            ret.state,
            InstanceState::Skipped(SkipReason::ConditionFalse)
        );
        assert!(ret.issues.is_empty());
        assert_eq!(e.members[0].instances[0].state, InstanceState::Invalid);
        assert_eq!(
            e.members[0].instances[0].issues[0].code,
            "pack-group-conflict"
        );
    }

    #[test]
    fn vector_blank_continuation() {
        // LP-V14: header cells filled on the first line only are a conflict by design.
        let mut t = d1();
        t.rows[1].cells[1].text.clear();
        t.rows[2].cells[1].text.clear();
        let e = run(&order_pack(), &t).unwrap();
        let ship = &e.members[0].instances[0];
        assert_eq!(ship.state, InstanceState::Invalid);
        assert_eq!(ship.issues[0].key.as_deref(), Some("customer"));
        assert_eq!(ship.issues[0].rows, [1, 2]);
    }

    #[test]
    fn vector_copies_invalid() {
        // LP-V6 on a product member without an include: `x` and an empty cell.
        let mut pack = order_pack();
        no_include(&mut pack);
        let t = with_qty(["2", "x", ""]);
        let e = run(&pack, &t).unwrap();
        assert_eq!(e.members[2].instances[0].state, InstanceState::Ready);
        assert_eq!(e.members[2].instances[0].copies, 2);
        assert!(product_issue_codes(&e, 2, 1).contains(&"pack-copies-invalid".to_owned()));
        assert!(product_issue_codes(&e, 2, 2).contains(&"pack-copies-invalid".to_owned()));
        assert_eq!(states(&e, 2)[1], InstanceState::Invalid);
        assert_eq!(states(&e, 2)[2], InstanceState::Invalid);
    }

    #[test]
    fn copies_empty_default() {
        // With a default of 1 an empty copies cell is one copy (the template does not require qty).
        let mut pack = order_pack();
        no_include(&mut pack);
        pack.members[2].copies = CopiesRule::Column {
            column: ColumnRef::ByHeader("qty".into()),
            default: Some(1),
            max: 50,
        };
        let mut decls = product_decls();
        decls[3].required = false;
        let (s, r) = (shipping_decls(), return_decls());
        let inputs = vec![
            MemberInput::from_member(&pack.members[0], &s),
            MemberInput::from_member(&pack.members[1], &r),
            MemberInput::from_member(&pack.members[2], &decls),
        ];
        let t = with_qty(["2", "1", ""]);
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        assert_eq!(e.members[2].instances[2].state, InstanceState::Ready);
        assert_eq!(e.members[2].instances[2].copies, 1);
    }

    #[test]
    fn copies_zero_skips() {
        // LP-V7 without the include: copies 0 is `copies-zero`.
        let mut pack = order_pack();
        no_include(&mut pack);
        let e = run(&pack, &with_qty(["2", "0", "3"])).unwrap();
        assert_eq!(
            states(&e, 2)[1],
            InstanceState::Skipped(SkipReason::CopiesZero)
        );
        assert!(e.members[2].instances[1].issues.is_empty());
    }

    #[test]
    fn vector_qty_zero_condition() {
        // LP-V7 with the include `gt 0`: false before copies are read.
        let e = run(&order_pack(), &with_qty(["2", "0", "3"])).unwrap();
        assert_eq!(
            states(&e, 2)[1],
            InstanceState::Skipped(SkipReason::ConditionFalse)
        );
    }

    #[test]
    fn vector_include_empty_cell() {
        // LP-V15: qty 2, empty, x with the include of section 13.1.
        let e = run(&order_pack(), &with_qty(["2", "", "x"])).unwrap();
        let st = states(&e, 2);
        assert_eq!(st[0], InstanceState::Ready);
        assert_eq!(st[1], InstanceState::Skipped(SkipReason::ConditionFalse));
        assert_eq!(st[2], InstanceState::Invalid);
        assert_eq!(product_issue_codes(&e, 2, 2), ["pack-include-error"]);
        assert_eq!(e.members[2].instances[2].issues[0].kind, IssueKind::Include);
    }

    #[test]
    fn vector_include_wrong_kind() {
        // contains on a number key: every non-empty line is an include error.
        let mut pack = order_pack();
        pack.members[2].include = Some(reyin_data::pack::PackCondition::Compare {
            op: reyin_data::pack::CmpOp::Contains,
            key: "qty".into(),
            operand: reyin_data::pack::Operand::Scalar(reyin_data::pack::Scalar::Text("1".into())),
        });
        let e = run(&pack, &with_qty(["2", "", "3"])).unwrap();
        let st = states(&e, 2);
        assert_eq!(st[0], InstanceState::Invalid);
        assert_eq!(st[1], InstanceState::Skipped(SkipReason::ConditionFalse));
        assert_eq!(st[2], InstanceState::Invalid);
    }

    #[test]
    fn include_false_skips_without_issues() {
        let e = run(&order_pack(), &d2()).unwrap();
        // Group 2 has no postcode: the return label is skipped, not invalid.
        let ret = &e.members[1].instances[1];
        assert_eq!(
            ret.state,
            InstanceState::Skipped(SkipReason::ConditionFalse)
        );
        assert!(ret.issues.is_empty());
    }

    #[test]
    fn vector_group_blocked_inputs() {
        // LP-V3 at the expansion level: shipping(1002) is invalid (required postcode).
        let e = run(&order_pack(), &d2()).unwrap();
        assert_eq!(
            states(&e, 0),
            [InstanceState::Ready, InstanceState::Invalid]
        );
        assert!(product_issue_codes(&e, 0, 1).contains(&"E-REC-REQUIRED-EMPTY".to_owned()));
        // The product entry of order 1002 is itself valid; the group policy is the planner's.
        assert_eq!(states(&e, 2)[3], InstanceState::Ready);
        assert_eq!(e.members[2].instances[3].group_no, 2);
    }

    #[test]
    fn vector_non_adjacent() {
        // LP-V9: order 1001 is rows 1 and 3, order 1002 row 2.
        let t = table(
            &["order_no", "sku"],
            &[&["1001", "a"], &["1002", "b"], &["1001", "c"]],
        );
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("order_no".into())]);
        let g = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap();
        assert_eq!(g.groups.len(), 2);
        assert_eq!(g.groups[0].rows, [0, 2]);
        assert_eq!(g.groups[1].rows, [1]);
        assert_eq!((g.groups[0].no, g.groups[1].no), (1, 2));
    }

    #[test]
    fn vector_key_empty() {
        // LP-V10: row 1 has an empty order number.
        let mut t = d1();
        t.rows[0].cells[0].text.clear();
        let g = group_rows(&t, &order_pack().data, RowRange::ALL, &Budget::default()).unwrap();
        assert_eq!(g.key_empty, [1]);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(g.groups[0].rows, [1, 2]);
        assert_eq!(g.selected, 3);
    }

    #[test]
    fn group_empty_key_skipped() {
        // A blank (whitespace) key is empty after trimming.
        let t = table(&["k", "v"], &[&["  ", "x"], &["a", "y"]]);
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("k".into())]);
        let g = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap();
        assert_eq!((g.key_empty.clone(), g.groups.len()), (vec![1], 1));
    }

    #[test]
    fn group_first_appearance() {
        let t = table(&["k"], &[&["b"], &["a"], &["b"], &["c"]]);
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("k".into())]);
        let g = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap();
        let order: Vec<&str> = g
            .groups
            .iter()
            .map(|g| t.rows[g.rows[0]].cells[0].text.as_str())
            .collect();
        assert_eq!(order, ["b", "a", "c"]);
    }

    #[test]
    fn group_key_is_byte_exact_and_trimmed() {
        let t = table(&["k"], &[&["a"], &[" a "], &["A"]]);
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("k".into())]);
        let g = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap();
        assert_eq!(g.groups.len(), 2, "trimmed texts equal, case differs");
    }

    #[test]
    fn range_by_row_no() {
        let t = table(&["k"], &[&["a"], &["b"], &["c"], &["d"]]);
        let spec = DataSpec::new(Shape::Rows, vec![]);
        let r = RowRange {
            first: 2,
            last: Some(3),
        };
        let g = group_rows(&t, &spec, r, &Budget::default()).unwrap();
        assert_eq!(g.groups[0].rows, [1, 2]);
        assert_eq!(g.selected, 2);
    }

    #[test]
    fn record_shape_rejects_two_rows() {
        // LP-V8 / LP-101.
        let t = table(&["k"], &[&["a"], &["b"]]);
        let spec = DataSpec::new(Shape::Record, vec![]);
        let e = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::InvalidSpec { field: "rows", .. }
        ));
        let m: reyin_model::Error = e.into();
        assert_eq!(m.code.as_str(), "E_UNSUPPORTED_OPTION");
        let one = table(&["k"], &[&["a"]]);
        assert!(group_rows(&one, &spec, RowRange::ALL, &Budget::default()).is_ok());
        let none = table(&["k"], &[]);
        assert!(group_rows(&none, &spec, RowRange::ALL, &Budget::default()).is_err());
    }

    #[test]
    fn limits_rows() {
        let rows: Vec<Vec<String>> = (0..10_001).map(|i| vec![i.to_string()]).collect();
        let refs: Vec<Vec<&str>> = rows.iter().map(|r| vec![r[0].as_str()]).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["k"], &slices);
        let spec = DataSpec::new(Shape::Rows, vec![]);
        let e = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::TooLarge {
                what: "rows",
                limit: 10_000,
                ..
            }
        ));
        // The range makes it fit: the limit counts selected rows.
        let r = RowRange {
            first: 2,
            last: None,
        };
        assert!(group_rows(&t, &spec, r, &Budget::default()).is_ok());
    }

    #[test]
    fn limits_groups_lines() {
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("k".into())]);
        let rows: Vec<Vec<String>> = (0..5_001).map(|i| vec![i.to_string()]).collect();
        let refs: Vec<Vec<&str>> = rows.iter().map(|r| vec![r[0].as_str()]).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["k"], &slices);
        let e = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::TooLarge {
                what: "groups",
                limit: 5_000,
                ..
            }
        ));
        let same: Vec<&[&str]> = (0..1_001).map(|_| &["x"][..]).collect();
        let t = table(&["k"], &same);
        let e = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::TooLarge {
                what: "lines-per-group",
                limit: 1_000,
                ..
            }
        ));
        let ok: Vec<&[&str]> = (0..1_000).map(|_| &["x"][..]).collect();
        assert!(
            group_rows(
                &table(&["k"], &ok),
                &spec,
                RowRange::ALL,
                &Budget::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn group_column_missing_is_a_data_error() {
        let t = table(&["a"], &[&["1"]]);
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("nope".into())]);
        let e = group_rows(&t, &spec, RowRange::ALL, &Budget::default()).unwrap_err();
        assert_eq!(e.code(), "E-MAP-COLUMN");
    }

    fn rows_pack(copies: CopiesRule, repeat_rows: usize) -> (LabelPack, reyin_data::Table) {
        let _ = repeat_rows;
        let json = r#"{
          "format": "reyin-label-pack", "version": 1, "id": "bomb", "name": "Bomb",
          "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
          "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
          "data": { "shape": "rows" },
          "members": [ { "id": "m", "title": "M", "template": { "id": "t" }, "repeat": "perRow",
            "copies": { "column": { "by-header": "n" }, "max": 1000 },
            "columns": [ { "key": "name", "column": { "by-header": "name" } } ] } ]
        }"#;
        let mut p = LabelPack::parse(json.as_bytes()).unwrap();
        p.members[0].copies = copies;
        (p, table(&["name", "n"], &[]))
    }

    fn bomb(rows: usize) -> Result<reyin_data::pack::Expansion, reyin_data::pack::PackError> {
        let (pack, _) = rows_pack(
            CopiesRule::Column {
                column: ColumnRef::ByHeader("n".into()),
                default: None,
                max: 1000,
            },
            rows,
        );
        let cells: Vec<Vec<String>> = (0..rows)
            .map(|i| vec![format!("l{i}"), "1000".into()])
            .collect();
        let refs: Vec<Vec<&str>> = cells
            .iter()
            .map(|r| vec![r[0].as_str(), r[1].as_str()])
            .collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["name", "n"], &slices);
        let decls = vec![text("name", true)];
        let inputs = vec![MemberInput::from_member(&pack.members[0], &decls)];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default())?;
        expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
    }

    #[test]
    fn vector_copies_bomb() {
        // LP-V16: 100 entries of 1000 copies are exactly the limit; the 101st passes it.
        let ok = bomb(100).unwrap();
        assert_eq!((ok.entries, ok.prints), (100, 100_000));
        let e = bomb(101).unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::TooLarge {
                what: "prints",
                limit: 100_000,
                ..
            }
        ));
        assert!(bomb(10_000).is_err());
    }

    #[test]
    fn limits_prints_early_abort() {
        // LP-105: the running total aborts at the first excess (see vector_copies_bomb for the 101st entry).
        assert!(matches!(
            bomb(101).unwrap_err(),
            reyin_data::pack::PackError::TooLarge { what: "prints", .. }
        ));
    }

    #[test]
    fn limits_one_code_each() {
        // LP-105: each limit has one `what` name.
        let names = [("rows", bomb_rows_error())];
        for (n, e) in names {
            assert!(matches!(e, reyin_data::pack::PackError::TooLarge { what, .. } if what == n));
        }
    }

    fn bomb_rows_error() -> reyin_data::pack::PackError {
        let rows: Vec<Vec<String>> = (0..10_001).map(|i| vec![i.to_string()]).collect();
        let refs: Vec<Vec<&str>> = rows.iter().map(|r| vec![r[0].as_str()]).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["k"], &slices);
        group_rows(
            &t,
            &DataSpec::new(Shape::Rows, vec![]),
            RowRange::ALL,
            &Budget::default(),
        )
        .unwrap_err()
    }

    #[test]
    fn limits_entries() {
        // 5,000 groups x 11 once members (distinct members) is not reachable with 16 members and
        // 5,000 groups (80,000 entries): sixteen once members over 3,200 groups pass 50,000.
        let mut members = String::new();
        for i in 0..16 {
            if i > 0 {
                members.push(',');
            }
            members.push_str(&format!(
                r#"{{ "id": "m{i}", "title": "M", "template": {{ "id": "t" }}, "repeat": "once",
                  "columns": [ {{ "key": "name", "column": {{ "by-header": "k" }}, "scope": "group" }} ] }}"#
            ));
        }
        let json = format!(
            r#"{{ "format": "reyin-label-pack", "version": 1, "id": "wide", "name": "Wide",
              "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
              "source": {{ "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" }},
              "data": {{ "shape": "grouped", "groupBy": [ {{ "by-header": "k" }} ] }},
              "members": [ {members} ] }}"#
        );
        let pack = LabelPack::parse(json.as_bytes()).unwrap();
        let keys: Vec<String> = (0..3_200).map(|i| i.to_string()).collect();
        let refs: Vec<Vec<&str>> = keys.iter().map(|k| vec![k.as_str()]).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["k"], &slices);
        let decls = vec![text("name", true)];
        let inputs: Vec<MemberInput<'_>> = pack
            .members
            .iter()
            .map(|m| MemberInput::from_member(m, &decls))
            .collect();
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert!(matches!(
            e,
            reyin_data::pack::PackError::TooLarge {
                what: "entries",
                limit: 50_000,
                ..
            }
        ));
    }

    #[test]
    fn plan_deterministic() {
        let a = run(&order_pack(), &d2()).unwrap();
        let b = run(&order_pack(), &d2()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn unbound_constants_and_unknown_keys_are_errors() {
        let pack = order_pack();
        let t = d1();
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        // The return template declares no `sender`: the constant names an unknown key.
        let (s, p) = (shipping_decls(), product_decls());
        let r = vec![text("order_no", true), text("postcode", true)];
        let inputs = order_inputs(&pack, &s, &r, &p);
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "E-MAP-UNKNOWN-KEY");
        // Wrong number of inputs.
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs[..2],
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert!(matches!(e, reyin_data::pack::PackError::InvalidSpec { .. }));
    }

    #[test]
    fn entries_accounted_once() {
        let e = run(&order_pack(), &d2()).unwrap();
        let total: usize = e.members.iter().map(|m| m.instances.len()).sum();
        assert_eq!(total as u64, e.entries);
        let g = group_rows(&d2(), &order_pack().data, RowRange::ALL, &Budget::default()).unwrap();
        let grouped: usize = g.groups.iter().map(|g| g.rows.len()).sum();
        assert_eq!(grouped + g.key_empty.len(), g.selected);
    }

    #[test]
    fn missing_required_is_reported_not_an_error() {
        // The return template requires `postcode`; drop its binding.
        let mut pack = order_pack();
        pack.members[1]
            .columns
            .retain(|c| c.binding.key != "postcode");
        let e = run(&pack, &d1()).unwrap();
        assert_eq!(e.members[1].missing_required, ["postcode"]);
    }

    #[test]
    fn once_copies_column_conflict_reported() {
        // M2: a once member reads its copies column from the first row; lines that disagree are a conflict.
        let mut pack = order_pack();
        pack.members[0].copies = CopiesRule::Column {
            column: ColumnRef::ByHeader("qty".into()),
            default: None,
            max: 50,
        };
        let e = run(&pack, &with_qty(["3", "2", "2"])).unwrap();
        let ship = &e.members[0].instances[0];
        assert_eq!(ship.state, InstanceState::Invalid);
        assert_eq!(ship.issues[0].code, "pack-group-conflict");
        assert_eq!(ship.issues[0].rows, [1, 2]);
        assert!(ship.issues[0].key.is_none());
        // Agreeing lines are fine.
        let e = run(&pack, &with_qty(["3", "3", "3"])).unwrap();
        assert_eq!(e.members[0].instances[0].copies, 3);
        // A nonEmpty include on a column that is filled on the first line and blank later is a conflict too.
        let mut pack = order_pack();
        pack.members[1].include = Some(reyin_data::pack::PackCondition::NonEmpty(
            ColumnRef::ByHeader("sku".into()),
        ));
        let mut t = d1();
        t.rows[1].cells[4].text.clear();
        let e = run(&pack, &t).unwrap();
        assert_eq!(e.members[1].instances[0].state, InstanceState::Invalid);
    }

    // ---- ranking -------------------------------------------------------------

    fn candidates() -> Vec<PackCandidate> {
        vec![
            PackCandidate::new("tpl-order-shipping", shipping_decls()),
            PackCandidate::new("tpl-order-return", return_decls()),
            PackCandidate::new("tpl-order-product", product_decls()),
        ]
    }

    fn rank(headers: &[&str], row: &[&str]) -> Vec<reyin_data::pack::PackMatch> {
        let t = table(headers, &[row]);
        rank_packs(
            &t,
            &[order_pack()],
            &candidates(),
            &[],
            &ProposeOptions::default(),
            &Budget::default(),
        )
        .unwrap()
    }

    #[test]
    fn rank_packs_vector_exact() {
        // LP-R1.
        let r = rank(
            &ORDER_HEADERS,
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
                "2",
            ],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].score, 1000);
        assert_eq!(r[0].band, Band::Strong);
        assert!(!r[0].ambiguous);
        assert!(
            r[0].members.iter().all(|m| m.score == 1000),
            "{:?}",
            r[0].members
        );
    }

    #[test]
    fn rank_packs_vector_postcode_case() {
        // LP-R2: `Postcode` resolves at 950.
        let headers = [
            "order_no", "customer", "address", "Postcode", "sku", "product", "qty",
        ];
        let r = rank(
            &headers,
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
                "2",
            ],
        );
        let scores: Vec<u16> = r[0].members.iter().map(|m| m.score).collect();
        assert_eq!(scores, [987, 978, 1000], "{:?}", r[0].members);
        assert_eq!(r[0].score, 991);
        assert_eq!(r[0].band, Band::Strong);
    }

    #[test]
    fn rank_packs_missing_required_member() {
        // LP-R3: no qty-like column.
        let headers = [
            "order_no", "customer", "address", "postcode", "sku", "product",
        ];
        let r = rank(
            &headers,
            &[
                "1001",
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
            ],
        );
        assert_eq!(r[0].score, 700);
        assert_eq!(r[0].band, Band::Likely);
        assert_eq!(r[0].missing_members, ["product"]);
        assert_eq!(r[0].members[2].score, 700);
        assert_eq!(r[0].members[2].missing_required, ["qty"]);
    }

    #[test]
    fn rank_packs_group_key_missing() {
        // LP-R4: no order_no.
        let headers = ["customer", "address", "postcode", "sku", "product", "qty"];
        let r = rank(
            &headers,
            &[
                "Ana Souza",
                "Rua A 10",
                "01000-000",
                "SKU-1",
                "Blue mug",
                "2",
            ],
        );
        assert_eq!(r[0].score, 600);
        assert!(r[0].reasons.contains(&"group-key-missing"));
    }

    #[test]
    fn rank_packs_none_below_500() {
        let r = rank(&["x", "y"], &["1", "2"]);
        assert!(r.is_empty());
    }

    #[test]
    fn rank_packs_order_independent() {
        let t = table(&ORDER_HEADERS, &[&["1001", "A", "B", "C", "S", "P", "2"]]);
        let mut other = order_pack();
        other.id = "order-pack-b".into();
        other.updated = "2026-11-18T09:00:00Z".into();
        let packs = [order_pack(), other.clone()];
        let rev = [other, order_pack()];
        let a = rank_packs(
            &t,
            &packs,
            &candidates(),
            &[],
            &ProposeOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        let b = rank_packs(
            &t,
            &rev,
            &candidates(),
            &[],
            &ProposeOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        assert_eq!(a, b);
        // Equal scores: the later `updated` first, and the two are ambiguous.
        assert_eq!(a[0].pack_id, "order-pack-b");
        assert!(a[0].ambiguous && a[1].ambiguous);
    }

    #[test]
    fn rank_packs_unknown_template_scores_zero() {
        let t = table(&ORDER_HEADERS, &[&["1001", "A", "B", "C", "S", "P", "2"]]);
        let r = rank_packs(
            &t,
            &[order_pack()],
            &candidates()[..2],
            &[],
            &ProposeOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        // The product member (required) is unresolved: capped at 700.
        assert_eq!(r[0].members[2].score, 0);
        assert!(r[0].score <= 700);
    }

    #[test]
    fn rank_packs_honours_cancel() {
        let t = table(&ORDER_HEADERS, &[&["1001", "A", "B", "C", "S", "P", "2"]]);
        let token = reyin_data::CancelToken::new();
        token.cancel();
        let mut b = Budget::default();
        b.cancel = Some(token);
        let e = rank_packs(
            &t,
            &[order_pack()],
            &candidates(),
            &[],
            &ProposeOptions::default(),
            &b,
        )
        .unwrap_err();
        assert_eq!(e.code(), "E-CANCELLED");
    }
}
