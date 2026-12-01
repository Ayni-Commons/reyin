//! Property tests of label packs: grouping partitions the selected rows exactly
//! once, expansion accounts for every instance exactly once and is
//! deterministic, and no byte mutation of a pack panics or yields an accepted
//! file that does not re-serialise canonically (the invariants of the fuzz target).
#![allow(clippy::unwrap_used)]

mod pack_support;

use pack_support::*;
use proptest::prelude::*;
use reyin_data::pack::{
    DataSpec, InstanceState, LabelPack, MemberInput, RowRange, Shape, expand, group_rows,
};
use reyin_data::{Budget, ColumnRef, ValidateOptions};

fn keys() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("a".to_owned()),
        Just("b".to_owned()),
        Just("c".to_owned()),
        Just(" a ".to_owned()),
        Just(String::new()),
        Just("  ".to_owned()),
        Just("A".to_owned()),
    ]
}

fn cell() -> impl Strategy<Value = String> {
    prop_oneof![
        ".{0,12}",
        Just(String::new()),
        Just("ssh-ed25519 ".to_owned()),
        Just("\u{202e}x".to_owned()),
        "[0-9]{1,8}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Substitute for the coverage-guided `fuzz_pack_expand`, which cannot link here:
    /// arbitrary cells through the built-in list pack never panic and are accounted once.
    #[test]
    fn expand_arbitrary_cells_bounded(rows in proptest::collection::vec((cell(), cell(), cell()), 0..25)) {
        use reyin_data::pack::BuiltinPacks;
        let pack = BuiltinPacks::get("builtin-key-set-list").unwrap();
        let cells: Vec<[String; 3]> = rows.into_iter().map(|(a, b, c)| [a, b, c]).collect();
        let refs: Vec<Vec<&str>> = cells.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["key_name", "public_key", "fingerprint"], &slices);
        let a = vec![text("key_name", true), text("key_text", true)];
        let b = vec![text("key_name", true), text("fingerprint", true)];
        let inputs = vec![MemberInput::from_member(&pack.members[0], &a), MemberInput::from_member(&pack.members[1], &b)];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(&t, &g, pack, &inputs, &ValidateOptions::default(), &Budget::default()).unwrap();
        let total: usize = e.members.iter().map(|m| m.instances.len()).sum();
        prop_assert_eq!(total as u64, e.entries);
        prop_assert!(e.entries <= reyin_data::pack::MAX_ENTRIES && e.prints <= reyin_data::pack::MAX_PRINTS);
    }

    #[test]
    fn grouping_partitions_selected_rows_once(rows in proptest::collection::vec(keys(), 0..40), first in 1u64..5, span in 0u64..50) {
        let cells: Vec<Vec<String>> = rows.iter().map(|k| vec![k.clone()]).collect();
        let refs: Vec<Vec<&str>> = cells.iter().map(|r| vec![r[0].as_str()]).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&["k"], &slices);
        let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("k".into())]);
        let range = RowRange { first, last: Some(first + span) };
        let g = group_rows(&t, &spec, range, &Budget::default()).unwrap();
        let mut seen = vec![false; t.rows.len()];
        let mut grouped = 0;
        let mut firsts = Vec::new();
        for group in &g.groups {
            firsts.push(group.rows[0]);
            let key = t.rows[group.rows[0]].cells[0].text.trim().to_owned();
            prop_assert!(!key.is_empty());
            for &ri in &group.rows {
                prop_assert!(!seen[ri], "a row is in one group only");
                seen[ri] = true;
                grouped += 1;
                prop_assert_eq!(t.rows[ri].cells[0].text.trim(), key.as_str());
                prop_assert!(range.contains(t.rows[ri].origin.row_no()));
            }
            // File order inside a group.
            prop_assert!(group.rows.windows(2).all(|w| w[0] < w[1]));
        }
        // Groups are numbered in order of first appearance.
        prop_assert!(firsts.windows(2).all(|w| w[0] < w[1]));
        prop_assert_eq!(grouped + g.key_empty.len(), g.selected);
        let in_range = t.rows.iter().filter(|r| range.contains(r.origin.row_no())).count();
        prop_assert_eq!(g.selected, in_range);
    }

    #[test]
    fn entries_accounted_once_and_deterministic(
        lines in proptest::collection::vec((keys(), prop_oneof![Just("1"), Just("2"), Just("0"), Just("x"), Just(""), Just("1000")]), 0..30)
    ) {
        let pack = order_pack();
        let rows: Vec<Vec<String>> = lines
            .iter()
            .enumerate()
            .map(|(i, (k, q))| {
                vec![k.clone(), "Cust".into(), "Addr".into(), "01000-000".into(), format!("SKU-{i}"), "Thing".into(), (*q).into()]
            })
            .collect();
        let refs: Vec<Vec<&str>> = rows.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
        let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
        let t = table(&ORDER_HEADERS, &slices);
        let (s, r, p) = (shipping_decls(), return_decls(), product_decls());
        let inputs = order_inputs(&pack, &s, &r, &p);
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let run = || expand(&t, &g, &pack, &inputs, &ValidateOptions::default(), &Budget::default());
        let (a, b) = (run(), run());
        match (a, b) {
            (Ok(a), Ok(b)) => {
                prop_assert_eq!(&a, &b);
                let total: usize = a.members.iter().map(|m| m.instances.len()).sum();
                prop_assert_eq!(total as u64, a.entries);
                let (mut ready, mut invalid, mut skipped) = (0, 0, 0);
                let mut prints = 0u64;
                for inst in a.members.iter().flat_map(|m| &m.instances) {
                    prints += u64::from(inst.copies);
                    match inst.state {
                        InstanceState::Ready => {
                            ready += 1;
                            prop_assert!(inst.record.is_some() && inst.copies >= 1);
                        }
                        InstanceState::Invalid => {
                            invalid += 1;
                            prop_assert!(inst.record.is_none() && !inst.issues.is_empty());
                        }
                        InstanceState::Skipped(_) => {
                            skipped += 1;
                            prop_assert!(inst.record.is_none() && inst.issues.is_empty());
                        }
                        _ => prop_assert!(false),
                    }
                }
                prop_assert_eq!(ready + invalid + skipped, total);
                prop_assert_eq!(prints, a.prints);
            }
            (Err(a), Err(b)) => prop_assert_eq!(a, b),
            _ => prop_assert!(false, "the same inputs gave different outcomes"),
        }
    }

    #[test]
    fn mutated_bytes_never_panic_and_accepted_files_are_canonical(
        edits in proptest::collection::vec((0usize..2_000, any::<u8>()), 1..4),
        cut in proptest::option::of(0usize..2_000)
    ) {
        let mut bytes = order_pack().to_bytes();
        for (i, b) in edits {
            let at = i % bytes.len();
            bytes[at] = b;
        }
        if let Some(c) = cut {
            bytes.truncate(c % bytes.len());
        }
        if let Ok(p) = LabelPack::parse(&bytes) {
            let canon = p.to_bytes();
            let again = LabelPack::parse(&canon).unwrap();
            prop_assert_eq!(again.to_bytes(), canon);
            prop_assert!(again == p);
        }
    }
}

#[test]
fn proptest_members_inputs_helper_compiles() {
    // Keeps `MemberInput` in the imports of this file honest.
    let pack = order_pack();
    let d = shipping_decls();
    let _ = MemberInput::from_member(&pack.members[0], &d);
}
