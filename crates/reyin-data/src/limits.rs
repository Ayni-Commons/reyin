//! Read limits (F1 section 6, registry in architecture section 7).

use serde::{Deserialize, Serialize};

const MIB: u64 = 1024 * 1024;

/// Limits applied by every reader. Defaults equal today's values; a caller
/// may lower any field and may raise it only up to the hard ceiling
/// ([`Limits::ceiling`], enforced by [`Limits::clamped`] and the builder).
///
/// ```
/// use reyin_data::Limits;
/// let l = Limits::default();
/// assert_eq!(l.max_rows, 100_000);
/// assert_eq!(l.max_columns, 512);
/// ```
///
/// Deserialising clamps every field to its ceiling, so untrusted option
/// JSON can never raise a limit above the hard ceiling.
///
/// ```
/// use reyin_data::Limits;
/// let l: Limits = serde_json::from_str(r#"{"maxRows": 5000000}"#)?;
/// assert_eq!(l.max_rows, 100_000);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "LimitsWire")]
#[non_exhaustive]
pub struct Limits {
    /// Input bytes (default and ceiling 64 MiB).
    pub max_input_bytes: u64,
    /// Data rows, header excluded (default and ceiling 100,000).
    pub max_rows: u32,
    /// Columns (default and ceiling 512).
    pub max_columns: u32,
    /// Bytes of one cell, UTF-8 after decoding (default and ceiling 65,536).
    pub max_cell_bytes: u32,
    /// XLSX used-range size in cells (default and ceiling 1,000,000).
    pub max_sheet_cells: u64,
    /// Total cells of a table, padding included (default 5,000,000, ceiling
    /// 20,000,000; provisional, V-F1-11). Checked before cells are allocated.
    pub max_cells: u64,
    /// Total decoded text bytes (default 64 MiB, ceiling 256 MiB).
    pub max_decoded_bytes: u64,
    /// NDJSON line bytes (default 1 MiB, ceiling 4 MiB).
    pub max_line_bytes: u32,
    /// JSON nesting depth (default and ceiling 2). A flat-shape switch: records
    /// must be flat objects; values are skipped without recursion, whatever the depth.
    pub max_json_depth: u32,
    /// Zip entries (default and ceiling 1,024).
    pub max_zip_entries: u32,
    /// Zip expanded bytes in total (default 64 MiB, ceiling 256 MiB).
    pub max_zip_expanded_total: u64,
    /// Zip expanded bytes of one entry (default 32 MiB, ceiling 128 MiB).
    pub max_zip_expanded_entry: u64,
    /// Zip expansion ratio per entry and in total (default 100, ceiling 200).
    pub max_zip_ratio: u32,
    /// XML element depth (default and ceiling 64).
    pub max_xml_depth: u32,
    /// Merge ranges of a sheet (default and ceiling 100,000; XLSX, `E-LIMIT-MERGES`).
    pub max_merges: u32,
    /// Hidden-row intervals (default and ceiling 100,000; XLSX, `E-LIMIT-INTERVALS`).
    pub max_intervals: u32,
    /// `col` elements of a sheet (default and ceiling 16,384; XLSX, `E-LIMIT-COLS`).
    pub max_cols: u32,
    /// Shared-string items (default and ceiling 1,000,000; XLSX, `E-LIMIT-SST`).
    pub max_sst_items: u32,
    /// Style records `xf` (default and ceiling 65,536; XLSX, `E-LIMIT-STYLES`).
    pub max_styles: u32,
    /// Number formats `numFmt` (default and ceiling 1,024; XLSX, `E-LIMIT-STYLES`).
    pub max_numfmts: u32,
    /// Sheets of a workbook (default and ceiling 256; XLSX, `E-LIMIT-SHEETS`).
    pub max_sheets: u32,
}

impl Limits {
    /// The hard ceilings: no [`Limits`] value may exceed these.
    pub const fn ceiling() -> Self {
        Self {
            max_input_bytes: 64 * MIB,
            max_rows: 100_000,
            max_columns: 512,
            max_cell_bytes: 65_536,
            max_sheet_cells: 1_000_000,
            max_cells: 20_000_000,
            max_decoded_bytes: 256 * MIB,
            max_line_bytes: (4 * MIB) as u32,
            max_json_depth: 2,
            max_zip_entries: 1_024,
            max_zip_expanded_total: 256 * MIB,
            max_zip_expanded_entry: 128 * MIB,
            max_zip_ratio: 200,
            max_xml_depth: 64,
            max_merges: 100_000,
            max_intervals: 100_000,
            max_cols: 16_384,
            max_sst_items: 1_000_000,
            max_styles: 65_536,
            max_numfmts: 1_024,
            max_sheets: 256,
        }
    }

    /// A builder starting from the defaults.
    pub fn builder() -> LimitsBuilder {
        LimitsBuilder(Self::default())
    }

    /// Lower every field that is above its ceiling to the ceiling.
    #[must_use]
    pub fn clamped(self) -> Self {
        let c = Self::ceiling();
        Self {
            max_input_bytes: self.max_input_bytes.min(c.max_input_bytes),
            max_rows: self.max_rows.min(c.max_rows),
            max_columns: self.max_columns.min(c.max_columns),
            max_cell_bytes: self.max_cell_bytes.min(c.max_cell_bytes),
            max_sheet_cells: self.max_sheet_cells.min(c.max_sheet_cells),
            max_cells: self.max_cells.min(c.max_cells),
            max_decoded_bytes: self.max_decoded_bytes.min(c.max_decoded_bytes),
            max_line_bytes: self.max_line_bytes.min(c.max_line_bytes),
            max_json_depth: self.max_json_depth.min(c.max_json_depth),
            max_zip_entries: self.max_zip_entries.min(c.max_zip_entries),
            max_zip_expanded_total: self.max_zip_expanded_total.min(c.max_zip_expanded_total),
            max_zip_expanded_entry: self.max_zip_expanded_entry.min(c.max_zip_expanded_entry),
            max_zip_ratio: self.max_zip_ratio.min(c.max_zip_ratio),
            max_xml_depth: self.max_xml_depth.min(c.max_xml_depth),
            max_merges: self.max_merges.min(c.max_merges),
            max_intervals: self.max_intervals.min(c.max_intervals),
            max_cols: self.max_cols.min(c.max_cols),
            max_sst_items: self.max_sst_items.min(c.max_sst_items),
            max_styles: self.max_styles.min(c.max_styles),
            max_numfmts: self.max_numfmts.min(c.max_numfmts),
            max_sheets: self.max_sheets.min(c.max_sheets),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * MIB,
            max_rows: 100_000,
            max_columns: 512,
            max_cell_bytes: 65_536,
            max_sheet_cells: 1_000_000,
            max_cells: 5_000_000,
            max_decoded_bytes: 64 * MIB,
            max_line_bytes: MIB as u32,
            max_json_depth: 2,
            max_zip_entries: 1_024,
            max_zip_expanded_total: 64 * MIB,
            max_zip_expanded_entry: 32 * MIB,
            max_zip_ratio: 100,
            max_xml_depth: 64,
            max_merges: 100_000,
            max_intervals: 100_000,
            max_cols: 16_384,
            max_sst_items: 1_000_000,
            max_styles: 65_536,
            max_numfmts: 1_024,
            max_sheets: 256,
        }
    }
}

/// Deserialisation mirror of [`Limits`]; missing fields take the defaults and
/// the result is clamped to the ceilings.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LimitsWire {
    max_input_bytes: u64,
    max_rows: u32,
    max_columns: u32,
    max_cell_bytes: u32,
    max_sheet_cells: u64,
    max_cells: u64,
    max_decoded_bytes: u64,
    max_line_bytes: u32,
    max_json_depth: u32,
    max_zip_entries: u32,
    max_zip_expanded_total: u64,
    max_zip_expanded_entry: u64,
    max_zip_ratio: u32,
    max_xml_depth: u32,
    max_merges: u32,
    max_intervals: u32,
    max_cols: u32,
    max_sst_items: u32,
    max_styles: u32,
    max_numfmts: u32,
    max_sheets: u32,
}

impl Default for LimitsWire {
    fn default() -> Self {
        let d = Limits::default();
        Self {
            max_input_bytes: d.max_input_bytes,
            max_rows: d.max_rows,
            max_columns: d.max_columns,
            max_cell_bytes: d.max_cell_bytes,
            max_sheet_cells: d.max_sheet_cells,
            max_cells: d.max_cells,
            max_decoded_bytes: d.max_decoded_bytes,
            max_line_bytes: d.max_line_bytes,
            max_json_depth: d.max_json_depth,
            max_zip_entries: d.max_zip_entries,
            max_zip_expanded_total: d.max_zip_expanded_total,
            max_zip_expanded_entry: d.max_zip_expanded_entry,
            max_zip_ratio: d.max_zip_ratio,
            max_xml_depth: d.max_xml_depth,
            max_merges: d.max_merges,
            max_intervals: d.max_intervals,
            max_cols: d.max_cols,
            max_sst_items: d.max_sst_items,
            max_styles: d.max_styles,
            max_numfmts: d.max_numfmts,
            max_sheets: d.max_sheets,
        }
    }
}

impl From<LimitsWire> for Limits {
    fn from(w: LimitsWire) -> Self {
        Self {
            max_input_bytes: w.max_input_bytes,
            max_rows: w.max_rows,
            max_columns: w.max_columns,
            max_cell_bytes: w.max_cell_bytes,
            max_sheet_cells: w.max_sheet_cells,
            max_cells: w.max_cells,
            max_decoded_bytes: w.max_decoded_bytes,
            max_line_bytes: w.max_line_bytes,
            max_json_depth: w.max_json_depth,
            max_zip_entries: w.max_zip_entries,
            max_zip_expanded_total: w.max_zip_expanded_total,
            max_zip_expanded_entry: w.max_zip_expanded_entry,
            max_zip_ratio: w.max_zip_ratio,
            max_xml_depth: w.max_xml_depth,
            max_merges: w.max_merges,
            max_intervals: w.max_intervals,
            max_cols: w.max_cols,
            max_sst_items: w.max_sst_items,
            max_styles: w.max_styles,
            max_numfmts: w.max_numfmts,
            max_sheets: w.max_sheets,
        }
        .clamped()
    }
}

/// Builds a [`Limits`]; [`LimitsBuilder::build`] clamps to the ceilings.
///
/// ```
/// use reyin_data::Limits;
/// let l = Limits::builder().max_rows(500).max_columns(10_000).build();
/// assert_eq!(l.max_rows, 500);
/// assert_eq!(l.max_columns, 512); // clamped to the ceiling
/// ```
#[derive(Clone, Copy, Debug)]
pub struct LimitsBuilder(Limits);

macro_rules! setters {
    ($($name:ident: $ty:ty),* $(,)?) => {$(
        #[doc = concat!("Set `", stringify!($name), "`.")]
        #[must_use]
        pub fn $name(mut self, v: $ty) -> Self {
            self.0.$name = v;
            self
        }
    )*};
}

impl LimitsBuilder {
    setters! {
        max_input_bytes: u64,
        max_rows: u32,
        max_columns: u32,
        max_cell_bytes: u32,
        max_sheet_cells: u64,
        max_cells: u64,
        max_decoded_bytes: u64,
        max_line_bytes: u32,
        max_json_depth: u32,
        max_zip_entries: u32,
        max_zip_expanded_total: u64,
        max_zip_expanded_entry: u64,
        max_zip_ratio: u32,
        max_xml_depth: u32,
        max_merges: u32,
        max_intervals: u32,
        max_cols: u32,
        max_sst_items: u32,
        max_styles: u32,
        max_numfmts: u32,
        max_sheets: u32,
    }

    /// Finish, never exceeding a ceiling.
    #[must_use]
    pub fn build(self) -> Limits {
        self.0.clamped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_ceiling_equals_today() {
        let d = Limits::default();
        assert_eq!(d.max_input_bytes, 64 * 1024 * 1024);
        assert_eq!(d.max_rows, 100_000);
        assert_eq!(d.max_columns, 512);
        assert_eq!(d.max_cell_bytes, 65_536);
        assert_eq!(d.max_sheet_cells, 1_000_000);
        let c = Limits::ceiling();
        assert_eq!(c.max_input_bytes, d.max_input_bytes);
        assert_eq!(c.max_rows, d.max_rows);
        assert_eq!(c.max_columns, d.max_columns);
        assert_eq!(c.max_cell_bytes, d.max_cell_bytes);
        assert_eq!(c.max_sheet_cells, d.max_sheet_cells);
    }

    #[test]
    fn defaults_match_registry() {
        let d = Limits::default();
        assert_eq!(d.max_cells, 5_000_000);
        assert_eq!(d.max_decoded_bytes, 64 << 20);
        assert_eq!(d.max_line_bytes, 1 << 20);
        assert_eq!(d.max_json_depth, 2);
        assert_eq!(d.max_zip_entries, 1_024);
        assert_eq!(d.max_zip_expanded_total, 64 << 20);
        assert_eq!(d.max_zip_expanded_entry, 32 << 20);
        assert_eq!(d.max_zip_ratio, 100);
        assert_eq!(d.max_xml_depth, 64);
    }

    #[test]
    fn defaults_never_exceed_ceiling() {
        assert_eq!(Limits::default().clamped(), Limits::default());
    }

    #[test]
    fn ceilings_match_registry() {
        let c = Limits::ceiling();
        assert_eq!(c.max_cells, 20_000_000);
        assert_eq!(c.max_decoded_bytes, 256 << 20);
        assert_eq!(c.max_line_bytes, 4 << 20);
        assert_eq!(c.max_zip_expanded_total, 256 << 20);
        assert_eq!(c.max_zip_expanded_entry, 128 << 20);
        assert_eq!(c.max_zip_ratio, 200);
    }

    #[test]
    fn builder_clamps_raised_values_and_keeps_lowered() {
        let l = Limits::builder()
            .max_rows(u32::MAX)
            .max_zip_ratio(50)
            .max_decoded_bytes(u64::MAX)
            .build();
        assert_eq!(l.max_rows, 100_000);
        assert_eq!(l.max_zip_ratio, 50);
        assert_eq!(l.max_decoded_bytes, 256 << 20);
    }

    #[test]
    fn serde_round_trip_uses_camel_case_and_defaults() {
        let json = serde_json::to_value(Limits::default()).unwrap();
        assert_eq!(json["maxRows"], 100_000);
        let back: Limits = serde_json::from_str("{\"maxRows\":5}").unwrap();
        assert_eq!(back.max_rows, 5);
        assert_eq!(back.max_columns, 512);
    }

    #[test]
    fn deserialisation_clamps_every_field_to_the_ceiling() {
        let huge = "{\"maxInputBytes\":1000000000000000000,\"maxRows\":4000000000,\
            \"maxColumns\":4000000000,\"maxCellBytes\":4000000000,\"maxSheetCells\":1000000000000,\"maxCells\":1000000000000,\
            \"maxDecodedBytes\":1000000000000000000,\"maxLineBytes\":4000000000,\
            \"maxJsonDepth\":4000000000,\"maxZipEntries\":4000000000,\
            \"maxZipExpandedTotal\":1000000000000000000,\"maxZipExpandedEntry\":1000000000000000000,\
            \"maxZipRatio\":4000000,\"maxXmlDepth\":4000000000}";
        let l: Limits = serde_json::from_str(huge).unwrap();
        assert_eq!(l, Limits::ceiling());
    }

    #[test]
    fn deserialisation_keeps_lowered_values_and_defaults() {
        let l: Limits = serde_json::from_str("{\"maxZipRatio\":10}").unwrap();
        assert_eq!(l.max_zip_ratio, 10);
        assert_eq!(l.max_rows, 100_000);
        let d: Limits = serde_json::from_str("{}").unwrap();
        assert_eq!(d, Limits::default());
    }
}
