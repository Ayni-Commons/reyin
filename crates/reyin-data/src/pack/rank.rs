//! Ranking packs against a data file (LP1 section 6, LP-300 to LP-303).
//!
//! The member score is the F2 section 6 score of the member's own bindings
//! against the table and the member's template declarations, computed by the
//! same engine as template ranking. A variable filled by a pack constant or
//! prompt counts as bound at 1000. The pack score is the weighted mean of the
//! member scores (3 for a required member, 1 otherwise), floored by the
//! signature and capped when a required member cannot be filled or the group
//! key is missing. All arithmetic is in integers. Nothing is applied: the
//! result is data the user confirms.

use std::cmp::Reverse;
use std::collections::HashSet;

use reyin_model::label::{VariableDecl, VariableKind};

use crate::budget::Budget;
use crate::error::{DataError, MappingError};
use crate::mapping::{ColumnBinding, ColumnMapping, ColumnResolver, MappingPreset, TemplateRef};
use crate::pack::error::PackError;
use crate::pack::model::{LabelPack, MAX_PACKS, Shape};
use crate::propose::{AMBIGUITY_MARGIN, MAX_VARIABLES, ProposeOptions, profile_for, score_preset};
use crate::rank::MAX_CANDIDATES;
use crate::score::Band;
use crate::table::Table;

/// A template known to the host: its id and variable declarations.
///
/// ```
/// use reyin_data::pack::PackCandidate;
/// let c = PackCandidate::new("tpl-order-shipping", Vec::new());
/// assert_eq!(c.template_id, "tpl-order-shipping");
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PackCandidate {
    /// The template id a pack member names.
    pub template_id: String,
    /// The template's variable declarations.
    pub decls: Vec<VariableDecl>,
}

impl PackCandidate {
    /// A candidate.
    #[must_use]
    pub fn new(template_id: impl Into<String>, decls: Vec<VariableDecl>) -> Self {
        Self {
            template_id: template_id.into(),
            decls,
        }
    }
}

/// The score of one member of a pack.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemberScore {
    /// The member id.
    pub member_id: String,
    /// The F2 member score, 0 to 1000 (0 when the template is unknown here).
    pub score: u16,
    /// Required variables with no binding and no default (F2-055).
    pub missing_required: Vec<String>,
}

/// One ranked pack.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackMatch {
    /// The pack id.
    pub pack_id: String,
    /// The pack score, 0 to 1000.
    pub score: u16,
    /// `Strong` 900 to 1000, `Likely` 700 to 899, `Weak` 500 to 699 (F2-057).
    pub band: Band,
    /// True for each of the two best entries when they differ by less than 50.
    pub ambiguous: bool,
    /// One score per member, in member order.
    pub members: Vec<MemberScore>,
    /// Required members that cannot be filled from this file (reason `member-unmapped`).
    pub missing_members: Vec<String>,
    /// Pack-level reasons: `group-key-missing`, `signature-exact`, `signature-set`.
    pub reasons: Vec<&'static str>,
}

fn weight(required: bool) -> u64 {
    if required { 3 } else { 1 }
}

fn is_required_var(d: &VariableDecl) -> bool {
    d.required
        && matches!(d.default, None | Some(serde_json::Value::Null))
        && !matches!(d.kind, VariableKind::Counter { .. })
}

/// Rank `packs` against `table`, best first (LP-300 to LP-303).
///
/// Packs below 500 are omitted, so no pack is invented from a file. `presets`
/// is accepted for the shape of the API; member scores use the pack's own
/// bindings and do not consult saved mapping presets in version 1. The result
/// does not depend on the order of the packs or of the candidates.
///
/// # Errors
/// Cancellation or timeout from `budget`; `E-LIMIT-COLUMNS` for more than 256
/// candidates or 500 packs; `E-MAP-DUPLICATE-KEY` for a repeated candidate or
/// pack id (the result would depend on their order). No partial result.
pub fn rank_packs(
    table: &Table,
    packs: &[LabelPack],
    candidates: &[PackCandidate],
    _presets: &[MappingPreset],
    opts: &ProposeOptions,
    budget: &Budget,
) -> Result<Vec<PackMatch>, PackError> {
    if candidates.len() > MAX_CANDIDATES || packs.len() > MAX_PACKS {
        return Err(DataError::TooLarge {
            what: crate::table::LimitKind::Columns,
            limit: MAX_CANDIDATES as u64,
            format: None,
            row_no: None,
        }
        .into());
    }
    let mut ids = HashSet::new();
    for c in candidates {
        if c.decls.len() > MAX_VARIABLES || !ids.insert(c.template_id.as_str()) {
            return Err(DataError::Mapping(MappingError::DuplicateKey).into());
        }
    }
    let mut pack_ids = HashSet::new();
    if packs.iter().any(|p| !pack_ids.insert(p.id.as_str())) {
        return Err(DataError::Mapping(MappingError::DuplicateKey).into());
    }
    let mut o = opts.clone();
    o.budget = budget.clone();
    let clock = budget.start();
    let profile = profile_for(table, &o)?;
    let resolver = ColumnResolver::new(table);
    let mut spaced: Vec<String> = (0..resolver.width())
        .map(|i| {
            crate::normalize::spaced_form(resolver.headers().get(i).map_or("", String::as_str))
        })
        .collect();
    spaced.sort_unstable();
    let mut out: Vec<(PackMatch, &LabelPack)> = Vec::new();
    for pack in packs {
        clock.check()?;
        if pack.source.format.is_some_and(|f| f != table.source.format) {
            continue;
        }
        let mut members = Vec::with_capacity(pack.members.len());
        let mut missing_members = Vec::new();
        let (mut sum, mut weights) = (0u64, 0u64);
        let mut solid = true;
        for m in &pack.members {
            clock.check()?;
            let cand = candidates.iter().find(|c| c.template_id == m.template.id);
            let (score, missing, member_solid) = match cand {
                None => (0u16, Vec::new(), false),
                Some(c) => {
                    let mut preset = MappingPreset::new(pack.id.clone(), pack.name.clone());
                    preset.source = pack.source.clone();
                    preset.ignore = pack.ignore.clone();
                    preset.template = Some(TemplateRef::new(
                        m.template.id.clone(),
                        m.template.variables_digest.clone(),
                    ));
                    preset.mapping = ColumnMapping::new(
                        m.columns
                            .iter()
                            .map(|b| b.binding.clone())
                            .collect::<Vec<ColumnBinding>>(),
                    );
                    let mut filled: HashSet<String> = m.constants.keys().cloned().collect();
                    filled.extend(m.prompts.iter().map(|p| p.key.clone()));
                    let mut mo = o.clone();
                    mo.template_id = Some(m.template.id.clone());
                    let p = score_preset(table, &c.decls, &preset, &mo, &profile, &filled)?;
                    // Every required variable resolved with conformance of 800 or more.
                    let all_solid = c.decls.iter().filter(|d| is_required_var(d)).all(|d| {
                        p.columns
                            .iter()
                            .any(|x| x.key == d.key && x.type_conformance >= 800)
                    });
                    (p.score, p.missing_required, all_solid)
                }
            };
            if m.required {
                solid &= member_solid;
                if score < 500 || !missing.is_empty() {
                    missing_members.push(m.id.clone());
                }
            }
            sum += weight(m.required) * u64::from(score);
            weights += weight(m.required);
            members.push(MemberScore {
                member_id: m.id.clone(),
                score,
                missing_required: missing,
            });
        }
        let mut score = sum
            .checked_div(weights)
            .map_or(0, |v| u16::try_from(v).unwrap_or(1000));
        let mut reasons: Vec<&'static str> = Vec::new();
        // Signature floors (F2-054) apply when every required member is solid.
        if let Some(sig) = &pack.signature
            && solid
        {
            if sig.fingerprint == profile.fingerprint {
                score = score.max(950);
                reasons.push("signature-exact");
            } else {
                let mut theirs: Vec<&str> = sig.headers.iter().map(String::as_str).collect();
                theirs.sort_unstable();
                if theirs.len() == spaced.len()
                    && theirs.iter().zip(&spaced).all(|(a, b)| *a == b.as_str())
                {
                    score = score.max(900);
                    reasons.push("signature-set");
                }
            }
        }
        if !missing_members.is_empty() {
            score = score.min(700);
        }
        if pack.data.shape == Shape::Grouped
            && pack.data.group_by.iter().any(|c| {
                resolver
                    .resolve(&ColumnBinding::new("group", c.clone()))
                    .is_err()
            })
        {
            score = score.min(600);
            reasons.push("group-key-missing");
        }
        if score < 500 {
            continue;
        }
        out.push((
            PackMatch {
                pack_id: pack.id.clone(),
                score,
                band: Band::of(score),
                ambiguous: false,
                members,
                missing_members,
                reasons,
            },
            pack,
        ));
    }
    out.sort_by(|(a, pa), (b, pb)| {
        Reverse(a.score)
            .cmp(&Reverse(b.score))
            .then_with(|| pb.updated.as_bytes().cmp(pa.updated.as_bytes()))
            .then_with(|| pa.id.as_bytes().cmp(pb.id.as_bytes()))
    });
    let mut result: Vec<PackMatch> = out.into_iter().map(|(m, _)| m).collect();
    if let [a, b, ..] = result.as_mut_slice()
        && a.score.abs_diff(b.score) < AMBIGUITY_MARGIN
    {
        a.ambiguous = true;
        b.ambiguous = true;
    }
    Ok(result)
}
