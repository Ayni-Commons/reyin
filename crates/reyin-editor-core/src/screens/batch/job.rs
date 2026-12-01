//! The batch job's steps and what the job holds between them.
//!
//! A [`BatchJob`] is small on purpose: the host handles of the file and the table, the header
//! choice, the confirmations the person has given and the template choice. It holds no cell value
//! and no path (the host keeps both), so it can be kept, compared and shown in a test freely.

use super::data_step::{DataSummary, HeaderChoice, Unsure};
use super::map_step::MappingProgress;
use super::template_step::TemplateChoice;
use crate::screens::api::{FileHandle, TableHandle};
use crate::screens::text::DisplayText;

/// The five steps of the batch job (UI plan section 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 1: pick the data file.
    Data,
    /// 2: choose the template.
    Template,
    /// 3: map columns to variables.
    Map,
    /// 4: preview.
    Preview,
    /// 5: print.
    Run,
}

impl Step {
    /// The steps in order.
    pub const ALL: [Self; 5] = [
        Self::Data,
        Self::Template,
        Self::Map,
        Self::Preview,
        Self::Run,
    ];

    /// The title on the stepper.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Data => "Data",
            Self::Template => "Template",
            Self::Map => "Columns",
            Self::Preview => "Preview",
            Self::Run => "Print",
        }
    }

    /// The step's position, from 1.
    #[must_use]
    pub const fn number(self) -> usize {
        match self {
            Self::Data => 1,
            Self::Template => 2,
            Self::Map => 3,
            Self::Preview => 4,
            Self::Run => 5,
        }
    }

    /// Whether this build has the step's screen. All five are built.
    #[must_use]
    pub const fn is_built(self) -> bool {
        true
    }

    /// The step before this one, if any (Back is always safe).
    #[must_use]
    pub const fn previous(self) -> Option<Self> {
        match self {
            Self::Data => None,
            Self::Template => Some(Self::Data),
            Self::Map => Some(Self::Template),
            Self::Preview => Some(Self::Map),
            Self::Run => Some(Self::Preview),
        }
    }

    /// The step after this one, if any.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Data => Some(Self::Template),
            Self::Template => Some(Self::Map),
            Self::Map => Some(Self::Preview),
            Self::Preview => Some(Self::Run),
            Self::Run => None,
        }
    }
}

/// The job between steps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchJob {
    file: Option<FileHandle>,
    table: Option<TableHandle>,
    file_name: Option<DisplayText>,
    header: HeaderChoice,
    header_needs_confirmation: bool,
    header_confirmed: bool,
    unsure: Option<Unsure>,
    reading_confirmed: bool,
    template: Option<TemplateChoice>,
    mapping: Option<MappingProgress>,
    plan_ready: bool,
}

impl BatchJob {
    /// Take a file that was just read. A new file invalidates everything decided about the old
    /// one: the confirmations and the template choice.
    pub fn set_loaded(&mut self, file: FileHandle, summary: &DataSummary) {
        self.file = Some(file);
        self.table = Some(summary.table);
        self.file_name = Some(summary.file_name.clone());
        self.header = summary.header;
        self.header_needs_confirmation = summary.header_needs_confirmation;
        self.header_confirmed = false;
        self.unsure = summary.unsure;
        self.reading_confirmed = false;
        self.template = None;
        self.mapping = None;
        self.plan_ready = false;
    }

    /// Forget the data (a new file is being chosen, or the workspace was left).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The picked file's handle.
    #[must_use]
    pub fn file(&self) -> Option<FileHandle> {
        self.file
    }

    /// The held table's handle.
    #[must_use]
    pub fn table(&self) -> Option<TableHandle> {
        self.table
    }

    /// The file's name.
    #[must_use]
    pub fn file_name(&self) -> Option<&DisplayText> {
        self.file_name.as_ref()
    }

    /// The header mode the data was read with (`Present` until the person chooses otherwise; a
    /// detected result is `Present` or `Absent`, never `Auto`).
    #[must_use]
    pub fn header(&self) -> HeaderChoice {
        self.header
    }

    /// Whether the person confirmed a header decision the reader made from the content.
    #[must_use]
    pub fn header_confirmed(&self) -> bool {
        self.header_confirmed
    }

    /// Whether the person checked a reading the reader was unsure about.
    #[must_use]
    pub fn reading_confirmed(&self) -> bool {
        self.reading_confirmed
    }

    /// The person confirms the header decision.
    pub fn confirm_header(&mut self) {
        self.header_confirmed = true;
    }

    /// The person has checked the sample of an uncertain reading.
    pub fn confirm_reading(&mut self) {
        self.reading_confirmed = true;
    }

    /// The template the person chose, if any.
    #[must_use]
    pub fn template(&self) -> Option<TemplateChoice> {
        self.template
    }

    /// Set or clear the template choice. Another template invalidates the mapping made for the
    /// first: the person maps the columns again.
    pub fn choose_template(&mut self, choice: Option<TemplateChoice>) {
        if self.template.map(|t| t.key) != choice.map(|t| t.key) {
            self.mapping = None;
        }
        self.template = choice;
    }

    /// What step 3 left: whether any problem still stops Next. `None` until the step has run.
    #[must_use]
    pub fn mapping(&self) -> Option<MappingProgress> {
        self.mapping
    }

    /// Step 3 reports where it stands (after every proposal and edit).
    pub fn set_mapping(&mut self, progress: Option<MappingProgress>) {
        self.mapping = progress;
    }

    /// Step 4 reports whether a plan is made and can be printed (the host holds it): Print is only
    /// reachable then.
    pub fn set_plan_ready(&mut self, ready: bool) {
        self.plan_ready = ready;
    }

    /// Whether the mapping of step 3 exists and nothing stops the preview.
    #[must_use]
    pub fn mapping_ready(&self) -> bool {
        self.mapping.is_some_and(MappingProgress::is_ready)
    }

    /// Whether the job is ready for `step`. Going back is always allowed; going on needs the
    /// decisions of the steps before. An unconfirmed automatic header decision, or a reading the
    /// reader was unsure about, blocks step 2.
    #[must_use]
    pub fn can_enter(&self, step: Step) -> bool {
        match step {
            Step::Data => true,
            Step::Template => {
                self.table.is_some()
                    && !(self.header_needs_confirmation && !self.header_confirmed)
                    && !(self.unsure.is_some() && !self.reading_confirmed)
            }
            Step::Map => self.can_enter(Step::Template) && self.template.is_some(),
            // The preview needs a mapping with no problem left; Print needs a plan.
            Step::Preview => self.can_enter(Step::Map) && self.mapping_ready(),
            Step::Run => self.can_enter(Step::Preview) && self.plan_ready,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_five_in_order_and_all_are_built() {
        // All five steps have a screen.
        let numbers: Vec<usize> = Step::ALL.iter().map(|s| s.number()).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5]);
        assert_eq!(Step::ALL.iter().filter(|s| s.is_built()).count(), 5);
        for step in Step::ALL {
            if let Some(next) = step.next() {
                assert_eq!(next.previous(), Some(step));
            }
        }
        assert_eq!(Step::Data.previous(), None);
        assert_eq!(Step::Run.next(), None);
        assert_eq!(Step::Map.title(), "Columns");
    }

    #[test]
    fn an_empty_job_can_only_enter_the_first_step() {
        let job = BatchJob::default();
        assert!(job.can_enter(Step::Data));
        for step in [Step::Template, Step::Map, Step::Preview, Step::Run] {
            assert!(!job.can_enter(step), "{step:?}");
        }
        assert_eq!(
            job.header(),
            HeaderChoice::Present,
            "the default is present"
        );
    }
}
