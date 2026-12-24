//! Editor state and the command/undo model.
//!
//! Platform-independent: no Dioxus or windowing code, so the same state drives the
//! web, desktop and server surfaces and is testable headlessly.
// No unsafe code in the library. The one exception is a unit test of the key wipe that reads the
// key buffer's own live allocation after clearing it (`secret_input` tests in
// `screens/pack/key.rs`); it compiles only in this crate's own test build.
#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(test, deny(unsafe_code))]

pub mod library;
pub mod paper;
pub mod props;
pub mod qr_fit;
pub mod qr_secret;
pub mod queue;
pub mod screens;
pub mod store;
pub mod text_runs;
pub mod topics;

pub use props::{ElementProps, MAX_TABLE_SIDE};
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::{Element, LabelDocument};
use reyin_templates::{Engine, RenderContext, ResolvedLabel, TemplateError};
use serde_json::Value;
use time::OffsetDateTime;
use time_tz::Tz;

mod clipboard;
pub use clipboard::{PASTE_OFFSET_UM, frame_update};
mod variables;

/// A data record for template resolution (a JSON object of variable values).
pub type DataRecord = serde_json::Map<String, Value>;

/// What "today" means when the editor resolves a Date element or a `today`
/// date variable.
///
/// [`DateClock::Live`] reads the current instant on every resolve and the
/// machine's zone once per run (cached), so a label open across midnight shows
/// the new date on its next draw. The zone comes from the OS (`/etc/localtime`,
/// the Windows registry or the browser's `Intl`), never from `TZ`; a platform
/// that cannot name it falls back to UTC. [`DateClock::Fixed`] pins both for
/// tests and previews, where a wall clock would make the result depend on the day.
#[derive(Clone, Copy, Debug)]
pub enum DateClock {
    /// The current instant in the machine's time zone, read at every resolve.
    Live,
    /// A pinned instant and time zone.
    Fixed {
        /// The pinned "now".
        now: OffsetDateTime,
        /// The zone dates and `today` rules are evaluated in.
        timezone: &'static Tz,
    },
}

impl DateClock {
    /// A pinned clock in `timezone` (tests, previews).
    pub fn fixed(now: OffsetDateTime, timezone: &'static Tz) -> Self {
        Self::Fixed { now, timezone }
    }

    /// A pinned clock in UTC (tests, previews).
    pub fn utc(now: OffsetDateTime) -> Self {
        Self::Fixed {
            now,
            timezone: reyin_templates::utc_timezone(),
        }
    }

    /// The instant and zone to resolve with now.
    fn at(self) -> (OffsetDateTime, &'static Tz) {
        match self {
            Self::Live => (OffsetDateTime::now_utc(), reyin_templates::local_timezone()),
            Self::Fixed { now, timezone } => (now, timezone),
        }
    }
}

/// Where a command comes from: a caller, whose styled runs are checked, or the
/// undo history, which holds states this editor already had.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Trust {
    Caller,
    History,
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    forward: Command,
    inverse: Command,
    prior_schema_version: u16,
}

/// The platform-independent editor state.
pub struct Editor {
    /// The document being edited (read-only; edits go through `apply`).
    document: LabelDocument,
    /// The current selection (element indices).
    pub selection: Selection,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    /// Template variables set by the variable panel (used by `resolve`).
    variables: DataRecord,
    /// The template engine (compiled builtin templates).
    engine: Engine,
    /// What "today" means for Date elements (live by default).
    date_clock: DateClock,
}

/// A reversible edit.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// Insert an element at `index`.
    AddElement {
        /// The element to insert.
        element: Element,
        /// The insertion index.
        index: usize,
    },
    /// Remove the element at `index`.
    RemoveElement {
        /// The index to remove.
        index: usize,
    },
    /// Replace the element at `index` with a whole `Element`.
    UpdateElement {
        /// The index to replace.
        index: usize,
        /// The replacement element.
        element: Element,
    },
    /// Move the element at `from` to final index `to` (remove-then-insert).
    Reorder {
        /// The source index.
        from: usize,
        /// The destination (final) index.
        to: usize,
    },
    /// Set (or clear) a template variable. `None` removes it.
    SetVariable {
        /// The variable name.
        name: String,
        /// The new value, or `None` to clear.
        value: Option<Value>,
    },
    /// Declare a new variable at `index` in the document's variable list (the
    /// variables panel's "New variable"). Use [`Editor::add_variable`], which
    /// checks the declaration first; the command itself is mechanical so undo
    /// can restore a declaration exactly.
    AddVariable {
        /// The new declaration.
        variable: reyin_model::label::VariableDecl,
        /// Its position in the document's variable list.
        index: usize,
        /// A run-time value to restore with the declaration (undo of a delete),
        /// or `None` for a newly created variable.
        runtime: Option<Value>,
    },
    /// Replace the declaration named `key` with `variable` (the variables
    /// panel's "Edit"). Use [`Editor::update_variable`], which checks it (a
    /// rename of a used key goes through [`Command::ReplaceDocument`] so the
    /// uses change in the same step); the command itself is mechanical so undo
    /// can restore the old one.
    UpdateVariable {
        /// The key of the declaration being replaced.
        key: String,
        /// The replacement declaration (its `key` may differ).
        variable: reyin_model::label::VariableDecl,
        /// A run-time value to restore after the declaration is replaced (the
        /// inverse of an edit that dropped it), or `None` to follow the
        /// declaration the way a person's edit does.
        runtime: Option<Value>,
    },
    /// Remove the declaration named `key` (the variables panel's "Delete").
    /// Use [`Editor::remove_variable`], which refuses while the key is used;
    /// the command itself is mechanical so undo can restore the declaration.
    RemoveVariable {
        /// The key to remove.
        key: String,
    },
    /// Apply a field-level patch to the element at `index`.
    PatchElement {
        /// The index to patch.
        index: usize,
        /// The patch to apply.
        patch: ElementPatch,
    },
    /// Rename the label (one undo step). The name is cleaned like `set_name`.
    SetName {
        /// The new name.
        name: String,
    },
    /// Set or clear the paper shown behind the design (P-19; display only, one undo step).
    SetPaper {
        /// The new paper look, or `None` for plain white.
        paper: Option<reyin_model::paper::PaperLook>,
    },
    /// Change the elements and their embedded assets as one undoable edit.
    SetElementsAndImages {
        /// The new element stack.
        elements: Vec<Element>,
        /// Embedded PNG bytes keyed by content address.
        images: std::sync::Arc<std::collections::BTreeMap<String, String>>,
        /// The file version required by the new image map.
        schema_version: u16,
    },
    /// Replace the whole document and its template variables in one undo step
    /// (applying a library preset). The inverse holds the previous
    /// document and variables; undo restores both exactly.
    ReplaceDocument {
        /// The new document.
        document: Box<LabelDocument>,
        /// The new variable values, for example a preset's sample data.
        variables: Box<DataRecord>,
    },
}

/// The rule behind [`Editor::follow_declaration_value`], on a bare record so a
/// rename can work out the new values before it is applied.
pub(crate) fn follow_declaration(
    variables: &mut DataRecord,
    old_key: &str,
    old_kind: &reyin_model::label::VariableKind,
    new: &reyin_model::label::VariableDecl,
    restore: Option<Value>,
) -> Option<Value> {
    let old_value = variables.remove(old_key);
    let same_kind = std::mem::discriminant(old_kind) == std::mem::discriminant(&new.kind);
    let secret = matches!(new.kind, reyin_model::label::VariableKind::Secret { .. });
    let keep = restore.or_else(|| {
        if same_kind && !secret {
            old_value.clone()
        } else {
            None
        }
    });
    if let Some(value) = keep {
        variables.insert(new.key.clone(), value);
    }
    old_value
}

/// A label name as stored: control characters become spaces, trimmed, one line, at most 120 characters.
fn clean_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(120)
        .collect()
}

/// A field-level element edit.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ElementPatch {
    /// Replace a text element's text. Styled runs follow the edit
    /// ([`text_runs::rebase_after_edit`]): the characters that stay keep their style.
    Text {
        /// The new text.
        text: String,
    },
    /// Replace a QR element's structured payload (see `reyin-qr`'s `Payload`).
    QrPayload {
        /// The new payload, e.g. `{"format":"url","url":"https://example.com"}`.
        payload: Value,
    },
    /// Replace an element's frame (position and size).
    Frame {
        /// The new frame in micrometres.
        frame: Rect,
    },
    /// Rename an element (its id, shown in the layer list). Ids are unique.
    Rename {
        /// The new id.
        id: String,
    },
    /// Lock or unlock an element (a locked element cannot be moved on the canvas).
    Locked {
        /// Whether it is locked.
        locked: bool,
    },
    /// Hide or show an element (a hidden element is not printed).
    Hidden {
        /// Whether it is hidden.
        hidden: bool,
    },
    /// Change a text element's font size, weight and italic. The size must be
    /// above 0 and within [`max_text_size_pt`] (the renderer rejects larger ones).
    /// A weight or italic that changes is set for the whole text: styled runs lose
    /// that attribute ([`text_runs::set_whole`]). Undo restores them exactly.
    TextStyle {
        /// Size in points.
        size_pt: f32,
        /// Weight, 100 to 900.
        weight: u16,
        /// Italic.
        italic: bool,
    },
    /// Turn an element by a quarter turn step (0, 90, 180 or 270 degrees).
    Rotation {
        /// The new rotation.
        rotation: Rotation,
    },
    /// Give or take away one style attribute for part of a text
    /// ([`text_runs::set_range`]). `start` and `len` count Unicode scalar values and
    /// must lie inside the text, with `len` at least 1; the range is widened to whole
    /// grapheme clusters and `{{…}}` tags.
    TextRange {
        /// Index of the first character.
        start: u32,
        /// Number of characters.
        len: u32,
        /// The attribute.
        attr: text_runs::TextAttr,
        /// Whether the characters get it or lose it.
        on: bool,
    },
    /// Replace a text element's text and character style as a whole: text, size,
    /// weight, italic, underline, strikethrough and styled runs. This is what undoing
    /// a text or formatting edit applies, so everything comes back exactly. Sent as
    /// a new command, the size and weight must be ones the element may carry and the
    /// runs must fit the text.
    TextSnapshot(text_runs::TextSnapshot),
    /// Replace every inspector field of the element's kind (line thickness, barcode
    /// settings, table cells and so on); see [`ElementProps`].
    Props(ElementProps),
}

/// The resolution used when nothing else says what the printer's is.
pub const DEFAULT_DPI: u16 = 203;

/// The resolution a label is drawn and checked at: its own fixed value, or else
/// the selected printer's (`printer_dpi`), or else [`DEFAULT_DPI`].
pub fn effective_dpi(
    choice: reyin_model::media::DpiChoice,
    printer_dpi: Option<u16>,
) -> reyin_model::units::Dpi {
    match choice {
        reyin_model::media::DpiChoice::Fixed(d) if d.x > 0 && d.y > 0 => d,
        _ => reyin_model::units::Dpi::square(printer_dpi.filter(|d| *d > 0).unwrap_or(DEFAULT_DPI)),
    }
}

/// A variable as a sentence names it: its label up to any note in brackets
/// ("SKU (at most 10 characters fit the barcode)" is "SKU"), else its key.
pub fn variable_name(decl: &reyin_model::label::VariableDecl) -> String {
    let label = decl.label.split(" (").next().unwrap_or_default().trim();
    if label.is_empty() {
        decl.key.clone()
    } else {
        label.to_string()
    }
}

/// The largest text size in points the renderer accepts at `dpi_y`: at most 1000 pt
/// and at most 2048 device pixels.
pub fn max_text_size_pt(dpi_y: u16) -> f32 {
    let px_limit = 2048.0 * 72.0 / f32::from(dpi_y.max(1));
    // Floored to 0.1 pt so rounding a typed value can never cross the renderer's limit.
    ((px_limit.min(1000.0) * 10.0).floor() / 10.0).max(0.1)
}

/// The current selection.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Selection {
    /// No element selected.
    #[default]
    None,
    /// One element selected, by index.
    One(usize),
    /// Several elements selected, by index.
    Many(Vec<usize>),
}

/// An edit that cannot be applied.
#[derive(Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum EditError {
    /// `index` does not address a valid slot in a list of `len` elements.
    #[error("element index {index} out of bounds (len {len})")]
    IndexOutOfBounds {
        /// The invalid index.
        index: usize,
        /// The element list length.
        len: usize,
    },
    /// The patch does not apply to the element's kind (for example a text patch
    /// on a barcode).
    #[error("patch does not apply to this element kind")]
    PatchMismatch,
    /// Another element already has this id, or the id is empty.
    #[error("element name {0:?} is empty or already used")]
    BadId(String),
    /// A text size, weight or style value outside what the renderer accepts.
    #[error("{0}")]
    BadTextStyle(String),
    /// A variable declaration is not valid; the message says why and is meant
    /// for the person editing it.
    #[error("{0}")]
    BadVariable(String),
    /// A variable is used in the document, so it cannot be renamed or deleted:
    /// the references would stop resolving. `places` names where it is used.
    #[error("`{key}` is used in {}; change that first", .places.join(", "))]
    VariableInUse {
        /// The key that is used.
        key: String,
        /// The places that use it, as sentences.
        places: Vec<String>,
    },
    /// The label cannot be resolved, so the edit cannot be worked out.
    #[error("the label cannot be resolved: {0}")]
    Unresolved(String),
}

/// A template that could not be resolved.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ResolveError {
    /// The template engine rejected the document or data.
    #[error("template resolve failed: {0}")]
    Template(#[from] TemplateError),
    /// The resolve produced no label for the record.
    #[error("resolve produced no label")]
    NoLabels,
}

/// The mutable common fields of any element variant.
fn common_mut(el: &mut Element) -> &mut reyin_model::label::ElementCommon {
    // The model's defining-crate accessor is exhaustive, so a future Element
    // variant cannot reach an unreachable panic here.
    el.common_mut()
}

/// The first problem with the styled runs of `element` or of a text inside it
/// (group children included), as an edit refusal.
fn check_runs(element: &Element) -> Result<(), EditError> {
    match element {
        Element::Text(t) => t.validate_runs().map_err(|problem| {
            EditError::BadTextStyle(format!("text `{}`: {problem}", t.common.id))
        }),
        Element::Group(g) => g.children.iter().try_for_each(check_runs),
        _ => Ok(()),
    }
}

/// Put the styled runs of `element`, and of every text inside it, in canonical form.
fn normalize_runs(element: &mut Element) {
    match element {
        Element::Text(t) => t.normalize(),
        Element::Group(g) => g.children.iter_mut().for_each(normalize_runs),
        _ => {}
    }
}

/// Every element id in `elements`, group children included.
fn collect_ids(elements: &[Element], out: &mut std::collections::HashSet<String>) {
    for el in elements {
        out.insert(el.common().id.clone());
        if let Element::Group(g) = el {
            collect_ids(&g.children, out);
        }
    }
}

/// `base`, or `base-2`, `base-3`, ... whichever is not in `used`.
fn fresh_id(base: &str, used: &std::collections::HashSet<String>) -> String {
    let base = if base.trim().is_empty() {
        "element"
    } else {
        base.trim()
    };
    if !used.contains(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !used.contains(id))
        .unwrap_or_else(|| base.to_string())
}

/// Give `el` and, for a group, all its children ids not in `used` (and record them).
fn reid(el: &mut Element, used: &mut std::collections::HashSet<String>) {
    let id = fresh_id(&el.common().id, used);
    used.insert(id.clone());
    common_mut(el).id = id;
    if let Element::Group(g) = el {
        for child in &mut g.children {
            reid(child, used);
        }
    }
}

/// The mutable frame of any element variant.
fn frame_mut(el: &mut Element) -> &mut Rect {
    &mut common_mut(el).frame
}

/// Where a layer moves in the stacking order (later elements draw on top).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerMove {
    /// One step towards the top.
    Forward,
    /// One step towards the bottom.
    Backward,
    /// To the top.
    ToFront,
    /// To the bottom.
    ToBack,
}

impl Editor {
    /// A new editor holding `document`.
    pub fn new(document: LabelDocument) -> Self {
        Self {
            document,
            selection: Selection::None,
            undo: Vec::new(),
            redo: Vec::new(),
            variables: DataRecord::new(),
            engine: Engine::new(),
            date_clock: DateClock::Live,
        }
    }

    /// A new editor holding `document` and the values typed for it, as a label file is
    /// opened: the values are where the panel shows them, and there is nothing to undo.
    pub fn with_values(document: LabelDocument, values: DataRecord) -> Self {
        Self {
            variables: values,
            ..Self::new(document)
        }
    }

    /// The keys of the required variables that have no value and no default, in
    /// declaration order: what a person must type before the label prints. A Counter and
    /// a Date with a rule are never missing (the label supplies them).
    pub fn missing_values(&self) -> Vec<String> {
        use reyin_model::label::VariableKind;
        self.document
            .variables
            .iter()
            .filter(|v| v.required && v.default.as_ref().is_none_or(Value::is_null))
            .filter(|v| {
                !matches!(
                    v.kind,
                    VariableKind::Counter { .. } | VariableKind::Date { rule: Some(_) }
                )
            })
            .filter(|v| self.variables.get(&v.key).is_none_or(Value::is_null))
            .map(|v| v.key.clone())
            .collect()
    }

    /// The label as designed, for a view: a required variable with no value does not stop
    /// the whole label. It is drawn with a stand-in: a text shows the variable's name (so
    /// a barcode it feeds still draws), a number 0, a choice its first option, a date
    /// today; the other kinds are drawn empty. Printing never uses this; it resolves with
    /// [`Editor::resolve`], which still asks for every required value.
    pub fn resolve_design(&self) -> Result<ResolvedLabel, ResolveError> {
        use reyin_model::label::VariableKind;
        let missing = self.missing_values();
        if missing.is_empty() {
            return self.resolve(&DataRecord::new());
        }
        let mut design = self.document.clone();
        let mut values = self.variables.clone();
        let today = || {
            let format = time::format_description::well_known::Rfc3339;
            self.date_clock.at().0.format(&format).ok()
        };
        for decl in &mut design.variables {
            if !missing.contains(&decl.key) {
                continue;
            }
            // A stand-in the engine accepts: a text shows the variable's name, which also
            // gives a barcode it feeds something to draw; the others the nearest neutral value.
            let stand_in = match &decl.kind {
                VariableKind::Text { max_len } | VariableKind::Multiline { max_len } => {
                    let cut = max_len.map_or(usize::MAX, |n| n as usize);
                    Some(Value::from(
                        variable_name(decl).chars().take(cut).collect::<String>(),
                    ))
                }
                VariableKind::Number { .. } => Some(Value::from(0)),
                VariableKind::Choice { options } => options.first().cloned().map(Value::from),
                VariableKind::Date { .. } => today().map(Value::from),
                _ => None,
            };
            match stand_in {
                Some(value) => {
                    values.insert(decl.key.clone(), value);
                }
                None => decl.required = false,
            }
        }
        let (mut labels, _) = self.resolve_document(&design, &values, &DataRecord::new(), 1)?;
        Ok(labels.remove(0))
    }

    /// The clock Date elements resolve against.
    pub fn date_clock(&self) -> DateClock {
        self.date_clock
    }

    /// Pin the clock (tests and previews); [`DateClock::Live`] restores the
    /// machine's clock.
    pub fn set_date_clock(&mut self, clock: DateClock) {
        self.date_clock = clock;
    }

    /// `self` with a pinned clock (tests and previews).
    #[must_use]
    pub fn with_date_clock(mut self, clock: DateClock) -> Self {
        self.date_clock = clock;
        self
    }

    /// The document being edited (read-only; edits go through `apply`).
    pub fn document(&self) -> &LabelDocument {
        &self.document
    }

    /// The template variables currently set.
    pub fn variables(&self) -> &DataRecord {
        &self.variables
    }

    /// Resolve the document against `data` (merged with the variables set via
    /// `SetVariable`, which win) into a `ResolvedLabel` the UI can render.
    ///
    /// Date elements and `today` variables use the editor's [`DateClock`]:
    /// today's date, in the person's time zone, by default.
    pub fn resolve(&self, data: &DataRecord) -> Result<ResolvedLabel, ResolveError> {
        self.resolve_copies(data, 1)
            .map(|(mut labels, _)| labels.remove(0))
    }

    /// Resolve `copies` printed copies of the label, one label each. A Counter advances
    /// once per copy, exactly as the core's `prepare` does, so five copies read 0001 to
    /// 0005. Also returns what each counter reads next, by name.
    pub fn resolve_copies(
        &self,
        data: &DataRecord,
        copies: u32,
    ) -> Result<(Vec<ResolvedLabel>, std::collections::BTreeMap<String, i64>), ResolveError> {
        self.resolve_document(&self.document, &self.variables, data, copies)
    }

    /// [`Editor::resolve_copies`] for another document and values (a candidate edit), with
    /// this editor's engine and clock. `values` win over `data`, as the panel's values do.
    pub(crate) fn resolve_document(
        &self,
        document: &LabelDocument,
        values: &DataRecord,
        data: &DataRecord,
        copies: u32,
    ) -> Result<(Vec<ResolvedLabel>, std::collections::BTreeMap<String, i64>), ResolveError> {
        let mut record = data.clone();
        for (name, value) in values {
            record.insert(name.clone(), value.clone());
        }
        let (now, timezone) = self.date_clock.at();
        let mut ctx = RenderContext {
            now,
            timezone,
            locale: "en".parse().expect("`en` is a valid locale"),
            counters: Default::default(),
            untrusted_values: false,
        };
        let records = vec![record; copies.max(1) as usize];
        let outcome = self.engine.resolve(document, &records, &mut ctx)?;
        if outcome.labels.is_empty() {
            return Err(ResolveError::NoLabels);
        }
        Ok((outcome.labels, outcome.counters_next))
    }

    /// Whether printing the label numbers anything: a Counter element (inside groups
    /// too) or a Counter variable.
    pub fn has_counter(&self) -> bool {
        fn any(elements: &[Element]) -> bool {
            elements.iter().any(|e| match e {
                Element::Counter(_) => true,
                Element::Group(g) => any(&g.children),
                _ => false,
            })
        }
        any(&self.document.elements)
            || self
                .document
                .variables
                .iter()
                .any(|v| matches!(v.kind, reyin_model::label::VariableKind::Counter { .. }))
    }

    /// Move every Counter on to what it reads after `copies` printed copies, as one undo
    /// step (a replaced document). Nothing changes when the label has no counter.
    ///
    /// Counters that share a name stay in step: they are one counter, so each takes the
    /// value that name reads next. A locked element is advanced too: the lock only stops
    /// moving it on the canvas, and the inspector edits locked elements' values the same
    /// way.
    pub fn advance_counters(&mut self, copies: u32) -> Result<(), EditError> {
        if copies == 0 || !self.has_counter() {
            return Ok(());
        }
        let (_, next) = self
            .resolve_copies(&DataRecord::new(), copies)
            .map_err(|e| EditError::Unresolved(e.to_string()))?;
        let mut document = self.document.clone();
        set_counter_starts(&mut document.elements, &next);
        for variable in &mut document.variables {
            if let (Some(n), reyin_model::label::VariableKind::Counter { start, .. }) =
                (next.get(&variable.key), &mut variable.kind)
            {
                *start = *n;
            }
        }
        if document == self.document {
            return Ok(());
        }
        self.apply(Command::ReplaceDocument {
            document: Box::new(document),
            variables: Box::new(self.variables.clone()),
        })
    }

    /// Apply a command, push it on the undo stack, and clear redo.
    pub fn apply(&mut self, cmd: Command) -> Result<(), EditError> {
        let prior_schema_version = self.document.schema_version;
        // Formatting a range that already looks that way is not an edit: no undo step.
        let unchanged_if = match &cmd {
            Command::PatchElement {
                index,
                patch: ElementPatch::TextRange { .. },
            } => self.document.elements.get(*index).cloned(),
            _ => None,
        };
        let inverse = self.mutate(&cmd, Trust::Caller)?;
        if let (Some(before), Command::PatchElement { index, .. }) = (&unchanged_if, &cmd)
            && self.document.elements.get(*index) == Some(before)
        {
            self.document.schema_version = prior_schema_version;
            return Ok(());
        }
        self.redo.clear();
        self.undo.push(HistoryEntry {
            forward: cmd,
            inverse,
            prior_schema_version,
        });
        Ok(())
    }

    /// Set the label's resolution: a fixed value, or `UsePrinter` to follow the
    /// selected printer. Not an undoable edit: the history is kept.
    pub fn set_dpi_choice(&mut self, choice: reyin_model::media::DpiChoice) {
        self.document.media.dpi = choice;
    }

    /// Commit an image insertion or asset-backed paste as one undo step.
    pub fn apply_image_edit(&mut self, document: LabelDocument) -> Result<(), EditError> {
        self.apply(Command::SetElementsAndImages {
            elements: document.elements,
            images: document.meta.images,
            schema_version: document.schema_version,
        })
    }

    /// Replace the whole document and its template variables as one undoable
    /// edit (applying a library preset). The selection is cleared
    /// because element indices change; undo restores the previous document,
    /// its variables and leaves the earlier undo history intact.
    pub fn replace_document(
        &mut self,
        document: LabelDocument,
        variables: DataRecord,
    ) -> Result<(), EditError> {
        self.selection = Selection::None;
        self.apply(Command::ReplaceDocument {
            document: Box::new(document),
            variables: Box::new(variables),
        })
    }

    /// Set the label's name (used for its file name). Not an undoable edit: the
    /// history is kept. Trimmed, one line, at most 120 characters.
    pub fn set_name(&mut self, name: &str) {
        self.document.name = clean_name(name);
    }

    /// Rename the label as one undoable step. Returns whether the name changed
    /// (the same name after cleaning is not an edit and adds no history).
    pub fn rename(&mut self, name: &str) -> bool {
        let cleaned = clean_name(name);
        if cleaned == self.document.name {
            return false;
        }
        self.apply(Command::SetName { name: cleaned }).is_ok()
    }

    /// Set the paper shown behind the design as one undoable step (P-19). A look
    /// that is not well formed is refused; the same look again adds no history.
    /// Returns whether the paper changed.
    pub fn set_paper(&mut self, paper: Option<reyin_model::paper::PaperLook>) -> bool {
        if paper.as_ref().is_some_and(|p| !p.is_valid()) || paper == self.document.meta.paper {
            return false;
        }
        self.apply(Command::SetPaper { paper }).is_ok()
    }

    /// An element id not used yet, starting from `base` (`base`, `base-2`, ...).
    pub fn unique_id(&self, base: &str) -> String {
        let base = if base.trim().is_empty() {
            "element"
        } else {
            base.trim()
        };
        let mut used = std::collections::HashSet::new();
        collect_ids(&self.document.elements, &mut used);
        if !used.contains(base) {
            return base.to_string();
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|id| !used.contains(id))
            .unwrap_or_else(|| base.to_string())
    }

    /// Copy the element at `index` just above it, shifted 2 mm right and down,
    /// with a new id; returns the copy's index.
    pub fn duplicate(&mut self, index: usize) -> Result<usize, EditError> {
        let len = self.document.elements.len();
        let mut copy = self
            .document
            .elements
            .get(index)
            .cloned()
            .ok_or(EditError::IndexOutOfBounds { index, len })?;
        let mut used = std::collections::HashSet::new();
        collect_ids(&self.document.elements, &mut used);
        reid(&mut copy, &mut used);
        let common = common_mut(&mut copy);
        common.frame.x = reyin_model::units::Um(common.frame.x.0.saturating_add(2000));
        common.frame.y = reyin_model::units::Um(common.frame.y.0.saturating_add(2000));
        common.locked = false;
        self.apply(Command::AddElement {
            element: copy,
            index: index + 1,
        })?;
        Ok(index + 1)
    }

    /// Move the layer at `index` in the stacking order; returns its new index.
    /// A move that changes nothing (already on top, say) records no undo step.
    pub fn move_layer(&mut self, index: usize, to: LayerMove) -> Result<usize, EditError> {
        let len = self.document.elements.len();
        if index >= len {
            return Err(EditError::IndexOutOfBounds { index, len });
        }
        let target = match to {
            LayerMove::Forward => (index + 1).min(len - 1),
            LayerMove::Backward => index.saturating_sub(1),
            LayerMove::ToFront => len - 1,
            LayerMove::ToBack => 0,
        };
        if target != index {
            self.apply(Command::Reorder {
                from: index,
                to: target,
            })?;
        }
        Ok(target)
    }

    /// Undo the last command, returning the command that was undone, or `None`.
    pub fn undo(&mut self) -> Option<Command> {
        let entry = self.undo.pop()?;
        if self.mutate(&entry.inverse, Trust::History).is_ok() {
            self.document.schema_version = entry.prior_schema_version;
            let command = entry.forward.clone();
            self.redo.push(entry);
            Some(command)
        } else {
            self.undo.push(entry);
            None
        }
    }

    /// Redo the last undone command, returning it, or `None`.
    pub fn redo(&mut self) -> Option<Command> {
        let entry = self.redo.pop()?;
        // The forward command is applied as it first was (a replaced text has its
        // runs moved again), so redo gives the same result.
        if self.mutate(&entry.forward, Trust::Caller).is_ok() {
            let command = entry.forward.clone();
            self.undo.push(entry);
            Some(command)
        } else {
            self.redo.push(entry);
            None
        }
    }

    /// Follow a declaration change with its run-time value: when the key
    /// changes and the kind stays the same, the typed value moves to the new
    /// key; when the kind changes or the new declaration is a secret, it is
    /// dropped. The value never stays under a key the document no longer
    /// declares, which is how a stale or secret value would reach the library
    /// file. The value that was there is returned so the inverse command can
    /// carry it back on undo.
    fn follow_declaration_value(
        &mut self,
        old_key: &str,
        old_kind: &reyin_model::label::VariableKind,
        new: &reyin_model::label::VariableDecl,
        restore: Option<Value>,
    ) -> Option<Value> {
        follow_declaration(&mut self.variables, old_key, old_kind, new, restore)
    }

    /// Apply a command to the editor state and return its inverse. A command from a
    /// caller has its styled runs checked; one from the history is the exact state
    /// this editor held before and is put back as it was.
    fn mutate(&mut self, cmd: &Command, trust: Trust) -> Result<Command, EditError> {
        use reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        let needed = LabelDocument::required_schema_version;
        // Styled runs are the only thing that needs their label version, so an
        // element edit that removes the last of them gives the version back: a
        // word made bold and plain again leaves the file as it was.
        let had_runs = self.document.schema_version == TEXT_RUNS_SCHEMA_VERSION
            && matches!(
                cmd,
                Command::AddElement { .. }
                    | Command::RemoveElement { .. }
                    | Command::UpdateElement { .. }
                    | Command::PatchElement { .. }
            )
            && needed(&self.document) == TEXT_RUNS_SCHEMA_VERSION;
        let inverse = self.mutate_as_given(cmd, trust)?;
        if had_runs {
            let needed = needed(&self.document);
            if needed < TEXT_RUNS_SCHEMA_VERSION {
                self.document.schema_version = needed;
            }
        }
        Ok(inverse)
    }

    /// [`Editor::mutate`] without the label-version follow-up.
    fn mutate_as_given(&mut self, cmd: &Command, trust: Trust) -> Result<Command, EditError> {
        let len = self.document.elements.len();
        match cmd {
            Command::AddElement { element, index } => {
                if *index > len {
                    return Err(EditError::IndexOutOfBounds { index: *index, len });
                }
                if trust == Trust::Caller {
                    check_runs(element)?;
                }
                self.document.schema_version = self.document.schema_version.max(
                    LabelDocument::required_element_schema_version(std::slice::from_ref(element)),
                );
                self.document.elements.insert(*index, element.clone());
                Ok(Command::RemoveElement { index: *index })
            }
            Command::RemoveElement { index } => {
                if *index >= len {
                    return Err(EditError::IndexOutOfBounds { index: *index, len });
                }
                let removed = self.document.elements.remove(*index);
                Ok(Command::AddElement {
                    element: removed,
                    index: *index,
                })
            }
            Command::UpdateElement { index, element } => {
                if *index >= len {
                    return Err(EditError::IndexOutOfBounds { index: *index, len });
                }
                let mut element = element.clone();
                if trust == Trust::Caller {
                    // The runs are the caller's, taken as given: nothing here can
                    // tell an edited text from a draft whose runs were already
                    // moved. Invalid runs are refused, valid ones made canonical.
                    check_runs(&element)?;
                    normalize_runs(&mut element);
                }
                self.document.schema_version = self.document.schema_version.max(
                    LabelDocument::required_element_schema_version(std::slice::from_ref(&element)),
                );
                let old = std::mem::replace(&mut self.document.elements[*index], element);
                Ok(Command::UpdateElement {
                    index: *index,
                    element: old,
                })
            }
            Command::Reorder { from, to } => {
                if *from >= len || *to >= len {
                    let bad = if *from >= len { *from } else { *to };
                    return Err(EditError::IndexOutOfBounds { index: bad, len });
                }
                let el = self.document.elements.remove(*from);
                self.document.elements.insert(*to, el);
                Ok(Command::Reorder {
                    from: *to,
                    to: *from,
                })
            }
            Command::SetVariable { name, value } => {
                let old = self.variables.get(name).cloned();
                match value {
                    Some(v) => self.variables.insert(name.clone(), v.clone()),
                    None => self.variables.remove(name),
                };
                Ok(Command::SetVariable {
                    name: name.clone(),
                    value: old,
                })
            }
            Command::AddVariable {
                variable,
                index,
                runtime,
            } => {
                if *index > self.document.variables.len() {
                    return Err(EditError::BadVariable(format!(
                        "variable index {index} is past the {} declared",
                        self.document.variables.len()
                    )));
                }
                self.document.variables.insert(*index, variable.clone());
                if let Some(value) = runtime {
                    self.variables.insert(variable.key.clone(), value.clone());
                }
                Ok(Command::RemoveVariable {
                    key: variable.key.clone(),
                })
            }
            Command::UpdateVariable {
                key,
                variable,
                runtime,
            } => {
                let Some(index) = self.document.variables.iter().position(|v| v.key == *key) else {
                    return Err(EditError::BadVariable(format!(
                        "there is no variable named `{key}`"
                    )));
                };
                let old = std::mem::replace(&mut self.document.variables[index], variable.clone());
                // The typed value follows the declaration. A renamed key with
                // the same kind keeps its value under the new key; a value that
                // is no longer allowed (a new kind, or a secret) is dropped, so
                // a key nothing declares any more cannot keep a value that a
                // later library save would write out. The inverse carries the
                // old value so undo puts it back.
                let old_runtime =
                    self.follow_declaration_value(key, &old.kind, variable, runtime.clone());
                Ok(Command::UpdateVariable {
                    key: variable.key.clone(),
                    variable: old,
                    runtime: old_runtime,
                })
            }
            Command::RemoveVariable { key } => {
                let Some(index) = self.document.variables.iter().position(|v| v.key == *key) else {
                    return Err(EditError::BadVariable(format!(
                        "there is no variable named `{key}`"
                    )));
                };
                let removed = self.document.variables.remove(index);
                let runtime = self.variables.remove(key);
                Ok(Command::AddVariable {
                    variable: removed,
                    index,
                    runtime,
                })
            }
            Command::SetName { name } => {
                let old = std::mem::replace(&mut self.document.name, name.clone());
                Ok(Command::SetName { name: old })
            }
            Command::SetPaper { paper } => {
                let old = std::mem::replace(&mut self.document.meta.paper, paper.clone());
                Ok(Command::SetPaper { paper: old })
            }
            Command::SetElementsAndImages {
                elements,
                images,
                schema_version,
            } => {
                if trust == Trust::Caller {
                    elements.iter().try_for_each(check_runs)?;
                }
                Ok(Command::SetElementsAndImages {
                    elements: std::mem::replace(&mut self.document.elements, elements.clone()),
                    images: std::mem::replace(&mut self.document.meta.images, images.clone()),
                    schema_version: std::mem::replace(
                        &mut self.document.schema_version,
                        (*schema_version)
                            .max(LabelDocument::required_element_schema_version(elements)),
                    ),
                })
            }
            Command::ReplaceDocument {
                document,
                variables,
            } => {
                if trust == Trust::Caller {
                    document.elements.iter().try_for_each(check_runs)?;
                }
                let old_document = std::mem::replace(&mut self.document, (**document).clone());
                let old_variables = std::mem::replace(&mut self.variables, (**variables).clone());
                Ok(Command::ReplaceDocument {
                    document: Box::new(old_document),
                    variables: Box::new(old_variables),
                })
            }
            Command::PatchElement { index, patch } => {
                if *index >= len {
                    return Err(EditError::IndexOutOfBounds { index: *index, len });
                }
                // A label that follows its printer is only checked against the 1000 pt
                // cap here (the screen checks the printer's own limit); a fixed
                // resolution gets the full renderer rule.
                let dpi_y = match self.document.media.dpi {
                    reyin_model::media::DpiChoice::Fixed(d) => d.y,
                    reyin_model::media::DpiChoice::UsePrinter => 72,
                };
                let el = &mut self.document.elements[*index];
                let inverse = match patch {
                    ElementPatch::TextStyle {
                        size_pt,
                        weight,
                        italic,
                    } => {
                        let Element::Text(t) = el else {
                            return Err(EditError::PatchMismatch);
                        };
                        let max = max_text_size_pt(dpi_y);
                        if !(size_pt.is_finite() && *size_pt > 0.0 && *size_pt <= max) {
                            return Err(EditError::BadTextStyle(format!(
                                "text size must be above 0 and at most {max:.0} pt at {dpi_y} dpi"
                            )));
                        }
                        if !(100..=900).contains(weight) {
                            return Err(EditError::BadTextStyle(
                                "text weight must be between 100 and 900".into(),
                            ));
                        }
                        if t.runs.is_empty() || (t.weight == *weight && t.italic == *italic) {
                            let old = ElementPatch::TextStyle {
                                size_pt: t.size_pt,
                                weight: t.weight,
                                italic: t.italic,
                            };
                            t.size_pt = *size_pt;
                            t.weight = *weight;
                            t.italic = *italic;
                            old
                        } else {
                            // The whole text takes the attribute that changed, so no
                            // run keeps another value for it.
                            let before = text_runs::TextSnapshot::of(t);
                            t.size_pt = *size_pt;
                            if t.weight != *weight {
                                text_runs::set_whole_weight(t, *weight);
                            }
                            if t.italic != *italic {
                                text_runs::set_whole(t, text_runs::TextAttr::Italic, *italic);
                            }
                            ElementPatch::TextSnapshot(before)
                        }
                    }
                    ElementPatch::Text { text } => {
                        let Element::Text(t) = el else {
                            return Err(EditError::PatchMismatch);
                        };
                        if t.runs.is_empty() || t.text == *text {
                            let old = std::mem::replace(&mut t.text, text.clone());
                            ElementPatch::Text { text: old }
                        } else {
                            // The runs count characters of the old text: move them
                            // onto the new one. What became uniform folds into the
                            // element's own style, so the inverse holds all of it.
                            let before = text_runs::TextSnapshot::of(t);
                            text_runs::set_text(t, text);
                            ElementPatch::TextSnapshot(before)
                        }
                    }
                    ElementPatch::TextRange {
                        start,
                        len: run_len,
                        attr,
                        on,
                    } => {
                        let Element::Text(t) = el else {
                            return Err(EditError::PatchMismatch);
                        };
                        let chars = t.text.chars().count();
                        let range = usize::try_from(*start)
                            .ok()
                            .zip(usize::try_from(*run_len).ok())
                            .and_then(|(start, len)| Some(start..start.checked_add(len)?))
                            .filter(|range| !range.is_empty() && range.end <= chars);
                        let Some(range) = range else {
                            return Err(EditError::BadTextStyle(format!(
                                "the part to format must be inside the text ({chars} characters)"
                            )));
                        };
                        let before = text_runs::TextSnapshot::of(t);
                        text_runs::set_range(t, range, *attr, *on)?;
                        ElementPatch::TextSnapshot(before)
                    }
                    ElementPatch::TextSnapshot(snapshot) => {
                        let Element::Text(t) = el else {
                            return Err(EditError::PatchMismatch);
                        };
                        let before = text_runs::TextSnapshot::of(t);
                        if trust == Trust::Caller {
                            let max = max_text_size_pt(dpi_y);
                            let size = snapshot.size_pt;
                            if !(size.is_finite() && size > 0.0 && size <= max) {
                                return Err(EditError::BadTextStyle(format!(
                                    "text size must be above 0 and at most {max:.0} pt at {dpi_y} dpi"
                                )));
                            }
                            if !reyin_model::label::TEXT_WEIGHT_RANGE.contains(&snapshot.weight) {
                                return Err(EditError::BadTextStyle(
                                    "text weight is outside what a text may carry".into(),
                                ));
                            }
                            let mut checked = t.clone();
                            snapshot.restore(&mut checked);
                            checked.validate_runs().map_err(EditError::BadTextStyle)?;
                        }
                        snapshot.restore(t);
                        ElementPatch::TextSnapshot(before)
                    }
                    ElementPatch::QrPayload { payload } => {
                        let Element::Qr(q) = el else {
                            return Err(EditError::PatchMismatch);
                        };
                        let old = std::mem::replace(&mut q.payload, payload.clone());
                        ElementPatch::QrPayload { payload: old }
                    }
                    ElementPatch::Frame { frame } => {
                        let old = std::mem::replace(frame_mut(el), *frame);
                        ElementPatch::Frame { frame: old }
                    }
                    ElementPatch::Rename { id } => {
                        let new_id = id.trim().to_string();
                        // Ids are unique across the whole label, group children included.
                        let mut used = std::collections::HashSet::new();
                        for (j, e) in self.document.elements.iter().enumerate() {
                            if j == *index {
                                if let Element::Group(g) = e {
                                    collect_ids(&g.children, &mut used);
                                }
                            } else {
                                collect_ids(std::slice::from_ref(e), &mut used);
                            }
                        }
                        let taken = used.contains(&new_id);
                        if new_id.is_empty() || taken {
                            return Err(EditError::BadId(new_id));
                        }
                        let el = &mut self.document.elements[*index];
                        let old = std::mem::replace(&mut common_mut(el).id, new_id);
                        ElementPatch::Rename { id: old }
                    }
                    ElementPatch::Locked { locked } => {
                        let old = std::mem::replace(&mut common_mut(el).locked, *locked);
                        ElementPatch::Locked { locked: old }
                    }
                    ElementPatch::Rotation { rotation } => {
                        let old = std::mem::replace(&mut common_mut(el).rotation, *rotation);
                        ElementPatch::Rotation { rotation: old }
                    }
                    ElementPatch::Props(props) => ElementPatch::Props(props.apply(el)?),
                    ElementPatch::Hidden { hidden } => {
                        let old = std::mem::replace(&mut common_mut(el).hidden, *hidden);
                        ElementPatch::Hidden { hidden: old }
                    }
                };
                // A patch that leaves styled runs or decorations on a text needs the
                // label version that can hold them (undo puts the earlier version back).
                if let el @ Element::Text(_) = &self.document.elements[*index] {
                    self.document.schema_version = self.document.schema_version.max(
                        LabelDocument::required_element_schema_version(std::slice::from_ref(el)),
                    );
                }
                Ok(Command::PatchElement {
                    index: *index,
                    patch: inverse,
                })
            }
        }
    }
}

/// Give each Counter element (inside groups too) the value its name reads next.
fn set_counter_starts(elements: &mut [Element], next: &std::collections::BTreeMap<String, i64>) {
    for element in elements {
        match element {
            Element::Counter(c) => {
                if let Some(n) = next.get(&c.name) {
                    c.start = *n;
                }
            }
            Element::Group(g) => set_counter_starts(&mut g.children, next),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;
    use time_tz::{Offset, TimeZone};

    fn doc() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"test",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
        )
        .expect("minimal label parses")
    }

    /// A label with one Counter element (start 1, pad 4) named `serial`.
    fn counter_label() -> Editor {
        let mut d = doc();
        d.elements = vec![
            serde_json::from_str(
                r#"{"type":"counter","id":"n","name":"serial","frame":{"x":0,"y":0,"w":20000,"h":6000},
                    "start":1,"step":1,"pad":4,"prefix":"","suffix":""}"#,
            )
            .expect("counter element"),
        ];
        Editor::new(d)
    }

    fn counter_text(label: &ResolvedLabel) -> String {
        label
            .document
            .elements
            .iter()
            .find_map(|e| match e {
                Element::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text")
    }

    #[test]
    fn five_copies_of_a_counter_read_one_to_five() {
        let (labels, next) = counter_label()
            .resolve_copies(&DataRecord::new(), 5)
            .expect("resolves");
        let texts: Vec<_> = labels.iter().map(counter_text).collect();
        assert_eq!(texts, ["0001", "0002", "0003", "0004", "0005"]);
        assert_eq!(next["serial"], 6);
    }

    #[test]
    fn advancing_the_counter_is_one_undo_step_and_the_next_print_continues() {
        let mut ed = counter_label();
        ed.advance_counters(5).expect("advances");
        let (labels, _) = ed.resolve_copies(&DataRecord::new(), 2).expect("resolves");
        assert_eq!(counter_text(&labels[0]), "0006");
        assert_eq!(counter_text(&labels[1]), "0007");
        assert!(matches!(ed.undo(), Some(Command::ReplaceDocument { .. })));
        assert!(ed.undo().is_none(), "one step only");
        assert_eq!(
            counter_text(&ed.resolve(&DataRecord::new()).expect("resolves")),
            "0001"
        );
    }

    #[test]
    fn a_counter_with_its_own_start_step_and_padding_numbers_each_copy() {
        let mut ed = counter_label();
        let mut d = ed.document().clone();
        let Element::Counter(c) = &mut d.elements[0] else {
            panic!("a counter")
        };
        c.start = 100;
        c.step = 5;
        c.pad = 6;
        c.prefix = "No ".into();
        ed = Editor::new(d);
        let (labels, next) = ed.resolve_copies(&DataRecord::new(), 3).expect("resolves");
        let texts: Vec<_> = labels.iter().map(counter_text).collect();
        assert_eq!(texts, ["No 000100", "No 000105", "No 000110"]);
        assert_eq!(next["serial"], 115);
        ed.advance_counters(3).expect("advances");
        assert_eq!(
            counter_text(&ed.resolve(&DataRecord::new()).expect("resolves")),
            "No 000115"
        );
    }

    #[test]
    fn two_counters_with_one_name_stay_in_step_and_a_locked_one_advances() {
        let mut d = counter_label().document().clone();
        let mut second = d.elements[0].clone();
        let Element::Counter(c) = &mut second else {
            panic!("a counter")
        };
        c.common.id = "n2".into();
        c.common.locked = true;
        d.elements.push(second);
        let mut ed = Editor::new(d);
        // One counter name: each label takes two numbers.
        let (labels, _) = ed.resolve_copies(&DataRecord::new(), 2).expect("resolves");
        assert_eq!(labels.len(), 2);
        ed.advance_counters(1).expect("advances");
        let starts: Vec<_> = ed
            .document()
            .elements
            .iter()
            .map(|e| match e {
                Element::Counter(c) => c.start,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            starts,
            [3, 3],
            "both elements read the one counter's next value"
        );
    }

    #[test]
    fn a_label_that_cannot_resolve_says_so_instead_of_pretending() {
        let mut d = counter_label().document().clone();
        let Element::Counter(c) = &mut d.elements[0] else {
            panic!("a counter")
        };
        c.prefix = "{{missing".into();
        let mut ed = Editor::new(d);
        assert!(matches!(
            ed.advance_counters(1),
            Err(EditError::Unresolved(_))
        ));
    }

    #[test]
    fn a_label_without_a_counter_is_not_an_edit() {
        let mut ed = Editor::new(doc());
        ed.advance_counters(3).expect("no-op");
        assert!(ed.undo().is_none());
    }

    #[test]
    fn a_rename_is_one_undo_step_and_a_same_name_is_not_an_edit() {
        let mut ed = Editor::new(doc());
        assert!(!ed.rename("test"), "same name adds no history");
        assert!(ed.undo().is_none());
        assert!(ed.rename("  Shipping\n label  "));
        assert_eq!(ed.document().name, "Shipping  label");
        assert!(matches!(ed.undo(), Some(Command::SetName { .. })));
        assert_eq!(ed.document().name, "test");
        assert!(ed.undo().is_none(), "one step only");
        assert!(matches!(ed.redo(), Some(Command::SetName { .. })));
        assert_eq!(ed.document().name, "Shipping  label");
    }

    #[test]
    fn set_paper_is_one_undo_step_and_refuses_malformed_looks() {
        use reyin_model::paper::PaperLook;
        let mut ed = Editor::new(doc());
        assert!(ed.set_paper(Some(PaperLook::builtin("kraft"))));
        assert_eq!(ed.document().meta.paper, Some(PaperLook::builtin("kraft")));
        assert!(!ed.set_paper(Some(PaperLook::builtin("kraft"))));
        assert!(!ed.set_paper(Some(PaperLook::builtin("Not valid"))));
        assert!(matches!(ed.undo(), Some(Command::SetPaper { .. })));
        assert_eq!(ed.document().meta.paper, None);
        assert!(matches!(ed.redo(), Some(Command::SetPaper { .. })));
        assert_eq!(ed.document().meta.paper, Some(PaperLook::builtin("kraft")));
    }

    fn text_element(id: &str) -> Element {
        serde_json::from_value(serde_json::json!({
            "type": "text",
            "id": id,
            "text": id,
            "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
        }))
        .expect("text element parses")
    }

    fn doc_with_elements() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"test",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                    {"type":"text","id":"a","text":"a","frame":{"x":1000,"y":1000,"w":10000,"h":5000}},
                    {"type":"text","id":"b","text":"b","frame":{"x":1000,"y":1000,"w":10000,"h":5000}}
                ]}"#,
        )
        .expect("two-element label parses")
    }

    fn template_with_variable() -> LabelDocument {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut d = doc();
        d.variables = vec![VariableDecl {
            key: "name".into(),
            kind: VariableKind::Text { max_len: None },
            label: "Name".into(),
            required: true,
            default: None,
        }];
        d.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text",
                "id": "name",
                "text": "{{name}}",
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
            }))
            .expect("text element"),
        ];
        d
    }

    #[test]
    fn text_style_patches_validate_and_undo() {
        let mut ed = Editor::new(doc());
        ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(
            reyin_model::units::Dpi::square(203),
        ));
        ed.apply(Command::AddElement {
            element: text_element("a"),
            index: 0,
        })
        .expect("add");
        let style = |size_pt: f32, weight: u16| Command::PatchElement {
            index: 0,
            patch: ElementPatch::TextStyle {
                size_pt,
                weight,
                italic: true,
            },
        };
        ed.apply(style(24.0, 700)).expect("valid");
        let Element::Text(t) = &ed.document.elements[0] else {
            panic!("text")
        };
        assert_eq!((t.size_pt, t.weight, t.italic), (24.0, 700, true));
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, 1000.1, 800.0] {
            assert!(
                matches!(ed.apply(style(bad, 400)), Err(EditError::BadTextStyle(_))),
                "{bad}"
            );
        }
        assert!(ed.apply(style(12.0, 50)).is_err());
        assert_eq!(
            effective_dpi(reyin_model::media::DpiChoice::UsePrinter, None).x,
            203
        );
        assert_eq!(
            effective_dpi(reyin_model::media::DpiChoice::UsePrinter, Some(300)).y,
            300
        );
        assert_eq!(
            effective_dpi(
                reyin_model::media::DpiChoice::Fixed(reyin_model::units::Dpi::square(600)),
                Some(300)
            )
            .x,
            600
        );
        assert!(ed.apply(style(max_text_size_pt(203), 400)).is_ok());
        assert_eq!(max_text_size_pt(600), 245.7);
        // The renderer's own rule: at most 1000 pt and 2048 device pixels.
        for dpi in [72u16, 96, 203, 300, 600, 1200] {
            let m = max_text_size_pt(dpi);
            assert!(m <= 1000.0 && m * f32::from(dpi) / 72.0 <= 2048.0, "{dpi}");
        }
        // A text patch on a non-text element is a mismatch; weights are bounded.
        assert!(ed.apply(style(12.0, 901)).is_err());
        assert!(ed.apply(style(12.0, 900)).is_ok());
        ed.undo();
        ed.undo();
        ed.undo();
        let Element::Text(t) = &ed.document.elements[0] else {
            panic!("text")
        };
        assert_eq!((t.size_pt, t.weight, t.italic), (10.0, 400, false));
    }

    #[test]
    fn add_remove_undo_redo_roundtrip() {
        let mut ed = Editor::new(doc());

        ed.apply(Command::AddElement {
            element: text_element("e1"),
            index: 0,
        })
        .expect("apply succeeds");
        assert_eq!(ed.document.elements.len(), 1);

        assert!(matches!(ed.undo(), Some(Command::AddElement { .. })));
        assert_eq!(ed.document.elements.len(), 0);

        assert!(matches!(ed.redo(), Some(Command::AddElement { .. })));
        assert_eq!(ed.document.elements.len(), 1);

        ed.apply(Command::RemoveElement { index: 0 })
            .expect("remove succeeds");
        assert_eq!(ed.document.elements.len(), 0);

        assert!(matches!(ed.undo(), Some(Command::RemoveElement { .. })));
        assert_eq!(ed.document.elements.len(), 1);
    }

    #[test]
    fn update_element_roundtrip() {
        let mut ed = Editor::new(doc_with_elements());
        ed.apply(Command::UpdateElement {
            index: 0,
            element: text_element("z"),
        })
        .expect("update succeeds");
        assert_eq!(ed.document.elements.len(), 2);
        assert!(matches!(ed.document.elements.first(), Some(Element::Text(t)) if t.text == "z"));

        assert!(matches!(ed.undo(), Some(Command::UpdateElement { .. })));
        assert!(matches!(ed.document.elements.first(), Some(Element::Text(t)) if t.text == "a"));

        assert!(matches!(ed.redo(), Some(Command::UpdateElement { .. })));
    }

    #[test]
    fn reorder_roundtrip() {
        let mut ed = Editor::new(doc_with_elements());
        ed.apply(Command::Reorder { from: 0, to: 1 })
            .expect("reorder");
        assert_eq!(ed.document.elements.len(), 2);
        assert!(matches!(ed.document.elements.first(), Some(Element::Text(t)) if t.text == "b"));

        assert!(matches!(ed.undo(), Some(Command::Reorder { .. })));
        assert_eq!(ed.document.elements.len(), 2);

        assert!(matches!(ed.redo(), Some(Command::Reorder { .. })));
    }

    #[test]
    fn out_of_bounds_is_an_error() {
        let mut ed = Editor::new(doc());
        assert_eq!(
            ed.apply(Command::RemoveElement { index: 0 }),
            Err(EditError::IndexOutOfBounds { index: 0, len: 0 })
        );
    }

    #[test]
    fn resolve_substitutes_variables() {
        let ed = Editor::new(template_with_variable());
        let data: DataRecord = serde_json::json!({"name": "World"})
            .as_object()
            .expect("object")
            .clone();
        let resolved = ed.resolve(&data).expect("resolve succeeds");
        assert_eq!(resolved.text_of("name"), Some("World"));
    }

    #[test]
    fn resolve_uses_set_variables_over_data() {
        let mut ed = Editor::new(template_with_variable());
        ed.apply(Command::SetVariable {
            name: "name".into(),
            value: Some(Value::String("Editor".into())),
        })
        .expect("set variable");
        let data: DataRecord = serde_json::json!({"name": "World"})
            .as_object()
            .expect("object")
            .clone();
        let resolved = ed.resolve(&data).expect("resolve succeeds");
        assert_eq!(resolved.text_of("name"), Some("Editor"));
    }

    fn date_doc() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"dated",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                    {"type":"date","id":"stamp","format":"dd/MM/yyyy",
                     "frame":{"x":1000,"y":1000,"w":20000,"h":6000}}
                ]}"#,
        )
        .expect("dated label parses")
    }

    #[test]
    fn a_new_date_element_uses_the_injected_today() {
        let ed = Editor::new(date_doc())
            .with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve succeeds");
        assert_eq!(resolved.text_of("stamp"), Some("04/03/2026"));
    }

    #[test]
    fn the_persons_zone_decides_the_local_date_near_midnight() {
        let sao_paulo = RenderContext::timezone("America/Sao_Paulo").expect("zone");
        let ed = Editor::new(date_doc()).with_date_clock(DateClock::fixed(
            datetime!(2026-03-04 01:30:00 UTC),
            sao_paulo,
        ));
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve succeeds");
        assert_eq!(
            resolved.text_of("stamp"),
            Some("03/03/2026"),
            "01:30 UTC is still 3 March in Sao Paulo (UTC-3)"
        );
    }

    #[test]
    fn the_elements_own_time_zone_still_wins() {
        let mut doc = date_doc();
        let Element::Date(date) = &mut doc.elements[0] else {
            panic!("date element")
        };
        date.timezone = Some("UTC".to_string());
        let sao_paulo = RenderContext::timezone("America/Sao_Paulo").expect("zone");
        let ed = Editor::new(doc).with_date_clock(DateClock::fixed(
            datetime!(2026-03-04 01:30:00 UTC),
            sao_paulo,
        ));
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve succeeds");
        assert_eq!(resolved.text_of("stamp"), Some("04/03/2026"));
    }

    #[test]
    fn a_bound_date_variable_wins_over_todays_date() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut doc = doc();
        doc.variables = vec![VariableDecl {
            key: "issued".into(),
            kind: VariableKind::Date { rule: None },
            label: "Issued".into(),
            required: false,
            default: Some(Value::String("2024-05-06".into())),
        }];
        doc.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text",
                "id": "issued",
                "text": "{{date issued \"dd/MM/yyyy\"}}",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 6000}
            }))
            .expect("text element"),
        ];
        let ed =
            Editor::new(doc).with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve succeeds");
        assert_eq!(
            resolved.text_of("issued"),
            Some("06/05/2024"),
            "the stored date variable is used, not the clock"
        );
    }

    #[test]
    fn a_literal_text_date_is_unchanged() {
        let mut doc = doc();
        doc.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text",
                "id": "flat",
                "text": "2020-05-06",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 6000}
            }))
            .expect("text element"),
        ];
        let ed =
            Editor::new(doc).with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve succeeds");
        assert_eq!(resolved.text_of("flat"), Some("2020-05-06"));
    }

    /// The machine's zone, read directly from the platform for the oracle.
    fn system_zone() -> &'static time_tz::Tz {
        time_tz::system::get_timezone().unwrap_or_else(|_| reyin_templates::utc_timezone())
    }

    /// The `dd/MM/yyyy HH` local stamp `at` falls on in `zone`.
    fn local_stamp_text(at: OffsetDateTime, zone: &'static time_tz::Tz) -> String {
        let local = at.to_offset(zone.get_offset_utc(&at).to_utc());
        format!(
            "{:02}/{:02}/{:04} {:02}",
            local.day(),
            u8::from(local.month()),
            local.year(),
            local.hour()
        )
    }

    #[test]
    fn the_live_clock_uses_the_machines_local_zone() {
        // The hour keeps the test meaningful when local and UTC share a date: a UTC
        // regression shows a different hour wherever the zone is not UTC. The live clock may
        // cross an hour or midnight between the captures, so either side is accepted.
        let mut doc = date_doc();
        let Element::Date(date) = &mut doc.elements[0] else {
            panic!("date element")
        };
        date.format = "dd/MM/yyyy HH".to_string();
        let before = OffsetDateTime::now_utc();
        let resolved = Editor::new(doc)
            .resolve(&DataRecord::new())
            .expect("resolve succeeds");
        let after = OffsetDateTime::now_utc();
        let got = resolved.text_of("stamp").expect("date text");
        let zone = system_zone();
        let expected_before = local_stamp_text(before, zone);
        let expected_after = local_stamp_text(after, zone);
        assert!(
            got == expected_before || got == expected_after,
            "the live stamp {got} is neither {expected_before} nor {expected_after}"
        );
    }

    #[test]
    fn a_data_value_reaches_a_rule_less_date_variable() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut doc = doc();
        doc.variables = vec![VariableDecl {
            key: "issued".into(),
            kind: VariableKind::Date { rule: None },
            label: "Issued".into(),
            required: false,
            default: None,
        }];
        doc.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text",
                "id": "issued",
                "text": "{{date issued \"dd/MM/yyyy\"}}",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 6000}
            }))
            .expect("text element"),
        ];
        let data: DataRecord = serde_json::json!({"issued": "2024-02-02"})
            .as_object()
            .expect("object")
            .clone();
        let ed =
            Editor::new(doc).with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        let resolved = ed.resolve(&data).expect("resolve succeeds");
        assert_eq!(resolved.text_of("issued"), Some("02/02/2024"));
    }

    #[test]
    fn set_variable_undo_roundtrip() {
        let mut ed = Editor::new(template_with_variable());
        ed.apply(Command::SetVariable {
            name: "name".into(),
            value: Some(Value::String("x".into())),
        })
        .expect("set");
        assert_eq!(ed.variables().get("name"), Some(&Value::String("x".into())));

        assert!(matches!(ed.undo(), Some(Command::SetVariable { .. })));
        assert_eq!(ed.variables().get("name"), None);

        assert!(matches!(ed.redo(), Some(Command::SetVariable { .. })));
        assert_eq!(ed.variables().get("name"), Some(&Value::String("x".into())));
    }

    #[test]
    fn patch_text_roundtrip() {
        let mut ed = Editor::new(doc_with_elements());
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Text { text: "new".into() },
        })
        .expect("patch text");
        assert!(matches!(ed.document.elements.first(), Some(Element::Text(t)) if t.text == "new"));

        assert!(matches!(ed.undo(), Some(Command::PatchElement { .. })));
        assert!(matches!(ed.document.elements.first(), Some(Element::Text(t)) if t.text == "a"));
    }

    /// A label whose first element is "Hello world" with "world" in bold.
    fn doc_with_styled_text() -> (LabelDocument, Vec<reyin_model::label::TextRun>) {
        let runs = vec![reyin_model::label::TextRun {
            start: 6,
            len: 5,
            weight: Some(700),
            ..Default::default()
        }];
        let mut doc = doc_with_elements();
        doc.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        let Some(Element::Text(t)) = doc.elements.first_mut() else {
            panic!("text element");
        };
        t.text = "Hello world".into();
        t.runs = runs.clone();
        assert!(doc.validate().is_empty(), "{:?}", doc.validate());
        (doc, runs)
    }

    fn first_text(ed: &Editor) -> &reyin_model::label::TextElement {
        match ed.document.elements.first() {
            Some(Element::Text(t)) => t,
            other => panic!("text element, got {other:?}"),
        }
    }

    fn patch(ed: &mut Editor, patch: ElementPatch) -> Result<(), EditError> {
        ed.apply(Command::PatchElement { index: 0, patch })
    }

    /// Undo gives back `before` and redo gives back the state the edit left, exactly.
    fn assert_undo_redo_exact(ed: &mut Editor, before: &LabelDocument) {
        let after = ed.document.clone();
        assert!(after.validate().is_empty(), "{:?}", after.validate());
        assert!(ed.undo().is_some());
        assert_eq!(&ed.document, before, "undo");
        assert!(ed.redo().is_some());
        assert_eq!(ed.document, after, "redo");
        assert!(ed.undo().is_some());
        assert_eq!(&ed.document, before, "second undo");
        assert!(ed.redo().is_some());
    }

    fn bold_run(start: u32, len: u32) -> reyin_model::label::TextRun {
        reyin_model::label::TextRun {
            start,
            len,
            weight: Some(700),
            ..Default::default()
        }
    }

    /// A group holding one text, "Hello world" with "world" in bold.
    fn group_with_styled_text() -> Element {
        serde_json::from_value(serde_json::json!({
            "type": "group", "id": "g", "frame": {"x": 0, "y": 0, "w": 20000, "h": 9000},
            "children": [{
                "type": "text", "id": "inner", "text": "Hello world",
                "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000},
                "runs": [{"start": 6, "len": 5, "weight": 700}]
            }]
        }))
        .expect("group")
    }

    fn inner_text(el: &Element) -> &reyin_model::label::TextElement {
        match el {
            Element::Group(g) => match g.children.first() {
                Some(Element::Text(t)) => t,
                other => panic!("text child, got {other:?}"),
            },
            other => panic!("group, got {other:?}"),
        }
    }

    #[test]
    fn a_text_patch_moves_styled_runs_and_undo_restores_them() {
        let (doc, runs) = doc_with_styled_text();
        let mut ed = Editor::new(doc.clone());
        let text = |text: &str| ElementPatch::Text { text: text.into() };

        patch(&mut ed, text("Oh, Hello world")).expect("patch text");
        assert_eq!(first_text(&ed).text, "Oh, Hello world");
        assert_eq!(first_text(&ed).runs, vec![bold_run(10, 5)]);
        assert_undo_redo_exact(&mut ed, &doc);
        // Typed after the bold word: bold as well.
        let moved = ed.document.clone();
        patch(&mut ed, text("Oh, Hello world!")).expect("patch text");
        assert_eq!(first_text(&ed).runs, vec![bold_run(10, 6)]);
        assert_undo_redo_exact(&mut ed, &moved);
        assert!(ed.undo().is_some());
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // Only the bold word is left: the text is bold as a whole, without runs.
        patch(&mut ed, text("world")).expect("patch text");
        assert!(first_text(&ed).runs.is_empty());
        assert_eq!(first_text(&ed).weight, 700);
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());
        assert_eq!(first_text(&ed).weight, 400);
        assert_eq!(first_text(&ed).runs, runs);

        // The bold word is deleted: nothing is left to format.
        patch(&mut ed, text("Hi")).expect("patch text");
        assert!(first_text(&ed).runs.is_empty());
        assert_eq!(first_text(&ed).weight, 400);
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // The same text again changes nothing.
        patch(&mut ed, text("Hello world")).expect("same text");
        assert_eq!(ed.document, doc);
    }

    #[test]
    fn a_text_style_patch_sets_the_whole_text_and_undo_restores_the_runs() {
        let (mut doc, _) = doc_with_styled_text();
        let italic = reyin_model::label::TextRun {
            start: 0,
            len: 5,
            italic: Some(true),
            ..Default::default()
        };
        let Some(Element::Text(t)) = doc.elements.first_mut() else {
            panic!("text element");
        };
        t.runs.insert(0, italic);
        let size = t.size_pt;
        let mut ed = Editor::new(doc.clone());

        // A new weight is the weight of every character; the italic part stays.
        let style = |size_pt, weight, italic| ElementPatch::TextStyle {
            size_pt,
            weight,
            italic,
        };
        patch(&mut ed, style(20.0, 600, false)).expect("style");
        let t = first_text(&ed);
        assert_eq!((t.size_pt, t.weight, t.italic), (20.0, 600, false));
        assert_eq!(t.runs, vec![italic]);
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // Italic for the whole text removes the italic part and keeps the bold one.
        patch(&mut ed, style(size, 400, true)).expect("style");
        assert!(first_text(&ed).italic);
        assert_eq!(first_text(&ed).runs, vec![bold_run(6, 5)]);
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // A size change alone leaves the runs alone.
        patch(&mut ed, style(30.0, 400, false)).expect("style");
        assert_eq!(first_text(&ed).size_pt, 30.0);
        assert_eq!(first_text(&ed).runs, vec![italic, bold_run(6, 5)]);
        assert_undo_redo_exact(&mut ed, &doc);
    }

    #[test]
    fn a_range_patch_formats_part_of_a_text_and_raises_the_label_version() {
        let mut doc = doc_with_elements();
        let Some(Element::Text(t)) = doc.elements.first_mut() else {
            panic!("text element");
        };
        t.text = "Hello world".into();
        assert_eq!(doc.schema_version, 1);
        let mut ed = Editor::new(doc.clone());
        let range = |start, len, on| ElementPatch::TextRange {
            start,
            len,
            attr: text_runs::TextAttr::Bold,
            on,
        };

        patch(&mut ed, range(6, 5, true)).expect("range");
        assert_eq!(first_text(&ed).runs, vec![bold_run(6, 5)]);
        assert_eq!(
            ed.document.schema_version,
            reyin_model::label::TEXT_RUNS_SCHEMA_VERSION
        );
        assert_undo_redo_exact(&mut ed, &doc);

        // Off again: no runs left, and the label is what it was, version included.
        let formatted = ed.document.clone();
        patch(&mut ed, range(6, 5, false)).expect("range");
        assert_eq!(ed.document, doc);
        assert_eq!(
            store::label_to_json(&ed.document),
            store::label_to_json(&doc)
        );
        let mut library = store::UserLibrary::new();
        library
            .save_preset("Plain again", "", ed.document.clone(), DataRecord::new())
            .expect("stored as a template");
        assert_undo_redo_exact(&mut ed, &formatted);

        // Formatting that changes nothing is not an edit: no undo step, redo kept.
        assert!(ed.undo().is_some());
        let steps = |ed: &Editor| (ed.undo.len(), ed.redo.len());
        let history = steps(&ed);
        patch(&mut ed, range(6, 5, true)).expect("range");
        assert_eq!(ed.document, formatted);
        assert_eq!(steps(&ed), history);
        assert!(ed.redo().is_some());
        assert!(ed.undo().is_some());
        assert!(ed.undo().is_some());
        assert_eq!(ed.document, doc);

        // The whole text folds into the element: no runs, so no newer version.
        patch(&mut ed, range(0, 11, true)).expect("range");
        assert!(first_text(&ed).runs.is_empty());
        assert_eq!(first_text(&ed).weight, 700);
        assert_eq!(ed.document.schema_version, 1);
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // A range outside the text, or an empty one, is refused and nothing changes.
        for bad in [
            range(8, 9, true),
            range(0, 0, true),
            range(u32::MAX, 2, true),
        ] {
            assert!(matches!(
                patch(&mut ed, bad),
                Err(EditError::BadTextStyle(_))
            ));
            assert_eq!(ed.document, doc);
        }
    }

    #[test]
    fn a_snapshot_patch_is_checked_and_raises_the_label_version() {
        let mut ed = Editor::new(doc_with_elements());
        let doc = ed.document.clone();
        let mut snapshot = text_runs::TextSnapshot::of(first_text(&ed));
        snapshot.text = "Hello world".into();
        snapshot.runs = vec![bold_run(6, 5)];

        patch(&mut ed, ElementPatch::TextSnapshot(snapshot.clone())).expect("snapshot");
        assert_eq!(first_text(&ed).runs, vec![bold_run(6, 5)]);
        assert_eq!(
            ed.document.schema_version,
            reyin_model::label::TEXT_RUNS_SCHEMA_VERSION
        );
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());
        assert_eq!(ed.document.schema_version, 1);

        // Runs that do not fit the text, a size or a weight no text may carry: refused.
        let mut past = snapshot.clone();
        past.text = "Hi".into();
        let mut size = snapshot.clone();
        size.size_pt = 0.0;
        let mut weight = snapshot.clone();
        weight.weight = 0;
        for bad in [past, size, weight] {
            assert!(matches!(
                patch(&mut ed, ElementPatch::TextSnapshot(bad)),
                Err(EditError::BadTextStyle(_))
            ));
            assert_eq!(ed.document, doc);
        }
    }

    #[test]
    fn replacing_a_text_takes_the_runs_of_the_draft_as_given() {
        // Stored: "ab" with "b" in bold.
        let (mut doc, _) = doc_with_styled_text();
        let Some(Element::Text(t)) = doc.elements.first_mut() else {
            panic!("text element");
        };
        t.text = "ab".into();
        t.runs = vec![bold_run(1, 1)];
        let mut ed = Editor::new(doc.clone());
        let update = |ed: &mut Editor, t: reyin_model::label::TextElement| {
            ed.apply(Command::UpdateElement {
                index: 0,
                element: Element::Text(t),
            })
        };

        // The draft appends "c" (bold, like the letter before it), then un-bolds it.
        // Its runs are those of the stored text again, with another text.
        let mut draft = first_text(&ed).clone();
        text_runs::set_text(&mut draft, "abc");
        assert_eq!(draft.runs, vec![bold_run(1, 2)]);
        assert_eq!(
            text_runs::toggle_range(&mut draft, 2..3, text_runs::TextAttr::Bold),
            Ok(false)
        );
        assert_eq!(draft.runs, vec![bold_run(1, 1)]);
        update(&mut ed, draft).expect("update");
        assert_eq!(first_text(&ed).text, "abc");
        assert_eq!(first_text(&ed).runs, vec![bold_run(1, 1)], "only b is bold");
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // A replacement that keeps the text keeps the runs (a style change, say).
        let mut restyled = first_text(&ed).clone();
        restyled.italic = true;
        update(&mut ed, restyled).expect("update");
        assert_eq!(first_text(&ed).runs, vec![bold_run(1, 1)]);
        assert!(ed.undo().is_some());

        // Runs that are valid but not canonical are stored canonical: bold over
        // the whole text is the element's own weight.
        let mut whole = first_text(&ed).clone();
        whole.runs = vec![bold_run(0, 1), bold_run(1, 1)];
        update(&mut ed, whole).expect("update");
        assert!(first_text(&ed).runs.is_empty());
        assert_eq!(first_text(&ed).weight, 700);
        assert_eq!(
            ed.document.schema_version, 1,
            "no runs left to need version 4"
        );
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        // Runs left behind by a text that got shorter are refused, never guessed at.
        let mut stale = first_text(&ed).clone();
        stale.text = "a".into();
        assert!(matches!(
            update(&mut ed, stale),
            Err(EditError::BadTextStyle(_))
        ));
        assert_eq!(ed.document, doc);
    }

    #[test]
    fn an_element_with_invalid_runs_is_refused() {
        let (doc, _) = doc_with_styled_text();
        let mut ed = Editor::new(doc.clone());
        let mut bad = first_text(&ed).clone();
        bad.runs = vec![bold_run(6, 50)];
        let mut bad_group = group_with_styled_text();
        let Element::Group(g) = &mut bad_group else {
            panic!("group");
        };
        let Some(Element::Text(child)) = g.children.first_mut() else {
            panic!("text child");
        };
        child.runs = vec![bold_run(3, 2), bold_run(1, 1)];

        for element in [Element::Text(bad), bad_group] {
            for cmd in [
                Command::UpdateElement {
                    index: 0,
                    element: element.clone(),
                },
                Command::AddElement {
                    element: element.clone(),
                    index: 0,
                },
            ] {
                assert!(matches!(ed.apply(cmd), Err(EditError::BadTextStyle(_))));
                assert_eq!(ed.document, doc);
            }
        }
        assert!(ed.undo().is_none(), "a refused edit leaves no history");

        // A valid group is taken, and raises the label version for its runs.
        let mut ed = Editor::new(doc_with_elements());
        ed.apply(Command::AddElement {
            element: group_with_styled_text(),
            index: 0,
        })
        .expect("add");
        assert_eq!(
            ed.document.schema_version,
            reyin_model::label::TEXT_RUNS_SCHEMA_VERSION
        );
        assert!(ed.document.validate().is_empty());
    }

    #[test]
    fn replacing_a_group_takes_its_childrens_runs_as_given() {
        // `UpdateElement` never moves runs, at the top level or inside a group: the
        // child's runs are checked and stored as they come.
        let mut doc = doc_with_elements();
        doc.elements.insert(0, group_with_styled_text());
        doc.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        assert!(doc.validate().is_empty(), "{:?}", doc.validate());
        let mut ed = Editor::new(doc.clone());
        let with_child_text = |text: &str| {
            let mut edited = group_with_styled_text();
            let Element::Group(g) = &mut edited else {
                panic!("group");
            };
            let Some(Element::Text(child)) = g.children.first_mut() else {
                panic!("text child");
            };
            child.text = text.into();
            edited
        };

        ed.apply(Command::UpdateElement {
            index: 0,
            element: with_child_text("Well, Hello world"),
        })
        .expect("update");
        let child = inner_text(&ed.document.elements[0]);
        assert_eq!(child.text, "Well, Hello world");
        assert_eq!(child.runs, vec![bold_run(6, 5)], "as given");
        assert_undo_redo_exact(&mut ed, &doc);
        assert!(ed.undo().is_some());

        assert!(matches!(
            ed.apply(Command::UpdateElement {
                index: 0,
                element: with_child_text("Hello"),
            }),
            Err(EditError::BadTextStyle(_))
        ));
        assert_eq!(ed.document, doc);

        // Removing the group removes the last runs, and the version they needed.
        ed.apply(Command::RemoveElement { index: 0 })
            .expect("remove");
        assert_eq!(ed.document.schema_version, 1);
        assert_undo_redo_exact(&mut ed, &doc);
    }

    #[test]
    fn a_whole_document_with_invalid_runs_is_refused() {
        let (doc, _) = doc_with_styled_text();
        let mut bad = doc.clone();
        let Some(Element::Text(t)) = bad.elements.first_mut() else {
            panic!("text element");
        };
        t.runs = vec![bold_run(6, 50)];
        let mut ed = Editor::new(doc.clone());
        assert!(matches!(
            ed.replace_document(bad.clone(), DataRecord::new()),
            Err(EditError::BadTextStyle(_))
        ));
        assert!(matches!(
            ed.apply_image_edit(bad.clone()),
            Err(EditError::BadTextStyle(_))
        ));
        assert_eq!(ed.document, doc);
        assert!(ed.undo().is_none());

        // A valid one is taken, and undo puts back a document that was opened
        // with invalid runs exactly as it was.
        let mut ed = Editor::new(bad.clone());
        ed.replace_document(doc.clone(), DataRecord::new())
            .expect("replace");
        assert!(ed.undo().is_some());
        assert_eq!(ed.document, bad);
        ed.apply_image_edit(doc.clone()).expect("image edit");
        assert!(ed.undo().is_some());
        assert_eq!(ed.document, bad);
    }

    #[test]
    fn undo_puts_back_a_text_whose_runs_were_already_invalid() {
        // A label opened with runs that do not fit: edits repair, undo restores as it was.
        let (mut doc, _) = doc_with_styled_text();
        let Some(Element::Text(t)) = doc.elements.first_mut() else {
            panic!("text element");
        };
        t.runs = vec![bold_run(6, 50), bold_run(2, 1)];
        let mut ed = Editor::new(doc.clone());

        patch(
            &mut ed,
            ElementPatch::Text {
                text: "Hello world!".into(),
            },
        )
        .expect("patch text");
        assert_eq!(first_text(&ed).runs, vec![bold_run(2, 1), bold_run(6, 6)]);
        assert!(ed.document.validate().is_empty());
        assert!(ed.undo().is_some());
        assert_eq!(ed.document, doc);

        let mut fixed = first_text(&ed).clone();
        fixed.runs.clear();
        ed.apply(Command::UpdateElement {
            index: 0,
            element: Element::Text(fixed),
        })
        .expect("update");
        assert!(ed.document.validate().is_empty());
        assert!(ed.undo().is_some());
        assert_eq!(ed.document, doc);
        assert!(ed.redo().is_some());
        assert!(first_text(&ed).runs.is_empty());
    }

    #[test]
    fn random_text_edits_keep_the_label_valid_and_undo_exact() {
        const PIECES: [&str; 10] = [
            "a",
            " ",
            "e\u{301}",
            "😀",
            "👨\u{200d}👩\u{200d}👧",
            "日",
            "{{",
            "}}",
            "{{n}}",
            "\u{200d}",
        ];
        const ATTRS: [text_runs::TextAttr; 4] = [
            text_runs::TextAttr::Bold,
            text_runs::TextAttr::Italic,
            text_runs::TextAttr::Underline,
            text_runs::TextAttr::Strikethrough,
        ];
        for seed in 0..60u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66;
            let mut below = |bound: usize| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                usize::try_from(state >> 33).unwrap_or(0) % bound.max(1)
            };
            let mut ed = Editor::new(doc_with_elements());
            let mut states = vec![ed.document.clone()];
            for step in 0..40 {
                let current = first_text(&ed).clone();
                let chars: Vec<char> = current.text.chars().collect();
                let edited_text = {
                    let from = below(chars.len() + 1);
                    let to = (from + below(4)).min(chars.len());
                    let mut new: String = chars[..from].iter().collect();
                    for _ in 0..below(4) {
                        new.push_str(PIECES[below(PIECES.len())]);
                    }
                    new.extend(&chars[to..]);
                    new
                };
                let cmd = match below(6) {
                    0 | 1 => Command::PatchElement {
                        index: 0,
                        patch: ElementPatch::Text {
                            text: edited_text.clone(),
                        },
                    },
                    2 => {
                        let mut stale = current.clone();
                        stale.text = edited_text.clone();
                        Command::UpdateElement {
                            index: 0,
                            element: Element::Text(stale),
                        }
                    }
                    3 => Command::PatchElement {
                        index: 0,
                        patch: ElementPatch::TextStyle {
                            size_pt: 12.0,
                            weight: [400, 700][below(2)],
                            italic: below(2) == 0,
                        },
                    },
                    _ => {
                        let start = below(chars.len() + 2);
                        Command::PatchElement {
                            index: 0,
                            patch: ElementPatch::TextRange {
                                start: u32::try_from(start).unwrap_or(0),
                                len: u32::try_from(below(5)).unwrap_or(0),
                                attr: ATTRS[below(4)],
                                on: below(2) == 0,
                            },
                        }
                    }
                };
                let before = ed.document.clone();
                let steps = ed.undo.len();
                match ed.apply(cmd) {
                    // Formatting that changes nothing leaves no undo step.
                    Ok(()) if ed.undo.len() == steps => assert_eq!(ed.document, before),
                    Ok(()) => states.push(ed.document.clone()),
                    Err(_) => assert_eq!(ed.document, before, "a refusal changes nothing"),
                }
                let problems = ed.document.validate();
                assert!(problems.is_empty(), "seed {seed} step {step}: {problems:?}");
                let t = first_text(&ed);
                assert!(t.effective_runs().is_ok(), "seed {seed} step {step}");
                assert!(t.runs.len() <= reyin_model::label::MAX_TEXT_RUNS);
            }
            for expected in states.iter().rev().skip(1) {
                assert!(ed.undo().is_some());
                assert_eq!(&ed.document, expected, "seed {seed}: undo");
            }
            assert!(ed.undo().is_none());
            for expected in states.iter().skip(1) {
                assert!(ed.redo().is_some());
                assert_eq!(&ed.document, expected, "seed {seed}: redo");
            }
        }
    }

    #[test]
    fn patch_frame_roundtrip() {
        use reyin_model::units::Um;
        let mut ed = Editor::new(doc_with_elements());
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Frame {
                frame: Rect {
                    x: Um(9),
                    y: Um(9),
                    w: Um(9),
                    h: Um(9),
                },
            },
        })
        .expect("patch frame");
        assert_eq!(ed.document.elements[0].common().frame.x, Um(9));

        assert!(matches!(ed.undo(), Some(Command::PatchElement { .. })));
        assert_eq!(ed.document.elements[0].common().frame.x, Um(1000));
    }

    fn qr_element(id: &str) -> Element {
        serde_json::from_value(serde_json::json!({
            "type": "qr", "id": id,
            "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 10000},
            "payload": {"format": "text", "text": "old"},
            "ecc": "M", "minModuleUm": 500
        }))
        .expect("qr element parses")
    }

    #[test]
    fn patch_qr_payload_roundtrip() {
        let mut d = doc();
        d.elements = vec![qr_element("q")];
        let mut ed = Editor::new(d);
        let payload = serde_json::json!({"format": "url", "url": "https://example.com"});
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::QrPayload {
                payload: payload.clone(),
            },
        })
        .expect("patch qr");
        assert!(matches!(&ed.document.elements[0], Element::Qr(q) if q.payload == payload));
        assert!(matches!(ed.undo(), Some(Command::PatchElement { .. })));
        assert!(matches!(&ed.document.elements[0], Element::Qr(q) if q.payload["text"] == "old"));
    }

    #[test]
    fn patch_qr_payload_on_non_qr_is_an_error() {
        let mut ed = Editor::new(doc_with_elements());
        assert_eq!(
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::QrPayload {
                    payload: serde_json::json!({})
                },
            }),
            Err(EditError::PatchMismatch)
        );
    }

    #[test]
    fn patch_text_on_non_text_is_an_error() {
        let mut d = doc();
        d.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "rect",
                "id": "r1",
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000},
                "strokeUm": 100
            }))
            .expect("rect element parses"),
        ];
        let mut ed = Editor::new(d);
        assert_eq!(
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::Text { text: "x".into() },
            }),
            Err(EditError::PatchMismatch)
        );
    }

    #[test]
    fn layers_move_lock_hide_rename_duplicate_and_undo() {
        let mut ed = Editor::new(doc_with_elements()); // [a, b]
        assert_eq!(ed.move_layer(0, LayerMove::ToFront), Ok(1));
        assert_eq!(ed.document.elements[1].common().id, "a");
        assert_eq!(
            ed.move_layer(1, LayerMove::ToFront),
            Ok(1),
            "already on top"
        );
        assert_eq!(ed.move_layer(1, LayerMove::Backward), Ok(0));
        assert_eq!(ed.document.elements[0].common().id, "a");
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Locked { locked: true },
        })
        .expect("lock");
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Hidden { hidden: true },
        })
        .expect("hide");
        assert!(ed.document.elements[0].common().locked);
        assert!(ed.document.elements[0].common().hidden);
        ed.undo();
        assert!(!ed.document.elements[0].common().hidden);
        // Rename refuses empty and taken names.
        assert!(matches!(
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::Rename { id: "b".into() }
            }),
            Err(EditError::BadId(_))
        ));
        assert!(matches!(
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::Rename { id: " ".into() }
            }),
            Err(EditError::BadId(_))
        ));
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Rename { id: "title".into() },
        })
        .expect("rename");
        assert_eq!(ed.document.elements[0].common().id, "title");
        // Duplicate: new id, shifted, unlocked, right above the original.
        let copy = ed.duplicate(0).expect("duplicate");
        assert_eq!(copy, 1);
        let (orig, dup) = (
            ed.document.elements[0].common().clone(),
            ed.document.elements[1].common().clone(),
        );
        assert_eq!(dup.id, "title-2");
        assert_eq!(dup.frame.x.0, orig.frame.x.0 + 2000);
        assert!(!dup.locked);
        assert!(ed.duplicate(9).is_err());
        ed.undo();
        assert_eq!(ed.document.elements.len(), 2);
    }

    fn mixed_doc() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"test",
                "media":{"size":{"width":60000,"length":60000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                    {"type":"line","id":"l","frame":{"x":1000,"y":1000,"w":20000,"h":1000},"x2":20000,"y2":0,"thicknessUm":300},
                    {"type":"rect","id":"r","frame":{"x":1000,"y":5000,"w":10000,"h":5000},"strokeUm":300},
                    {"type":"barcode","id":"b","frame":{"x":1000,"y":12000,"w":20000,"h":8000},"symbology":"code128","data":"123","moduleUm":250,"heightUm":6000},
                    {"type":"table","id":"t","frame":{"x":1000,"y":22000,"w":20000,"h":8000},"columns":[10000,10000],"rows":[[{"text":"a"},{"text":"b"}]]}
                ]}"#,
        )
        .expect("mixed label parses")
    }

    fn props_of(ed: &Editor, i: usize) -> ElementProps {
        ElementProps::of(&ed.document.elements[i]).expect("has props")
    }

    #[test]
    fn rotation_and_line_props_apply_and_undo() {
        let mut ed = Editor::new(mixed_doc());
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Rotation {
                rotation: Rotation::R90,
            },
        })
        .expect("rotate");
        assert_eq!(ed.document.elements[0].common().rotation, Rotation::R90);
        ed.undo();
        assert_eq!(ed.document.elements[0].common().rotation, Rotation::R0);

        let ElementProps::Line { x2, y2, .. } = props_of(&ed, 0) else {
            panic!("line props")
        };
        assert_eq!((x2.0, y2.0), (20000, 0));
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Props(ElementProps::Line {
                x2: reyin_model::units::Um(10000),
                y2: reyin_model::units::Um(10000),
                thickness_um: reyin_model::units::Um(1200),
            }),
        })
        .expect("line");
        let Element::Line(l) = &ed.document.elements[0] else {
            panic!()
        };
        assert_eq!((l.x2.0, l.y2.0, l.thickness_um.0), (10000, 10000, 1200));
        ed.undo();
        let Element::Line(l) = &ed.document.elements[0] else {
            panic!()
        };
        assert_eq!((l.x2.0, l.thickness_um.0), (20000, 300));
        ed.redo();
        assert_eq!(
            props_of(&ed, 0).clone(),
            ElementProps::Line {
                x2: reyin_model::units::Um(10000),
                y2: reyin_model::units::Um(10000),
                thickness_um: reyin_model::units::Um(1200),
            }
        );
    }

    #[test]
    fn props_reject_bad_values_and_wrong_kinds() {
        use reyin_model::units::Um;
        let mut ed = Editor::new(mixed_doc());
        let thin = ElementProps::Line {
            x2: Um(1),
            y2: Um(0),
            thickness_um: Um(0),
        };
        assert!(
            ed.apply(Command::PatchElement {
                index: 0,
                patch: ElementPatch::Props(thin.clone())
            })
            .is_err()
        );
        // A line patch on a rectangle.
        let ok_line = ElementProps::Line {
            x2: Um(1),
            y2: Um(0),
            thickness_um: Um(100),
        };
        assert!(matches!(
            ed.apply(Command::PatchElement {
                index: 1,
                patch: ElementPatch::Props(ok_line)
            }),
            Err(EditError::PatchMismatch)
        ));
        let mut t = props_of(&ed, 3);
        if let ElementProps::Table { columns, .. } = &mut t {
            columns.push(Um(5000)); // rows now too short
        }
        assert!(t.validate().is_err());
        let mut b = props_of(&ed, 2);
        if let ElementProps::Barcode { module_um, .. } = &mut b {
            *module_um = Um(0);
        }
        assert!(b.validate().is_err());
        assert_eq!(ed.document.elements.len(), 4);
        assert!(ed.undo().is_none(), "nothing was applied");
    }

    #[test]
    fn barcode_and_table_props_round_trip() {
        use reyin_model::label::{HumanReadable, TableCell};
        use reyin_model::units::Um;
        let mut ed = Editor::new(mixed_doc());
        let ElementProps::Barcode {
            symbology, data, ..
        } = props_of(&ed, 2)
        else {
            panic!()
        };
        ed.apply(Command::PatchElement {
            index: 2,
            patch: ElementPatch::Props(ElementProps::Barcode {
                symbology,
                data: format!("{data}9"),
                module_um: Um(300),
                height_um: Um(9000),
                human_readable: HumanReadable::None,
                check_digit: true,
            }),
        })
        .expect("barcode");
        let Element::Barcode(b) = &ed.document.elements[2] else {
            panic!()
        };
        assert_eq!(b.data, "1239");
        assert!(b.check_digit);
        let ElementProps::Table {
            mut columns,
            mut rows,
            borders,
        } = props_of(&ed, 3)
        else {
            panic!()
        };
        columns.push(Um(5000));
        rows[0].push(TableCell {
            text: "c".into(),
            style: Default::default(),
            valign: Default::default(),
            fit: Default::default(),
            invert: false,
        });
        ed.apply(Command::PatchElement {
            index: 3,
            patch: ElementPatch::Props(ElementProps::Table {
                columns,
                rows,
                borders: !borders,
            }),
        })
        .expect("table");
        let Element::Table(t) = &ed.document.elements[3] else {
            panic!()
        };
        assert_eq!((t.columns.len(), t.rows[0].len(), t.borders), (3, 3, true));
        ed.undo();
        ed.undo();
        let Element::Barcode(b) = &ed.document.elements[2] else {
            panic!()
        };
        assert_eq!(b.data, "123");
    }

    #[test]
    fn replacing_the_document_is_one_undoable_step_that_keeps_history() {
        let mut ed = Editor::new(doc());
        ed.apply(Command::AddElement {
            element: text_element("kept"),
            index: 0,
        })
        .expect("add");
        let before = ed.document().clone();
        let mut next = doc();
        next.name = "preset label".into();
        next.elements = vec![text_element("from preset")];
        let mut vars = DataRecord::new();
        vars.insert("name".into(), serde_json::json!("Ana"));
        ed.replace_document(next, vars.clone()).expect("replace");
        assert_eq!(ed.document().name, "preset label");
        assert_eq!(ed.variables(), &vars);
        assert!(matches!(ed.selection, Selection::None));
        // The replace is one step: undo brings back the document before it.
        assert!(matches!(ed.undo(), Some(Command::ReplaceDocument { .. })));
        assert_eq!(ed.document(), &before);
        assert!(ed.variables().is_empty());
        // The earlier edit is still on the undo stack (undo returns the
        // command that was undone, which is the AddElement itself).
        assert!(matches!(ed.undo(), Some(Command::AddElement { .. })));
        assert!(ed.document().elements.is_empty());
        // Redo replays both steps exactly.
        assert!(matches!(ed.redo(), Some(Command::AddElement { .. })));
        assert!(matches!(ed.redo(), Some(Command::ReplaceDocument { .. })));
        assert_eq!(ed.document().name, "preset label");
        assert_eq!(ed.variables(), &vars);
    }
}
