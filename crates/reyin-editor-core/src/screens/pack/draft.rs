//! The pack draft (mockup P-31 state 12): what the person types when they make or edit a
//! label pack, and the checks that run before anything is saved.
//!
//! The draft is **typed and bounded**: every field is a name, a number, a choice from a closed set or
//! a short text, and there is no free-form carrier (no JSON value, byte string, path or id). The
//! page never names a pack id, a file or a byte: the host builds the pack file from the draft with
//! the crate's own constructors, makes the id and the time stamps, and checks the result by writing
//! it out and reading it back (the strict parser is the final judge).
//!
//! * A rule for when a label prints is one of a **closed set** of plain sentences ([`RuleChoice`]):
//!   always, a column is filled or empty, or a field of the label compares with a number or a text.
//!   There is no expression, no list and no "contains".
//! * A Secret variable is offered nowhere ([`TemplateChoice::bindable`]); a pack that already asks for
//!   a key opens with those parts **locked** ([`MemberLocks`]) and the host carries them unchanged.
//! * Every check gives a [`DraftProblem`] that names a field and a code; its sentence is fixed per
//!   code and **never repeats what was typed** ([`DraftCode::sentence`]).

use crate::screens::pack::list::PackShape;
use crate::screens::text::{DisplayText, display_text};

/// Most characters of a pack name.
pub const MAX_PACK_NAME: usize = 120;
/// Most characters of a pack description.
pub const MAX_PACK_DESCRIPTION: usize = 500;
/// Most members of a pack.
pub const MAX_DRAFT_MEMBERS: usize = 16;
/// Most printer roles of a pack.
pub const MAX_DRAFT_ROLES: usize = 8;
/// Most characters of a member title.
pub const MAX_MEMBER_TITLE: usize = 120;
/// Most characters of a role name.
pub const MAX_ROLE_CHARS: usize = 32;
/// Most group columns.
pub const MAX_DRAFT_GROUP_COLUMNS: usize = 4;
/// Most column bindings of a member.
pub const MAX_DRAFT_BINDINGS: usize = 512;
/// Most constants of a member.
pub const MAX_DRAFT_CONSTANTS: usize = 64;
/// Most characters of a constant's text, of a rule's text and of a header.
pub const MAX_DRAFT_TEXT: usize = 256;
/// Most copies of a label.
pub const MAX_DRAFT_COPIES: u32 = 1000;
/// Most characters of the key of a variable.
pub const MAX_VARIABLE_KEY: usize = 64;

/// How the rows of the data relate (the choice of "Does one order or group span several rows?").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftShape {
    /// The file has one row.
    One,
    /// Each row is its own job.
    Rows,
    /// Rows with the same key belong to one job.
    Grouped,
}

impl DraftShape {
    /// The three choices, in the order the page lists them.
    pub const ALL: [Self; 3] = [Self::Rows, Self::Grouped, Self::One];

    /// The words of the choice.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "No, the file has one row",
            Self::Rows => "No, each row is its own job",
            Self::Grouped => "Yes, rows with the same key are one job",
        }
    }

    /// The pack shape the screens list it as.
    #[must_use]
    pub const fn shape(self) -> PackShape {
        match self {
            Self::One => PackShape::One,
            Self::Rows => PackShape::Rows,
            Self::Grouped => PackShape::Grouped,
        }
    }
}

/// What an invalid label does (LP-206).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidPolicy {
    /// Leave out the whole order (or group) the label belongs to.
    SkipOrder,
    /// Print the valid labels and report the others.
    PrintValid,
}

impl InvalidPolicy {
    /// Both choices.
    pub const ALL: [Self; 2] = [Self::SkipOrder, Self::PrintValid];

    /// The words of the choice.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SkipOrder => "Leave out the whole order",
            Self::PrintValid => "Print the valid labels",
        }
    }
}

/// How often a member prints (LP-004: the pairs that fit the shape).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HowOften {
    /// Once for the job.
    Once,
    /// Once for each row.
    PerRow,
    /// Once for each line of the order.
    PerLine,
}

impl HowOften {
    /// The words of the choice.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Once => "Once for the job",
            Self::PerRow => "Once for each row",
            Self::PerLine => "Once for each line of the order",
        }
    }

    /// The choices that fit `shape`, and only those.
    #[must_use]
    pub const fn allowed(shape: DraftShape) -> &'static [Self] {
        match shape {
            DraftShape::One | DraftShape::Rows => &[Self::Once, Self::PerRow],
            DraftShape::Grouped => &[Self::Once, Self::PerLine],
        }
    }

    /// Whether `self` fits `shape`.
    #[must_use]
    pub fn fits(self, shape: DraftShape) -> bool {
        Self::allowed(shape).contains(&self)
    }

    /// The choice a shape change moves to.
    #[must_use]
    pub const fn default_for(shape: DraftShape) -> Self {
        match shape {
            DraftShape::Grouped => Self::PerLine,
            _ => Self::PerRow,
        }
    }
}

/// A column of the file the person names: by its header, or by its position (counted from 0 here,
/// shown from 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnChoice {
    /// By the text of its header.
    Header(String),
    /// By its place in the row.
    Position(u32),
}

/// How a rule compares (a closed set of six).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleOp {
    /// Is equal to.
    Equals,
    /// Differs from.
    Differs,
    /// Is more than.
    MoreThan,
    /// Is at least.
    AtLeast,
    /// Is less than.
    LessThan,
    /// Is at most.
    AtMost,
}

impl RuleOp {
    /// Every operator.
    pub const ALL: [Self; 6] = [
        Self::Equals,
        Self::Differs,
        Self::MoreThan,
        Self::AtLeast,
        Self::LessThan,
        Self::AtMost,
    ];

    /// The words.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Equals => "equals",
            Self::Differs => "differs from",
            Self::MoreThan => "is more than",
            Self::AtLeast => "is at least",
            Self::LessThan => "is less than",
            Self::AtMost => "is at most",
        }
    }

    /// Whether the operator also takes a text (the others take a number only).
    #[must_use]
    pub const fn takes_text(self) -> bool {
        matches!(self, Self::Equals | Self::Differs)
    }
}

/// What a rule compares with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleValue {
    /// A whole number.
    Number(i64),
    /// A short text.
    Text(String),
}

/// When a member prints: one of a closed set of plain sentences. Nothing else can be said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleChoice {
    /// The rule of the pack this draft was opened from is more than this editor can show (a list,
    /// a combination, a text search). It is kept as it is. Only a member that came from a stored
    /// pack can have it; the host refuses it anywhere else.
    Kept,
    /// Always.
    Always,
    /// When the column is filled.
    Filled(ColumnChoice),
    /// When the column is empty.
    Empty(ColumnChoice),
    /// When a field of the label compares in this way.
    Compare {
        /// The field of the label (a variable key of its design).
        field: String,
        /// How it compares.
        op: RuleOp,
        /// With what.
        value: RuleValue,
    },
}

/// How many copies of each label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopiesChoice {
    /// A fixed number, 1 to 1000.
    Fixed(u32),
    /// A number from a column.
    FromColumn {
        /// The column.
        column: ColumnChoice,
        /// What an empty cell means (0 to 1000), if anything.
        default: Option<u32>,
        /// The most accepted (1 to 1000).
        max: u32,
    },
}

/// A template choice the host issued (a number of its list, never an id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TemplateChoiceRef(u32);

impl TemplateChoiceRef {
    /// Make a choice number. Host adapters and fakes only (scan test).
    #[must_use]
    pub const fn issue(number: u32) -> Self {
        Self(number)
    }

    /// The number.
    #[must_use]
    pub const fn number(self) -> u32 {
        self.0
    }
}

/// Which label design a member prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplatePick {
    /// Not chosen yet.
    Unchosen,
    /// One the host listed.
    Choice(TemplateChoiceRef),
    /// The design the pack names already (kept as it is; its name as the host shows it).
    Kept(DisplayText),
}

/// What kind of value a variable of a label takes, in plain words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariableWord {
    /// Text.
    Text,
    /// A number.
    Number,
    /// Yes or no.
    YesNo,
    /// A date.
    Date,
    /// A secret: asked at print time, offered nowhere else.
    Secret,
    /// Anything else the label has (a picture, a counter).
    Other,
}

impl VariableWord {
    /// The word on screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "number",
            Self::YesNo => "yes or no",
            Self::Date => "date",
            Self::Secret => "asked at print time",
            Self::Other => "other",
        }
    }
}

/// One variable of a label design the person may fill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateVariableView {
    /// The key (cleaned text; the draft uses it to bind a column).
    pub key: DisplayText,
    /// The kind, in plain words.
    pub kind: VariableWord,
}

impl TemplateVariableView {
    /// A variable from raw text.
    #[must_use]
    pub fn new(key: &str, kind: VariableWord) -> Self {
        Self {
            key: display_text(key, MAX_VARIABLE_KEY),
            kind,
        }
    }
}

/// A label design the person can choose for a member, as the host lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateChoice {
    /// The choice, a number of the host's list.
    pub choice: TemplateChoiceRef,
    /// The name (cleaned).
    pub name: DisplayText,
    /// The size, in words.
    pub size: DisplayText,
    /// The variables of the design.
    pub variables: Vec<TemplateVariableView>,
}

impl TemplateChoice {
    /// A choice from raw texts.
    #[must_use]
    pub fn new(
        choice: TemplateChoiceRef,
        name: &str,
        size: &str,
        variables: Vec<TemplateVariableView>,
    ) -> Self {
        Self {
            choice,
            name: display_text(name, 80),
            size: display_text(size, 40),
            variables,
        }
    }

    /// The variables a column or a constant may fill: **never a Secret one**.
    #[must_use]
    pub fn bindable(&self) -> Vec<&TemplateVariableView> {
        self.variables
            .iter()
            .filter(|v| v.kind != VariableWord::Secret)
            .collect()
    }

    /// The secret variables, named only as "asked at print time".
    #[must_use]
    pub fn asked_at_print_time(&self) -> usize {
        self.variables
            .iter()
            .filter(|v| v.kind == VariableWord::Secret)
            .count()
    }
}

/// A variable filled from a column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftBinding {
    /// The variable's key.
    pub variable: String,
    /// The column.
    pub column: ColumnChoice,
    /// Cut the spaces around the text.
    pub trim: bool,
}

/// What a constant is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstChoice {
    /// A short text.
    Text(String),
    /// A whole number.
    Number(i64),
    /// Yes or no.
    YesNo(bool),
}

/// A variable that gets the same value on every label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftConstant {
    /// The variable's key.
    pub variable: String,
    /// The value.
    pub value: ConstChoice,
}

/// The parts of a member that the editor shows and does not change: a pack that asks for a key at
/// print time, or fills a Secret variable from a column, opens with these counts and the host carries
/// the parts as they were.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemberLocks {
    /// Keys asked at print time.
    pub prompts: u8,
    /// Columns bound to a Secret variable.
    pub locked_columns: u8,
}

impl MemberLocks {
    /// Whether anything is locked.
    #[must_use]
    pub const fn any(self) -> bool {
        self.prompts > 0 || self.locked_columns > 0
    }
}

/// The sentence shown beside locked parts.
pub const LOCKED_SENTENCE: &str =
    "Asked at print time, never saved. These parts stay as they are; you cannot change them here.";

/// One label of the pack (a member), as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftMember {
    /// The place of this member in the pack the draft was opened from (host-checked).
    pub origin: Option<u8>,
    /// The title ("Shipping label").
    pub title: String,
    /// Whether the file must have what this label needs.
    pub required: bool,
    /// The label design.
    pub template: TemplatePick,
    /// The printer role (`[a-z][a-z0-9_]{0,31}`).
    pub role: String,
    /// How often it prints.
    pub often: HowOften,
    /// When it prints.
    pub rule: RuleChoice,
    /// How many copies.
    pub copies: CopiesChoice,
    /// Variables filled from columns.
    pub bindings: Vec<DraftBinding>,
    /// Variables with a fixed value.
    pub constants: Vec<DraftConstant>,
    /// What stays locked.
    pub locks: MemberLocks,
}

impl DraftMember {
    /// A new member with the plain defaults for `shape`.
    #[must_use]
    pub fn blank(shape: DraftShape) -> Self {
        Self {
            origin: None,
            title: String::new(),
            required: true,
            template: TemplatePick::Unchosen,
            role: "default".to_owned(),
            often: HowOften::default_for(shape),
            rule: RuleChoice::Always,
            copies: CopiesChoice::Fixed(1),
            bindings: Vec::new(),
            constants: Vec::new(),
            locks: MemberLocks::default(),
        }
    }
}

/// The pack as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackDraft {
    /// What the pack is called.
    pub name: String,
    /// A line about it.
    pub description: String,
    /// How rows relate.
    pub shape: DraftShape,
    /// The columns that name a job (grouped only; 1 to 4).
    pub group_by: Vec<ColumnChoice>,
    /// What an invalid label does.
    pub on_invalid: InvalidPolicy,
    /// The labels, in print order.
    pub members: Vec<DraftMember>,
}

impl PackDraft {
    /// An empty draft: no name, rows, one blank label.
    #[must_use]
    pub fn blank() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            shape: DraftShape::Rows,
            group_by: Vec::new(),
            on_invalid: InvalidPolicy::SkipOrder,
            members: vec![DraftMember::blank(DraftShape::Rows)],
        }
    }

    /// Change how rows relate; each member's "how often" moves to one that fits.
    pub fn set_shape(&mut self, shape: DraftShape) {
        self.shape = shape;
        if shape != DraftShape::Grouped {
            self.group_by.clear();
        }
        for member in &mut self.members {
            if !member.often.fits(shape) {
                member.often = HowOften::default_for(shape);
            }
        }
    }

    /// Add a label (refused at the limit; the answer says whether it was added).
    pub fn add_member(&mut self) -> bool {
        if self.members.len() >= MAX_DRAFT_MEMBERS {
            return false;
        }
        self.members.push(DraftMember::blank(self.shape));
        true
    }

    /// Take a label out (the last one stays: a pack has at least one).
    pub fn remove_member(&mut self, index: usize) -> bool {
        if self.members.len() <= 1 || index >= self.members.len() {
            return false;
        }
        self.members.remove(index);
        true
    }

    /// Move a label one place up (`up`) or down; the answer is its new place.
    pub fn move_member(&mut self, index: usize, up: bool) -> Option<usize> {
        let to = if up { index.checked_sub(1)? } else { index + 1 };
        if index >= self.members.len() || to >= self.members.len() {
            return None;
        }
        self.members.swap(index, to);
        Some(to)
    }

    /// The printer roles in use, each once, in order of first use.
    #[must_use]
    pub fn roles(&self) -> Vec<&str> {
        let mut roles: Vec<&str> = Vec::new();
        for m in &self.members {
            if !roles.contains(&m.role.as_str()) {
                roles.push(m.role.as_str());
            }
        }
        roles
    }
}

/// Where a problem is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftField {
    /// The pack's name.
    Name,
    /// The description.
    Description,
    /// The shape.
    Shape,
    /// The group columns.
    GroupBy,
    /// The list of labels as a whole.
    Members,
    /// The roles as a whole.
    Roles,
    /// A label (by its place) and the part of it.
    Member(u8, MemberPart),
}

/// The part of a label a problem is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberPart {
    /// Title.
    Title,
    /// Label design.
    Template,
    /// Printer role.
    Role,
    /// How often.
    Often,
    /// The rule.
    Rule,
    /// Copies.
    Copies,
    /// The columns.
    Bindings,
    /// The fixed values.
    Constants,
}

impl DraftField {
    /// The words of the place, for the problem list.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Name => "Pack name".to_owned(),
            Self::Description => "Description".to_owned(),
            Self::Shape => "Order or group".to_owned(),
            Self::GroupBy => "Group columns".to_owned(),
            Self::Members => "Labels".to_owned(),
            Self::Roles => "Printers".to_owned(),
            Self::Member(i, part) => format!(
                "Label {}: {}",
                u32::from(i) + 1,
                match part {
                    MemberPart::Title => "name",
                    MemberPart::Template => "label design",
                    MemberPart::Role => "printer",
                    MemberPart::Often => "how many",
                    MemberPart::Rule => "print it when",
                    MemberPart::Copies => "copies",
                    MemberPart::Bindings => "columns",
                    MemberPart::Constants => "fixed values",
                }
            ),
        }
    }
}

/// Why a field is not right. One fixed sentence per code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftCode {
    /// Nothing was typed.
    Empty,
    /// Longer than allowed.
    TooLong,
    /// More than allowed.
    TooMany,
    /// A character that is not allowed.
    BadCharacters,
    /// A number outside its range.
    OutOfRange,
    /// A choice that does not fit the others.
    DoesNotFit,
    /// A label design is needed.
    NeedsTemplate,
    /// The same thing twice.
    Duplicate,
    /// A column or variable that is not there.
    NotThere,
    /// A Secret variable cannot be filled here.
    SecretVariable,
    /// The text looks like key material and is never saved.
    KeyShaped,
    /// A label that prints once for the job takes fixed values only.
    OnceTakesConstants,
    /// The pack changed on disk since it was opened.
    Changed,
    /// A built-in pack is read-only.
    ReadOnly,
    /// The file would be larger than a pack file may be.
    FileTooLarge,
    /// The store holds as many packs as it may.
    PackLimit,
    /// Any other reason (a code this version does not know).
    Other,
}

impl DraftCode {
    /// Every code, for tests.
    pub const ALL: [Self; 16] = [
        Self::Empty,
        Self::TooLong,
        Self::TooMany,
        Self::BadCharacters,
        Self::OutOfRange,
        Self::DoesNotFit,
        Self::NeedsTemplate,
        Self::Duplicate,
        Self::NotThere,
        Self::SecretVariable,
        Self::KeyShaped,
        Self::OnceTakesConstants,
        Self::Changed,
        Self::ReadOnly,
        Self::FileTooLarge,
        Self::PackLimit,
    ];

    /// The sentence. It never repeats what was typed.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Empty => "This is needed.",
            Self::TooLong => "This is longer than it may be.",
            Self::TooMany => "There are more of these than a pack may have.",
            Self::BadCharacters => {
                "Use lower-case letters, digits and underscores, starting with a letter."
            }
            Self::OutOfRange => "This number is outside what is allowed.",
            Self::DoesNotFit => "This choice does not fit the others.",
            Self::NeedsTemplate => "Choose a label design.",
            Self::Duplicate => "The same thing is listed twice.",
            Self::NotThere => "This is not a column or a field of the label.",
            Self::SecretVariable => {
                "A secret field is asked when you print. It cannot be filled here."
            }
            Self::KeyShaped => "This looks like a key. A key is never saved in a pack.",
            Self::OnceTakesConstants => {
                "A label that prints once for the job takes fixed values only."
            }
            Self::Changed => "The pack changed. Open it again.",
            Self::ReadOnly => "A built-in pack cannot be changed. Duplicate it to change a copy.",
            Self::FileTooLarge => "The pack would be larger than a pack file may be.",
            Self::PackLimit => "You have as many packs as are allowed. Delete one first.",
            Self::Other => "This is not right.",
        }
    }
}

/// One thing to put right: a place and a code. It holds no text the person typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftProblem {
    /// Where.
    pub field: DraftField,
    /// Why.
    pub code: DraftCode,
}

impl DraftProblem {
    /// A problem.
    #[must_use]
    pub const fn new(field: DraftField, code: DraftCode) -> Self {
        Self { field, code }
    }

    /// The line of the problem list.
    #[must_use]
    pub fn line(self) -> String {
        format!("{}: {}", self.field.label(), self.code.sentence())
    }
}

/// The limits, one sentence each.
pub const LIMIT_SENTENCES: [(&str, &str); 7] = [
    ("members", "A pack has 1 to 16 labels."),
    ("bindings", "A label fills at most 512 fields from columns."),
    ("constants", "A label has at most 64 fixed values."),
    ("roles", "A pack uses at most 8 printers."),
    ("packs", "You can keep at most 500 packs."),
    ("file", "A pack file is at most 512 KiB."),
    ("copies", "A label prints 1 to 1000 copies."),
];

fn valid_role(role: &str) -> bool {
    let mut chars = role.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && role.chars().count() <= MAX_ROLE_CHARS
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

fn column_problem(column: &ColumnChoice) -> Option<DraftCode> {
    match column {
        ColumnChoice::Header(h) if h.trim().is_empty() => Some(DraftCode::Empty),
        ColumnChoice::Header(h) if chars(h) > MAX_DRAFT_TEXT => Some(DraftCode::TooLong),
        ColumnChoice::Header(_) => None,
        ColumnChoice::Position(p) if *p >= 512 => Some(DraftCode::OutOfRange),
        ColumnChoice::Position(_) => None,
    }
}

/// Check a draft. Pure: it reads nothing and writes nothing. `choices` is the host's list of label
/// designs (it tells which variables are secret and which are there); the host adds its own checks
/// (the stored pack, the key-material rule over every string) when it saves.
#[must_use]
pub fn check_draft(draft: &PackDraft, choices: &[TemplateChoice]) -> Vec<DraftProblem> {
    let mut found = Vec::new();
    let mut add = |field: DraftField, code: DraftCode| found.push(DraftProblem::new(field, code));
    if draft.name.trim().is_empty() {
        add(DraftField::Name, DraftCode::Empty);
    } else if chars(&draft.name) > MAX_PACK_NAME {
        add(DraftField::Name, DraftCode::TooLong);
    }
    if chars(&draft.description) > MAX_PACK_DESCRIPTION {
        add(DraftField::Description, DraftCode::TooLong);
    }
    if draft.shape == DraftShape::Grouped {
        if draft.group_by.is_empty() {
            add(DraftField::GroupBy, DraftCode::Empty);
        } else if draft.group_by.len() > MAX_DRAFT_GROUP_COLUMNS {
            add(DraftField::GroupBy, DraftCode::TooMany);
        }
        if let Some(code) = draft.group_by.iter().find_map(column_problem) {
            add(DraftField::GroupBy, code);
        }
    }
    if draft.members.is_empty() {
        add(DraftField::Members, DraftCode::Empty);
    } else if draft.members.len() > MAX_DRAFT_MEMBERS {
        add(DraftField::Members, DraftCode::TooMany);
    }
    if draft.roles().len() > MAX_DRAFT_ROLES {
        add(DraftField::Roles, DraftCode::TooMany);
    }
    for (at, member) in draft.members.iter().enumerate().take(MAX_DRAFT_MEMBERS) {
        let at = u8::try_from(at).unwrap_or(u8::MAX);
        member_problems(draft, member, at, choices, &mut found);
    }
    found
}

fn member_problems(
    draft: &PackDraft,
    member: &DraftMember,
    at: u8,
    choices: &[TemplateChoice],
    found: &mut Vec<DraftProblem>,
) {
    let mut add = |part: MemberPart, code: DraftCode| {
        found.push(DraftProblem::new(DraftField::Member(at, part), code));
    };
    if member.title.trim().is_empty() {
        add(MemberPart::Title, DraftCode::Empty);
    } else if chars(&member.title) > MAX_MEMBER_TITLE {
        add(MemberPart::Title, DraftCode::TooLong);
    }
    let design = match &member.template {
        TemplatePick::Unchosen => {
            add(MemberPart::Template, DraftCode::NeedsTemplate);
            None
        }
        TemplatePick::Choice(choice) => {
            let found_choice = choices.iter().find(|c| c.choice == *choice);
            if found_choice.is_none() {
                add(MemberPart::Template, DraftCode::NotThere);
            }
            found_choice
        }
        TemplatePick::Kept(_) => None,
    };
    if !valid_role(&member.role) {
        add(
            MemberPart::Role,
            if member.role.is_empty() {
                DraftCode::Empty
            } else {
                DraftCode::BadCharacters
            },
        );
    }
    if !member.often.fits(draft.shape) {
        add(MemberPart::Often, DraftCode::DoesNotFit);
    }
    if draft.shape == DraftShape::Rows
        && member.often == HowOften::Once
        && (!member.bindings.is_empty() || !matches!(member.copies, CopiesChoice::Fixed(_)))
    {
        add(MemberPart::Bindings, DraftCode::OnceTakesConstants);
    }
    match &member.rule {
        RuleChoice::Always => {}
        RuleChoice::Kept => {
            if member.origin.is_none() {
                add(MemberPart::Rule, DraftCode::DoesNotFit);
            }
        }
        RuleChoice::Filled(c) | RuleChoice::Empty(c) => {
            if let Some(code) = column_problem(c) {
                add(MemberPart::Rule, code);
            }
        }
        RuleChoice::Compare { field, op, value } => {
            if field.trim().is_empty() {
                add(MemberPart::Rule, DraftCode::Empty);
            } else if chars(field) > MAX_VARIABLE_KEY
                || matches!(value, RuleValue::Text(t) if chars(t) > MAX_DRAFT_TEXT)
            {
                add(MemberPart::Rule, DraftCode::TooLong);
            } else if matches!(value, RuleValue::Text(_)) && !op.takes_text() {
                add(MemberPart::Rule, DraftCode::DoesNotFit);
            } else if design.is_some_and(|d| !d.variables.iter().any(|v| v.key.as_str() == field)) {
                add(MemberPart::Rule, DraftCode::NotThere);
            }
        }
    }
    match &member.copies {
        CopiesChoice::Fixed(n) if !(1..=MAX_DRAFT_COPIES).contains(n) => {
            add(MemberPart::Copies, DraftCode::OutOfRange);
        }
        CopiesChoice::FromColumn {
            column,
            default,
            max,
        } => {
            if let Some(code) = column_problem(column) {
                add(MemberPart::Copies, code);
            } else if !(1..=MAX_DRAFT_COPIES).contains(max)
                || default.is_some_and(|d| d > MAX_DRAFT_COPIES)
            {
                add(MemberPart::Copies, DraftCode::OutOfRange);
            }
        }
        CopiesChoice::Fixed(_) => {}
    }
    binding_problems(member, design, &mut add);
}

fn binding_problems(
    member: &DraftMember,
    design: Option<&TemplateChoice>,
    add: &mut impl FnMut(MemberPart, DraftCode),
) {
    if member.bindings.len() > MAX_DRAFT_BINDINGS {
        add(MemberPart::Bindings, DraftCode::TooMany);
    }
    if member.constants.len() > MAX_DRAFT_CONSTANTS {
        add(MemberPart::Constants, DraftCode::TooMany);
    }
    let known =
        |key: &str| design.is_none_or(|d| d.variables.iter().any(|v| v.key.as_str() == key));
    let secret = |key: &str| {
        design.is_some_and(|d| {
            d.variables
                .iter()
                .any(|v| v.key.as_str() == key && v.kind == VariableWord::Secret)
        })
    };
    let mut seen: Vec<&str> = Vec::new();
    for binding in member.bindings.iter().take(MAX_DRAFT_BINDINGS) {
        if binding.variable.is_empty() {
            add(MemberPart::Bindings, DraftCode::Empty);
        } else if chars(&binding.variable) > MAX_VARIABLE_KEY {
            add(MemberPart::Bindings, DraftCode::TooLong);
        } else if secret(&binding.variable) {
            add(MemberPart::Bindings, DraftCode::SecretVariable);
        } else if !known(&binding.variable) {
            add(MemberPart::Bindings, DraftCode::NotThere);
        } else if seen.contains(&binding.variable.as_str()) {
            add(MemberPart::Bindings, DraftCode::Duplicate);
        }
        seen.push(binding.variable.as_str());
        if let Some(code) = column_problem(&binding.column) {
            add(MemberPart::Bindings, code);
        }
    }
    for constant in member.constants.iter().take(MAX_DRAFT_CONSTANTS) {
        if constant.variable.is_empty() {
            add(MemberPart::Constants, DraftCode::Empty);
        } else if chars(&constant.variable) > MAX_VARIABLE_KEY {
            add(MemberPart::Constants, DraftCode::TooLong);
        } else if secret(&constant.variable) {
            add(MemberPart::Constants, DraftCode::SecretVariable);
        } else if !known(&constant.variable) {
            add(MemberPart::Constants, DraftCode::NotThere);
        } else if seen.contains(&constant.variable.as_str()) {
            add(MemberPart::Constants, DraftCode::Duplicate);
        }
        seen.push(constant.variable.as_str());
        if matches!(&constant.value, ConstChoice::Text(t) if chars(t) > MAX_DRAFT_TEXT) {
            add(MemberPart::Constants, DraftCode::TooLong);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(n: u32) -> TemplateChoice {
        TemplateChoice::new(
            TemplateChoiceRef::issue(n),
            "Shipping",
            "100 x 150 mm",
            vec![
                TemplateVariableView::new("name", VariableWord::Text),
                TemplateVariableView::new("token", VariableWord::Secret),
            ],
        )
    }

    fn good() -> PackDraft {
        let mut d = PackDraft::blank();
        d.name = "Orders".to_owned();
        d.members[0].title = "Shipping label".to_owned();
        d.members[0].template = TemplatePick::Choice(TemplateChoiceRef::issue(1));
        d
    }

    #[test]
    fn a_good_draft_has_no_problem() {
        assert_eq!(check_draft(&good(), &[choice(1)]), Vec::new());
    }

    #[test]
    fn draft_has_no_free_form_carrier() {
        // The draft's source names no raw value, byte string, path or id field.
        let source = include_str!("draft.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or(source);
        for needle in [
            "Vec<u8>",
            "PathBuf",
            "serde_json",
            ": Value",
            "<Value>",
            "pack_id: ",
            "path: ",
        ] {
            for line in code.lines() {
                let t = line.trim_start();
                if t.starts_with("//") || t.contains("\"") {
                    continue;
                }
                assert!(!line.contains(needle), "{needle} in {line}");
            }
        }
    }

    #[test]
    fn repeat_and_shape_pairs_follow_lp004() {
        assert!(HowOften::Once.fits(DraftShape::Rows));
        assert!(HowOften::PerRow.fits(DraftShape::Rows));
        assert!(HowOften::PerRow.fits(DraftShape::One));
        assert!(!HowOften::PerLine.fits(DraftShape::Rows));
        assert!(HowOften::PerLine.fits(DraftShape::Grouped));
        assert!(HowOften::Once.fits(DraftShape::Grouped));
        assert!(!HowOften::PerRow.fits(DraftShape::Grouped));
        // Changing the shape moves every member to a pair that fits.
        let mut d = good();
        d.members[0].often = HowOften::PerRow;
        d.set_shape(DraftShape::Grouped);
        assert_eq!(d.members[0].often, HowOften::PerLine);
        d.set_shape(DraftShape::Rows);
        assert_eq!(d.members[0].often, HowOften::PerRow);
        // A pair that does not fit is a problem, not a silent change.
        d.members[0].often = HowOften::PerLine;
        let problems = check_draft(&d, &[choice(1)]);
        assert!(problems.contains(&DraftProblem::new(
            DraftField::Member(0, MemberPart::Often),
            DraftCode::DoesNotFit
        )));
        // A once member of rows takes constants only.
        d.members[0].often = HowOften::Once;
        d.members[0].bindings.push(DraftBinding {
            variable: "name".into(),
            column: ColumnChoice::Position(0),
            trim: false,
        });
        assert!(check_draft(&d, &[choice(1)]).contains(&DraftProblem::new(
            DraftField::Member(0, MemberPart::Bindings),
            DraftCode::OnceTakesConstants
        )));
    }

    #[test]
    fn rule_forms_are_the_closed_set() {
        // Six operators, all numbers; only equals and differs take a text.
        assert_eq!(RuleOp::ALL.len(), 6);
        assert_eq!(RuleOp::ALL.iter().filter(|o| o.takes_text()).count(), 2);
        let mut d = good();
        d.members[0].rule = RuleChoice::Compare {
            field: "name".into(),
            op: RuleOp::MoreThan,
            value: RuleValue::Text("x".into()),
        };
        assert!(
            check_draft(&d, &[choice(1)])
                .iter()
                .any(|p| p.code == DraftCode::DoesNotFit)
        );
        d.members[0].rule = RuleChoice::Compare {
            field: "name".into(),
            op: RuleOp::AtLeast,
            value: RuleValue::Number(3),
        };
        assert_eq!(check_draft(&d, &[choice(1)]), Vec::new());
        // The source of the rule type names no `in`, `contains` or expression.
        let source = include_str!("draft.rs");
        let rule = source
            .split("pub enum RuleOp")
            .nth(1)
            .and_then(|s| s.split("pub enum RuleValue").next())
            .expect("rule section");
        for banned in ["In,", "Contains", "StartsWith", "EndsWith", "Expr"] {
            assert!(!rule.contains(banned), "{banned}");
        }
    }

    #[test]
    fn secret_variables_are_offered_nowhere() {
        let c = choice(1);
        assert_eq!(c.bindable().len(), 1);
        assert!(c.bindable().iter().all(|v| v.kind != VariableWord::Secret));
        assert_eq!(c.asked_at_print_time(), 1);
        let mut d = good();
        d.members[0].bindings.push(DraftBinding {
            variable: "token".into(),
            column: ColumnChoice::Position(0),
            trim: false,
        });
        d.members[0].constants.push(DraftConstant {
            variable: "token".into(),
            value: ConstChoice::Text("x".into()),
        });
        let found = check_draft(&d, &[c]);
        assert!(found.contains(&DraftProblem::new(
            DraftField::Member(0, MemberPart::Bindings),
            DraftCode::SecretVariable
        )));
        assert!(found.contains(&DraftProblem::new(
            DraftField::Member(0, MemberPart::Constants),
            DraftCode::SecretVariable
        )));
    }

    #[test]
    fn draft_problems_have_fixed_sentences_and_never_echo_text() {
        let hostile = "<img src=x onerror=alert(1)>";
        let mut d = good();
        d.name = hostile.repeat(10);
        d.members[0].role = hostile.to_owned();
        d.members[0].title = hostile.repeat(10);
        d.members[0].rule = RuleChoice::Filled(ColumnChoice::Header(hostile.repeat(20)));
        let found = check_draft(&d, &[choice(1)]);
        assert!(found.len() >= 3);
        for problem in found {
            let line = problem.line();
            assert!(!line.contains("onerror"), "{line}");
            assert!(!line.contains('<'), "{line}");
        }
        // One fixed sentence per code, none empty, none alike.
        let mut all: Vec<&str> = DraftCode::ALL.iter().map(|c| c.sentence()).collect();
        assert!(all.iter().all(|s| !s.is_empty() && s.ends_with('.')));
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), DraftCode::ALL.len());
        // A code this version does not know gets the generic sentence.
        assert_eq!(DraftCode::Other.sentence(), "This is not right.");
    }

    #[test]
    fn draft_limits_have_sentences() {
        for key in [
            "members",
            "bindings",
            "constants",
            "roles",
            "packs",
            "file",
            "copies",
        ] {
            assert!(
                LIMIT_SENTENCES
                    .iter()
                    .any(|(k, s)| *k == key && s.ends_with('.')),
                "{key}"
            );
        }
        let mut d = good();
        for _ in 0..MAX_DRAFT_MEMBERS {
            d.add_member();
        }
        assert_eq!(d.members.len(), MAX_DRAFT_MEMBERS);
        assert!(!d.add_member());
        // Roles: nine different ones are one too many.
        for (i, m) in d.members.iter_mut().enumerate().take(9) {
            m.role = format!("r{i}");
        }
        assert!(
            check_draft(&d, &[choice(1)])
                .iter()
                .any(|p| p.field == DraftField::Roles && p.code == DraftCode::TooMany)
        );
    }

    #[test]
    fn members_move_and_leave_by_the_draft_alone() {
        let mut d = good();
        d.add_member();
        d.members[1].title = "Second".into();
        assert_eq!(d.move_member(1, true), Some(0));
        assert_eq!(d.members[0].title, "Second");
        assert_eq!(d.move_member(0, true), None);
        assert_eq!(d.move_member(1, false), None);
        assert!(d.remove_member(0));
        assert!(!d.remove_member(0), "the last label stays");
    }
}
