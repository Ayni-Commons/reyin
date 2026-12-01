//! An in-memory table of entered values (LP-805, V-LP-14).
//!
//! The key backup set is used by typing, not by saving a one-key spreadsheet:
//! the host builds a table from an entry form, it exists only for the run, has
//! `header_confirmed = true` (the header decision is `Requested`, no
//! confirmation needed) and no source file hash. Secret variables are never
//! entered into the table (LP-820): a Secret value is asked through a prompt.

use crate::error::DataError;
use crate::limits::Limits;
use crate::table::{
    Format, HeaderDecision, HeaderMode, HeaderReason, SourceInfo, Table, TableBuilder,
};

impl Table {
    /// A table built from entered values: `headers` and `rows` of plain text.
    ///
    /// The table has an empty source hash and the display name `entered`; its
    /// header decision is `Present` with reason `Requested`, so no header
    /// confirmation is needed. The default [`Limits`] apply.
    ///
    /// ```
    /// use reyin_data::Table;
    /// let t = Table::from_entered(
    ///     ["key_name", "fingerprint"],
    ///     [["ci-signing", "SHA256:abc"]],
    /// )?;
    /// assert_eq!(t.width(), 2);
    /// assert_eq!(t.rows[0].origin.row_no(), 1);
    /// assert!(t.source.sha256.is_empty() && !t.header_decision.needs_confirmation);
    /// # Ok::<(), reyin_data::DataError>(())
    /// ```
    ///
    /// # Errors
    /// A limit error (`E-LIMIT-*`) when the values exceed the default limits.
    pub fn from_entered<H, R, C>(headers: H, rows: R) -> Result<Self, DataError>
    where
        H: IntoIterator,
        H::Item: Into<String>,
        R: IntoIterator,
        R::Item: IntoIterator<Item = C>,
        C: Into<String>,
    {
        let mut source = SourceInfo::new(Format::Csv);
        source.name = Some("entered".to_owned());
        let mut b = TableBuilder::new(source, Limits::default());
        b.headers(headers.into_iter().map(Into::into))?;
        for (i, row) in rows.into_iter().enumerate() {
            let line = u64::try_from(i).unwrap_or(u64::MAX).saturating_add(2);
            b.push_text_row(line, row.into_iter().map(Into::into))?;
        }
        b.header_decision(HeaderDecision {
            value: HeaderMode::Present,
            reason: HeaderReason::Requested,
            needs_confirmation: false,
        });
        Ok(b.finish())
    }
}
