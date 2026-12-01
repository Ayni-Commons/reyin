//! Grouping rows by the group key (LP1 section 4).
//!
//! [`group_rows`] is the only place that counts selected rows, groups and lines
//! (LP-105): the limits are checked before any grouping allocation.

use std::collections::HashMap;

use crate::budget::Budget;
use crate::mapping::{ColumnBinding, ColumnResolver};
use crate::pack::error::PackError;
use crate::pack::model::{DataSpec, Shape};
use crate::table::Table;

/// Most selected rows in one run (LP-105, `rows`).
pub const MAX_ROWS: usize = 10_000;
/// Most groups in one run (`groups`).
pub const MAX_GROUPS: usize = 5_000;
/// Most lines in one group (`lines-per-group`).
pub const MAX_LINES_PER_GROUP: usize = 1_000;

/// The rows a run takes: 1-based inclusive source row numbers (`row_no`, BAT-30).
///
/// ```
/// use reyin_data::pack::RowRange;
/// assert!(RowRange::ALL.contains(7));
/// let r = RowRange { first: 2, last: Some(3) };
/// assert!(!r.contains(1) && r.contains(2) && r.contains(3) && !r.contains(4));
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RowRange {
    /// The first row, 1-based.
    pub first: u64,
    /// The last row, inclusive; `None` means to the end.
    pub last: Option<u64>,
}

impl RowRange {
    /// Every row.
    pub const ALL: Self = Self {
        first: 1,
        last: None,
    };

    /// Whether `row_no` is inside the range.
    #[must_use]
    pub fn contains(&self, row_no: u64) -> bool {
        row_no >= self.first && self.last.is_none_or(|l| row_no <= l)
    }
}

/// One group: its number and its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Group {
    /// 1-based, in order of first appearance.
    pub no: u32,
    /// Indexes into `Table::rows`, in file order.
    pub rows: Vec<usize>,
}

/// The result of [`group_rows`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Grouping {
    /// The shape that was grouped.
    pub shape: Shape,
    /// The groups: one for shapes `record` and `rows`, one per key for `grouped`.
    pub groups: Vec<Group>,
    /// `row_no` of every selected row with an empty key cell (reason `key-empty`).
    pub key_empty: Vec<u64>,
    /// The selected rows: grouped rows plus `key_empty` rows.
    pub selected: usize,
}

/// Group the selected rows of `table` (LP-100 to LP-102, LP-105).
///
/// ```
/// use reyin_data::pack::{DataSpec, RowRange, Shape, group_rows};
/// use reyin_data::{Budget, ColumnRef, Format, Limits, SourceInfo, TableBuilder};
///
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["order", "sku"])?;
/// b.push_text_row(2, ["1001", "a"])?;
/// b.push_text_row(3, ["1002", "b"])?;
/// b.push_text_row(4, ["1001", "c"])?;
/// let table = b.finish();
/// let spec = DataSpec::new(Shape::Grouped, vec![ColumnRef::ByHeader("order".into())]);
/// let g = group_rows(&table, &spec, RowRange::ALL, &Budget::default())?;
/// assert_eq!(g.groups.len(), 2);
/// assert_eq!(g.groups[0].rows, [0, 2]); // first appearance, file order
/// # Ok::<(), reyin_data::pack::PackError>(())
/// ```
///
/// # Errors
/// `InvalidSpec { field: "rows" }` for shape `record` without exactly one
/// selected row; `TooLarge` for `rows`, `groups` or `lines-per-group`; a data
/// error when a group column does not exist; cancellation or timeout.
pub fn group_rows(
    table: &Table,
    spec: &DataSpec,
    range: RowRange,
    budget: &Budget,
) -> Result<Grouping, PackError> {
    let clock = budget.start();
    let selected: Vec<usize> = table
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| range.contains(r.origin.row_no()))
        .map(|(i, _)| i)
        .take(MAX_ROWS + 2)
        .collect();
    if spec.shape == Shape::Record && selected.len() != 1 {
        return Err(PackError::InvalidSpec {
            field: "rows",
            detail: "shape record needs exactly one selected data row",
        });
    }
    if selected.len() > MAX_ROWS {
        return Err(PackError::TooLarge {
            what: "rows",
            limit: MAX_ROWS as u64,
        });
    }
    match spec.shape {
        Shape::Record | Shape::Rows => {
            let groups = if selected.is_empty() {
                Vec::new()
            } else {
                vec![Group {
                    no: 1,
                    rows: selected.clone(),
                }]
            };
            Ok(Grouping {
                shape: spec.shape,
                groups,
                key_empty: Vec::new(),
                selected: selected.len(),
            })
        }
        _ => {
            let resolver = ColumnResolver::new(table);
            let mut cols = Vec::with_capacity(spec.group_by.len());
            for (i, c) in spec.group_by.iter().enumerate() {
                let b = ColumnBinding::new(format!("group{i}"), c.clone());
                cols.push(resolver.resolve(&b).map_err(PackError::from)?.column);
            }
            let mut index: HashMap<Vec<&str>, usize> = HashMap::new();
            let mut groups: Vec<Group> = Vec::new();
            let mut key_empty = Vec::new();
            for (n, &ri) in selected.iter().enumerate() {
                if n % 4096 == 0 {
                    clock.check()?;
                }
                let row = &table.rows[ri];
                let key: Vec<&str> = cols
                    .iter()
                    .map(|&c| row.cells.get(c).map_or("", |cell| cell.text.trim()))
                    .collect();
                if key.iter().any(|k| k.is_empty()) {
                    key_empty.push(row.origin.row_no());
                    continue;
                }
                let gi = match index.get(&key) {
                    Some(&gi) => gi,
                    None => {
                        if groups.len() >= MAX_GROUPS {
                            return Err(PackError::TooLarge {
                                what: "groups",
                                limit: MAX_GROUPS as u64,
                            });
                        }
                        groups.push(Group {
                            no: u32::try_from(groups.len() + 1).unwrap_or(u32::MAX),
                            rows: Vec::new(),
                        });
                        index.insert(key, groups.len() - 1);
                        groups.len() - 1
                    }
                };
                if groups[gi].rows.len() >= MAX_LINES_PER_GROUP {
                    return Err(PackError::TooLarge {
                        what: "lines-per-group",
                        limit: MAX_LINES_PER_GROUP as u64,
                    });
                }
                groups[gi].rows.push(ri);
            }
            Ok(Grouping {
                shape: Shape::Grouped,
                groups,
                key_empty,
                selected: selected.len(),
            })
        }
    }
}
