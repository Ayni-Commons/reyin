//! Step 2 of the batch job: choose a template (mockup P-20).
//!
//! The host ranks the editor library's templates against the file that was read and returns a
//! [`TemplateRanking`]: the matches, best first, each with how many of its variables found a
//! column, plus the saved mapping that recognised the file, if one did. This module decides what
//! the screen shows and what is selected for the person.
//!
//! **The margin rule.** A template is pre-selected only when it is a strong match (a fit of 90
//! percent or more) and no other template is within [`AMBIGUITY_MARGIN`] points of it. Close
//! matches pre-select nothing: Reyin never guesses between templates that fit about equally well.
//! The equality of the margin with the engine's own is asserted by a test of the desktop host.
//!
//! **Mockup states built** (numbers of P-20): 1 strong match, 2 several close matches, 3 no match,
//! 4 saved mapping recognised, 5 saved mapping made for a different file shape, 6 no templates, and
//! 8 odd names (any state with hostile text: it is shown as text). **Left out:** 7, "new variables
//! from this file", because creating variables from a file is deferred (UI plan section 6);
//! the "create from this file" buttons of states 3 and 6 are left out with it.
//!
//! Applying a saved mapping is an explicit act of step 3; here a saved mapping is only
//! recognised and described.

use crate::screens::text::{DisplayText, display_text};

/// Two best matches closer than this (in score points, of 1000) are ambiguous; nothing is picked.
/// Equal to `reyin_data::AMBIGUITY_MARGIN`.
pub const AMBIGUITY_MARGIN: u16 = 50;
/// A match is strong from this score (of 1000). Equal to the lower end of `reyin_data::Band::Strong`.
pub const STRONG_SCORE: u16 = 900;
/// The most matches shown.
pub const MAX_MATCHES: usize = 100;
/// The longest template or mapping name shown, in characters.
pub const MAX_TITLE_CHARS: usize = 80;
/// The most missing variables named on one card.
pub const MAX_MISSING_SHOWN: usize = 8;

/// The numbers of the P-20 states this module builds (8 is any state with hostile text).
pub const BUILT: [u8; 7] = [1, 2, 3, 4, 5, 6, 8];
/// The states of P-20 not built, with the reason.
pub const NOT_BUILT: [(u8, &str); 1] = [(
    7,
    "new variables from this file: creating variables from a file is deferred (UI plan section 6)",
)];

/// Which match, by its position in the host's ranking. It is a number, never the library's id:
/// ids and keys on the screen are indices, so no library text reaches an attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TemplateKey(usize);

impl TemplateKey {
    /// The key of the `index`-th match.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// The position.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// What the person chose in step 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TemplateChoice {
    /// The template.
    pub key: TemplateKey,
    /// Whether the person asked to use the saved mapping that recognised the file. Nothing is
    /// applied in this step; step 3 does it.
    pub use_saved_mapping: bool,
}

/// Where a template comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateOrigin {
    /// The person's own saved label.
    Yours,
    /// A label that comes with Reyin.
    BuiltIn,
}

impl TemplateOrigin {
    /// The words on the card.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Yours => "Your template",
            Self::BuiltIn => "Built in",
        }
    }
}

/// How well a template fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitBand {
    /// 90 percent or more.
    Strong,
    /// 70 to 89 percent.
    Likely,
    /// Below 70 percent.
    Weak,
}

impl FitBand {
    /// The band of a score (of 1000).
    #[must_use]
    pub const fn of(score: u16) -> Self {
        match score {
            900.. => Self::Strong,
            700..=899 => Self::Likely,
            _ => Self::Weak,
        }
    }
}

/// How a saved mapping's file shape compares with this file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetShape {
    /// The same columns in the same order.
    SameColumns,
    /// The same columns in another order.
    SameColumnsOtherOrder,
    /// Different columns.
    Different,
}

/// A saved mapping that recognised the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetView {
    /// The mapping's name.
    pub name: DisplayText,
    /// How its file shape compares.
    pub shape: PresetShape,
    /// How many columns the mapping expects, when it says.
    pub expected_columns: Option<u32>,
    /// How many columns this file has.
    pub file_columns: u32,
}

impl PresetView {
    /// A view of a saved mapping; the name is cleaned and cut.
    #[must_use]
    pub fn new(
        name: &str,
        shape: PresetShape,
        expected_columns: Option<u32>,
        file_columns: u32,
    ) -> Self {
        Self {
            name: display_text(name, MAX_TITLE_CHARS),
            shape,
            expected_columns,
            file_columns,
        }
    }

    /// "We know this file..." for a mapping that fits as it is; `None` otherwise.
    #[must_use]
    pub fn recognised_sentence(&self) -> Option<DisplayText> {
        (self.shape == PresetShape::SameColumns).then(|| {
            display_text(
                &format!(
                    "We know this file. It has the same {} columns, in the same order, as the saved mapping {}.",
                    self.file_columns, self.name
                ),
                300,
            )
        })
    }

    /// One sentence naming the difference when the file's shape is not the mapping's; `None` when
    /// it is the same. (The side-by-side view is in the map step.)
    #[must_use]
    pub fn difference_sentence(&self) -> Option<DisplayText> {
        let text = match self.shape {
            PresetShape::SameColumns => return None,
            PresetShape::SameColumnsOtherOrder => format!(
                "The saved mapping {} has the same columns as this file, in a different order.",
                self.name
            ),
            PresetShape::Different => match self.expected_columns {
                Some(n) if n != self.file_columns => format!(
                    "The saved mapping {} expects {n} columns. This file has {}.",
                    self.name, self.file_columns
                ),
                _ => format!(
                    "The saved mapping {} was made for a file with different columns.",
                    self.name
                ),
            },
        };
        Some(display_text(&text, 300))
    }
}

/// The raw parts of a [`TemplateMatchView`] as the host reads them.
#[derive(Clone, Debug)]
pub struct MatchParts<'a> {
    /// The template's name.
    pub title: &'a str,
    /// Where it comes from.
    pub origin: TemplateOrigin,
    /// Its size, as text ("100 x 60 mm").
    pub size: &'a str,
    /// The fit score, 0 to 1000.
    pub score: u16,
    /// The engine's own ambiguity flag.
    pub ambiguous: bool,
    /// How many variables the template has.
    pub variables_total: u32,
    /// How many have a column.
    pub found: u32,
    /// The names of required variables without a column.
    pub missing: Vec<&'a str>,
    /// How many columns of the file no variable uses.
    pub unused_columns: u32,
    /// The saved mapping that recognised the file for this template, if any.
    pub preset: Option<PresetView>,
}

/// One template and how well it fits the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateMatchView {
    /// Its place in the ranking.
    pub key: TemplateKey,
    /// The name.
    pub title: DisplayText,
    /// Where it comes from.
    pub origin: TemplateOrigin,
    /// Its size.
    pub size: DisplayText,
    /// The fit score, 0 to 1000.
    pub score: u16,
    /// The band.
    pub band: FitBand,
    /// The engine's ambiguity flag.
    pub ambiguous: bool,
    /// How many variables the template has.
    pub variables_total: u32,
    /// How many have a column.
    pub found: u32,
    /// Required variables without a column (at most [`MAX_MISSING_SHOWN`] named).
    pub missing: Vec<DisplayText>,
    /// How many required variables have no column (all of them, named or not).
    pub missing_count: u32,
    /// Columns of the file that no variable uses.
    pub unused_columns: u32,
    /// The saved mapping that recognised the file, if any.
    pub preset: Option<PresetView>,
}

impl TemplateMatchView {
    /// A match at position `index`.
    #[must_use]
    pub fn new(index: usize, parts: MatchParts<'_>) -> Self {
        let missing_count = u32::try_from(parts.missing.len()).unwrap_or(u32::MAX);
        Self {
            key: TemplateKey::new(index),
            title: display_text(parts.title, MAX_TITLE_CHARS),
            origin: parts.origin,
            size: display_text(parts.size, 40),
            score: parts.score.min(1000),
            band: FitBand::of(parts.score),
            ambiguous: parts.ambiguous,
            variables_total: parts.variables_total,
            found: parts.found,
            missing: parts
                .missing
                .iter()
                .take(MAX_MISSING_SHOWN)
                .map(|m| display_text(m, 40))
                .collect(),
            missing_count,
            unused_columns: parts.unused_columns,
            preset: parts.preset,
        }
    }

    /// The fit in whole percent (96 for a score of 964).
    #[must_use]
    pub fn fit_percent(&self) -> u16 {
        self.score / 10
    }

    /// One fixed sentence about the variables.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        if self.missing_count == 0 {
            "Every variable has a column."
        } else {
            "Some variables have no column yet."
        }
    }
}

/// What the host found when it ranked the templates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateRanking {
    /// The matches, best first (at most [`MAX_MATCHES`]).
    pub matches: Vec<TemplateMatchView>,
    /// How many templates were tried (0 means the library has none that can be matched).
    pub templates_total: u32,
    /// How many saved mappings could not be read and were left out.
    pub skipped_mappings: u32,
}

impl TemplateRanking {
    /// A ranking; the list is bounded.
    #[must_use]
    pub fn new(mut matches: Vec<TemplateMatchView>, templates_total: u32, skipped: u32) -> Self {
        matches.truncate(MAX_MATCHES);
        Self {
            matches,
            templates_total,
            skipped_mappings: skipped,
        }
    }

    /// Whether the best match leads the others by at least the margin (and there is one).
    #[must_use]
    pub fn leads_by_margin(&self) -> bool {
        let mut scores: Vec<u16> = self.matches.iter().map(|m| m.score).collect();
        scores.sort_unstable_by(|a, b| b.cmp(a));
        match scores.as_slice() {
            [] => false,
            [_] => true,
            [best, second, ..] => best - second >= AMBIGUITY_MARGIN,
        }
    }

    /// The index of the match to pre-select, by the margin rule: the first match, only when it is
    /// strong, the engine did not call it ambiguous, and it leads by the margin.
    #[must_use]
    pub fn preselected(&self) -> Option<usize> {
        let first = self.matches.first()?;
        let strong = first.band == FitBand::Strong && first.score >= STRONG_SCORE;
        (strong && !first.ambiguous && self.leads_by_margin()).then_some(0)
    }
}

/// The state of step 2, by the mockup's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateState {
    /// P-20 state 6: the library has no template that can be matched.
    NoTemplates,
    /// P-20 state 3: templates exist, none fits.
    NoMatch,
    /// P-20 state 1: one strong match by a clear margin, pre-selected.
    StrongMatch,
    /// P-20 state 2: several close matches, or none clear enough; nothing pre-selected.
    CloseMatches,
    /// P-20 state 4: a saved mapping recognises the file as it is.
    SavedMappingRecognised,
    /// P-20 state 5: a saved mapping applies, but the file's shape differs.
    SavedMappingOtherShape,
}

impl TemplateState {
    /// The number of the mockup state.
    #[must_use]
    pub const fn p20_state(self) -> u8 {
        match self {
            Self::StrongMatch => 1,
            Self::CloseMatches => 2,
            Self::NoMatch => 3,
            Self::SavedMappingRecognised => 4,
            Self::SavedMappingOtherShape => 5,
            Self::NoTemplates => 6,
        }
    }
}

/// Step 2 as the screen holds it: the ranking and what is selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateStep {
    ranking: TemplateRanking,
    selected: Option<usize>,
    use_saved_mapping: bool,
}

impl TemplateStep {
    /// The step for a ranking, with the margin rule's pre-selection applied.
    #[must_use]
    pub fn new(ranking: TemplateRanking) -> Self {
        let selected = ranking.preselected();
        Self {
            ranking,
            selected,
            use_saved_mapping: false,
        }
    }

    /// The ranking.
    #[must_use]
    pub fn ranking(&self) -> &TemplateRanking {
        &self.ranking
    }

    /// The selected match's position.
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Which state of the mockup this is. A saved mapping (states 4 and 5) is judged from the
    /// selected match, so it shows whichever card the person picked, not only the pre-selected one.
    #[must_use]
    pub fn state(&self) -> TemplateState {
        if self.ranking.templates_total == 0 {
            return TemplateState::NoTemplates;
        }
        if self.ranking.matches.is_empty() {
            return TemplateState::NoMatch;
        }
        let Some(selected) = self.selected else {
            return TemplateState::CloseMatches;
        };
        match self.selected_preset().map(|p| p.shape) {
            Some(PresetShape::SameColumns) => TemplateState::SavedMappingRecognised,
            Some(_) => TemplateState::SavedMappingOtherShape,
            None if self.ranking.preselected() == Some(selected) => TemplateState::StrongMatch,
            None => TemplateState::CloseMatches,
        }
    }

    /// The saved mapping of the selected match, if it has one.
    #[must_use]
    pub fn selected_preset(&self) -> Option<&PresetView> {
        self.ranking
            .matches
            .get(self.selected?)
            .and_then(|m| m.preset.as_ref())
    }

    /// Select a match. An index outside the list is ignored. Choosing another match drops a
    /// "use the saved mapping" request, which belongs to the first.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.ranking.matches.len() {
            return false;
        }
        if self.selected != Some(index) {
            self.use_saved_mapping = false;
        }
        self.selected = Some(index);
        true
    }

    /// Select nothing ("Choose a template myself").
    pub fn clear(&mut self) {
        self.selected = None;
        self.use_saved_mapping = false;
    }

    /// Ask to use the saved mapping of the selected match (it is applied in step 3).
    pub fn use_saved_mapping(&mut self, yes: bool) {
        self.use_saved_mapping = yes && self.selected_preset().is_some();
    }

    /// Whether the saved mapping is to be used.
    #[must_use]
    pub fn uses_saved_mapping(&self) -> bool {
        self.use_saved_mapping
    }

    /// Whether Next is enabled: a template is selected.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        self.selected.is_some()
    }

    /// The choice to keep in the job.
    #[must_use]
    pub fn choice(&self) -> Option<TemplateChoice> {
        self.selected.map(|i| TemplateChoice {
            key: TemplateKey::new(i),
            use_saved_mapping: self.use_saved_mapping,
        })
    }

    /// The heading and the explanation for the states that have no list or that explain why
    /// nothing was picked (it goes once the person has picked); `None` for the states whose list speaks for itself.
    #[must_use]
    pub fn notice(&self) -> Option<(&'static str, &'static str)> {
        match self.state() {
            TemplateState::NoTemplates => Some((
                "You have no templates yet",
                "Design a label with variables first, then come back and choose it here.",
            )),
            TemplateState::NoMatch => Some((
                "No template fits",
                "None of your templates has variables that match the columns of this file. Open a different label in the editor, or add variables to one, then come back.",
            )),
            // The explanation of "nothing is picked" goes away once the person has picked.
            TemplateState::CloseMatches if self.selected.is_some() => None,
            TemplateState::CloseMatches => Some(if self.ranking.matches.len() > 1 {
                (
                    "Why nothing is picked",
                    "Several templates fit about equally well, or none fits clearly enough. Pick the one you want. We never guess between close matches.",
                )
            } else {
                (
                    "Why nothing is picked",
                    "This template does not fit clearly enough to be picked for you. Pick it if it is the one you want.",
                )
            }),
            _ => None,
        }
    }

    /// What Next says while it is disabled.
    #[must_use]
    pub fn continue_blocker(&self) -> Option<&'static str> {
        if self.can_continue() {
            None
        } else if self.ranking.matches.is_empty() {
            Some("No template to continue with")
        } else {
            Some("Pick a template to continue")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::corpus::XSS_CORPUS;

    fn m(index: usize, title: &str, score: u16, preset: Option<PresetView>) -> TemplateMatchView {
        TemplateMatchView::new(
            index,
            MatchParts {
                title,
                origin: TemplateOrigin::Yours,
                size: "100 \u{d7} 60 mm",
                score,
                ambiguous: false,
                variables_total: 7,
                found: if score >= 900 { 7 } else { 4 },
                missing: if score >= 900 {
                    vec![]
                } else {
                    vec!["Gift note"]
                },
                unused_columns: 1,
                preset,
            },
        )
    }

    fn ranking(scores: &[u16]) -> TemplateRanking {
        TemplateRanking::new(
            scores
                .iter()
                .enumerate()
                .map(|(i, s)| m(i, "Label", *s, None))
                .collect(),
            scores.len() as u32,
            0,
        )
    }

    #[test]
    fn strong_match_preselects_only_by_margin() {
        // A clear lead: picked.
        let step = TemplateStep::new(ranking(&[960, 520, 310]));
        assert_eq!(step.selected(), Some(0));
        assert_eq!(step.state(), TemplateState::StrongMatch);
        assert!(step.can_continue());
        // The second is within the margin: nothing is picked, even though the first is strong.
        let step = TemplateStep::new(ranking(&[960, 920]));
        assert_eq!(step.selected(), None);
        assert_eq!(step.state(), TemplateState::CloseMatches);
        // Exactly the margin apart: picked; one point less: not.
        assert_eq!(TemplateStep::new(ranking(&[950, 900])).selected(), Some(0));
        assert_eq!(TemplateStep::new(ranking(&[950, 901])).selected(), None);
        // A lone match that is not strong is never picked for the person.
        assert_eq!(TemplateStep::new(ranking(&[880])).selected(), None);
        assert_eq!(TemplateStep::new(ranking(&[900])).selected(), Some(0));
        // The engine's own flag is honoured as well.
        let mut flagged = ranking(&[990, 400]);
        flagged.matches[0].ambiguous = true;
        assert_eq!(TemplateStep::new(flagged).selected(), None);
        // The order of the scores in the list does not fool the rule.
        assert_eq!(
            TemplateStep::new(ranking(&[400, 990, 980])).selected(),
            None
        );
    }

    #[test]
    fn close_matches_preselect_nothing() {
        let mut step = TemplateStep::new(ranking(&[880, 860, 840]));
        assert_eq!(step.state(), TemplateState::CloseMatches);
        assert_eq!(step.selected(), None);
        assert!(!step.can_continue());
        assert_eq!(step.continue_blocker(), Some("Pick a template to continue"));
        let (heading, body) = step.notice().expect("an explanation");
        assert_eq!(heading, "Why nothing is picked");
        assert!(body.contains("never guess"));
        // Picking is the person's act; choosing again moves it, and an index out of range is ignored.
        assert!(step.select(1));
        assert_eq!(step.choice().expect("a value").key.index(), 1);
        assert!(!step.select(9));
        assert_eq!(step.selected(), Some(1));
        step.clear();
        assert_eq!(step.choice(), None);
    }

    #[test]
    fn no_templates_state() {
        let none = TemplateStep::new(TemplateRanking::new(vec![], 0, 0));
        assert_eq!(none.state(), TemplateState::NoTemplates);
        assert_eq!(none.state().p20_state(), 6);
        assert_eq!(
            none.notice().expect("a value").0,
            "You have no templates yet"
        );
        assert!(!none.can_continue());
        // Templates exist but none fits.
        let no_fit = TemplateStep::new(TemplateRanking::new(vec![], 12, 0));
        assert_eq!(no_fit.state(), TemplateState::NoMatch);
        assert_eq!(no_fit.state().p20_state(), 3);
        assert_eq!(no_fit.notice().expect("a value").0, "No template fits");
        assert_eq!(
            no_fit.continue_blocker(),
            Some("No template to continue with")
        );
    }

    #[test]
    fn saved_mapping_recognised_and_other_shape() {
        let same = PresetView::new("Weekly orders", PresetShape::SameColumns, Some(8), 8);
        let step = TemplateStep::new(TemplateRanking::new(
            vec![
                m(0, "Shipping label", 960, Some(same.clone())),
                m(1, "Gift tag", 300, None),
            ],
            2,
            0,
        ));
        assert_eq!(step.state(), TemplateState::SavedMappingRecognised);
        assert_eq!(step.state().p20_state(), 4);
        assert_eq!(
            same.recognised_sentence().expect("a value").as_str(),
            "We know this file. It has the same 8 columns, in the same order, as the saved mapping Weekly orders."
        );
        assert_eq!(same.difference_sentence(), None);
        // Nothing is applied by itself: "use the saved mapping" is the person's click.
        let mut step = step;
        assert!(!step.uses_saved_mapping());
        step.use_saved_mapping(true);
        assert!(step.uses_saved_mapping());
        assert!(step.choice().expect("a value").use_saved_mapping);
        // Moving to another template drops the request.
        step.select(1);
        assert!(!step.uses_saved_mapping());

        let other = PresetView::new("Weekly orders", PresetShape::Different, Some(8), 9);
        let step = TemplateStep::new(TemplateRanking::new(
            vec![m(0, "Shipping label", 910, Some(other.clone()))],
            1,
            0,
        ));
        assert_eq!(step.state(), TemplateState::SavedMappingOtherShape);
        assert_eq!(step.state().p20_state(), 5);
        assert_eq!(
            other.difference_sentence().expect("a value").as_str(),
            "The saved mapping Weekly orders expects 8 columns. This file has 9."
        );
        assert!(other.recognised_sentence().is_none());
        let reordered = PresetView::new("W", PresetShape::SameColumnsOtherOrder, Some(8), 8);
        assert!(
            reordered
                .difference_sentence()
                .expect("a value")
                .as_str()
                .contains("different order")
        );
        let unknown = PresetView::new("W", PresetShape::Different, None, 8);
        assert!(
            unknown
                .difference_sentence()
                .expect("a value")
                .as_str()
                .contains("different columns")
        );
    }

    #[test]
    fn the_built_and_left_out_states_cover_the_mockup() {
        let mut all: Vec<u8> = BUILT.to_vec();
        all.extend(NOT_BUILT.iter().map(|(n, _)| *n));
        all.sort_unstable();
        assert_eq!(all, (1..=8).collect::<Vec<u8>>());
    }

    #[test]
    fn texts_are_cleaned_and_lists_bounded() {
        for hostile in XSS_CORPUS {
            let view = TemplateMatchView::new(
                0,
                MatchParts {
                    title: hostile,
                    origin: TemplateOrigin::BuiltIn,
                    size: hostile,
                    score: 5000,
                    ambiguous: false,
                    variables_total: 1,
                    found: 0,
                    missing: vec![hostile; 40],
                    unused_columns: 0,
                    preset: Some(PresetView::new(hostile, PresetShape::Different, None, 1)),
                },
            );
            assert!(view.title.chars() <= MAX_TITLE_CHARS);
            assert!(view.size.chars() <= 40);
            assert_eq!(view.missing.len(), MAX_MISSING_SHOWN);
            assert_eq!(view.missing_count, 40);
            assert_eq!(view.score, 1000, "a score is bounded");
            assert!(!view.title.as_str().chars().any(char::is_control));
        }
        let many = TemplateRanking::new((0..500).map(|i| m(i, "t", 600, None)).collect(), 500, 0);
        assert_eq!(many.matches.len(), MAX_MATCHES);
        assert_eq!(m(0, "t", 964, None).fit_percent(), 96);
        assert_eq!(FitBand::of(900), FitBand::Strong);
        assert_eq!(FitBand::of(899), FitBand::Likely);
        assert_eq!(FitBand::of(699), FitBand::Weak);
    }
    #[test]
    fn a_saved_mapping_shows_for_whichever_card_is_selected() {
        let same = PresetView::new("Weekly orders", PresetShape::SameColumns, Some(4), 4);
        // Close matches: nothing is pre-selected, the recognising mapping is on the second card.
        let ranking =
            TemplateRanking::new(vec![m(0, "A", 880, None), m(1, "B", 870, Some(same))], 2, 0);
        let mut step = TemplateStep::new(ranking);
        assert_eq!(step.state(), TemplateState::CloseMatches);
        assert!(step.notice().is_some() && step.selected_preset().is_none());
        // Picking the card with the mapping brings the banner state and the toggle with it.
        step.select(1);
        assert_eq!(step.state(), TemplateState::SavedMappingRecognised);
        assert!(step.selected_preset().is_some());
        step.use_saved_mapping(true);
        assert!(step.choice().expect("a choice").use_saved_mapping);
        // The "nothing is picked" explanation is gone once something is picked.
        let mut plain = TemplateStep::new(ranking_of(&[880, 870]));
        plain.select(0);
        assert_eq!(plain.state(), TemplateState::CloseMatches);
        assert!(plain.notice().is_none());
        // Moving to the card without a mapping drops the banner state and the request.
        step.select(0);
        assert_eq!(step.state(), TemplateState::CloseMatches);
        assert!(!step.uses_saved_mapping());
        // A pre-selected strong match with a mapping of another shape is state 5, and stays 5 after
        // the person selects it again; a strong match picked by the margin rule is state 1.
        let other = PresetView::new("W", PresetShape::Different, Some(8), 9);
        let step = TemplateStep::new(TemplateRanking::new(
            vec![m(0, "A", 960, Some(other))],
            1,
            0,
        ));
        assert_eq!(step.state(), TemplateState::SavedMappingOtherShape);
        assert_eq!(
            TemplateStep::new(ranking_of(&[960, 500])).state(),
            TemplateState::StrongMatch
        );
    }

    fn ranking_of(scores: &[u16]) -> TemplateRanking {
        ranking(scores)
    }
}
