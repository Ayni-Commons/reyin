//! The Variables panel: create, edit and delete a label's variables, fill their
//! values and insert a reference into the selected text element.
//!
//! A variable is declared in the document (`VariableDecl`) and printed with
//! `{{key}}`. The model and its checks live in `reyin-editor-core`; this file
//! is the person's form over them. The panel is mounted once in the rail's
//! Variables flyout (opened by the rail's Variables tool and by
//! Automations > Edit variables, or Label data > Edit variables in the browser), so there is
//! one form and one list.
//!
//! The name, default and hostile-text rules are the editor core's
//! (`Editor::variable_problem`); this file only turns the form into a
//! declaration and shows the core's message. The value rows set a run-time
//! value through `Command::SetVariable`, as they always have.

use dioxus::prelude::*;
use reyin_editor_core::screens::{DisplayText, display_text};
use reyin_editor_core::{Command, Editor};
use reyin_model::label::{Element as LabelElement, VariableDecl, VariableKind};
use serde_json::Value;

use crate::inspector::fields::{TextAreaField, parse_num};
use crate::ui::field::{SelectField, TextField};

/// The hint under a multi-line default value: which keys apply it and which add a line.
const MULTILINE_DEFAULT_HINT: &str = if crate::inspector::fields::ENTER_APPLIES {
    "Several lines are kept; Enter applies, Shift+Enter adds a line."
} else {
    "Several lines are kept; Return adds a line, tapping outside applies."
};

/// The most characters of a variable label the panel shows.
const MAX_SHOWN_LABEL: usize = 64;

/// The id prefix of the Variables panel in the rail, where a text's value is set.
pub(crate) const RAIL_ID_PREFIX: &str = "rail-variables";

/// What the browser's panel says about filling variables from a file: the desktop app has the
/// Batch job for it, the browser has no such screen.
pub(crate) const DATA_FILE_NOTE: &str =
    "To fill these variables from a data file, use Batch job in the desktop app.";

/// The kinds the form can create and edit. The model has more (Counter, Secret,
/// Image, QR); those keep the value rules of the template or batch that declares
/// them and are listed read-only here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindChoice {
    /// One line of text.
    Text,
    /// Several lines of text.
    Multiline,
    /// A decimal number.
    Number,
    /// A date, with an optional rule such as `today+3d`.
    Date,
    /// True or false.
    Boolean,
    /// One of a list of options.
    Choice,
}

impl KindChoice {
    /// Every kind the form offers, in display order.
    pub(crate) const ALL: [Self; 6] = [
        Self::Text,
        Self::Multiline,
        Self::Number,
        Self::Date,
        Self::Boolean,
        Self::Choice,
    ];

    /// The stable value of the kind select.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Multiline => "multiline",
            Self::Number => "number",
            Self::Date => "date",
            Self::Boolean => "boolean",
            Self::Choice => "choice",
        }
    }

    /// The kind a form value stands for.
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// The kind as a person reads it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Multiline => "Text, several lines",
            Self::Number => "Number",
            Self::Date => "Date",
            Self::Boolean => "True or false",
            Self::Choice => "One of a list",
        }
    }

    /// The form kind for a declaration, or `None` for a kind the form does not
    /// edit.
    pub(crate) fn from_decl(kind: &VariableKind) -> Option<Self> {
        match kind {
            VariableKind::Text { .. } => Some(Self::Text),
            VariableKind::Multiline { .. } => Some(Self::Multiline),
            VariableKind::Number { .. } => Some(Self::Number),
            VariableKind::Date { .. } => Some(Self::Date),
            VariableKind::Boolean => Some(Self::Boolean),
            VariableKind::Choice { .. } => Some(Self::Choice),
            _ => None,
        }
    }

    /// The options of the kind select.
    pub(crate) fn options() -> Vec<(String, String)> {
        Self::ALL
            .into_iter()
            .map(|kind| (kind.key().to_string(), kind.label().to_string()))
            .collect()
    }
}

/// The kind as the list shows it, including the kinds the form does not edit.
pub(crate) fn kind_label(kind: &VariableKind) -> String {
    match kind {
        VariableKind::Text { .. } => "Text",
        VariableKind::Multiline { .. } => "Several lines",
        VariableKind::Number { .. } => "Number",
        VariableKind::Date { .. } => "Date",
        VariableKind::Counter { .. } => "Counter",
        VariableKind::Choice { .. } => "One of a list",
        VariableKind::Boolean => "True or false",
        VariableKind::Image => "Image",
        VariableKind::Secret { .. } => "Secret",
        VariableKind::Qr => "QR code",
        _ => "Unknown",
    }
    .to_string()
}

/// How the variable being named is written in a text.
fn name_hint(key: &str) -> String {
    let used = match key.trim() {
        "" => "Used as {{name}}, for example {{customer}}".to_string(),
        name => format!("Used as {{{{{name}}}}}"),
    };
    format!("{used}. Lowercase letters, digits and _ only.")
}

/// The form's fields, before they become a declaration.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct VariableDraft {
    /// The key, `{{key}}` in a text.
    pub key: String,
    /// The kind of value.
    pub kind: Option<KindChoice>,
    /// The default value, as typed.
    pub default: String,
    /// The maximum length of a text value.
    pub max_len: String,
    /// The number display pattern.
    pub pattern: String,
    /// The date rule.
    pub date_rule: String,
    /// The choice options, one per line.
    pub options: String,
}

impl VariableDraft {
    /// A form for a new variable of the given kind.
    pub(crate) fn new(kind: KindChoice) -> Self {
        let mut draft = Self {
            kind: Some(kind),
            ..Self::default()
        };
        if kind == KindChoice::Choice {
            draft.options = "One\nTwo".to_string();
            draft.default = "One".to_string();
        }
        if kind == KindChoice::Boolean {
            draft.default = "true".to_string();
        }
        draft
    }

    /// The form filled from an existing declaration.
    pub(crate) fn from_decl(decl: &VariableDecl) -> Option<Self> {
        let kind = KindChoice::from_decl(&decl.kind)?;
        let text = |value: &Value| match value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let default = decl.default.as_ref().map(text).unwrap_or_default();
        let (max_len, pattern, date_rule, options) = match &decl.kind {
            VariableKind::Text { max_len } | VariableKind::Multiline { max_len } => (
                max_len.map(|n| n.to_string()).unwrap_or_default(),
                String::new(),
                String::new(),
                String::new(),
            ),
            VariableKind::Number { pattern } => (
                String::new(),
                pattern.clone().unwrap_or_default(),
                String::new(),
                String::new(),
            ),
            VariableKind::Date { rule } => (
                String::new(),
                String::new(),
                rule.clone().unwrap_or_default(),
                String::new(),
            ),
            VariableKind::Choice { options } => (
                String::new(),
                String::new(),
                String::new(),
                options.join("\n"),
            ),
            _ => (String::new(), String::new(), String::new(), String::new()),
        };
        Some(Self {
            key: decl.key.clone(),
            kind: Some(kind),
            default,
            max_len,
            pattern,
            date_rule,
            options,
        })
    }

    /// The declaration this form describes, or why it cannot be built. `old` is
    /// the declaration being edited: a variable that had no default may keep
    /// none, so a rename does not demand a value it never had.
    pub(crate) fn to_decl(&self, old: Option<&VariableDecl>) -> Result<VariableDecl, String> {
        let key = self.key.trim().to_string();
        let kind = self.kind.ok_or("Choose a kind.")?;
        let old_had_no_default = old.is_some_and(|old| old.default.is_none());
        let default = self.default_value(kind, old_had_no_default)?;
        let required = old.is_some_and(|old| old.required);
        let label = old.map_or_else(
            || key.clone(),
            |old| {
                if old.label == old.key {
                    key.clone()
                } else {
                    old.label.clone()
                }
            },
        );
        let variable_kind = match kind {
            KindChoice::Text | KindChoice::Multiline => {
                let max_len = if self.max_len.trim().is_empty() {
                    None
                } else {
                    Some(
                        self.max_len
                            .trim()
                            .parse::<u32>()
                            .map_err(|_| "Enter a whole number for the maximum length.")?,
                    )
                };
                if kind == KindChoice::Text {
                    VariableKind::Text { max_len }
                } else {
                    VariableKind::Multiline { max_len }
                }
            }
            KindChoice::Number => VariableKind::Number {
                pattern: Some(self.pattern.trim().to_string()).filter(|p| !p.is_empty()),
            },
            KindChoice::Date => VariableKind::Date {
                rule: Some(self.date_rule.trim().to_string()).filter(|rule| !rule.is_empty()),
            },
            KindChoice::Boolean => VariableKind::Boolean,
            KindChoice::Choice => {
                let mut options = Vec::new();
                for option in self.options.split('\n') {
                    let option = option.strip_suffix('\r').unwrap_or(option);
                    if !option.is_empty() && !options.contains(&option.to_string()) {
                        options.push(option.to_string());
                    }
                }
                if options.is_empty() {
                    return Err("Add at least one option, one per line.".into());
                }
                VariableKind::Choice { options }
            }
        };
        Ok(VariableDecl {
            key,
            kind: variable_kind,
            label,
            required,
            default,
        })
    }

    /// The JSON default for the kind.
    fn default_value(
        &self,
        kind: KindChoice,
        old_had_no_default: bool,
    ) -> Result<Option<Value>, String> {
        let empty = self.default.trim().is_empty();
        match kind {
            KindChoice::Text | KindChoice::Multiline => {
                if empty {
                    if old_had_no_default {
                        return Ok(None);
                    }
                    return Err("Enter a default value.".into());
                }
                Ok(Some(Value::String(self.default.clone())))
            }
            KindChoice::Number => {
                if empty {
                    if old_had_no_default {
                        return Ok(None);
                    }
                    return Err("Enter a default number.".into());
                }
                let number = parse_num(&self.default).ok_or("Enter a number, for example 12.5.")?;
                let number =
                    serde_json::Number::from_f64(number).ok_or("Enter a finite number.")?;
                Ok(Some(Value::Number(number)))
            }
            KindChoice::Date => {
                if empty {
                    if self.date_rule.trim().is_empty() && !old_had_no_default {
                        return Err("Enter a default date, or a rule such as today+3d.".into());
                    }
                    return Ok(None);
                }
                Ok(Some(Value::String(self.default.clone())))
            }
            KindChoice::Boolean => Ok(Some(Value::Bool(self.default.trim() != "false"))),
            KindChoice::Choice => {
                let options: Vec<&str> = self
                    .options
                    .split('\n')
                    .map(|option| option.strip_suffix('\r').unwrap_or(option))
                    .filter(|option| !option.is_empty())
                    .collect();
                if self.default.trim().is_empty() {
                    return Err("Choose a default option.".into());
                }
                if !options.contains(&self.default.as_str()) {
                    return Err("The default must be one of the options.".into());
                }
                Ok(Some(Value::String(self.default.clone())))
            }
        }
    }
}

/// The value currently in effect for a variable: the value set, else its default.
fn current_value(editor: &Editor, key: &str) -> String {
    let text = |value: &Value| match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if let Some(value) = editor.variables().get(key) {
        return text(value);
    }
    editor
        .document()
        .variables
        .iter()
        .find(|decl| decl.key == key)
        .and_then(|decl| decl.default.as_ref().map(text))
        .unwrap_or_default()
}

/// What was typed into each number's value box, by variable key: "12.50" must not come back as
/// "12.5". It belongs to the app and not to the panel, which is built again each time it is
/// opened. It is emptied when another label replaces this one.
static TYPED_NUMBERS: GlobalSignal<std::collections::HashMap<String, String>> =
    Signal::global(std::collections::HashMap::new);

/// Forget the typed number texts: a different label is being edited.
pub(crate) fn forget_typed_numbers() {
    TYPED_NUMBERS.write().clear();
}

/// The text of a number's value box: what was typed, while it still stands for the value in
/// effect (an undo or a change made elsewhere shows the new value).
fn typed_or(kind: &VariableKind, typed: Option<&String>, current: String) -> String {
    let stands = |text: &&String| {
        matches!(
            value_from_text(kind, text),
            Ok(Some(Value::Number(number))) if number.to_string() == current
        )
    };
    typed.filter(stands).cloned().unwrap_or(current)
}

/// What kind of control a value row offers for a variable kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValueInput {
    /// Text, date, image reference or choice.
    Text,
    /// Several lines of text, kept as typed in a text area.
    Multiline,
    /// A number.
    Number,
    /// True or false.
    Boolean,
    /// A secret, masked; `true` when it may hold several lines. Kept in memory only.
    Secret(bool),
    /// The value is assigned by the template or batch, never typed here.
    Hidden,
}

/// The value control for a variable kind.
pub(crate) fn value_input(kind: &VariableKind) -> ValueInput {
    match kind {
        VariableKind::Number { .. } => ValueInput::Number,
        VariableKind::Boolean => ValueInput::Boolean,
        VariableKind::Multiline { .. } => ValueInput::Multiline,
        VariableKind::Secret { multiline } => ValueInput::Secret(*multiline),
        VariableKind::Counter { .. } | VariableKind::Qr => ValueInput::Hidden,
        _ => ValueInput::Text,
    }
}

/// The run-time value a typed box stands for, in the kind's own JSON type.
/// An empty box clears the value (`None`), so the declaration's default applies.
pub(crate) fn value_from_text(kind: &VariableKind, text: &str) -> Result<Option<Value>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    match kind {
        VariableKind::Number { .. } => {
            let number = parse_num(text).ok_or("Enter a number, for example 12.5.")?;
            let number = serde_json::Number::from_f64(number).ok_or("Enter a finite number.")?;
            Ok(Some(Value::Number(number)))
        }
        VariableKind::Boolean => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(Some(Value::Bool(true))),
            "false" | "0" | "no" | "off" => Ok(Some(Value::Bool(false))),
            _ => Err("Enter true or false.".into()),
        },
        VariableKind::Choice { options } => {
            if options.contains(&text.to_string()) {
                Ok(Some(Value::String(text.to_string())))
            } else {
                Err("Enter one of the options.".into())
            }
        }
        VariableKind::Secret { multiline: false } if text.contains(['\n', '\r']) => {
            Err("A password is one line; remove the line breaks.".into())
        }
        VariableKind::Counter { .. } | VariableKind::Qr => {
            Err("This value is filled by its template or batch.".into())
        }
        _ => Ok(Some(Value::String(text.to_string()))),
    }
}

/// The value box of a Secret variable: masked, with a Show/Hide button, kept away from the
/// browser's autofill and from password managers. The value lives in the editor's memory
/// only: the label file holds the document, and a saved template drops secret values, so
/// reopening asks again. A multi-line secret (a key file) is not drawn at all until Show is
/// pressed: a text area cannot be a password box, and masking it by style does not work in
/// every browser.
#[component]
fn SecretValueBox(
    id: String,
    value: String,
    multiline: bool,
    on_change: EventHandler<FormEvent>,
) -> Element {
    let mut shown = use_signal(|| false);
    let hint_id = format!("{id}-hint");
    let toggle_id = if multiline && !shown() {
        id.clone()
    } else {
        format!("{id}-show")
    };
    rsx! {
        if multiline && shown() {
            textarea {
                id: "{id}",
                rows: "3",
                autocomplete: "off",
                spellcheck: "false",
                "data-1p-ignore": "true",
                "data-lpignore": "true",
                "data-bwignore": "true",
                "data-form-type": "other",
                "aria-describedby": "{hint_id}",
                value: "{value}",
                onchange: move |e| on_change.call(e),
            }
        } else if multiline {
            p { class: "field-hint",
                if value.is_empty() { "Empty. Press Show to type it." } else { "Hidden. Press Show to see or change it." }
            }
        } else {
            input {
                id: "{id}",
                r#type: if shown() { "text" } else { "password" },
                autocomplete: "new-password",
                spellcheck: "false",
                "data-1p-ignore": "true",
                "data-lpignore": "true",
                "data-bwignore": "true",
                "data-form-type": "other",
                "aria-describedby": "{hint_id}",
                value: "{value}",
                onchange: move |e| on_change.call(e),
            }
        }
        button {
            id: "{toggle_id}",
            r#type: "button",
            class: "text-button",
            "aria-pressed": "{shown()}",
            onclick: move |_| shown.toggle(),
            if shown() { "Hide" } else { "Show" }
        }
        p { id: "{hint_id}", class: "field-hint", "{SECRET_HINT}" }
    }
}

/// What the panel says about Save: typed values go into the label file, secrets never.
pub(crate) const SAVED_VALUES_HINT: &str =
    "Values you type here are saved with the label. Secret values never are.";

/// A row whose value the label file does not keep.
pub(crate) const NOT_SAVED_HINT: &str = "Not saved with the label.";

/// What a Secret value box says about where the value goes.
pub(crate) const SECRET_HINT: &str = "Not saved in the file. It is kept only while this label is open, for the preview and printing; after you reopen the file, type it again. A batch can fill it too.";

/// The DOM id of a variable input; the prefix keeps the rail flyout and any
/// other test or preview mount distinct.
pub(crate) fn variable_dom_id(prefix: &str, key: &str) -> String {
    format!("{prefix}-{key}")
}

/// Keep the keys whose variable has a value box in the Variables panel; a
/// Secret or a kind the form does not offer has none to go to.
fn with_value_box(editor: &Editor, keys: Vec<String>) -> Vec<String> {
    let has_box = |key: &String| {
        (editor.document().variables.iter())
            .find(|v| v.key == *key)
            .is_some_and(|v| KindChoice::from_decl(&v.kind).is_some())
    };
    keys.into_iter().filter(has_box).collect()
}

/// The variables a text is nothing but (one tag, with optional formatting) that
/// can be set in the panel, first in the text first: the text is edited through
/// them, never as a template.
pub(crate) fn values_of_text(editor: &Editor, text: &str) -> Vec<String> {
    with_value_box(editor, editor.variables_shown_alone(text))
}

/// The variables a text prints anywhere, words around them included, that can
/// be set in the panel.
pub(crate) fn values_in_text(editor: &Editor, text: &str) -> Vec<String> {
    with_value_box(editor, editor.variables_shown_by(text))
}

/// Show the Variables panel with the value box of `key` focused: where a text
/// that prints the variable is edited (the panel's own id prefix is the rail's).
pub(crate) fn show_value(key: &str) {
    crate::shell::show_variables();
    crate::library_panel::focus_when_present(&variable_dom_id(RAIL_ID_PREFIX, key));
}

/// Append `{{key}}` to the selected text element, as one undoable edit. A
/// selection that is not text is refused with a sentence that says what to do.
pub(crate) fn insert_reference(
    editor: &mut Editor,
    selected: Option<usize>,
    key: &str,
) -> Result<(), String> {
    let Some(index) = selected else {
        return Err("Select a text element on the label first.".into());
    };
    let Some(LabelElement::Text(text)) = editor.document().elements.get(index) else {
        return Err(
            "The selected element is not text. Select a text element, or use Insert variable in its Text panel."
                .into(),
        );
    };
    let next = format!("{}{{{{{key}}}}}", text.text);
    editor
        .apply(Command::PatchElement {
            index,
            patch: reyin_editor_core::ElementPatch::Text { text: next },
        })
        .map_err(|error| error.to_string())
}

/// One list row's key, shown as inert text (a document is untrusted input).
#[component]
fn VariableRowLabel(value: DisplayText) -> Element {
    rsx! { span { class: "variable-key", "{value}" } }
}

/// One row of the variables list, taken from the document for this render.
struct Row {
    index: usize,
    key: String,
    label: String,
    kind_label: String,
    kind: VariableKind,
    control_id: String,
    editable: bool,
    current: String,
    input: ValueInput,
    /// A value is typed that the label file does not keep (an image, a QR code, one that
    /// does not fit its variable). Secrets say so in their own hint.
    not_saved: bool,
}

/// The editor with its declared defaults only, no run-time value typed over them. The
/// command line and batches use the declared default, and some values are never saved
/// (secrets, QR codes, images), so a declaration has to draw on its own.
fn declaration_probe(editor: &Editor) -> Editor {
    Editor::new(editor.document().clone()).with_date_clock(editor.date_clock())
}

/// Whether the probe draws, strictly: a required variable with no default fails it, as
/// it fails every print path. (The canvas's own check draws such a label's design.)
fn declaration_draws(probe: &Editor, printer_dpi: Option<u16>) -> Result<(), String> {
    let resolved = crate::resolve_at(probe, printer_dpi)?;
    crate::render_preview(&resolved).map(|_| ())
}

/// Apply the form's declaration and keep the label drawable. A declaration
/// change that stops the label drawing (for example a default too long for a
/// barcode) is rolled back and its reason returned, like the Inspector's own
/// edits. The check resolves the declaration alone, because a run-time value
/// typed over it is not part of the saved label.
fn apply_declaration(
    editor: &mut Editor,
    mode: &FormMode,
    decl: VariableDecl,
    printer_dpi: Option<u16>,
) -> Result<(), String> {
    let was_drawing = declaration_draws(&declaration_probe(editor), printer_dpi).is_ok();
    match mode {
        FormMode::New => {
            let index = editor.document().variables.len();
            editor.add_variable(decl, index)
        }
        FormMode::Edit(key) => editor.update_variable(key, decl),
    }
    .map_err(|error| format!("{error}"))?;
    if was_drawing && let Err(reason) = declaration_draws(&declaration_probe(editor), printer_dpi) {
        editor.rollback(1);
        return Err(format!("{}: {reason}.", crate::inspector::NOT_APPLIED));
    }
    Ok(())
}

/// What the form is doing: adding a variable or editing the one named `key`.
#[derive(Clone, Debug, PartialEq)]
enum FormMode {
    /// A new variable.
    New,
    /// The variable with this key.
    Edit(String),
}

/// The Variables rail flyout body: the list of variables and the create/edit
/// form. It is the one place a variable is declared.
#[component]
pub(crate) fn VariableTable(
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    // Each mount has its own prefix, so two mounts never duplicate ids.
    #[props(default = "data-variables")] id_prefix: &'static str,
) -> Element {
    let mut mode = use_signal(|| Option::<FormMode>::None);
    let mut draft = use_signal(VariableDraft::default);
    let mut form_error = use_signal(String::new);
    let mut note = use_signal(String::new);
    // Opening another label or applying a preset replaces the document; a form
    // open for the previous variables must not save into the new one.
    let mut document_id = use_signal(|| editor.read().document().id);
    use_effect(move || {
        let id = editor.read().document().id;
        if id != document_id() {
            document_id.set(id);
            mode.set(None);
            form_error.set(String::new());
            note.set(String::new());
            forget_typed_numbers();
        }
    });

    let printer_dpi = try_consume_context::<crate::PrinterDpi>().and_then(|p| *p.0.peek());
    let rows: Vec<Row> = {
        let ed = editor.read();
        let (_, not_kept) =
            reyin_editor_core::store::storable_values(ed.document(), ed.variables());
        ed.document()
            .variables
            .iter()
            .enumerate()
            .map(|(index, decl)| Row {
                index,
                key: decl.key.clone(),
                label: decl.label.clone(),
                kind_label: kind_label(&decl.kind),
                kind: decl.kind.clone(),
                control_id: variable_dom_id(id_prefix, &decl.key),
                editable: KindChoice::from_decl(&decl.kind).is_some(),
                current: typed_or(
                    &decl.kind,
                    TYPED_NUMBERS.read().get(&decl.key),
                    current_value(&ed, &decl.key),
                ),
                input: value_input(&decl.kind),
                not_saved: not_kept.iter().any(|n| {
                    n.key == decl.key
                        && !matches!(
                            n.reason,
                            reyin_editor_core::store::NotKeptReason::Secret
                                | reyin_editor_core::store::NotKeptReason::Counter
                        )
                }),
            })
            .collect()
    };
    let selected_text = selected
        .read()
        .and_then(|index| {
            editor
                .read()
                .document()
                .elements
                .get(index)
                .map(|element| matches!(element, LabelElement::Text(_)))
        })
        .unwrap_or(false);
    let has_rows = !rows.is_empty();

    let save = use_callback(move |_: ()| {
        let Some(current) = mode() else {
            return;
        };
        let old = match &current {
            FormMode::New => None,
            FormMode::Edit(key) => editor
                .read()
                .document()
                .variables
                .iter()
                .find(|decl| decl.key == *key)
                .cloned(),
        };
        let decl = match draft.read().to_decl(old.as_ref()) {
            Ok(decl) => decl,
            Err(problem) => {
                form_error.set(problem);
                return;
            }
        };
        let result = apply_declaration(&mut editor.write(), &current, decl, printer_dpi);
        match result {
            Ok(()) => {
                form_error.set(String::new());
                note.set(String::new());
                mode.set(None);
            }
            Err(error) => form_error.set(error),
        }
    });

    let new_variable = move |_| {
        draft.set(VariableDraft::new(KindChoice::Text));
        form_error.set(String::new());
        note.set(String::new());
        mode.set(Some(FormMode::New));
    };

    rsx! {
        div { class: "variable-panel",
            p { class: "field-hint",
                if cfg!(kind_mobile) {
                    "A variable is filled in wherever a text prints it. Use Insert variable in a text's panel to add one. The value set here is used in the preview."
                } else {
                    "A variable is filled in wherever a text prints {{{{name}}}}. The value set here is used in the preview."
                }
            }
            p { class: "field-hint", "{SAVED_VALUES_HINT}" }
            if !cfg!(feature = "native-api") {
                p { class: "field-hint", id: "variable-data-note", "{DATA_FILE_NOTE}" }
            }
            button {
                id: "variable-new",
                r#type: "button",
                class: "text-button",
                onclick: new_variable,
                "+ New variable"
            }
            if let Some(current) = mode() {
                form {
                    class: "variable-form",
                    onsubmit: move |event| {
                        event.prevent_default();
                        save.call(());
                    },
                    h3 { class: "variable-form-title",
                        if current == FormMode::New { "New variable" } else { "Edit variable" }
                    }
                    TextField {
                        id: format!("{id_prefix}-form-key"),
                        label: "Name",
                        value: draft.read().key.clone(),
                        placeholder: "customer",
                        hint: name_hint(&draft.read().key),
                        on_input: move |value: String| draft.write().key = value,
                    }
                    SelectField {
                        id: format!("{id_prefix}-form-kind"),
                        label: "Kind",
                        value: draft.read().kind.map(KindChoice::key).unwrap_or("text").to_string(),
                        options: KindChoice::options(),
                        on_select: move |value: String| {
                            if let Some(kind) = KindChoice::from_key(&value) {
                                let mut form = draft.write();
                                form.kind = Some(kind);
                                if kind == KindChoice::Choice {
                                    if form.options.trim().is_empty() {
                                        form.options = "One\nTwo".to_string();
                                    }
                                    if !form
                                        .options
                                        .split('\n')
                                        .any(|option| option == form.default)
                                    {
                                        form.default = form
                                            .options
                                            .split('\n')
                                            .next()
                                            .unwrap_or("One")
                                            .to_string();
                                    }
                                }
                                if kind == KindChoice::Boolean {
                                    form.default = if form.default.trim() == "false" {
                                        "false".to_string()
                                    } else {
                                        "true".to_string()
                                    };
                                }
                            }
                        },
                    }
                    match draft.read().kind.unwrap_or(KindChoice::Text) {
                        KindChoice::Text => rsx! {
                            TextField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default value",
                                value: draft.read().default.clone(),
                                hint: "Printed when nothing else fills the variable.",
                                on_input: move |value: String| draft.write().default = value,
                            }
                            TextField {
                                id: format!("{id_prefix}-form-max-len"),
                                label: "Longest text",
                                value: draft.read().max_len.clone(),
                                placeholder: "no limit",
                                input_type: "number",
                                hint: "Characters; leave empty for no limit.",
                                on_input: move |value: String| draft.write().max_len = value,
                            }
                        },
                        KindChoice::Multiline => rsx! {
                            TextAreaField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default value",
                                value: draft.read().default.clone(),
                                hint: MULTILINE_DEFAULT_HINT,
                                on_apply: move |value: String| {
                                    draft.write().default = value;
                                    Ok(())
                                },
                            }
                            TextField {
                                id: format!("{id_prefix}-form-max-len"),
                                label: "Longest text",
                                value: draft.read().max_len.clone(),
                                placeholder: "no limit",
                                input_type: "number",
                                hint: "Characters; leave empty for no limit.",
                                on_input: move |value: String| draft.write().max_len = value,
                            }
                        },
                        KindChoice::Number => rsx! {
                            TextField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default value",
                                value: draft.read().default.clone(),
                                placeholder: "12.5",
                                hint: "A number; comma or point as the decimal mark.",
                                on_input: move |value: String| draft.write().default = value,
                            }
                            TextField {
                                id: format!("{id_prefix}-form-pattern"),
                                label: "Number format",
                                value: draft.read().pattern.clone(),
                                placeholder: "#,##0.00",
                                hint: "Optional; for example #,##0.00.",
                                on_input: move |value: String| draft.write().pattern = value,
                            }
                        },
                        KindChoice::Date => rsx! {
                            TextField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default date",
                                value: draft.read().default.clone(),
                                placeholder: "2026-11-27",
                                hint: "YYYY-MM-DD or RFC 3339. Leave empty when a rule supplies the date.",
                                on_input: move |value: String| draft.write().default = value,
                            }
                            TextField {
                                id: format!("{id_prefix}-form-rule"),
                                label: "Rule",
                                value: draft.read().date_rule.clone(),
                                placeholder: "today+3d",
                                hint: "today, now, today+3d, now-1w. A default wins over the rule.",
                                on_input: move |value: String| draft.write().date_rule = value,
                            }
                            p { class: "field-hint",
                                "Write the date with a format where it is used: {{{{date key \"dd/MM/yyyy\"}}}}."
                            }
                        },
                        KindChoice::Boolean => rsx! {
                            SelectField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default value",
                                value: draft.read().default.trim().to_string(),
                                options: vec![
                                    ("true".to_string(), "True".to_string()),
                                    ("false".to_string(), "False".to_string()),
                                ],
                                on_select: move |value: String| draft.write().default = value,
                            }
                        },
                        KindChoice::Choice => rsx! {
                            TextAreaField {
                                id: format!("{id_prefix}-form-options"),
                                label: "Options",
                                value: draft.read().options.clone(),
                                placeholder: "Small\nMedium\nLarge",
                                hint: "One option per line; a comma stays part of its option.",
                                on_apply: move |value: String| {
                                    draft.write().options = value;
                                    Ok(())
                                },
                            }
                            TextField {
                                id: format!("{id_prefix}-form-default"),
                                label: "Default option",
                                value: draft.read().default.clone(),
                                hint: "One of the options above, exactly as written.",
                                on_input: move |value: String| draft.write().default = value,
                            }
                        },
                    }
                    if !form_error().is_empty() {
                        p { class: "field-hint error", role: "alert", "{form_error}" }
                    }
                    div { class: "variable-actions",
                        button { r#type: "submit", class: "primary", "Save" }
                        button {
                            r#type: "button",
                            class: "text-button",
                            onclick: move |_| {
                                form_error.set(String::new());
                                mode.set(None);
                            },
                            "Cancel"
                        }
                    }
                }
            }
            if !note().is_empty() {
                p { class: "field-hint error", role: "alert", "{note}" }
            }
            if !has_rows && mode().is_none() {
                p { class: "field-hint",
                    "This label has no variables. Create one, then insert it into a text element."
                }
            }
            for row in rows {
                {
                    let index = row.index;
                    let key = row.key.clone();
                    let label = row.label.clone();
                    let kind_label = row.kind_label.clone();
                    let kind = row.kind.clone();
                    let control_id = row.control_id.clone();
                    let editable = row.editable;
                    let input = row.input;
                    let current = row.current.clone();
                    let not_saved = row.not_saved;
                    let input_key = key.clone();
                    let insert_key = key.clone();
                    let delete_key = key.clone();
                    rsx! {
                        div { class: "variable-row", key: "{key}",
                            div { class: "variable-row-head",
                                VariableRowLabel { value: display_text(&key, MAX_SHOWN_LABEL) }
                                span { class: "variable-kind", "{kind_label}" }
                            }
                            if label != key && !label.is_empty() {
                                p { class: "field-hint", "{display_text(&label, MAX_SHOWN_LABEL)}" }
                            }
                            if input == ValueInput::Hidden {
                                p { class: "field-hint",
                                    "This value is filled by its template or batch."
                                }
                            } else {
                                label { r#for: "{control_id}", "Value" }
                                {
                                    let on_change = move |event: FormEvent| {
                                        match value_from_text(&kind, &event.value()) {
                                            Ok(value) => {
                                                if matches!(kind, VariableKind::Number { .. }) {
                                                    TYPED_NUMBERS.write().insert(input_key.clone(), event.value());
                                                }
                                                editor.write().apply(Command::SetVariable {
                                                    name: input_key.clone(),
                                                    value,
                                                }).ok();
                                                note.set(String::new());
                                            }
                                            Err(error) => note.set(error),
                                        }
                                    };
                                    if let ValueInput::Secret(multiline) = input {
                                        rsx! {
                                            SecretValueBox { id: control_id.clone(), value: current.clone(), multiline, on_change }
                                        }
                                    } else if input == ValueInput::Multiline {
                                        // A single-line box drops the line breaks.
                                        rsx! {
                                            textarea {
                                                id: "{control_id}",
                                                rows: "3",
                                                value: "{current}",
                                                onchange: on_change,
                                            }
                                        }
                                    } else {
                                        rsx! {
                                            input {
                                                id: "{control_id}",
                                                value: "{current}",
                                                onchange: on_change,
                                            }
                                        }
                                    }
                                }
                            }
                            if not_saved {
                                p { class: "field-hint", "{NOT_SAVED_HINT}" }
                            }
                            if !editable {
                                p { class: "field-hint",
                                    "Declared by the template or batch; edit it there."
                                }
                            }
                            div { class: "variable-actions",
                                button {
                                    r#type: "button",
                                    class: "text-button",
                                    id: "variable-append-{index}",
                                    disabled: !selected_text,
                                    title: if selected_text {
                                        "Add this variable to the end of the selected text element"
                                    } else {
                                        "Select a text element first"
                                    },
                                    onclick: move |_| {
                                        let selected_index = *selected.read();
                                        match insert_reference(
                                            &mut editor.write(),
                                            selected_index,
                                            &insert_key,
                                        ) {
                                            Ok(()) => note.set(String::new()),
                                            Err(error) => note.set(error),
                                        }
                                    },
                                    "Add to end"
                                }
                                if editable {
                                    button {
                                        r#type: "button",
                                        class: "text-button",
                                        id: "variable-edit-{index}",
                                        onclick: move |_| {
                                            let decl = editor
                                                .read()
                                                .document()
                                                .variables
                                                .get(index)
                                                .cloned();
                                            if let Some(decl) = decl
                                                && let Some(next) = VariableDraft::from_decl(&decl)
                                            {
                                                draft.set(next);
                                                form_error.set(String::new());
                                                note.set(String::new());
                                                mode.set(Some(FormMode::Edit(decl.key.clone())));
                                            }
                                        },
                                        "Edit"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "text-button danger",
                                    id: "variable-delete-{index}",
                                    onclick: move |_| {
                                        match editor.write().remove_variable(&delete_key) {
                                            Ok(()) => note.set(String::new()),
                                            Err(error) => note.set(format!("{error}")),
                                        }
                                    },
                                    "Delete"
                                }
                            }
                        }
                    }
                }
            }
            if has_rows {
                p { class: "field-hint", {if cfg!(kind_mobile) { "Press Return or tap outside the box to update the label." } else { "Press Enter or click away to update the label." }} }
                {crate::native_use_with_data()}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus_harness::assert_corpus_inert;
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    use reyin_model::label::LabelDocument;

    fn doc(text: &str) -> LabelDocument {
        let mut document = crate::test_label_document(50_000, 30_000);
        document.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text",
                "id": "greeting",
                "text": text,
                "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 5000}
            }))
            .expect("text element"),
        ];
        document
    }

    fn text_variable(key: &str, value: &str) -> VariableDecl {
        VariableDecl {
            key: key.into(),
            kind: VariableKind::Text { max_len: None },
            label: key.into(),
            required: false,
            default: Some(Value::String(value.into())),
        }
    }

    #[test]
    fn the_form_builds_the_kinds_it_offers() {
        let mut text = VariableDraft::new(KindChoice::Text);
        text.key = "customer".into();
        text.default = "Ada".into();
        assert_eq!(
            text.to_decl(None).expect("text"),
            text_variable("customer", "Ada")
        );

        let mut number = VariableDraft::new(KindChoice::Number);
        number.key = "qty".into();
        number.default = "12,5".into();
        number.pattern = "#,##0.00".into();
        let decl = number.to_decl(None).expect("number");
        assert!(
            matches!(decl.kind, VariableKind::Number { pattern: Some(pattern) } if pattern == "#,##0.00")
        );
        assert_eq!(decl.default, serde_json::json!(12.5).into());

        let mut date = VariableDraft::new(KindChoice::Date);
        date.key = "due".into();
        date.date_rule = "today+3d".into();
        let decl = date.to_decl(None).expect("date with a rule");
        assert_eq!(
            decl.kind,
            VariableKind::Date {
                rule: Some("today+3d".into())
            }
        );
        assert_eq!(decl.default, None);

        let mut multiline = VariableDraft::new(KindChoice::Multiline);
        multiline.key = "note".into();
        multiline.default = "first line\nsecond line".into();
        let decl = multiline.to_decl(None).expect("multiline");
        assert_eq!(
            decl.default,
            Some(Value::String("first line\nsecond line".into()))
        );

        let mut choice = VariableDraft::new(KindChoice::Choice);
        choice.key = "size".into();
        choice.options = "Small, red\nMedium".into();
        choice.default = "Medium".into();
        let decl = choice.to_decl(None).expect("choice");
        assert!(
            matches!(&decl.kind, VariableKind::Choice { options } if options == &["Small, red".to_string(), "Medium".to_string()])
        );
        assert_eq!(decl.default, Some(Value::String("Medium".into())));
    }

    #[test]
    fn the_form_refuses_an_empty_default_for_a_new_variable() {
        let mut draft = VariableDraft::new(KindChoice::Text);
        draft.key = "customer".into();
        assert!(draft.to_decl(None).is_err());
        draft.default = "Ada".into();
        assert!(draft.to_decl(None).is_ok());

        let mut date = VariableDraft::new(KindChoice::Date);
        date.key = "due".into();
        assert!(date.to_decl(None).is_err(), "no date and no rule");
        date.date_rule = "today".into();
        assert!(date.to_decl(None).is_ok(), "the rule supplies the date");
    }

    #[test]
    fn appending_a_reference_adds_it_and_resolves_to_the_default() {
        let mut editor = Editor::new(doc("Hello, "));
        editor
            .add_variable(text_variable("name", "World"), 0)
            .expect("add");
        insert_reference(&mut editor, Some(0), "name").expect("insert");
        let LabelElement::Text(text) = &editor.document().elements[0] else {
            panic!("text");
        };
        assert_eq!(text.text, "Hello, {{name}}");
        let resolved = editor
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        assert_eq!(resolved.text_of("greeting"), Some("Hello, World"));
        editor.undo().expect("insert is one undo step");
        let LabelElement::Text(text) = &editor.document().elements[0] else {
            panic!("text");
        };
        assert_eq!(text.text, "Hello, ");
    }

    #[test]
    fn inserting_refuses_a_non_text_selection() {
        use crate::palette::Kind;
        let mut editor = Editor::new(crate::test_label_document(50_000, 30_000));
        crate::palette::add(&mut editor, Kind::Qr).expect("QR");
        let index = editor.document().elements.len() - 1;
        let error = insert_reference(&mut editor, Some(index), "name").expect_err("refused");
        assert!(error.contains("not text"), "{error}");
        let error = insert_reference(&mut editor, None, "name").expect_err("refused");
        assert!(error.contains("Select a text element"), "{error}");
    }

    #[test]
    fn a_used_variable_cannot_be_deleted_from_the_panel() {
        let mut editor = Editor::new(doc("Hello, {{name}}"));
        editor
            .add_variable(text_variable("name", "World"), 0)
            .expect("add");
        let error = editor.remove_variable("name").expect_err("used");
        assert!(
            format!("{error}").contains("text element `greeting`"),
            "{error}"
        );
        assert_eq!(editor.document().variables.len(), 1);
    }

    #[test]
    fn an_edit_keeps_a_custom_label_and_a_missing_default() {
        let mut old = text_variable("customer", "");
        old.label = "Customer name".into();
        old.default = None;
        let mut draft = VariableDraft::from_decl(&old).expect("form");
        draft.key = "buyer".into();
        let decl = draft.to_decl(Some(&old)).expect("rename");
        assert_eq!(decl.key, "buyer");
        assert_eq!(decl.label, "Customer name");
        assert_eq!(decl.default, None);
    }

    #[test]
    fn hostile_labels_are_shown_as_inert_text() {
        for raw in XSS_CORPUS {
            let shown = display_text(raw, MAX_SHOWN_LABEL);
            let mut dom = VirtualDom::new_with_props(
                VariableRowLabel,
                VariableRowLabelProps {
                    value: shown.clone(),
                },
            );
            let html = {
                dom.rebuild_in_place();
                dioxus_ssr::render(&dom)
            };
            if shown.as_str().contains('<') {
                assert!(
                    !html.contains(shown.as_str()),
                    "the markup is escaped for {raw:?}: {html}"
                );
            }
        }
    }

    #[test]
    fn the_panel_says_what_save_keeps_and_marks_a_value_it_does_not() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut editor = Editor::new(doc("Hello, {{name}}"));
                editor
                    .add_variable(text_variable("name", "World"), 0)
                    .expect("add");
                let logo = serde_json::from_value(serde_json::json!({
                    "key": "logo", "kind": {"type": "image"}, "label": "Logo"
                }))
                .expect("image variable");
                editor.add_variable(logo, 1).expect("add");
                editor
                    .apply(Command::SetVariable {
                        name: "logo".into(),
                        value: Some(serde_json::json!(format!("sha256:{}", "0".repeat(64)))),
                    })
                    .expect("typed");
                editor
            });
            let selected = use_signal(|| Some(0usize));
            rsx! { VariableTable { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(SAVED_VALUES_HINT), "{html}");
        assert_eq!(
            html.matches(NOT_SAVED_HINT).count(),
            1,
            "only the logo row: {html}"
        );
        let logo_row = html.find("variable-append-1").expect("logo row");
        assert!(html.find(NOT_SAVED_HINT).expect("hint") < logo_row);
        assert!(
            html.find("variable-append-0").expect("name row")
                < html.find(NOT_SAVED_HINT).expect("hint")
        );
    }

    #[test]
    fn the_panel_mounts_and_shows_the_new_variable_action() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut editor = Editor::new(doc("Hello, {{name}}"));
                editor
                    .add_variable(text_variable("name", "World"), 0)
                    .expect("add");
                editor
            });
            let selected = use_signal(|| Some(0usize));
            rsx! { VariableTable { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("variable-new"),
            "the new action is drawn: {html}"
        );
        assert!(
            html.contains("variable-append-0"),
            "the append action is drawn: {html}"
        );
        assert!(
            html.contains("variable-edit-0"),
            "the edit action is drawn: {html}"
        );
        assert!(
            html.contains("variable-delete-0"),
            "the delete action is drawn: {html}"
        );
    }

    #[test]
    fn value_rows_store_the_kinds_type_and_clear_on_an_empty_box() {
        assert_eq!(
            value_from_text(&VariableKind::Number { pattern: None }, "12,5").expect("number"),
            Some(serde_json::json!(12.5))
        );
        assert!(value_from_text(&VariableKind::Number { pattern: None }, "twelve").is_err());
        assert_eq!(
            value_from_text(&VariableKind::Boolean, "yes").expect("boolean"),
            Some(Value::Bool(true))
        );
        assert_eq!(
            value_from_text(&VariableKind::Boolean, "false").expect("boolean"),
            Some(Value::Bool(false))
        );
        assert_eq!(
            value_from_text(&VariableKind::Text { max_len: None }, "Ada").expect("text"),
            Some(Value::String("Ada".into()))
        );
        assert_eq!(
            value_from_text(&VariableKind::Text { max_len: None }, "").expect("empty"),
            None
        );
        assert_eq!(
            value_input(&VariableKind::Secret { multiline: false }),
            ValueInput::Secret(false)
        );
        assert_eq!(
            value_from_text(&VariableKind::Secret { multiline: false }, "pa;ss:word")
                .expect("secret"),
            Some(Value::String("pa;ss:word".into()))
        );
        assert!(value_from_text(&VariableKind::Secret { multiline: false }, "a\nb").is_err());
        assert_eq!(
            value_from_text(&VariableKind::Secret { multiline: true }, "a\nb").expect("key"),
            Some(Value::String("a\nb".into()))
        );
        assert_eq!(
            value_input(&VariableKind::Number { pattern: None }),
            ValueInput::Number
        );
    }

    #[test]
    fn a_number_box_keeps_the_typed_text_while_the_value_stands() {
        let kind = VariableKind::Number { pattern: None };
        let typed = "12.50".to_string();
        assert_eq!(typed_or(&kind, Some(&typed), "12.5".into()), "12.50");
        assert_eq!(typed_or(&kind, Some(&typed), "3.0".into()), "3.0");
        assert_eq!(typed_or(&kind, None, "12.5".into()), "12.5");
    }

    /// The panel is built again each time it is opened (on a phone it is a screen of its own):
    /// the text typed into a number's box is still there.
    #[test]
    fn a_typed_number_text_survives_closing_and_opening_the_panel() {
        use crate::inspector_tests::{element_id, form_event, install_test_converter};
        static SHOWN: GlobalSignal<bool> = Signal::global(|| true);
        install_test_converter();
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut editor = Editor::new(doc("{{price}}"));
                let price = VariableDecl {
                    key: "price".into(),
                    kind: VariableKind::Number { pattern: None },
                    label: "Price".into(),
                    required: false,
                    default: Some(serde_json::json!(1)),
                };
                editor.add_variable(price, 0).expect("add");
                editor
            });
            let selected = use_signal(|| None::<usize>);
            rsx! { if SHOWN() { VariableTable { editor, selected } } }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        let id = element_id(&edits, &variable_dom_id("data-variables", "price"));
        dom.runtime()
            .handle_event("change", form_event("12.50"), id);
        dom.process_events();
        dom.render_immediate_to_vec();
        assert!(dioxus_ssr::render(&dom).contains("value=\"12.50\""));
        dom.in_runtime(|| *SHOWN.write() = false);
        dom.render_immediate_to_vec();
        assert!(
            !dioxus_ssr::render(&dom).contains("12.5"),
            "the panel is closed"
        );
        dom.in_runtime(|| *SHOWN.write() = true);
        dom.render_immediate_to_vec();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("value=\"12.50\""), "{html}");
        // Another label replacing this one drops the text.
        dom.in_runtime(forget_typed_numbers);
        dom.in_runtime(|| *SHOWN.write() = false);
        dom.render_immediate_to_vec();
        dom.in_runtime(|| *SHOWN.write() = true);
        dom.render_immediate_to_vec();
        assert!(dioxus_ssr::render(&dom).contains("value=\"12.5\""));
    }

    #[test]
    fn a_number_override_reaches_the_resolver_as_a_number() {
        let mut editor = Editor::new(doc("{{qty}}"));
        editor
            .add_variable(
                VariableDecl {
                    key: "qty".into(),
                    kind: VariableKind::Number { pattern: None },
                    label: "Qty".into(),
                    required: false,
                    default: Some(serde_json::json!(1)),
                },
                0,
            )
            .expect("add");
        let value = value_from_text(&VariableKind::Number { pattern: None }, "12,5")
            .expect("number")
            .expect("some");
        editor
            .apply(Command::SetVariable {
                name: "qty".into(),
                value: Some(value),
            })
            .expect("set");
        let resolved = editor
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        assert_eq!(resolved.text_of("greeting"), Some("12.5"));
    }

    /// A hidden multi-line secret draws no text area and no value, only a hint, until Show
    /// is pressed (some browsers do not mask a text area).
    #[test]
    fn a_hidden_multiline_secret_is_not_drawn_until_show_is_pressed() {
        use crate::inspector_tests::{click_event, element_id, install_test_converter};
        install_test_converter();
        fn app() -> Element {
            rsx! {
                SecretValueBox {
                    id: "rail-variables-key",
                    value: "line-one-secret\nline-two-secret",
                    multiline: true,
                    on_change: |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        let hidden = dioxus_ssr::render(&dom);
        assert!(!hidden.contains("<textarea"), "{hidden}");
        assert!(!hidden.contains("line-one-secret"), "{hidden}");
        assert!(hidden.contains("Hidden. Press Show"), "{hidden}");
        assert!(hidden.contains("aria-pressed=\"false\""), "{hidden}");
        // While hidden, the Show button carries the control id, so a "Go to" lands on it.
        dom.runtime().handle_event(
            "click",
            click_event(),
            element_id(&edits, "rail-variables-key"),
        );
        dom.process_events();
        dom.render_immediate_to_vec();
        let shown = dioxus_ssr::render(&dom);
        assert!(shown.contains("<textarea"), "{shown}");
        assert!(shown.contains("line-one-secret"), "{shown}");
        assert!(shown.contains("id=\"rail-variables-key-show\""), "{shown}");
        assert!(shown.contains("aria-pressed=\"true\""), "{shown}");
    }

    #[test]
    fn a_multiline_value_shows_its_two_lines() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut document = doc("{{sender}}");
                document.variables = vec![VariableDecl {
                    key: "sender".into(),
                    kind: VariableKind::Multiline { max_len: None },
                    label: "Sender".into(),
                    required: false,
                    default: Some(Value::String("NORTHLINE SUPPLY\nOutbound".into())),
                }];
                Editor::new(document)
            });
            let selected = use_signal(|| None::<usize>);
            rsx! { VariableTable { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        // A single-line box drops the break; a text area keeps it.
        assert!(
            html.contains("<textarea"),
            "a multiline value is shown in a text area: {html}"
        );
        assert!(
            html.contains("NORTHLINE SUPPLY\nOutbound"),
            "the break between the two lines is kept: {html}"
        );
        assert_eq!(
            value_input(&VariableKind::Multiline { max_len: None }),
            ValueInput::Multiline
        );
        assert_eq!(
            value_from_text(
                &VariableKind::Multiline { max_len: None },
                "NORTHLINE SUPPLY\nOutbound"
            )
            .expect("multiline"),
            Some(Value::String("NORTHLINE SUPPLY\nOutbound".into()))
        );
    }

    #[test]
    fn the_panel_says_which_kinds_are_edited_by_their_template() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut document = doc("Hello");
                document.variables = vec![
                    VariableDecl {
                        key: "code".into(),
                        kind: VariableKind::Secret { multiline: false },
                        label: "Code".into(),
                        required: false,
                        default: None,
                    },
                    VariableDecl {
                        key: "serial".into(),
                        kind: VariableKind::Counter {
                            start: 1,
                            step: 1,
                            pad: 4,
                        },
                        label: "Serial".into(),
                        required: false,
                        default: None,
                    },
                ];
                Editor::new(document)
            });
            let selected = use_signal(|| None::<usize>);
            rsx! { VariableTable { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("Declared by the template or batch; edit it there."),
            "the unsupported kinds say where they are edited: {html}"
        );
        assert!(
            html.contains("This value is filled by its template or batch."),
            "a hidden value says why there is no box: {html}"
        );
        // A secret has a masked box that says it stays out of the file.
        assert!(html.contains(r#"type="password""#), "{html}");
        assert!(html.contains(r#"autocomplete="new-password""#), "{html}");
        assert!(html.contains(r#"data-1p-ignore="true""#), "{html}");
        assert!(html.contains("Not saved in the file."), "{html}");
    }

    #[test]
    fn a_typed_secret_stays_out_of_the_saved_file_and_is_no_unsaved_edit() {
        let mut document = doc("Hello");
        document.variables = vec![VariableDecl {
            key: "code".into(),
            kind: VariableKind::Secret { multiline: false },
            label: "Code".into(),
            required: false,
            default: None,
        }];
        let mut editor = Editor::new(document);
        let saved_print = crate::file_bar::fingerprint(&editor);
        let value = value_from_text(&VariableKind::Secret { multiline: false }, "hunter2-secret")
            .expect("secret");
        editor
            .apply(Command::SetVariable {
                name: "code".into(),
                value,
            })
            .expect("set");
        assert_eq!(
            crate::file_bar::fingerprint(&editor),
            saved_print,
            "Save would write nothing new"
        );
        // What every platform's Save writes.
        let (saved, _) = crate::file_bar::file_text(&editor).expect("saves");
        assert!(!saved.contains("hunter2-secret"), "{saved}");
        // Reopening the saved file asks again: no value comes back.
        let (doc, values) = reyin_editor_core::store::open_label_file(&saved).expect("opens");
        let reopened = Editor::with_values(doc, values);
        assert!(reopened.variables().get("code").is_none());
    }

    #[test]
    fn a_declaration_edit_that_stops_the_label_drawing_is_rolled_back() {
        use serde_json::json;
        let mut document = crate::test_label_document(50_000, 30_000);
        document.variables = vec![text_variable("code", "1")];
        document.elements = vec![
            serde_json::from_value(json!({
                "type": "barcode", "id": "bar", "data": "{{code}}",
                "symbology": "code128", "moduleUm": 200, "heightUm": 5000,
                "frame": {"x": 1000, "y": 1000, "w": 45000, "h": 8000}
            }))
            .expect("barcode"),
        ];
        let mut editor = Editor::new(document);
        assert!(crate::props_panel::draws(&editor, None).is_ok());
        let mut long = text_variable("code", "1");
        long.default = Some(Value::String("1234567890".repeat(80)));
        let error = apply_declaration(&mut editor, &FormMode::Edit("code".into()), long, None)
            .expect_err("the barcode no longer draws");
        assert!(error.contains("Not applied"), "{error}");
        assert_eq!(
            editor.document().variables[0].default,
            Some(Value::String("1".into())),
            "the declaration is back"
        );
    }

    #[test]
    fn a_bad_default_hidden_by_a_typed_override_is_still_rolled_back() {
        use serde_json::json;
        let mut document = crate::test_label_document(50_000, 30_000);
        document.variables = vec![text_variable("code", "1")];
        document.elements = vec![
            serde_json::from_value(json!({
                "type": "barcode", "id": "bar", "data": "{{code}}",
                "symbology": "code128", "moduleUm": 200, "heightUm": 5000,
                "frame": {"x": 1000, "y": 1000, "w": 45000, "h": 8000}
            }))
            .expect("barcode"),
        ];
        let mut editor = Editor::new(document);
        // A typed value that draws today hides the declaration's own default.
        editor
            .apply(Command::SetVariable {
                name: "code".into(),
                value: Some(Value::String("1".into())),
            })
            .expect("override");
        assert!(
            crate::props_panel::draws(&editor, None).is_ok(),
            "the override draws"
        );
        let mut long = text_variable("code", "1");
        long.default = Some(Value::String("1234567890".repeat(80)));
        let error = apply_declaration(&mut editor, &FormMode::Edit("code".into()), long, None)
            .expect_err("the saved default cannot draw, override or not");
        assert!(error.contains("Not applied"), "{error}");
        assert_eq!(
            editor.document().variables[0].default,
            Some(Value::String("1".into())),
            "the declaration is back"
        );
        assert_eq!(
            editor.variables().get("code"),
            Some(&Value::String("1".into())),
            "the typed value is untouched"
        );
    }

    #[test]
    fn the_corpus_harness_sees_the_row_label_as_text() {
        assert_corpus_inert("variable row label", |value| {
            VirtualDom::new_with_props(VariableRowLabel, VariableRowLabelProps { value })
        });
    }

    /// The browser's panel says where a data file fills the variables; the desktop app has the
    /// Batch job there and says nothing.
    #[test]
    fn the_panel_points_the_browser_to_batch_job_in_the_desktop_app() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(doc("Hello")));
            let selected = use_signal(|| None::<usize>);
            rsx! { VariableTable { editor, selected } }
        }
        assert_eq!(
            DATA_FILE_NOTE,
            "To fill these variables from a data file, use Batch job in the desktop app."
        );
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert_eq!(
            html.contains("variable-data-note"),
            !cfg!(feature = "native-api"),
            "{html}"
        );
        if !cfg!(feature = "native-api") {
            assert!(html.contains(DATA_FILE_NOTE), "{html}");
        }
    }
}
