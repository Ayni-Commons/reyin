//! Ranking templates against a data file (spec C1-052, F2-056, F2-057).
//!
//! "Which of my templates fits this file?" Every candidate template is scored
//! by its best proposal (the best saved preset, or the `New` proposal from
//! header similarity) with the numbers of F2 section 6; templates below 500
//! are omitted. Nothing is applied: the result is data the user confirms.
//!
//! **Work bound.** The table is profiled once; each candidate then costs one
//! `propose` call (at most `columns x variables` name comparisons plus the
//! bindings of the presets). At most [`MAX_CANDIDATES`] candidates are
//! accepted and the [`Budget`](crate::Budget) is checked per candidate and
//! inside every proposal. The result never depends on the order of the
//! candidates or presets (F2-058).

use std::cmp::Reverse;
use std::collections::HashSet;

use reyin_model::label::VariableDecl;

use crate::error::{DataError, codes};
use crate::mapping::MappingPreset;
use crate::propose::{
    AMBIGUITY_MARGIN, MAX_VARIABLES, Proposal, ProposeOptions, profile_for, propose_profiled,
};
use crate::score::Band;
use crate::table::{LimitKind, Table};

/// Most candidate templates in one call.
pub const MAX_CANDIDATES: usize = 256;

/// A template to rank: id, title and variable declarations (C1 section 2.5).
///
/// ```
/// use reyin_data::TemplateCandidate;
/// let c = TemplateCandidate::new("product-price", "Product price", Vec::new());
/// assert_eq!(c.id, "product-price");
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TemplateCandidate {
    /// The template id (a preset's `template.id` is compared with it).
    pub id: String,
    /// A display title; not used for ranking.
    pub title: String,
    /// The template's variable declarations.
    pub variables: Vec<VariableDecl>,
}

impl TemplateCandidate {
    /// A candidate.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        variables: Vec<VariableDecl>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            variables,
        }
    }
}

/// One ranked template.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TemplateMatch {
    /// The template id.
    pub template_id: String,
    /// The template score, 0 to 1000 (F2-056): the score of `best`.
    pub score: u16,
    /// `Strong` 900 to 1000, `Likely` 700 to 899, `Weak` 500 to 699 (F2-057).
    pub band: Band,
    /// True for each of the two best entries when they differ by less than 50;
    /// only a `Strong`, non-ambiguous result may be offered as the default.
    pub ambiguous: bool,
    /// The template's best proposal: the best preset or the `New` proposal.
    pub best: Proposal,
}

/// Rank `candidates` against `table`, best first (C1-052).
///
/// Order: score descending, then fewer missing required variables, then more
/// columns covered, then template id in byte order. Templates below 500 are
/// omitted. `opts.template_id` is ignored: each candidate's own id is used, so
/// a preset saved for another template is capped at 600 (`other-template`).
///
/// ```
/// use reyin_data::{Band, Format, Limits, ProposeOptions, SourceInfo, TableBuilder, TemplateCandidate, rank_templates};
/// use reyin_model::label::{VariableDecl, VariableKind};
///
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["SKU", "Name", "Price"])?;
/// b.push_text_row(2, ["A1", "Widget", "10"])?;
/// let table = b.finish();
/// let d = |k: &str, l: &str, kind| VariableDecl {
///     key: k.into(), kind, label: l.into(), required: true, default: None,
/// };
/// let products = TemplateCandidate::new("products", "Products", vec![
///     d("sku", "SKU", VariableKind::Text { max_len: None }),
///     d("name", "Name", VariableKind::Text { max_len: None }),
///     d("price", "Price", VariableKind::Number { pattern: None }),
/// ]);
/// let shipping = TemplateCandidate::new("shipping", "Shipping", vec![
///     d("recipient", "Recipient", VariableKind::Text { max_len: None }),
///     d("zip", "ZIP", VariableKind::Text { max_len: None }),
/// ]);
/// let ranked = rank_templates(&table, &[shipping, products], &[], &ProposeOptions::default())?;
/// assert_eq!(ranked.len(), 1); // shipping scores below 500: omitted
/// assert_eq!(ranked[0].template_id, "products");
/// assert_eq!((ranked[0].score, ranked[0].band), (1000, Band::Strong));
/// # Ok::<(), reyin_data::DataError>(())
/// ```
///
/// # Errors
/// `Cancelled` or `Timeout` from the budget; `E-LIMIT-COLUMNS` (`TooLarge`) for
/// more than [`MAX_CANDIDATES`] candidates or a candidate with more than 512
/// declarations; `E-MAP-DUPLICATE-KEY` when two candidates share an id (the
/// ranking would depend on their order). No partial result is returned.
pub fn rank_templates(
    table: &Table,
    candidates: &[TemplateCandidate],
    presets: &[MappingPreset],
    opts: &ProposeOptions,
) -> Result<Vec<TemplateMatch>, DataError> {
    if candidates.len() > MAX_CANDIDATES {
        return Err(DataError::TooLarge {
            what: LimitKind::Columns,
            limit: MAX_CANDIDATES as u64,
            format: None,
            row_no: None,
        });
    }
    let mut ids = HashSet::new();
    for c in candidates {
        if c.variables.len() > MAX_VARIABLES {
            return Err(DataError::TooLarge {
                what: LimitKind::Columns,
                limit: MAX_VARIABLES as u64,
                format: None,
                row_no: None,
            });
        }
        if !ids.insert(c.id.as_str()) {
            return Err(DataError::format(
                codes::MAP_DUPLICATE_KEY,
                "two candidate templates share an id",
                None,
                None,
            ));
        }
    }
    let clock = opts.budget.start();
    let profile = profile_for(table, opts)?;
    let mut out = Vec::new();
    for c in candidates {
        clock.check()?;
        let mut o = opts.clone();
        o.template_id = Some(c.id.clone());
        let list = propose_profiled(table, &c.variables, presets, &o, &profile)?;
        // `propose` returns its list best first and always holds `New`.
        let Some(best) = list.into_iter().next() else {
            continue;
        };
        if best.score < 500 {
            continue;
        }
        out.push(TemplateMatch {
            template_id: c.id.clone(),
            score: best.score,
            band: best.band,
            ambiguous: false,
            best,
        });
    }
    out.sort_by(|a, b| {
        Reverse(a.score)
            .cmp(&Reverse(b.score))
            .then(
                a.best
                    .missing_required
                    .len()
                    .cmp(&b.best.missing_required.len()),
            )
            .then(Reverse(a.best.columns.len()).cmp(&Reverse(b.best.columns.len())))
            .then(a.template_id.as_bytes().cmp(b.template_id.as_bytes()))
    });
    if let [a, b, ..] = out.as_mut_slice()
        && a.score.abs_diff(b.score) < AMBIGUITY_MARGIN
    {
        a.ambiguous = true;
        b.ambiguous = true;
    }
    Ok(out)
}
