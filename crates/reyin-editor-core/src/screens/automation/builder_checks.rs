//! The flow builder's small rules: the checks tree ("Only when"), the typed values
//! the draft keeps, the grammar of names and paths, the header names a flow file may never carry,
//! and the draft comparison shown after a newer version was saved.
//!
//! Everything here is pure. The numbers are those of the flow file format (F3) and of
//! `reyin_flow::limits`; the builder is stricter in two places on purpose (a person builds at most
//! 4 groups deep and 20 checks; the engine allows 8 levels and 64 nodes), and the tests that
//! need the engine (`reyin-flow` is a dev-dependency only) compare the pinned values.
//!
//! * A check the builder has no operator for (`in`, `starts_with`, `ends_with`, `ge`, `le`, a `not`
//!   around anything but a path test, a value of another type) is kept as [`CheckNode::Raw`], shown
//!   in words as "a check Reyin cannot edit here" and written back unchanged: a save never drops it.
//! * There is no pattern operator: the list of [`LeafOp`] is the whole offer.

use super::builder::{FlowDraft, StepBody};
use crate::screens::text::{DisplayText, display_text};
use serde_json::{Map, Value};

/// Deepest nesting of groups a person can build (the first group is level 1).
pub const MAX_CHECK_DEPTH: usize = 4;
/// Most single checks a person can build in one flow.
pub const MAX_CHECKS: usize = 20;
/// Most entries of one group (`reyin_flow::limits::MAX_CONDITION_LIST`).
pub const MAX_GROUP_ENTRIES: usize = 16;
/// The largest integer a flow file may hold (2^53 - 1).
pub const MAX_SAFE_INT: i64 = (1 << 53) - 1;

// ---- typed values --------------------------------------------------------------------------------

/// What kind of value a field holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// Text.
    Text,
    /// A whole number.
    Number,
    /// Yes or no.
    YesNo,
}

impl ValueKind {
    /// The kinds a person can choose, in order.
    pub const ALL: [Self; 3] = [Self::Text, Self::Number, Self::YesNo];

    /// The word shown for the kind.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "number",
            Self::YesNo => "yes or no",
        }
    }

    /// A fixed word for a control's value.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "number",
            Self::YesNo => "yesno",
        }
    }

    /// The kind a control value names.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.slug() == slug)
    }
}

/// A value of a check, a label field or a request query: text, a whole number or yes or no.
/// Floating-point numbers do not exist in flow files (decimals are written as text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operand {
    /// What it is.
    pub kind: ValueKind,
    /// The text as typed; for a yes or no it is `true` or `false`.
    pub text: String,
}

impl Operand {
    /// A text value.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self {
            kind: ValueKind::Text,
            text: text.to_owned(),
        }
    }

    /// The operand a JSON value stands for: a string, a whole number in the file's safe range, or a
    /// boolean. Anything else (null, a fraction, a list, an object) is not an operand.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => Some(Self::text(s)),
            Value::Bool(b) => Some(Self {
                kind: ValueKind::YesNo,
                text: b.to_string(),
            }),
            Value::Number(n) => n
                .as_i64()
                .filter(|n| n.abs() <= MAX_SAFE_INT)
                .map(|n| Self {
                    kind: ValueKind::Number,
                    text: n.to_string(),
                }),
            _ => None,
        }
    }

    /// The JSON value. A number whose text is not a whole number is written as text, so the
    /// document stays valid JSON and the checks name the problem.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self.kind {
            ValueKind::Text => Value::String(self.text.clone()),
            ValueKind::YesNo => Value::Bool(self.text == "true"),
            ValueKind::Number => match whole_number(&self.text) {
                Some(n) => Value::from(n),
                None => Value::String(self.text.clone()),
            },
        }
    }

    /// The value of a size comparison: a whole number is a number, any other text stays text (a
    /// flow file writes decimals as text).
    #[must_use]
    pub fn sized(text: &str) -> Self {
        Self {
            kind: if whole_number(text.trim()).is_some() {
                ValueKind::Number
            } else {
                ValueKind::Text
            },
            text: text.trim().to_owned(),
        }
    }

    /// Whether the text can be used where a number is needed.
    #[must_use]
    pub fn is_decimal(&self) -> bool {
        is_decimal(&self.text)
    }
}

/// A whole number in the file's safe range, from its text.
#[must_use]
pub fn whole_number(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() > 16 {
        return None;
    }
    text.parse::<i64>().ok().filter(|n| n.abs() <= MAX_SAFE_INT)
}

/// Whether `text` is a decimal: an optional minus, digits, and optionally a point and digits.
#[must_use]
pub fn is_decimal(text: &str) -> bool {
    let body = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = body
        .split_once('.')
        .map_or((body, None), |(w, f)| (w, Some(f)));
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
        && body.len() <= 40
}

/// A number the person types: kept as typed, so a half-typed or wrong entry stays on screen and
/// the checks name it. Empty means "not set".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Num(String);

impl Num {
    /// A number from the text typed.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(text.trim().to_owned())
    }

    /// A number from a value.
    #[must_use]
    pub fn from_int(n: i64) -> Self {
        Self(n.to_string())
    }

    /// Not set.
    #[must_use]
    pub const fn unset() -> Self {
        Self(String::new())
    }

    /// The text as typed.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }

    /// Whether nothing is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The whole number, if the text is one.
    #[must_use]
    pub fn get(&self) -> Option<i64> {
        whole_number(&self.0)
    }

    /// The value for the document: a number, or nothing when unset or not a number.
    #[must_use]
    pub fn to_value(&self) -> Option<Value> {
        self.get().map(Value::from)
    }

    /// Whether the entry is empty or a whole number within `range`.
    #[must_use]
    pub fn fits(&self, range: &std::ops::RangeInclusive<i64>) -> bool {
        self.is_empty() || self.get().is_some_and(|n| range.contains(&n))
    }
}

// ---- names, paths, headers -----------------------------------------------------------------------

/// The characters of a flow id or alias (`[a-z0-9-]`, not starting with a hyphen).
fn slug_ok(text: &str, max: usize) -> bool {
    let mut chars = text.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && text.chars().count() <= max
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A flow id: `[a-z0-9][a-z0-9-]{0,63}`.
#[must_use]
pub fn is_flow_slug(text: &str) -> bool {
    slug_ok(text, 64)
}

/// An alias of a connection, printer or template: `[a-z0-9][a-z0-9-]{0,39}`.
#[must_use]
pub fn is_alias(text: &str) -> bool {
    slug_ok(text, 40)
}

/// A step id: the same grammar as an alias.
#[must_use]
pub fn is_step_id(text: &str) -> bool {
    slug_ok(text, 40)
}

/// A connection kind: `[a-z0-9][a-z0-9-]{0,31}`.
#[must_use]
pub fn is_kind(text: &str) -> bool {
    slug_ok(text, 32)
}

/// A template variable key: `[a-z][a-z0-9_]{0,39}`.
#[must_use]
pub fn is_variable_key(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && text.chars().count() <= 40
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A webhook topic or poll resource: 1 to 120 characters of `[A-Za-z0-9._/:-]`.
#[must_use]
pub fn is_topic(text: &str) -> bool {
    let n = text.chars().count();
    (1..=120).contains(&n)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | ':' | '-'))
}

/// The roots a path may start with.
const ROOTS: [&str; 4] = ["trigger", "vars", "steps", "run"];
/// What a payload field path starts with.
pub const PAYLOAD_PREFIX: &str = "trigger.payload.";

/// The path a person typed, as the file writes it: a text that starts with a root of the flow
/// language is kept, any other text is a field of the incoming data.
#[must_use]
pub fn full_path(typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() {
        return String::new();
    }
    let root = typed.split('.').next().unwrap_or("");
    if typed.contains('.') && ROOTS.contains(&root) {
        typed.to_owned()
    } else {
        format!("{PAYLOAD_PREFIX}{typed}")
    }
}

/// The path as it is shown: without the prefix of the incoming data.
#[must_use]
pub fn shown_path(path: &str) -> &str {
    path.strip_prefix(PAYLOAD_PREFIX).unwrap_or(path)
}

/// Whether `path` follows the path grammar: a root, then 1 to 11 segments of `[A-Za-z0-9_-]{1,64}`.
#[must_use]
pub fn is_path(path: &str) -> bool {
    let mut segments = path.split('.');
    let Some(root) = segments.next() else {
        return false;
    };
    let rest: Vec<&str> = segments.collect();
    ROOTS.contains(&root)
        && !rest.is_empty()
        && rest.len() < 12
        && rest.iter().all(|s| {
            (1..=64).contains(&s.chars().count())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// Header names a flow file may never carry, whatever the value (`forbidden_header`).
const FORBIDDEN_HEADERS: [&str; 8] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "set-cookie",
];
/// Words that make a header or query name look like a credential (`literal_secret`).
const CREDENTIAL_WORDS: [&str; 7] = [
    "token",
    "secret",
    "key",
    "password",
    "passwd",
    "signature",
    "credential",
];

/// Why a header or query name is refused, if it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRule {
    /// The name can never be set by a flow file (`Authorization`, `Cookie`, ...).
    Forbidden,
    /// The name looks like a credential: it has no literal value in a flow file.
    LooksLikeCredential,
}

/// Which rule a header or query name falls under (case-insensitive).
#[must_use]
pub fn name_rule(name: &str) -> Option<NameRule> {
    let lower = name.trim().to_ascii_lowercase();
    if FORBIDDEN_HEADERS.contains(&lower.as_str()) {
        Some(NameRule::Forbidden)
    } else if CREDENTIAL_WORDS.iter().any(|w| lower.contains(w)) {
        Some(NameRule::LooksLikeCredential)
    } else {
        None
    }
}

/// Whether a request path is a plain path: starts with `/`, no scheme, no `//` start, no `..`, no
/// `?` or `#` or `@` (a query goes in the query list).
#[must_use]
pub fn is_plain_request_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains("://")
        && !path.contains("..")
        && !path.contains(['?', '#', '@', '\\'])
        && !path.chars().any(char::is_control)
}

/// Whether a JSON value holds a number with a fraction or an exponent (not allowed in a file).
#[must_use]
pub fn has_fraction(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_i64().is_none() && n.as_u64().is_none(),
        Value::Array(items) => items.iter().any(has_fraction),
        Value::Object(map) => map.values().any(has_fraction),
        _ => false,
    }
}

// ---- the checks tree -----------------------------------------------------------------------------

/// What a single check compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    /// `eq`.
    Is,
    /// `ne`.
    IsNot,
    /// `contains`.
    Contains,
    /// `gt`.
    MoreThan,
    /// `lt`.
    LessThan,
}

impl CompareOp {
    /// The operator the file format spells.
    #[must_use]
    pub const fn engine(self) -> &'static str {
        match self {
            Self::Is => "eq",
            Self::IsNot => "ne",
            Self::Contains => "contains",
            Self::MoreThan => "gt",
            Self::LessThan => "lt",
        }
    }

    /// The operator of a file's spelling, if the builder has it.
    #[must_use]
    pub fn from_engine(word: &str) -> Option<Self> {
        [
            Self::Is,
            Self::IsNot,
            Self::Contains,
            Self::MoreThan,
            Self::LessThan,
        ]
        .into_iter()
        .find(|op| op.engine() == word)
    }

    /// Whether the value must be a number.
    #[must_use]
    pub const fn needs_number(self) -> bool {
        matches!(self, Self::MoreThan | Self::LessThan)
    }
}

/// The seven things a single check can say, in the order the picker lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafOp {
    /// Equal to a value.
    Is,
    /// Not equal to a value.
    IsNot,
    /// Contains a text.
    Contains,
    /// Greater than a number.
    MoreThan,
    /// Less than a number.
    LessThan,
    /// Has no value.
    IsEmpty,
    /// Has a value.
    IsNotEmpty,
}

impl LeafOp {
    /// Every operator the builder offers. There is no pattern operator.
    pub const ALL: [Self; 7] = [
        Self::Is,
        Self::IsNot,
        Self::Contains,
        Self::MoreThan,
        Self::LessThan,
        Self::IsEmpty,
        Self::IsNotEmpty,
    ];

    /// The words shown.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::IsNot => "is not",
            Self::Contains => "contains",
            Self::MoreThan => "is more than",
            Self::LessThan => "is less than",
            Self::IsEmpty => "is empty",
            Self::IsNotEmpty => "is not empty",
        }
    }

    /// A fixed word for a control's value.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::IsNot => "is-not",
            Self::Contains => "contains",
            Self::MoreThan => "more-than",
            Self::LessThan => "less-than",
            Self::IsEmpty => "is-empty",
            Self::IsNotEmpty => "is-not-empty",
        }
    }

    /// The operator a control value names.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.slug() == slug)
    }

    /// Whether the check carries a value.
    #[must_use]
    pub const fn has_value(self) -> bool {
        !matches!(self, Self::IsEmpty | Self::IsNotEmpty)
    }
}

/// One node of the checks tree.
#[derive(Clone, Debug, PartialEq)]
pub enum CheckNode {
    /// "all of these" (`all`) or "any of these" (`any`).
    Group {
        /// Any of the children (otherwise all of them).
        any: bool,
        /// The entries.
        children: Vec<CheckNode>,
    },
    /// A comparison of a field with a value.
    Compare {
        /// The path, as the file writes it.
        path: String,
        /// What is compared.
        op: CompareOp,
        /// The value.
        value: Operand,
    },
    /// A test that a field has (`present`) or has no value.
    Exists {
        /// The path, as the file writes it.
        path: String,
        /// `true`: "is not empty"; `false`: "is empty" (`not` around `exists`).
        present: bool,
    },
    /// A check this version cannot edit, kept as it is.
    Raw(Value),
}

impl CheckNode {
    /// A new, empty comparison ("is" with no value).
    #[must_use]
    pub fn new_compare() -> Self {
        Self::Compare {
            path: String::new(),
            op: CompareOp::Is,
            value: Operand::text(""),
        }
    }

    /// A new group of all of its entries.
    #[must_use]
    pub const fn new_group() -> Self {
        Self::Group {
            any: false,
            children: Vec::new(),
        }
    }

    /// The node a condition of a file stands for. A condition the builder cannot edit is kept
    /// whole as [`CheckNode::Raw`].
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        Self::parse(value).unwrap_or_else(|| Self::Raw(value.clone()))
    }

    fn parse(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        if let Some(list) = map.get("all").or_else(|| map.get("any")) {
            if map.len() != 1 {
                return None;
            }
            let any = map.contains_key("any");
            let children = list
                .as_array()?
                .iter()
                .map(Self::from_value)
                .collect::<Vec<_>>();
            return Some(Self::Group { any, children });
        }
        if let Some(path) = map.get("exists") {
            return (map.len() == 1).then_some(Self::Exists {
                path: path.as_str()?.to_owned(),
                present: true,
            });
        }
        if let Some(inner) = map.get("not") {
            let inner = inner.as_object()?;
            let path = inner.get("exists")?.as_str()?;
            return (map.len() == 1 && inner.len() == 1).then(|| Self::Exists {
                path: path.to_owned(),
                present: false,
            });
        }
        let op = CompareOp::from_engine(map.get("op")?.as_str()?)?;
        let path = map.get("path")?.as_str()?.to_owned();
        let value = Operand::from_value(map.get("value")?)?;
        (map.len() == 3).then_some(Self::Compare { path, op, value })
    }

    /// The condition of the file.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            Self::Group { any, children } => {
                let key = if *any { "any" } else { "all" };
                let list = children.iter().map(Self::to_value).collect();
                let mut map = Map::new();
                map.insert(key.to_owned(), Value::Array(list));
                Value::Object(map)
            }
            Self::Compare { path, op, value } => {
                let mut map = Map::new();
                map.insert("op".to_owned(), Value::from(op.engine()));
                map.insert("path".to_owned(), Value::from(path.clone()));
                map.insert("value".to_owned(), value.to_value());
                Value::Object(map)
            }
            Self::Exists { path, present } => {
                let mut exists = Map::new();
                exists.insert("exists".to_owned(), Value::from(path.clone()));
                if *present {
                    Value::Object(exists)
                } else {
                    let mut map = Map::new();
                    map.insert("not".to_owned(), Value::Object(exists));
                    Value::Object(map)
                }
            }
            Self::Raw(value) => value.clone(),
        }
    }

    /// How many single checks the node holds (groups do not count).
    #[must_use]
    pub fn check_count(&self) -> usize {
        match self {
            Self::Group { children, .. } => children.iter().map(Self::check_count).sum(),
            _ => 1,
        }
    }

    /// How many levels of groups the node has (a single check has none).
    #[must_use]
    pub fn group_depth(&self) -> usize {
        match self {
            Self::Group { children, .. } => {
                1 + children.iter().map(Self::group_depth).max().unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// The node at `path` (child indices from this node).
    #[must_use]
    pub fn at(&self, path: &[usize]) -> Option<&Self> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Self::Group { children, .. } => children.get(*first)?.at(rest),
            _ => None,
        }
    }

    /// The node at `path`, to change.
    pub fn at_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Self::Group { children, .. } => children.get_mut(*first)?.at_mut(rest),
            _ => None,
        }
    }

    /// What a single check says now, for the picker.
    #[must_use]
    pub fn leaf_op(&self) -> Option<LeafOp> {
        Some(match self {
            Self::Compare { op, .. } => match op {
                CompareOp::Is => LeafOp::Is,
                CompareOp::IsNot => LeafOp::IsNot,
                CompareOp::Contains => LeafOp::Contains,
                CompareOp::MoreThan => LeafOp::MoreThan,
                CompareOp::LessThan => LeafOp::LessThan,
            },
            Self::Exists { present: true, .. } => LeafOp::IsNotEmpty,
            Self::Exists { present: false, .. } => LeafOp::IsEmpty,
            _ => return None,
        })
    }

    /// The field of a single check.
    #[must_use]
    pub fn field(&self) -> Option<&str> {
        match self {
            Self::Compare { path, .. } | Self::Exists { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The check in words, as a clause ("payment status is paid").
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::Group { any, children } => {
                let joiner = if *any { " or " } else { " and " };
                let parts: Vec<String> = children.iter().map(Self::sentence).collect();
                match parts.len() {
                    0 => "(nothing yet)".to_owned(),
                    1 => parts.concat(),
                    _ if children.iter().any(|c| matches!(c, Self::Group { .. })) => parts
                        .iter()
                        .map(|p| format!("({p})"))
                        .collect::<Vec<_>>()
                        .join(joiner),
                    _ => parts.join(joiner),
                }
            }
            Self::Compare { path, op, value } => {
                let field = field_words(path);
                let op = LeafOp::from_compare(*op).word();
                format!("{field} {op} {}", value.text)
            }
            Self::Exists { path, present } => {
                let word = if *present { "is not empty" } else { "is empty" };
                format!("{} {word}", field_words(path))
            }
            Self::Raw(_) => "a check Reyin cannot edit here".to_owned(),
        }
    }
}

impl LeafOp {
    /// The picker entry of a comparison.
    #[must_use]
    pub const fn from_compare(op: CompareOp) -> Self {
        match op {
            CompareOp::Is => Self::Is,
            CompareOp::IsNot => Self::IsNot,
            CompareOp::Contains => Self::Contains,
            CompareOp::MoreThan => Self::MoreThan,
            CompareOp::LessThan => Self::LessThan,
        }
    }
}

/// A field in words: the path without the prefix of the incoming data, with the separators spoken
/// as spaces ("shipping_address.city" reads "shipping address city").
#[must_use]
pub fn field_words(path: &str) -> String {
    let shown = shown_path(path);
    if shown.is_empty() {
        return "(a field)".to_owned();
    }
    shown.replace(['_', '.', '-'], " ")
}

/// Why a check could not be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckLimit {
    /// More than [`MAX_CHECKS`] single checks.
    TooManyChecks,
    /// A group deeper than [`MAX_CHECK_DEPTH`].
    TooDeep,
    /// More than [`MAX_GROUP_ENTRIES`] in one group.
    GroupFull,
    /// There is nothing at that place.
    NoSuchPlace,
}

/// The root of the checks: no checks, or one node.
pub type Checks = Option<CheckNode>;

/// Add `node` into the group at `at` (empty: the first group). With no checks yet the node starts
/// a group of all; when the first level is a single check, it is wrapped into a group first.
///
/// # Errors
///
/// The limit that stopped it; nothing changes then.
pub fn add_check(root: &mut Checks, at: &[usize], node: CheckNode) -> Result<(), CheckLimit> {
    let mut next = root.clone();
    match &mut next {
        None => {
            next = Some(CheckNode::Group {
                any: false,
                children: vec![node],
            });
        }
        Some(existing) => {
            if at.is_empty() && !matches!(existing, CheckNode::Group { .. }) {
                let first = existing.clone();
                *existing = CheckNode::Group {
                    any: false,
                    children: vec![first],
                };
            }
            match existing.at_mut(at) {
                Some(CheckNode::Group { children, .. }) => {
                    if children.len() >= MAX_GROUP_ENTRIES {
                        return Err(CheckLimit::GroupFull);
                    }
                    children.push(node);
                }
                _ => return Err(CheckLimit::NoSuchPlace),
            }
        }
    }
    let tree = next.as_ref();
    if tree.is_some_and(|t| t.check_count() > MAX_CHECKS) {
        return Err(CheckLimit::TooManyChecks);
    }
    if tree.is_some_and(|t| t.group_depth() > MAX_CHECK_DEPTH) {
        return Err(CheckLimit::TooDeep);
    }
    *root = next;
    Ok(())
}

/// Remove the node at `path`. With no entry left in the first group, there are no checks.
///
/// # Errors
///
/// [`CheckLimit::NoSuchPlace`] when nothing is at `path`.
pub fn remove_check(root: &mut Checks, path: &[usize]) -> Result<(), CheckLimit> {
    let Some((last, parent_path)) = path.split_last() else {
        return if root.take().is_some() {
            Ok(())
        } else {
            Err(CheckLimit::NoSuchPlace)
        };
    };
    let Some(CheckNode::Group { children, .. }) = root.as_mut().and_then(|r| r.at_mut(parent_path))
    else {
        return Err(CheckLimit::NoSuchPlace);
    };
    if *last >= children.len() {
        return Err(CheckLimit::NoSuchPlace);
    }
    children.remove(*last);
    if matches!(root, Some(CheckNode::Group { children, .. }) if children.is_empty()) {
        *root = None;
    }
    Ok(())
}

/// Turn a single check into what `op` says, keeping its field and, where it fits, its value.
pub fn set_leaf_op(node: &mut CheckNode, op: LeafOp) {
    let (path, old) = match node {
        CheckNode::Compare { path, value, .. } => (path.clone(), Some(value.clone())),
        CheckNode::Exists { path, .. } => (path.clone(), None),
        _ => return,
    };
    *node = match op {
        LeafOp::IsEmpty => CheckNode::Exists {
            path,
            present: false,
        },
        LeafOp::IsNotEmpty => CheckNode::Exists {
            path,
            present: true,
        },
        other => {
            let compare = match other {
                LeafOp::Is => CompareOp::Is,
                LeafOp::IsNot => CompareOp::IsNot,
                LeafOp::Contains => CompareOp::Contains,
                LeafOp::MoreThan => CompareOp::MoreThan,
                _ => CompareOp::LessThan,
            };
            let mut value = old.unwrap_or_else(|| Operand::text(""));
            if compare == CompareOp::Contains {
                value.kind = ValueKind::Text;
            } else if compare.needs_number() {
                value = Operand::sized(&value.text);
            }
            CheckNode::Compare {
                path,
                op: compare,
                value,
            }
        }
    };
}

// ---- comparing two drafts ------------------------------------------------------------------------

/// One line of the difference between two versions of a flow: what changed, in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    /// What the line is about ("Name", "Step a: Printer").
    pub label: DisplayText,
    /// Your value.
    pub mine: DisplayText,
    /// The value in the newer version.
    pub theirs: DisplayText,
}

/// The longest cell of a difference.
const DIFF_CELL_CHARS: usize = 120;

/// The most lines a difference shows.
pub const MAX_DIFF_ROWS: usize = 40;

/// What a draft says, as (what, value) pairs in words. Two drafts differ where their facts do.
fn facts(draft: &FlowDraft) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut put = |label: String, value: String| out.push((label, value));
    put("Name".to_owned(), draft.name.clone());
    put(
        "Description".to_owned(),
        draft.description.clone().unwrap_or_default(),
    );
    for (label, value) in draft.trigger.facts() {
        put(format!("Start: {label}"), value);
    }
    put(
        "Only when".to_owned(),
        draft
            .checks
            .as_ref()
            .map(CheckNode::sentence)
            .unwrap_or_default(),
    );
    put(
        "This flow's limit per run".to_owned(),
        draft.limit_per_run.text().to_owned(),
    );
    put(
        "This flow's limit per day".to_owned(),
        draft.limit_per_day.text().to_owned(),
    );
    for (index, step) in draft.steps.iter().enumerate() {
        let letter = super::issues::step_letter(index);
        let kind = match &step.body {
            StepBody::Print(_) => "print a label",
            StepBody::Batch(_) => "print a batch",
            StepBody::Http(_) => "call a web service",
            StepBody::Kept(_) => "kept as it is",
        };
        put(format!("Step {letter}"), kind.to_owned());
        for (label, value) in step.facts() {
            put(format!("Step {letter}: {label}"), value);
        }
    }
    out
}

/// The lines in which `mine` and `theirs` differ, at most [`MAX_DIFF_ROWS`]. A line only one has is
/// shown with an empty cell on the other side.
#[must_use]
pub fn draft_diff(mine: &FlowDraft, theirs: &FlowDraft) -> Vec<DiffRow> {
    let a = facts(mine);
    let b = facts(theirs);
    let mut rows = Vec::new();
    let mut labels: Vec<&String> = Vec::new();
    for (label, _) in a.iter().chain(b.iter()) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    let get = |list: &[(String, String)], label: &str| {
        list.iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    for label in labels {
        let (m, t) = (get(&a, label), get(&b, label));
        if m != t {
            rows.push(DiffRow {
                label: display_text(label, DIFF_CELL_CHARS),
                mine: display_text(&m, DIFF_CELL_CHARS),
                theirs: display_text(&t, DIFF_CELL_CHARS),
            });
            if rows.len() >= MAX_DIFF_ROWS {
                break;
            }
        }
    }
    rows
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn leaf(path: &str, value: &str) -> CheckNode {
        CheckNode::Compare {
            path: format!("trigger.payload.{path}"),
            op: CompareOp::Is,
            value: Operand::text(value),
        }
    }

    #[test]
    fn numbers_and_decimals_follow_the_file_rules() {
        assert_eq!(whole_number("12"), Some(12));
        assert_eq!(whole_number("-3"), Some(-3));
        assert_eq!(whole_number("1.5"), None);
        assert_eq!(whole_number("9007199254740992"), None);
        assert_eq!(whole_number(""), None);
        assert!(is_decimal("10.50") && is_decimal("-3") && !is_decimal("abc") && !is_decimal("1."));
        assert!(Num::new("  7 ").fits(&(1..=10)) && !Num::new("11").fits(&(1..=10)));
        assert!(Num::unset().fits(&(1..=10)), "unset is allowed");
        assert!(!Num::new("x").fits(&(1..=10)));
        // A float is not an operand; a safe integer is.
        assert_eq!(Operand::from_value(&json!(1.5)), None);
        assert_eq!(
            Operand::from_value(&json!(5)),
            Some(Operand {
                kind: ValueKind::Number,
                text: "5".into()
            })
        );
        assert_eq!(Operand::from_value(&json!(null)), None);
        assert!(has_fraction(&json!({"a": [1, 2.5]})) && !has_fraction(&json!({"a": [1, 2]})));
    }

    #[test]
    fn names_and_paths_follow_the_grammar() {
        assert!(is_flow_slug("print-label-1") && !is_flow_slug("-x") && !is_flow_slug("A"));
        assert!(is_flow_slug(&"a".repeat(64)) && !is_flow_slug(&"a".repeat(65)));
        assert!(is_alias("shop") && !is_alias(&"a".repeat(41)) && !is_alias("a_b"));
        assert!(
            is_variable_key("order_name") && !is_variable_key("Order") && !is_variable_key("1a")
        );
        assert!(is_topic("orders/paid") && !is_topic("") && !is_topic("a b"));
        assert_eq!(full_path("order.id"), "trigger.payload.order.id");
        assert_eq!(full_path("vars.x"), "vars.x");
        assert_eq!(full_path("steps.a.output.id"), "steps.a.output.id");
        assert_eq!(shown_path("trigger.payload.order.id"), "order.id");
        assert!(is_path("trigger.payload.order.id") && !is_path("trigger") && !is_path("x.y"));
        assert!(!is_path("trigger.payload.a b"));
        assert!(is_plain_request_path("/orders/1/notes"));
        for bad in [
            "orders", "//x", "/a/../b", "/a?b=1", "http://x", "/a#b", "/a@b",
        ] {
            assert!(!is_plain_request_path(bad), "{bad}");
        }
    }

    #[test]
    fn credential_names_are_recognised() {
        for name in [
            "Authorization",
            "authorization",
            "Proxy-Authorization",
            "Cookie",
            "HOST",
        ] {
            assert_eq!(name_rule(name), Some(NameRule::Forbidden), "{name}");
        }
        for name in [
            "X-Api-Key",
            "x-auth-token",
            "X-Secret",
            "X-Signature",
            "password",
        ] {
            assert_eq!(
                name_rule(name),
                Some(NameRule::LooksLikeCredential),
                "{name}"
            );
        }
        assert_eq!(name_rule("X-Source"), None);
        assert_eq!(name_rule("Content-Type"), None);
    }

    #[test]
    fn checks_round_trip_through_the_file_spelling() {
        let cases = [
            json!({"op": "eq", "path": "trigger.payload.status", "value": "paid"}),
            json!({"op": "gt", "path": "trigger.payload.total", "value": 10}),
            json!({"op": "contains", "path": "trigger.payload.note", "value": "gift"}),
            json!({"exists": "trigger.payload.country"}),
            json!({"not": {"exists": "trigger.payload.country"}}),
            json!({"all": [{"op": "ne", "path": "trigger.payload.a", "value": true},
                           {"any": [{"exists": "trigger.payload.b"}]}]}),
        ];
        for case in cases {
            let node = CheckNode::from_value(&case);
            assert!(!matches!(node, CheckNode::Raw(_)), "{case}");
            assert_eq!(node.to_value(), case);
        }
        // What the builder has no operator for is kept whole.
        let kept = [
            json!({"op": "in", "path": "trigger.payload.a", "value": ["x", "y"]}),
            json!({"op": "starts_with", "path": "trigger.payload.a", "value": "x"}),
            json!({"op": "ge", "path": "trigger.payload.a", "value": 1}),
            json!({"not": {"op": "eq", "path": "trigger.payload.a", "value": 1}}),
            json!({"op": "eq", "path": "trigger.payload.a", "value": null}),
            json!({"matches": "x"}),
        ];
        for case in kept {
            let node = CheckNode::from_value(&case);
            assert!(matches!(node, CheckNode::Raw(_)), "{case}");
            assert_eq!(node.to_value(), case);
        }
    }

    #[test]
    fn no_pattern_operator_and_depth_and_count_limits() {
        // The offer has no pattern operator.
        for op in LeafOp::ALL {
            for banned in ["match", "regex", "pattern", "like", "eval", "expr"] {
                assert!(!op.slug().contains(banned) && !op.word().contains(banned));
            }
        }
        assert_eq!(LeafOp::ALL.len(), 7);
        for engine in [
            "matches",
            "regex",
            "eval",
            "expr",
            "starts_with",
            "ends_with",
            "in",
        ] {
            assert_eq!(CompareOp::from_engine(engine), None, "{engine}");
        }

        // Twenty checks fit (ten in the first group, ten in a group inside it); the twenty-first
        // is refused.
        let mut root: Checks = None;
        for _ in 0..10 {
            add_check(&mut root, &[], leaf("a", "b")).unwrap();
        }
        add_check(&mut root, &[], CheckNode::new_group()).unwrap();
        for _ in 0..10 {
            add_check(&mut root, &[10], leaf("a", "b")).unwrap();
        }
        assert_eq!(root.as_ref().unwrap().check_count(), MAX_CHECKS);
        assert_eq!(
            add_check(&mut root, &[10], leaf("a", "b")),
            Err(CheckLimit::TooManyChecks)
        );
        // One group holds at most 16 entries (the engine's list limit).
        let mut flat: Checks = None;
        for _ in 0..MAX_GROUP_ENTRIES {
            add_check(&mut flat, &[], leaf("a", "b")).unwrap();
        }
        assert_eq!(
            add_check(&mut flat, &[], leaf("a", "b")),
            Err(CheckLimit::GroupFull)
        );
        // Four groups deep fit, the fifth is refused, and nothing changed.
        let mut deep: Checks = None;
        add_check(&mut deep, &[], leaf("a", "b")).unwrap();
        let mut at: Vec<usize> = Vec::new();
        for level in 2..=MAX_CHECK_DEPTH {
            add_check(&mut deep, &at, CheckNode::new_group()).unwrap();
            at.push(deep.as_ref().unwrap().at(&at).map_or(0, |n| match n {
                CheckNode::Group { children, .. } => children.len() - 1,
                _ => 0,
            }));
            assert_eq!(deep.as_ref().unwrap().group_depth(), level);
        }
        let before = deep.clone();
        assert_eq!(
            add_check(&mut deep, &at, CheckNode::new_group()),
            Err(CheckLimit::TooDeep)
        );
        assert_eq!(deep, before);
        assert_eq!(
            add_check(&mut deep, &[9, 9], leaf("a", "b")),
            Err(CheckLimit::NoSuchPlace)
        );
        // The limits are below the engine's.
        const { assert!(MAX_CHECK_DEPTH <= 8 && MAX_CHECKS <= 64 && MAX_GROUP_ENTRIES == 16) };
    }

    #[test]
    fn a_single_check_is_wrapped_when_a_second_comes_and_removing_the_last_clears() {
        let mut root: Checks = Some(leaf("status", "paid"));
        add_check(&mut root, &[], leaf("country", "IT")).unwrap();
        assert!(
            matches!(&root, Some(CheckNode::Group { children, any: false }) if children.len() == 2)
        );
        remove_check(&mut root, &[0]).unwrap();
        remove_check(&mut root, &[0]).unwrap();
        assert_eq!(root, None);
        assert_eq!(remove_check(&mut root, &[0]), Err(CheckLimit::NoSuchPlace));
    }

    #[test]
    fn a_check_is_read_in_words() {
        let mut root: Checks = None;
        add_check(&mut root, &[], leaf("payment_status", "paid")).unwrap();
        add_check(
            &mut root,
            &[],
            CheckNode::Exists {
                path: "trigger.payload.shipping.country".into(),
                present: true,
            },
        )
        .unwrap();
        assert_eq!(
            root.unwrap().sentence(),
            "payment status is paid and shipping country is not empty"
        );
        assert_eq!(
            CheckNode::Raw(json!({"op": "in"})).sentence(),
            "a check Reyin cannot edit here"
        );
    }

    #[test]
    fn changing_the_operator_keeps_the_field_and_fits_the_value() {
        let mut node = leaf("total", "10");
        set_leaf_op(&mut node, LeafOp::IsEmpty);
        assert_eq!(node.leaf_op(), Some(LeafOp::IsEmpty));
        assert_eq!(node.field(), Some("trigger.payload.total"));
        set_leaf_op(&mut node, LeafOp::Contains);
        assert!(
            matches!(&node, CheckNode::Compare { op: CompareOp::Contains, value, .. } if value.kind == ValueKind::Text)
        );
    }
}
