//! Name scores, reasons, the final column score and the bands (spec F2-021 to
//! F2-029, F2-057).
//!
//! Only the stages `exact`, `alias`, `normalized`, `compact` and `synonym`
//! exist. The `fuzzy` stage (F2-026) and the es, de and fr synonyms are
//! deferred (RR-30) and are not available here. All arithmetic is integer.

use std::collections::HashSet;
use std::fmt;

use serde::{Serialize, Serializer};

use crate::normalize::Normalized;
use crate::synonyms::table;

/// Name score of an exact key or label match (F2-023).
pub const SCORE_EXACT: u16 = 1000;
/// Name score of an alias match (F2-023).
pub const SCORE_ALIAS: u16 = 960;
/// Name score of a normalised match (F2-024).
pub const SCORE_NORMALIZED: u16 = 950;
/// Name score of a compact match (F2-024).
pub const SCORE_COMPACT: u16 = 940;
/// Name score of a synonym match (F2-025).
pub const SCORE_SYNONYM: u16 = 900;

/// A stable reason code (F2-027, C1 `Reason`).
///
/// ```
/// use reyin_data::Reason;
/// assert_eq!(Reason::Synonym("price".into()).to_string(), "synonym:price");
/// assert_eq!(Reason::TypePartial(600).to_string(), "type-partial:600");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// Header equals the key byte for byte.
    ExactKey,
    /// Header equals the label byte for byte.
    ExactLabel,
    /// Spaced form equals an alias.
    Alias,
    /// Spaced forms are equal.
    Normalized,
    /// Compact forms are equal.
    Compact,
    /// Both names are in the synonym group with this id.
    Synonym(String),
    /// A preset binding resolved by the header text, byte for byte.
    HeaderExact,
    /// A preset binding resolved by position.
    Index,
    /// Every sampled cell converts (1000 milli).
    TypeConforms(u16),
    /// Some sampled cells convert (500 to 999 milli).
    TypePartial(u16),
    /// Fewer than half of the sampled cells convert.
    TypeIncompatible(u16),
    /// The column has no non-empty sampled cell.
    ColumnEmpty,
    /// Some cells are valid only in a locale that is not declared.
    LocaleRequired,
    /// An identifier column against a number variable.
    IdentifierAsNumber,
    /// The column looks like a copies count (a batch option, not a variable).
    CopiesLike,
    /// The header is empty after normalisation.
    EmptyHeader,
    /// The preset signature fingerprint equals the table's (F2-054).
    SignatureExact,
    /// The preset signature has the same headers in another order (F2-054).
    SignatureSet,
    /// The preset belongs to another template (F2-055).
    OtherTemplate,
    /// The template's variables changed since the preset was saved (F2-055).
    TemplateChanged,
    /// No column matches the binding.
    HeaderMissing,
    /// Several columns match the binding at the same stage.
    HeaderAmbiguous,
    /// The binding's key is not a variable of the template.
    KeyMissing,
    /// The variable is never bound automatically (Counter, Qr, Secret).
    Unmappable,
    /// The key is bound twice in the preset.
    DuplicateKey,
    /// Another binding of the preset already uses the column.
    ColumnShared,
    /// An index binding cannot be used on this table (F2-052).
    IndexUnusable,
}

impl Reason {
    /// The type reason for a conformance value (F2-027).
    #[must_use]
    pub fn for_conformance(conformance: u16) -> Self {
        if conformance >= 1000 {
            Self::TypeConforms(conformance)
        } else if conformance >= 500 {
            Self::TypePartial(conformance)
        } else {
            Self::TypeIncompatible(conformance)
        }
    }

    /// The stable code string.
    #[must_use]
    pub fn code(&self) -> String {
        match self {
            Self::ExactKey => "exact-key".into(),
            Self::ExactLabel => "exact-label".into(),
            Self::Alias => "alias".into(),
            Self::Normalized => "normalized".into(),
            Self::Compact => "compact".into(),
            Self::Synonym(g) => format!("synonym:{g}"),
            Self::HeaderExact => "header-exact".into(),
            Self::Index => "index".into(),
            Self::TypeConforms(m) => format!("type-conforms:{m}"),
            Self::TypePartial(m) => format!("type-partial:{m}"),
            Self::TypeIncompatible(m) => format!("type-incompatible:{m}"),
            Self::ColumnEmpty => "column-empty".into(),
            Self::LocaleRequired => "locale-required".into(),
            Self::IdentifierAsNumber => "identifier-as-number".into(),
            Self::CopiesLike => "copies-like".into(),
            Self::EmptyHeader => "empty-header".into(),
            Self::SignatureExact => "signature-exact".into(),
            Self::SignatureSet => "signature-set".into(),
            Self::OtherTemplate => "other-template".into(),
            Self::TemplateChanged => "template-changed".into(),
            Self::HeaderMissing => "header-missing".into(),
            Self::HeaderAmbiguous => "header-ambiguous".into(),
            Self::KeyMissing => "key-missing".into(),
            Self::Unmappable => "unmappable".into(),
            Self::DuplicateKey => "duplicate-key".into(),
            Self::ColumnShared => "column-shared".into(),
            Self::IndexUnusable => "index-unusable".into(),
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code())
    }
}

impl Serialize for Reason {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.code())
    }
}

/// The band of a column match (F2-029).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum MatchBand {
    /// 800 to 1000.
    Confident,
    /// 600 to 799.
    Suggested,
    /// 500 to 599 (below 500 a pair is not a candidate).
    Weak,
}

impl MatchBand {
    /// The band of a score; `None` below 500.
    ///
    /// ```
    /// use reyin_data::MatchBand;
    /// assert_eq!(MatchBand::of(800), Some(MatchBand::Confident));
    /// assert_eq!(MatchBand::of(799), Some(MatchBand::Suggested));
    /// assert_eq!(MatchBand::of(500), Some(MatchBand::Weak));
    /// assert_eq!(MatchBand::of(499), None);
    /// ```
    #[must_use]
    pub const fn of(score: u16) -> Option<Self> {
        match score {
            800.. => Some(Self::Confident),
            600..=799 => Some(Self::Suggested),
            500..=599 => Some(Self::Weak),
            _ => None,
        }
    }
}

/// The band of a proposal (F2-057).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Band {
    /// 900 to 1000.
    Strong,
    /// 700 to 899.
    Likely,
    /// Below 700.
    Weak,
}

impl Band {
    /// The band of a proposal score.
    ///
    /// ```
    /// use reyin_data::Band;
    /// assert_eq!(Band::of(900), Band::Strong);
    /// assert_eq!(Band::of(899), Band::Likely);
    /// assert_eq!(Band::of(699), Band::Weak);
    /// ```
    #[must_use]
    pub const fn of(score: u16) -> Self {
        match score {
            900.. => Self::Strong,
            700..=899 => Self::Likely,
            _ => Self::Weak,
        }
    }
}

/// A name score with its reasons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameScore {
    /// 0 to 1000.
    pub score: u16,
    /// The stage reasons that reached the maximum, in the order of F2-027.
    pub reasons: Vec<Reason>,
}

/// A table header in comparison forms.
pub(crate) struct HeaderForms {
    pub raw: String,
    pub norm: Normalized,
    pub group: Option<usize>,
}

impl HeaderForms {
    pub fn new(raw: &str) -> Self {
        let norm = Normalized::new(raw);
        let group = table().group_of(&norm.spaced);
        Self {
            raw: raw.to_owned(),
            norm,
            group,
        }
    }
}

/// The name sources of one variable (F2-022).
pub(crate) struct Names {
    key: String,
    key_n: Normalized,
    label: String,
    label_n: Normalized,
    aliases: HashSet<String>,
    key_group: Option<usize>,
    label_group: Option<usize>,
}

/// Most aliases considered per variable (F2 section 2.2).
const MAX_ALIASES: usize = 64;

impl Names {
    pub fn new<S: AsRef<str>>(key: &str, label: &str, aliases: &[S]) -> Self {
        let key_n = Normalized::new(key);
        let label_n = Normalized::new(label);
        let t = table();
        Self {
            key_group: t.group_of(&key_n.spaced),
            label_group: t.group_of(&label_n.spaced),
            key: key.to_owned(),
            label: label.to_owned(),
            key_n,
            label_n,
            aliases: aliases
                .iter()
                .take(MAX_ALIASES)
                .map(|a| Normalized::new(a.as_ref()).spaced)
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }
}

pub(crate) fn score(h: &HeaderForms, n: &Names) -> NameScore {
    if h.norm.is_empty() {
        return NameScore {
            score: 0,
            reasons: vec![Reason::EmptyHeader],
        };
    }
    let mut found: Vec<(u16, Reason)> = Vec::with_capacity(4);
    if h.raw == n.key {
        found.push((SCORE_EXACT, Reason::ExactKey));
    }
    if h.raw == n.label {
        found.push((SCORE_EXACT, Reason::ExactLabel));
    }
    if n.aliases.contains(&h.norm.spaced) {
        found.push((SCORE_ALIAS, Reason::Alias));
    }
    let spaced_eq = |s: &Normalized| !s.is_empty() && s.spaced == h.norm.spaced;
    if spaced_eq(&n.key_n) || spaced_eq(&n.label_n) {
        found.push((SCORE_NORMALIZED, Reason::Normalized));
    }
    let compact_eq =
        |s: &Normalized| !s.is_empty() && s.compact == h.norm.compact && s.spaced != h.norm.spaced;
    if compact_eq(&n.key_n) || compact_eq(&n.label_n) {
        found.push((SCORE_COMPACT, Reason::Compact));
    }
    if let Some(g) = h.group
        && (n.key_group == Some(g) || n.label_group == Some(g))
    {
        found.push((SCORE_SYNONYM, Reason::Synonym(table().id(g).to_owned())));
    }
    let best = found.iter().map(|(s, _)| *s).max().unwrap_or(0);
    NameScore {
        score: best,
        reasons: found
            .into_iter()
            .filter(|(s, _)| *s == best)
            .map(|(_, r)| r)
            .collect(),
    }
}

/// The name score of `header` against a variable's `key`, `label` and aliases
/// (F2-022 to F2-025): the maximum over the stages and sources.
///
/// ```
/// use reyin_data::{Reason, name_score};
/// let s = name_score("Preço", "price", "Price", &[]);
/// assert_eq!(s.score, 900);
/// assert_eq!(s.reasons, [Reason::Synonym("price".into())]);
/// assert_eq!(name_score("Título", "name", "Name", &["Titulo"]).score, 960);
/// assert_eq!(name_score("", "name", "Name", &[]).score, 0);
/// ```
#[must_use]
pub fn name_score(header: &str, key: &str, label: &str, aliases: &[&str]) -> NameScore {
    score(&HeaderForms::new(header), &Names::new(key, label, aliases))
}

/// The final column score (F2-028): `name * (500 + conformance / 2) / 1000`,
/// integer division at each step. A conformance below 500 makes the pair
/// incompatible; the value is then only a diagnostic.
///
/// ```
/// use reyin_data::final_score;
/// assert_eq!(final_score(1000, 600), 800);
/// assert_eq!(final_score(950, 999), 949);
/// assert_eq!(final_score(900, 0), 450);
/// ```
#[must_use]
pub fn final_score(name_score: u16, conformance: u16) -> u16 {
    let c = u32::from(conformance.min(1000));
    let v = u32::from(name_score.min(1000)) * (500 + c / 2) / 1000;
    u16::try_from(v).unwrap_or(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_and_synonym_reasons() {
        // S-18: the compact stage wins over the synonym stage.
        let s = name_score("zip code", "zipcode", "Zip", &[]);
        assert_eq!(s.score, 940);
        assert_eq!(s.reasons, [Reason::Compact]);
    }

    #[test]
    fn equal_stages_list_every_reason_in_order() {
        let s = name_score("price", "price", "price", &[]);
        assert_eq!(s.reasons, [Reason::ExactKey, Reason::ExactLabel]);
    }

    #[test]
    fn digits_must_agree() {
        assert_eq!(
            name_score("Address 1", "address_2", "Address 2", &[]).score,
            0
        );
    }
}
