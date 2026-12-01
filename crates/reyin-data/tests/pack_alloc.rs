//! Allocation budget of pack expansion (LP-106, LP-V16): an expansion bomb is
//! refused at the first excess within a stated memory, and the worst accepted
//! run stays inside the plan peak. A counting global allocator measures the
//! peak of live bytes above what was live before the call.
#![allow(clippy::unwrap_used)]

mod pack_support;

use std::sync::Mutex;

use pack_support::*;
use reyin_alloc_probe::{CountingAlloc, live_bytes, max_request, peak_bytes, reset};
use reyin_data::pack::{LabelPack, MemberInput, RowRange, expand, group_rows};
use reyin_data::{Budget, ValidateOptions};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

static LOCK: Mutex<()> = Mutex::new(());

const MIB: usize = 1024 * 1024;

fn rows_pack() -> LabelPack {
    LabelPack::parse(
        br#"{ "format": "reyin-label-pack", "version": 1, "id": "bomb", "name": "Bomb",
          "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
          "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
          "data": { "shape": "rows" },
          "members": [ { "id": "m", "title": "M", "template": { "id": "t" }, "repeat": "perRow",
            "copies": { "column": { "by-header": "n" }, "max": 1000 },
            "columns": [ { "key": "name", "column": { "by-header": "name" } } ] } ] }"#,
    )
    .unwrap()
}

/// Run an expansion over `rows` rows of `copies` copies and report the result and the memory it took.
fn measure(rows: usize, copies: &str, cell: &str) -> (bool, usize, usize) {
    let cells: Vec<[String; 2]> = (0..rows)
        .map(|_| [cell.to_owned(), copies.to_owned()])
        .collect();
    let refs: Vec<[&str; 2]> = cells
        .iter()
        .map(|c| [c[0].as_str(), c[1].as_str()])
        .collect();
    let slices: Vec<&[&str]> = refs.iter().map(|r| &r[..]).collect();
    let t = table(&["name", "n"], &slices);
    let pack = rows_pack();
    let decls = vec![text("name", true)];
    let inputs = vec![MemberInput::from_member(&pack.members[0], &decls)];
    let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default());
    let g = match g {
        Ok(g) => g,
        Err(_) => return (false, 0, 0),
    };
    let before = live_bytes();
    reset();
    // A debug build is slow on 60 KB cells: the time budget is not what is measured here.
    let mut budget = Budget::default();
    budget.wall_time = std::time::Duration::from_secs(600);
    let mut opts = ValidateOptions::default();
    opts.budget = budget.clone();
    let out = expand(&t, &g, &pack, &inputs, &opts, &budget);
    let peak = peak_bytes().saturating_sub(before);
    (out.is_ok(), peak, max_request())
}

mod pack {
    use super::*;

    #[test]
    fn copies_bomb_bounded_memory() {
        let _g = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 10,000 rows of 1,000 copies: refused at the 101st entry, long before any later row is built.
        let (ok, peak, biggest) = measure(10_000, "1000", "label");
        assert!(!ok);
        assert!(peak < 4 * MIB, "a refused bomb took {peak} bytes");
        assert!(biggest < 2 * MIB, "largest request {biggest}");
    }

    #[test]
    fn worst_accepted_input_stays_inside_the_plan_peak() {
        let _g = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 10,000 rows (the row limit), one copy each, long cells: accepted, and far below the 256 MiB plan peak.
        let long = "x ".repeat(50);
        let (ok, peak, biggest) = measure(10_000, "1", &long);
        assert!(ok);
        assert!(peak < 64 * MIB, "peak {peak}");
        assert!(biggest < 8 * MIB, "largest request {biggest}");
        // Cells near the cell limit (60,000 bytes) in 250 rows: the table is 15 MB, the plan stays below the peak.
        let huge = "y ".repeat(30_000);
        let (ok, peak, _) = measure(250, "1", &huge);
        assert!(ok);
        assert!(peak < 64 * MIB, "peak {peak}");
    }
}
