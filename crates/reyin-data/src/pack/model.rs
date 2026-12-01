//! The in-memory form of a label pack (LP1 section 3).

use std::collections::BTreeMap;

use crate::mapping::{ColumnBinding, ColumnRef, Signature, TemplateRef};
use crate::preset::SourceOptions;

/// Pack file format name (`format`).
pub const FORMAT_NAME: &str = "reyin-label-pack";
/// The file version this reader writes and the newest it reads.
pub const CURRENT_VERSION: u32 = 1;
/// Default file suffix.
pub const FILE_SUFFIX: &str = ".reyin-pack.json";
/// The id prefix reserved for built-in packs (LP-801).
pub const BUILTIN_PREFIX: &str = "builtin-";
/// File size limit, in bytes.
pub const MAX_PACK_BYTES: usize = 512 * 1024;
/// Members per pack.
pub const MAX_MEMBERS: usize = 16;
/// `groupBy` columns.
pub const MAX_GROUP_COLUMNS: usize = 4;
/// Distinct printer roles per pack.
pub const MAX_ROLES: usize = 8;
/// Strings in one file, in all fields.
pub const MAX_STRINGS: usize = 16_384;
/// Characters of a constant string.
pub const MAX_CONST_CHARS: usize = 256;
/// Constants per member.
pub const MAX_CONSTANTS: usize = 64;
/// Prompts per member.
pub const MAX_PROMPTS: usize = 8;
/// Bindings per member.
pub const MAX_MEMBER_BINDINGS: usize = 512;
/// Packs per store.
pub const MAX_PACKS: usize = 500;
/// Highest `copies` value.
pub const MAX_COPIES: u32 = 1000;
/// Nodes of an include condition.
pub const MAX_COND_NODES: usize = 64;
/// Depth of an include condition (the root is depth 1).
pub const MAX_COND_DEPTH: usize = 8;
/// Scalars of an `in` operand.
pub const MAX_IN_OPERANDS: usize = 64;
/// Entries of an `all` or `any` node.
pub const MAX_COND_ENTRIES: usize = 16;

/// How rows relate (section 4.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Shape {
    /// Exactly one data row.
    Record,
    /// Independent rows.
    Rows,
    /// Rows that share a group key.
    Grouped,
}

impl Shape {
    /// The file spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Rows => "rows",
            Self::Grouped => "grouped",
        }
    }
}

/// How entries are ordered in the plan (LP-205).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Order {
    /// All entries of member 1, then member 2, and so on.
    #[default]
    Member,
    /// Group by group, and inside a group member by member.
    Group,
}

/// What an invalid entry does to its group (LP-206).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum OnInvalid {
    /// An invalid entry blocks every entry of its group.
    #[default]
    SkipGroup,
    /// Valid entries print, invalid ones are reported.
    SkipEntry,
}

/// The `data` object (section 3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DataSpec {
    /// The shape.
    pub shape: Shape,
    /// The group key columns (shape `grouped` only; 1 to 4).
    pub group_by: Vec<ColumnRef>,
    /// Plan order.
    pub order: Order,
    /// Policy for invalid entries.
    pub on_invalid: OnInvalid,
}

impl DataSpec {
    /// A spec of the given shape with default order and policy.
    #[must_use]
    pub fn new(shape: Shape, group_by: Vec<ColumnRef>) -> Self {
        Self {
            shape,
            group_by,
            order: Order::default(),
            on_invalid: OnInvalid::default(),
        }
    }
}

/// How many label instances a member makes (section 4.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Repeat {
    /// One per group.
    Once,
    /// One per selected row (shapes `rows` and `record`).
    PerRow,
    /// One per line of each group (shape `grouped`).
    PerLine,
}

impl Repeat {
    /// The file spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::PerRow => "perRow",
            Self::PerLine => "perLine",
        }
    }
}

/// Where a bound value is read from (section 3.4).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scope {
    /// From the first row of the group; every row of the group must agree.
    Group,
    /// From the row itself.
    Line,
}

/// A binding of a member: the F2 binding object plus its effective scope.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemberBinding {
    /// The F2 binding.
    pub binding: ColumnBinding,
    /// The effective scope (written in the file only in shape `grouped`).
    pub scope: Scope,
}

impl MemberBinding {
    /// A binding with the given scope.
    #[must_use]
    pub fn new(binding: ColumnBinding, scope: Scope) -> Self {
        Self { binding, scope }
    }
}

/// A constant that fills a variable the data file does not supply (section 3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConstValue {
    /// Text of at most 256 characters.
    Text(String),
    /// An integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
}

/// The template a member prints (section 3.3). Same object as F2-007.
pub type MemberTemplate = TemplateRef;

/// A secret variable whose value a person types at print time (LP-810).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Prompt {
    /// The variable key.
    pub key: String,
    /// The label shown next to the prompt field (1 to 120 characters).
    pub label: String,
}

impl Prompt {
    /// A prompt.
    #[must_use]
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
        }
    }
}

/// How many prints an entry makes (section 3.6).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CopiesRule {
    /// A constant, 1 to 1000.
    Const(u32),
    /// A cell of the data.
    Column {
        /// The column.
        column: ColumnRef,
        /// Used for an empty cell (0 to 1000); `None` makes an empty cell invalid.
        default: Option<u32>,
        /// Largest accepted value (1 to 1000).
        max: u32,
    },
}

/// A comparison operator of an include condition.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CmpOp {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Greater than.
    Gt,
    /// Greater than or equal.
    Ge,
    /// Less than.
    Lt,
    /// Less than or equal.
    Le,
    /// One of a list.
    In,
    /// Substring.
    Contains,
    /// Prefix.
    StartsWith,
    /// Suffix.
    EndsWith,
}

impl CmpOp {
    /// The file spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Gt => "gt",
            Self::Ge => "ge",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::In => "in",
            Self::Contains => "contains",
            Self::StartsWith => "starts_with",
            Self::EndsWith => "ends_with",
        }
    }

    /// The operator named by `s`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "eq" => Self::Eq,
            "ne" => Self::Ne,
            "gt" => Self::Gt,
            "ge" => Self::Ge,
            "lt" => Self::Lt,
            "le" => Self::Le,
            "in" => Self::In,
            "contains" => Self::Contains,
            "starts_with" => Self::StartsWith,
            "ends_with" => Self::EndsWith,
            _ => return None,
        })
    }
}

/// A scalar operand.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scalar {
    /// Text.
    Text(String),
    /// An integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
}

/// The operand of a comparison: a scalar, or a list for `in`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operand {
    /// One scalar.
    Scalar(Scalar),
    /// At most 64 scalars (`in` only).
    List(Vec<Scalar>),
}

/// An include condition (section 3.5): the grammar of the flow condition with
/// the one path root `value` and two raw-cell leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PackCondition {
    /// All children are true (1 to 16).
    All(Vec<PackCondition>),
    /// Any child is true (1 to 16).
    Any(Vec<PackCondition>),
    /// The child is false.
    Not(Box<PackCondition>),
    /// `value.<key>` is present and not empty.
    Exists {
        /// The variable key.
        key: String,
    },
    /// A comparison of `value.<key>` with an operand.
    Compare {
        /// The operator.
        op: CmpOp,
        /// The variable key.
        key: String,
        /// The operand.
        operand: Operand,
    },
    /// The raw cell of a column is not empty.
    NonEmpty(ColumnRef),
    /// The raw cell of a column is empty.
    Empty(ColumnRef),
}

/// One label type of a pack (section 3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackMember {
    /// Id, `[a-z][a-z0-9_]{0,31}`, unique in the pack.
    pub id: String,
    /// Title shown in lists (1 to 120 characters).
    pub title: String,
    /// Weights ranking and flags a member whose data is missing.
    pub required: bool,
    /// The template, by opaque id.
    pub template: MemberTemplate,
    /// The printer role (an alias; a file never holds a printer id).
    pub printer_role: String,
    /// The repeat rule.
    pub repeat: Repeat,
    /// The include condition; `None` means always.
    pub include: Option<PackCondition>,
    /// The copies rule.
    pub copies: CopiesRule,
    /// The column bindings.
    pub columns: Vec<MemberBinding>,
    /// Secret variables asked at print time (LP-810).
    pub prompts: Vec<Prompt>,
    /// Fixed values for variables the data does not supply.
    pub constants: BTreeMap<String, ConstValue>,
}

impl PackMember {
    /// A member with every option at its default (role `default`, one copy, no
    /// bindings).
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        template_id: impl Into<String>,
        repeat: Repeat,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            required: true,
            template: TemplateRef::new(template_id, None),
            printer_role: "default".to_owned(),
            repeat,
            include: None,
            copies: CopiesRule::Const(1),
            columns: Vec::new(),
            prompts: Vec::new(),
            constants: BTreeMap::new(),
        }
    }
}

/// A label pack, in memory (LP1 section 3). `parse`, `to_bytes` and `digest` are
/// in the parser and writer modules. A pack holds no row data, secret, path,
/// URL or printer id, and nothing in it is executed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LabelPack {
    /// Id (`[a-z0-9][a-z0-9-]{0,62}`); names the file in a store.
    pub id: String,
    /// Display name (1 to 120 characters).
    pub name: String,
    /// Optional description (at most 500 characters).
    pub description: Option<String>,
    /// RFC 3339 UTC creation time.
    pub created: String,
    /// RFC 3339 UTC time of the last update; orders equal scores.
    pub updated: String,
    /// How to read the data file.
    pub source: SourceOptions,
    /// The data shape.
    pub data: DataSpec,
    /// The members, in plan order (1 to 16).
    pub members: Vec<PackMember>,
    /// The header signature of the export the pack was made for.
    pub signature: Option<Signature>,
    /// Headers marked "not needed".
    pub ignore: Vec<String>,
    /// True for the embedded built-in packs (never written by a store).
    pub builtin: bool,
}

impl LabelPack {
    /// A pack with the given id, name, data spec and members (timestamps at
    /// the epoch; set `created` and `updated`).
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        data: DataSpec,
        members: Vec<PackMember>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: None,
            created: crate::mapping::EPOCH.to_owned(),
            updated: crate::mapping::EPOCH.to_owned(),
            source: SourceOptions::default(),
            data,
            members,
            signature: None,
            ignore: Vec::new(),
            builtin: false,
        }
    }

    /// The member named `id`.
    #[must_use]
    pub fn member(&self, id: &str) -> Option<&PackMember> {
        self.members.iter().find(|m| m.id == id)
    }
}
