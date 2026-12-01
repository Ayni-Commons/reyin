//! Fuzz target for pack expansion in `reyin-data` (LP1 sections 4 and 5): a
//! pack file and a CSV table from one input, grouped and expanded under the
//! pack limits. No panic, a bounded single allocation, every instance counted
//! once, totals inside the limits (LP-105, LP-106), and the same input gives
//! the same result. `cargo +nightly fuzz run fuzz_pack_expand`.
//!
//! Input layout: two bytes (little endian) give the length of the pack file;
//! the pack file follows, then the CSV. Template declarations are derived from
//! the pack itself: every bound key and constant is an optional text variable,
//! every prompt key a Secret variable.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_data::pack::{
    InstanceState, LabelPack, MAX_ENTRIES, MAX_PRINTS, MemberInput, RowRange, expand, group_rows,
};
use reyin_data::{Budget, Format, Limits, ReadOptions, Source, ValidateOptions, read};
use reyin_model::label::{VariableDecl, VariableKind};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn decls_of(pack: &LabelPack, m: usize) -> Vec<VariableDecl> {
    let member = &pack.members[m];
    let text = |key: &str| VariableDecl {
        key: key.to_owned(),
        kind: VariableKind::Text { max_len: None },
        label: key.to_owned(),
        required: false,
        default: None,
    };
    let mut out: Vec<VariableDecl> = member
        .columns
        .iter()
        .map(|c| text(&c.binding.key))
        .collect();
    out.extend(member.constants.keys().map(|k| text(k)));
    out.extend(member.prompts.iter().map(|p| VariableDecl {
        key: p.key.clone(),
        kind: VariableKind::Secret { multiline: false },
        label: p.label.clone(),
        required: true,
        default: None,
    }));
    out
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 {
        return;
    }
    let n = usize::from(u16::from_le_bytes([data[0], data[1]])).min(data.len() - 2);
    let (pack_bytes, csv) = data[2..].split_at(n);
    let Ok(pack) = LabelPack::parse(pack_bytes) else {
        return;
    };
    let mut ro = ReadOptions::for_format(Format::Csv);
    ro.limits = Limits::builder()
        .max_rows(2_000)
        .max_columns(64)
        .max_input_bytes(256 * 1024)
        .build();
    let Ok(table) = read(Source::Bytes(csv), &ro) else {
        return;
    };
    reset();
    let range = RowRange::ALL;
    let budget = Budget::default();
    let Ok(grouping) = group_rows(&table, &pack.data, range, &budget) else {
        return;
    };
    let decls: Vec<Vec<VariableDecl>> = (0..pack.members.len())
        .map(|i| decls_of(&pack, i))
        .collect();
    let inputs: Vec<MemberInput<'_>> = pack
        .members
        .iter()
        .zip(&decls)
        .map(|(m, d)| MemberInput::from_member(m, d))
        .collect();
    let opts = ValidateOptions::default();
    let first = expand(&table, &grouping, &pack, &inputs, &opts, &budget);
    if let Ok(e) = &first {
        let total: usize = e.members.iter().map(|m| m.instances.len()).sum();
        assert_eq!(total as u64, e.entries);
        assert!(e.entries <= MAX_ENTRIES && e.prints <= MAX_PRINTS);
        let mut prints = 0u64;
        for inst in e.members.iter().flat_map(|m| &m.instances) {
            prints += u64::from(inst.copies);
            match inst.state {
                InstanceState::Ready => assert!(inst.record.is_some() && inst.copies >= 1),
                InstanceState::Invalid => assert!(!inst.issues.is_empty()),
                _ => assert!(inst.record.is_none()),
            }
        }
        assert_eq!(prints, e.prints);
        // Rows are accounted for exactly once (LP-102).
        let grouped: usize = grouping.groups.iter().map(|g| g.rows.len()).sum();
        assert_eq!(
            grouped + grouping.key_empty.len(),
            if matches!(pack.data.shape, reyin_data::pack::Shape::Grouped) {
                grouping.selected
            } else {
                grouped
            }
        );
    }
    // Determinism: the same input gives the same result (LP-204).
    let second = expand(&table, &grouping, &pack, &inputs, &opts, &budget);
    match (&first, &second) {
        (Ok(a), Ok(b)) => assert_eq!(a, b),
        (Err(a), Err(b)) => assert_eq!(a.code(), b.code()),
        _ => panic!("the same input gave different outcomes"),
    }
    // The expansion builds its mini tables in windows: no single huge allocation.
    assert!(
        max_request() <= 64 * 1024 * 1024,
        "a single allocation of {} bytes",
        max_request()
    );
});
