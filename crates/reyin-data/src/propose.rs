//! Proposals: matching a table's columns to a template's variables, alone or
//! through saved presets (spec C1-040 to C1-055, F2-022 to F2-029, F2-050 to
//! F2-058).
//!
//! Matching is local, deterministic and stateless; nothing is applied: a
//! proposal is data the user confirms (C1-042). The stages are exact, alias,
//! normalised, compact and synonym; the fuzzy stage is deferred (RR-30).
//!
//! **Work bound.** One profile of the table, then at most
//! `columns x variables` name comparisons (O(1) each: hashed alias and synonym
//! lookups) and a type fit only for pairs whose name matched, each fit cached
//! per column; the [`Budget`](crate::Budget) is checked per column and per
//! binding.
//!
//! **No guessing.** A `Secret`, `Qr` or `Counter` variable is never bound here
//! (C1-045); no locale is ever chosen (a column whose cells are valid only in
//! an undeclared locale is reported with reason `locale-required`); an
//! ambiguous resolution is unresolved, never a guess; no proposal writes the
//! `auto` locale.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use reyin_model::label::{VariableDecl, VariableKind};
use serde::Serialize;

use crate::budget::{Budget, BudgetClock};
use crate::error::DataError;
use crate::fit::{Conformer, Fit};
use crate::locale::LocaleTag;
use crate::mapping::{
    ColumnBinding, ColumnMapping, ColumnResolver, MappingPreset, ResolveStage, Unresolved,
    has_header, variables_digest,
};
use crate::normalize::Normalized;
use crate::profile::{InferOptions, InferredType, TableProfile};
use crate::score::{Band, HeaderForms, MatchBand, Names, Reason, final_score, score};
use crate::synonyms::{self, synonym_table_version};
use crate::table::{HeaderMode, LimitKind, Table};

/// Most variables a template may declare for matching.
pub const MAX_VARIABLES: usize = 512;
/// Most presets considered in one call (F2-043).
pub const MAX_PRESETS: usize = 1000;
/// Margin that a pre-selected match needs over its competitors (C1-042).
pub const PRESELECT_MARGIN: u16 = 100;
/// Two proposals closer than this are ambiguous (F2-057).
pub const AMBIGUITY_MARGIN: u16 = 50;

/// Options of [`propose`].
///
/// ```
/// use reyin_data::ProposeOptions;
/// let o = ProposeOptions::default();
/// assert!(o.locale.is_none()); // none declared (RR-08)
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ProposeOptions {
    /// The file's default locale; `None` means none declared.
    pub locale: Option<LocaleTag>,
    /// The id of the candidate template; a preset for another id is capped (F2-055).
    /// `None` means no template check: callers that rank templates must set it.
    pub template_id: Option<String>,
    /// Headers marked "not needed" by the caller (merged with a preset's).
    pub ignore: Vec<String>,
    /// Extra aliases per variable key for the `New` proposal (F2-022).
    pub extra_aliases: BTreeMap<String, Vec<String>>,
    /// Rows sampled for type conformance (default 10,000).
    pub sample_rows: usize,
    /// Cancellation and wall time (C1-092).
    pub budget: Budget,
}

impl Default for ProposeOptions {
    fn default() -> Self {
        Self {
            locale: None,
            template_id: None,
            ignore: Vec::new(),
            extra_aliases: BTreeMap::new(),
            sample_rows: 10_000,
            budget: Budget::default(),
        }
    }
}

/// What a proposal is made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum ProposalTarget {
    /// A saved preset, by id.
    Preset(String),
    /// Header similarity alone (F2-051).
    New,
}

/// The best competitor of a match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RunnerUp {
    /// The competing variable key.
    pub key: String,
    /// The competing column.
    pub column: usize,
    /// Its score.
    pub score: u16,
}

/// One column assigned to one variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ColumnMatch {
    /// The variable key.
    pub key: String,
    /// The column index.
    pub column: usize,
    /// The column's final header.
    pub header: String,
    /// The name score (for a preset binding, the resolution score).
    pub name_score: u16,
    /// Type conformance in milli.
    pub type_conformance: u16,
    /// The final column score (F2-028).
    pub score: u16,
    /// Why, in the order of F2-027.
    pub reasons: Vec<Reason>,
    /// The band.
    pub band: MatchBand,
    /// Always false for an assigned match; incompatible pairs are never assigned.
    pub incompatible: bool,
    /// Whether the match may be pre-selected: `Confident` with a margin of at
    /// least 100 over its competitors (C1-042). Nothing is applied by itself.
    pub preselected: bool,
    /// The best competitor, if any.
    pub runner_up: Option<RunnerUp>,
}

/// A column with no binding.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct UnmappedColumn {
    /// The column index.
    pub column: usize,
    /// The final header.
    pub header: String,
    /// The inferred type.
    pub inferred: InferredType,
    /// `copies-like` for a copies count column (F2-033).
    pub reasons: Vec<Reason>,
    /// A variable whose name matched this column but whose type did not fit,
    /// with the `type-incompatible` reason (R-18).
    pub blocked_key: Option<String>,
    /// Always `None` in v1 (variable proposals are deferred, RR-30).
    pub suggested_decl: Option<VariableDecl>,
}

/// A binding of a preset that could not be used on this table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct UnresolvedBinding {
    /// The variable key.
    pub key: String,
    /// `header-missing`, `header-ambiguous`, `key-missing`, `type-incompatible`, ...
    pub reason: Reason,
}

/// A warning on a proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Warning {
    /// Stable code, for example `W-PRESET-SKIPPED` (C1-055).
    pub code: &'static str,
    /// The preset concerned.
    pub preset_id: Option<String>,
}

/// A proposed mapping with its score and report.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Proposal {
    /// Preset or new.
    pub target: ProposalTarget,
    /// The proposed bindings, rewritten to the columns of this file (C1-049).
    pub mapping: ColumnMapping,
    /// Template score 0 to 1000 (F2-051, F2-053).
    pub score: u16,
    /// The band.
    pub band: Band,
    /// The assigned columns, in column order.
    pub columns: Vec<ColumnMatch>,
    /// Columns with no binding and not ignored.
    pub unmapped_columns: Vec<UnmappedColumn>,
    /// Required variables without a binding and without a default.
    pub missing_required: Vec<String>,
    /// Preset bindings that could not be used.
    pub unresolved: Vec<UnresolvedBinding>,
    /// Proposal-level reasons: `signature-exact`, `signature-set`,
    /// `other-template`, `template-changed`.
    pub reasons: Vec<Reason>,
    /// Warnings.
    pub warnings: Vec<Warning>,
    /// True when a match has a competitor within 100 (C1-042) or the best two
    /// proposals differ by less than 50 (F2-057): nothing may be the default.
    pub ambiguous: bool,
    /// Version of the synonym table used (C1-053).
    pub synonym_table_version: String,
}

fn check_decls(decls: &[VariableDecl]) -> Result<(), DataError> {
    if decls.len() > MAX_VARIABLES {
        return Err(DataError::TooLarge {
            what: LimitKind::Columns,
            limit: MAX_VARIABLES as u64,
            format: None,
            row_no: None,
        });
    }
    Ok(())
}

/// The one profile of a table that proposals and template ranking share.
pub(crate) fn profile_for(table: &Table, opts: &ProposeOptions) -> Result<TableProfile, DataError> {
    let infer = InferOptions {
        sample_rows: opts.sample_rows,
        include_samples: false,
        budget: opts.budget.clone(),
        ..InferOptions::default()
    };
    table.profile(&infer)
}

struct Var<'a> {
    decl: &'a VariableDecl,
    names: Names,
    weight: u64,
    /// Counter is not mappable at all (F2-050).
    mappable: bool,
    /// Counter, Qr and Secret are never bound by a proposal (C1-045).
    proposable: bool,
}

struct Ctx<'a> {
    table: &'a Table,
    vars: Vec<Var<'a>>,
    forms: Vec<HeaderForms>,
    resolver: ColumnResolver,
    conformer: Conformer<'a>,
    inferred: Vec<InferredType>,
    fingerprint: String,
    digest: String,
    clock: BudgetClock,
    header: bool,
    copies: Option<usize>,
}

/// A name match whose data did not fit: key, conformance, final score, identifier column.
type Blocked = (String, u16, u16, bool);

struct Draft {
    matches: Vec<ColumnMatch>,
    bindings: Vec<ColumnBinding>,
    unresolved: Vec<UnresolvedBinding>,
    reasons: Vec<Reason>,
    warnings: Vec<Warning>,
    ambiguous: bool,
    ignore: HashSet<String>,
    /// column -> (key, conformance) of a name match whose data did not fit.
    blocked: HashMap<usize, Blocked>,
}

fn fit_reasons(f: &Fit) -> Vec<Reason> {
    let mut r = vec![Reason::for_conformance(f.conformance)];
    if f.empty {
        // An all-empty column has conformance 500: not "partial".
        r = vec![Reason::ColumnEmpty];
    }
    if f.identifier_as_number {
        r.push(Reason::IdentifierAsNumber);
    }
    if f.locale_required {
        r.push(Reason::LocaleRequired);
    }
    r
}

fn ignore_set(lists: &[&[String]]) -> HashSet<String> {
    lists
        .iter()
        .flat_map(|l| l.iter())
        .map(|h| Normalized::new(h).spaced)
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Clone)]
struct Pair {
    col: usize,
    var: usize,
    name: u16,
    conformance: u16,
    score: u16,
    reasons: Vec<Reason>,
}

impl<'a> Ctx<'a> {
    fn new(
        table: &'a Table,
        decls: &'a [VariableDecl],
        opts: &ProposeOptions,
        profile: &TableProfile,
    ) -> Result<Self, DataError> {
        check_decls(decls)?;
        let clock = opts.budget.start();
        let width = profile.columns.len();
        let resolver = ColumnResolver::with_width(table, width);
        let forms: Vec<HeaderForms> = resolver
            .headers()
            .iter()
            .map(|h| HeaderForms::new(h))
            .collect();
        let mut seen = HashSet::new();
        let mut vars = Vec::new();
        for decl in decls {
            if !seen.insert(decl.key.as_str()) {
                continue;
            }
            let extra = opts
                .extra_aliases
                .get(&decl.key)
                .map_or(&[][..], Vec::as_slice);
            let mappable = !matches!(decl.kind, VariableKind::Counter { .. });
            vars.push(Var {
                decl,
                names: Names::new(&decl.key, &decl.label, extra),
                weight: if decl.required && decl.default.is_none() {
                    3
                } else {
                    1
                },
                mappable,
                proposable: mappable
                    && !matches!(decl.kind, VariableKind::Qr | VariableKind::Secret { .. }),
            });
        }
        let inferred: Vec<InferredType> = profile.columns.iter().map(|c| c.inferred).collect();
        let conformer = Conformer::new(
            table,
            opts.sample_rows,
            inferred.clone(),
            opts.budget.start(),
        );
        Ok(Self {
            table,
            vars,
            forms,
            resolver,
            conformer,
            inferred,
            fingerprint: profile.fingerprint.clone(),
            digest: variables_digest(decls),
            clock,
            header: has_header(table),
            copies: synonyms::table().group_by_id("copies"),
        })
    }

    fn width(&self) -> usize {
        self.resolver.width()
    }

    fn var_of(&self, key: &str) -> Option<usize> {
        self.vars.iter().position(|v| v.decl.key == key)
    }

    /// A `New` proposal from header similarity (F2-051, C1-041, C1-042).
    fn new_proposal(&mut self, opts: &ProposeOptions) -> Result<Proposal, DataError> {
        let mut candidates: Vec<Pair> = Vec::new();
        let mut blocked: HashMap<usize, Blocked> = HashMap::new();
        for col in 0..self.width() {
            self.clock.check()?;
            for vi in 0..self.vars.len() {
                if !self.vars[vi].proposable {
                    continue;
                }
                let name = score(&self.forms[col], &self.vars[vi].names);
                if name.score == 0 {
                    continue;
                }
                let kind = self.vars[vi].decl.kind.clone();
                let Some(fit) = self.conformer.fit(col, &kind, opts.locale)? else {
                    continue;
                };
                let final_ = final_score(name.score, fit.conformance);
                if fit.conformance < 500 {
                    // Diagnostic only; never assigned, never counted (F2-028).
                    let key = &self.vars[vi].decl.key;
                    let better = blocked
                        .get(&col)
                        .is_none_or(|b| final_ > b.2 || (final_ == b.2 && *key < b.0));
                    if better {
                        blocked.insert(
                            col,
                            (
                                key.clone(),
                                fit.conformance,
                                final_,
                                fit.identifier_as_number,
                            ),
                        );
                    }
                    continue;
                }
                if final_ < 500 {
                    continue;
                }
                let mut reasons = name.reasons;
                reasons.extend(fit_reasons(&fit));
                candidates.push(Pair {
                    col,
                    var: vi,
                    name: name.score,
                    conformance: fit.conformance,
                    score: final_,
                    reasons,
                });
            }
        }
        // C1-041: score, then required first, then column, then key bytes.
        candidates.sort_by(|a, b| {
            let (va, vb) = (&self.vars[a.var].decl, &self.vars[b.var].decl);
            Reverse(a.score)
                .cmp(&Reverse(b.score))
                .then(vb.required.cmp(&va.required))
                .then(a.col.cmp(&b.col))
                .then(va.key.as_bytes().cmp(vb.key.as_bytes()))
        });
        let mut col_taken = HashSet::new();
        let mut var_taken = HashSet::new();
        let mut chosen: Vec<usize> = Vec::new();
        for (i, p) in candidates.iter().enumerate() {
            if !col_taken.contains(&p.col) && !var_taken.contains(&p.var) {
                col_taken.insert(p.col);
                var_taken.insert(p.var);
                chosen.push(i);
            }
        }
        let mut ambiguous = false;
        let mut matches = Vec::new();
        let mut bindings = Vec::new();
        for &i in &chosen {
            let p = &candidates[i];
            // The strongest competitor for the same column or the same variable;
            // the list is sorted, so the first hit is the best.
            let rival = candidates
                .iter()
                .find(|q| (q.col == p.col) != (q.var == p.var));
            let margin = rival.map_or(u16::MAX, |q| p.score.saturating_sub(q.score));
            let band = MatchBand::of(p.score).unwrap_or(MatchBand::Weak);
            if rival.is_some() && margin < PRESELECT_MARGIN {
                ambiguous = true;
            }
            let key = self.vars[p.var].decl.key.clone();
            matches.push(ColumnMatch {
                key: key.clone(),
                column: p.col,
                header: self.resolver.headers()[p.col].clone(),
                name_score: p.name,
                type_conformance: p.conformance,
                score: p.score,
                reasons: p.reasons.clone(),
                band,
                incompatible: false,
                preselected: band == MatchBand::Confident
                    && margin >= PRESELECT_MARGIN
                    && !p.reasons.contains(&Reason::LocaleRequired),
                runner_up: rival.map(|q| RunnerUp {
                    key: self.vars[q.var].decl.key.clone(),
                    column: q.col,
                    score: q.score,
                }),
            });
            let column = if self.header {
                crate::mapping::ColumnRef::ByHeader(self.resolver.headers()[p.col].clone())
            } else {
                crate::mapping::ColumnRef::Index(p.col)
            };
            bindings.push(ColumnBinding::new(key, column));
        }
        matches.sort_by(|a, b| a.column.cmp(&b.column).then(a.key.cmp(&b.key)));
        bindings.sort_by_key(|b| {
            matches
                .iter()
                .position(|m| m.key == b.key)
                .unwrap_or(usize::MAX)
        });
        let draft = Draft {
            matches,
            bindings,
            unresolved: Vec::new(),
            reasons: Vec::new(),
            warnings: Vec::new(),
            ambiguous,
            ignore: ignore_set(&[&opts.ignore]),
            blocked,
        };
        Ok(self.finish(ProposalTarget::New, draft, None, false, false))
    }

    /// Score and report a draft: weights, floors, caps, missing and unmapped (F2-050 to F2-055).
    fn finish(
        &self,
        target: ProposalTarget,
        mut d: Draft,
        floor: Option<(u16, Reason)>,
        other_template: bool,
        template_changed: bool,
    ) -> Proposal {
        let score_of = |key: &str| {
            d.matches
                .iter()
                .find(|m| m.key == key)
                .map_or(0u64, |m| u64::from(m.score))
        };
        let (mut sum, mut weights) = (0u64, 0u64);
        for v in self.vars.iter().filter(|v| v.mappable) {
            sum += v.weight * score_of(&v.decl.key);
            weights += v.weight;
        }
        let mut p = sum
            .checked_div(weights)
            .map_or(0, |v| u16::try_from(v).unwrap_or(1000));
        let bound = |key: &str| d.matches.iter().find(|m| m.key == key);
        let missing: Vec<String> = self
            .vars
            .iter()
            .filter(|v| v.mappable && v.decl.required && v.decl.default.is_none())
            .filter(|v| bound(&v.decl.key).is_none())
            .map(|v| v.decl.key.clone())
            .collect();
        // Floors need every required variable resolved with conformance 800+.
        if let Some((value, reason)) = floor {
            let solid = self
                .vars
                .iter()
                .filter(|v| v.mappable && v.decl.required && v.decl.default.is_none())
                .all(|v| bound(&v.decl.key).is_some_and(|m| m.type_conformance >= 800));
            if solid {
                p = p.max(value);
                d.reasons.push(reason);
            }
        }
        if other_template {
            p = p.min(600);
            d.reasons.push(Reason::OtherTemplate);
        }
        if template_changed {
            p = p.min(850);
            d.reasons.push(Reason::TemplateChanged);
        }
        if !missing.is_empty() {
            p = p.min(700);
        }
        let mapped: HashSet<usize> = d.matches.iter().map(|m| m.column).collect();
        let unmapped_columns = (0..self.width())
            .filter(|c| !mapped.contains(c))
            .filter(|&c| !d.ignore.contains(&self.forms[c].norm.spaced))
            .map(|c| {
                let mut reasons = Vec::new();
                if self.forms[c].group.is_some() && self.forms[c].group == self.copies {
                    reasons.push(Reason::CopiesLike);
                }
                let blocked = d.blocked.get(&c);
                if let Some((_, conf, _, ident)) = blocked {
                    reasons.push(Reason::TypeIncompatible(*conf));
                    if *ident {
                        reasons.push(Reason::IdentifierAsNumber);
                    }
                }
                UnmappedColumn {
                    column: c,
                    header: self.resolver.headers()[c].clone(),
                    inferred: self.inferred.get(c).copied().unwrap_or(InferredType::Text),
                    reasons,
                    blocked_key: blocked.map(|b| b.0.clone()),
                    suggested_decl: None,
                }
            })
            .collect();
        Proposal {
            target,
            mapping: ColumnMapping::new(d.bindings),
            score: p,
            band: Band::of(p),
            columns: d.matches,
            unmapped_columns,
            missing_required: missing,
            unresolved: d.unresolved,
            reasons: d.reasons,
            warnings: d.warnings,
            ambiguous: d.ambiguous,
            synonym_table_version: synonym_table_version().to_owned(),
        }
    }

    /// A preset applied to this table (F2-052 to F2-055, C1-048, C1-049).
    fn preset_proposal(
        &mut self,
        preset: &MappingPreset,
        opts: &ProposeOptions,
        filled: &HashSet<String>,
    ) -> Result<Proposal, DataError> {
        let width = self.width();
        let absent = self.table.header_decision.value == HeaderMode::Absent;
        let mut d = Draft {
            matches: Vec::new(),
            bindings: Vec::new(),
            unresolved: Vec::new(),
            reasons: Vec::new(),
            warnings: Vec::new(),
            ambiguous: false,
            ignore: ignore_set(&[&preset.ignore, &opts.ignore]),
            blocked: HashMap::new(),
        };
        let mut seen: HashSet<&str> = HashSet::new();
        let mut taken: HashSet<usize> = HashSet::new();
        for b in &preset.mapping.bindings {
            self.clock.check()?;
            let fail = |d: &mut Draft, reason| {
                d.unresolved.push(UnresolvedBinding {
                    key: b.key.clone(),
                    reason,
                });
            };
            if !seen.insert(b.key.as_str()) {
                fail(&mut d, Reason::DuplicateKey);
                continue;
            }
            let Some(vi) = self.var_of(&b.key) else {
                fail(&mut d, Reason::KeyMissing);
                continue;
            };
            if !self.vars[vi].proposable {
                fail(&mut d, Reason::Unmappable);
                continue;
            }
            let found = match self.resolver.find(b) {
                Ok(f) => f,
                Err(Unresolved::Missing) => {
                    fail(&mut d, Reason::HeaderMissing);
                    continue;
                }
                Err(Unresolved::Ambiguous) => {
                    fail(&mut d, Reason::HeaderAmbiguous);
                    continue;
                }
            };
            let (resolution, reason) = match found.stage {
                ResolveStage::Exact => (1000, Reason::HeaderExact),
                ResolveStage::Normalized => (950, Reason::Normalized),
                ResolveStage::Alias => (960, Reason::Alias),
                _ => {
                    // F2-052: positions are for tables without a header row.
                    let sig_cols = preset.signature.as_ref().map(|s| s.columns);
                    match (absent, sig_cols) {
                        (true, Some(n)) if n == width => (800, Reason::Index),
                        (true, None) => (600, Reason::Index),
                        _ => {
                            fail(&mut d, Reason::IndexUnusable);
                            continue;
                        }
                    }
                }
            };
            // One column feeds one key in a proposal (C1-041).
            if !taken.insert(found.column) {
                fail(&mut d, Reason::ColumnShared);
                continue;
            }
            let locale = b.locale.or(preset.source.locale).or(opts.locale);
            let kind = self.vars[vi].decl.kind.clone();
            let Some(fit) = self.conformer.fit(found.column, &kind, locale)? else {
                fail(&mut d, Reason::Unmappable);
                continue;
            };
            if fit.conformance < 500 {
                d.blocked.insert(
                    found.column,
                    (b.key.clone(), fit.conformance, 0, fit.identifier_as_number),
                );
                fail(&mut d, Reason::TypeIncompatible(fit.conformance));
                continue;
            }
            let s = final_score(resolution, fit.conformance);
            let mut reasons = vec![reason];
            reasons.extend(fit_reasons(&fit));
            d.matches.push(ColumnMatch {
                key: b.key.clone(),
                column: found.column,
                header: self.resolver.headers()[found.column].clone(),
                name_score: resolution,
                type_conformance: fit.conformance,
                score: s,
                reasons,
                band: MatchBand::of(s).unwrap_or(MatchBand::Weak),
                incompatible: false,
                preselected: s >= 800,
                runner_up: None,
            });
            d.bindings
                .push(self.resolver.rewrite(b, found.column, self.header));
        }
        // Variables filled by a pack constant or prompt count as bound with
        // resolution and conformance 1000 (LP-300); they have no column.
        for v in self.vars.iter().filter(|v| v.mappable) {
            if filled.contains(&v.decl.key) && !d.matches.iter().any(|m| m.key == v.decl.key) {
                d.matches.push(ColumnMatch {
                    key: v.decl.key.clone(),
                    column: usize::MAX,
                    header: String::new(),
                    name_score: 1000,
                    type_conformance: 1000,
                    score: 1000,
                    reasons: vec![Reason::TypeConforms(1000)],
                    band: MatchBand::of(1000).unwrap_or(MatchBand::Weak),
                    incompatible: false,
                    preselected: true,
                    runner_up: None,
                });
            }
        }
        d.matches
            .sort_by(|a, b| a.column.cmp(&b.column).then(a.key.cmp(&b.key)));
        let floor = preset.signature.as_ref().and_then(|sig| {
            if sig.fingerprint == self.fingerprint {
                return Some((950, Reason::SignatureExact));
            }
            let mut mine: Vec<&str> = self.forms.iter().map(|f| f.norm.spaced.as_str()).collect();
            let mut theirs: Vec<&str> = sig.headers.iter().map(String::as_str).collect();
            mine.sort_unstable();
            theirs.sort_unstable();
            (mine.len() == theirs.len() && mine == theirs).then_some((900, Reason::SignatureSet))
        });
        let (other, changed) = match &preset.template {
            Some(t) => (
                opts.template_id.as_ref().is_some_and(|id| *id != t.id),
                t.variables_digest
                    .as_ref()
                    .is_some_and(|dg| *dg != self.digest),
            ),
            None => (false, false),
        };
        Ok(self.finish(
            ProposalTarget::Preset(preset.id.clone()),
            d,
            floor,
            other,
            changed,
        ))
    }
}

/// Propose mappings of `table` to one template's declarations: one proposal
/// per applicable preset plus one [`ProposalTarget::New`], best first
/// (C1-050).
///
/// Order: score descending, a preset before `New`, preset `updated`
/// descending, then id in byte order; proposals below 500 are dropped except
/// `New`, which is always returned. The result does not depend on the order of
/// `presets` or on columns being permuted (F2-058). A preset that fails the
/// format check (`source.format` against the table's format) is skipped with
/// `W-PRESET-SKIPPED` on the `New` proposal (C1-055). `Secret`, `Qr` and
/// `Counter` variables are never bound (C1-045).
///
/// ```
/// use reyin_data::{Format, Limits, ProposalTarget, ProposeOptions, SourceInfo, TableBuilder, propose};
/// use reyin_model::label::{VariableDecl, VariableKind};
///
/// let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
/// b.headers(["Nome", "Preço"])?;
/// b.push_text_row(2, ["Widget", "10"])?;
/// let table = b.finish();
/// let decl = |key: &str, label: &str, kind| VariableDecl {
///     key: key.into(), kind, label: label.into(), required: true, default: None,
/// };
/// let decls = [
///     decl("name", "Name", VariableKind::Text { max_len: None }),
///     decl("price", "Price", VariableKind::Number { pattern: None }),
/// ];
/// let out = propose(&table, &decls, &[], &ProposeOptions::default())?;
/// assert_eq!(out[0].target, ProposalTarget::New);
/// assert_eq!(out[0].score, 900); // two synonym matches (pt-BR), conformance 1000
/// assert!(out[0].missing_required.is_empty());
/// # Ok::<(), reyin_data::DataError>(())
/// ```
///
/// # Errors
/// `Cancelled` or `Timeout` from the budget; `E-LIMIT-COLUMNS` for more than
/// [`MAX_VARIABLES`] declarations. No partial result is returned.
pub fn propose(
    table: &Table,
    decls: &[VariableDecl],
    presets: &[MappingPreset],
    opts: &ProposeOptions,
) -> Result<Vec<Proposal>, DataError> {
    check_decls(decls)?;
    let profile = profile_for(table, opts)?;
    propose_profiled(table, decls, presets, opts, &profile)
}

/// The proposal of one preset on `table`, whatever its score (below 500 too):
/// the member score of a label pack (LP-300). Variables in `filled` count as
/// bound at 1000.
#[cfg(feature = "pack")]
pub(crate) fn score_preset(
    table: &Table,
    decls: &[VariableDecl],
    preset: &MappingPreset,
    opts: &ProposeOptions,
    profile: &TableProfile,
    filled: &HashSet<String>,
) -> Result<Proposal, DataError> {
    let mut ctx = Ctx::new(table, decls, opts, profile)?;
    ctx.preset_proposal(preset, opts, filled)
}

/// [`propose`] with a table profile computed once by the caller.
pub(crate) fn propose_profiled(
    table: &Table,
    decls: &[VariableDecl],
    presets: &[MappingPreset],
    opts: &ProposeOptions,
    profile: &TableProfile,
) -> Result<Vec<Proposal>, DataError> {
    let mut ctx = Ctx::new(table, decls, opts, profile)?;
    let mut new = ctx.new_proposal(opts)?;
    let mut sorted: Vec<&MappingPreset> = presets.iter().collect();
    sorted.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));
    let mut ranked: Vec<(Proposal, &str, &str)> = Vec::new();
    for (i, p) in sorted.iter().enumerate() {
        let conflicts = p.source.format.is_some_and(|f| f != table.source.format);
        if i >= MAX_PRESETS || conflicts || p.mapping.bindings.len() > MAX_VARIABLES {
            new.warnings.push(Warning {
                code: "W-PRESET-SKIPPED",
                preset_id: Some(p.id.clone()),
            });
            continue;
        }
        let proposal = ctx.preset_proposal(p, opts, &HashSet::new())?;
        if proposal.score >= 500 {
            ranked.push((proposal, &p.updated, &p.id));
        }
    }
    let mut all: Vec<(Proposal, Option<(&str, &str)>)> = ranked
        .into_iter()
        .map(|(p, u, i)| (p, Some((u, i))))
        .collect();
    all.push((new, None));
    all.sort_by(|a, b| {
        Reverse(a.0.score)
            .cmp(&Reverse(b.0.score))
            .then(a.1.is_none().cmp(&b.1.is_none()))
            .then_with(|| match (a.1, b.1) {
                (Some((ua, ia)), Some((ub, ib))) => ub
                    .as_bytes()
                    .cmp(ua.as_bytes())
                    .then(ia.as_bytes().cmp(ib.as_bytes())),
                _ => std::cmp::Ordering::Equal,
            })
    });
    let mut out: Vec<Proposal> = all.into_iter().map(|(p, _)| p).collect();
    mark_ambiguous(&mut out);
    Ok(out)
}

/// Flag the two best entries of a ranked list as ambiguous when their scores
/// differ by less than 50 (F2-057).
pub(crate) fn mark_ambiguous(list: &mut [Proposal]) {
    if let [a, b, ..] = list
        && a.score.abs_diff(b.score) < AMBIGUITY_MARGIN
    {
        a.ambiguous = true;
        b.ambiguous = true;
    }
}
