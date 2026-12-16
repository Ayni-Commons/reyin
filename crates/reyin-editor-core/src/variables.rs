//! Declared variables: checking and finding the places a key is used.
//!
//! A document declares its variables in `LabelDocument::variables`; a text,
//! barcode, 2D code, QR payload or table cell prints one with `{{key}}`. This
//! module is the one check a proposed declaration passes before it reaches the
//! document (the UI and the checked `Editor` methods both use it) and the one
//! scan that says where a key is used, so a rename or a delete can be refused
//! instead of leaving a reference that cannot resolve.
//!
//! The name rule is [`reyin_model::label::VariableDecl::key_is_valid`]; the
//! number-pattern, date-rule and choice-default rules come from
//! `reyin-templates`' own check, so this module never keeps a second copy of
//! them.

use crate::Editor;
use crate::screens::display_text;
use reyin_model::label::{Element, LabelDocument, VariableDecl, VariableKind};
use reyin_templates::{Engine, FieldKind, document_fields};
use serde_json::Value;

/// Whether `text` carries a control or invisible character: the shared display
/// rule (`display_text`) leaves it unchanged only when the text is clean. A
/// multi-line value allows a line feed; every line is checked on its own.
fn has_hidden_chars(text: &str, multiline: bool) -> bool {
    if multiline {
        text.split('\n').any(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            display_text(line, line.chars().count().saturating_add(1)).as_str() != line
        })
    } else {
        display_text(text, text.chars().count().saturating_add(1)).as_str() != text
    }
}

/// Whether a date default is one the template resolver accepts: `YYYY-MM-DD`
/// or an RFC 3339 instant.
fn date_is_valid(text: &str) -> bool {
    use std::sync::OnceLock;
    use time::format_description::FormatItem;
    use time::format_description::well_known::Rfc3339;
    static DATE_FMT: OnceLock<Vec<FormatItem<'static>>> = OnceLock::new();
    let fmt = DATE_FMT.get_or_init(|| {
        time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
            .expect("the static date format parses")
    });
    time::Date::parse(text, fmt).is_ok() || time::OffsetDateTime::parse(text, &Rfc3339).is_ok()
}

/// The problem with `decl`'s default, if any. `old` is the declaration being
/// replaced (if this is an edit): an optional variable that had no default may
/// keep none, so editing its name does not demand a value it never had.
fn default_problem(decl: &VariableDecl, old: Option<&VariableDecl>) -> Option<String> {
    let allow_missing = old.is_some_and(|old| old.default.is_none());
    if let Some(Value::String(text)) = &decl.default {
        let multiline = matches!(decl.kind, VariableKind::Multiline { .. });
        if has_hidden_chars(text, multiline) {
            return Some("The default contains a control or invisible character.".into());
        }
    }
    match &decl.kind {
        VariableKind::Text { max_len } | VariableKind::Multiline { max_len } => {
            let text = match &decl.default {
                Some(Value::String(text)) => text,
                Some(_) => return Some("The default of a text variable must be text.".into()),
                None if allow_missing => return None,
                None => return Some("Enter a default value.".into()),
            };
            if text.trim().is_empty() {
                return Some("The default value cannot be empty.".into());
            }
            if let Some(max) = max_len
                && text.chars().count() > usize::try_from(*max).unwrap_or(usize::MAX)
            {
                return Some(format!(
                    "The default is {} characters; at most {max} fit.",
                    text.chars().count()
                ));
            }
            None
        }
        VariableKind::Number { .. } => match &decl.default {
            Some(Value::Number(_)) => None,
            Some(_) => Some("The default of a number variable must be a number.".into()),
            None if allow_missing => None,
            None => Some("Enter a default number.".into()),
        },
        VariableKind::Date { rule } => {
            let default = match &decl.default {
                Some(Value::String(text)) => Some(text.as_str()),
                Some(_) => return Some("The default of a date variable must be a date.".into()),
                None => None,
            };
            if let Some(text) = default {
                if !date_is_valid(text) {
                    return Some("Enter the default date as YYYY-MM-DD or RFC 3339.".into());
                }
            } else if rule.is_none() && !allow_missing {
                return Some("Enter a default date or a rule such as today+3d.".into());
            }
            None
        }
        VariableKind::Boolean => match &decl.default {
            Some(Value::Bool(_)) => None,
            Some(_) => Some("The default of a true/false variable must be true or false.".into()),
            None if allow_missing => None,
            None => Some("Choose whether the default is true or false.".into()),
        },
        VariableKind::Choice { options } => {
            if options.is_empty() {
                return Some("Add at least one option.".into());
            }
            if options.iter().any(|option| option.trim().is_empty()) {
                return Some("Every option must have a value.".into());
            }
            if options.iter().any(|option| has_hidden_chars(option, false)) {
                return Some("An option contains a control or invisible character.".into());
            }
            if options.len()
                != options
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
            {
                return Some("Every option must be different.".into());
            }
            match &decl.default {
                Some(Value::String(text)) if options.contains(text) => None,
                Some(Value::String(_)) => Some("The default must be one of the options.".into()),
                Some(_) => Some("The default of a choice variable must be text.".into()),
                None if allow_missing => None,
                None => Some("Choose a default option.".into()),
            }
        }
        VariableKind::Secret { .. } => decl.default.is_some().then(|| {
            "A secret variable cannot have a default (it would be saved in the file).".into()
        }),
        // Other kinds keep their existing validation: the template engine checks
        // a number pattern, a date rule and a choice default for the kinds that
        // declare them; the form here only offers the kinds above.
        _ => None,
    }
}

/// Why `decl` cannot replace `old_key`'s declaration, if it cannot.
pub(crate) fn declaration_problem(
    engine: &Engine,
    document: &LabelDocument,
    decl: &VariableDecl,
    old_key: Option<&str>,
) -> Option<String> {
    if !VariableDecl::key_is_valid(&decl.key) {
        return Some(
            "The name must start with a lowercase letter and use only lowercase letters, digits and `_` (at most 64 characters)."
                .into(),
        );
    }
    if document
        .variables
        .iter()
        .any(|v| v.key == decl.key && Some(v.key.as_str()) != old_key)
    {
        return Some(format!(
            "Another variable already has the name \"{}\". Choose a different name.",
            decl.key
        ));
    }
    let old = old_key.and_then(|key| document.variables.iter().find(|v| v.key == key));
    if let Some(problem) = default_problem(decl, old) {
        return Some(problem);
    }
    // The template engine's own check: the number pattern, the date rule and a
    // choice/QR default, on a probe document holding the candidate declaration.
    let mut probe = document.clone();
    match old_key.and_then(|key| document.variables.iter().position(|v| v.key == key)) {
        Some(index) => probe.variables[index] = decl.clone(),
        None => probe.variables.push(decl.clone()),
    }
    let path = format!("variables.{}", decl.key);
    engine
        .check(&probe)
        .into_iter()
        .find(|issue| issue.severity == reyin_templates::Severity::Error && issue.path == path)
        .map(|issue| issue.message)
}

/// The document's places that print or read `key`, as sentences a person can
/// read; empty when the key is unused. The fields come from
/// `reyin_templates::document_fields`, the same walk that builds the engine's
/// parse cache, so a new templated field cannot be missed here. Element ids
/// travel through [`display_text`] because a document is untrusted input.
pub(crate) fn places(document: &LabelDocument, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for field in document_fields(document) {
        let found = if field.field == FieldKind::PrintIf {
            mentions(&field.text, key)
        } else {
            mentions_tag(&field.text, key)
        };
        if found {
            let id = display_text(&field.element_id, 60);
            out.push(match field.field {
                FieldKind::Text => format!("text element `{id}`"),
                FieldKind::Barcode => format!("barcode element `{id}`"),
                FieldKind::Matrix2d => format!("2D code element `{id}`"),
                FieldKind::ImageSource => format!("image element `{id}`"),
                FieldKind::QrLogo => format!("QR logo of element `{id}`"),
                FieldKind::QrPayload => format!("QR code payload of element `{id}`"),
                FieldKind::CounterPrefix => format!("counter prefix of element `{id}`"),
                FieldKind::CounterSuffix => format!("counter suffix of element `{id}`"),
                FieldKind::TableCell => format!("table element `{id}`"),
                FieldKind::PrintIf => format!("print condition of element `{id}`"),
            });
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Everything the engine reports as an error in `document`, as a set.
fn engine_errors(
    engine: &Engine,
    document: &LabelDocument,
) -> std::collections::BTreeSet<(String, String)> {
    engine
        .check(document)
        .into_iter()
        .filter(|issue| issue.severity == reyin_templates::Severity::Error)
        .map(|issue| (issue.path, issue.message))
        .collect()
}

/// The errors in `after` that were not in `before`, as sentences. A rename or a
/// delete that leaves a reference it did not update is caught here even if the
/// field scan above were to miss a field.
fn new_errors(
    before: &std::collections::BTreeSet<(String, String)>,
    after: &std::collections::BTreeSet<(String, String)>,
) -> Vec<String> {
    after
        .difference(before)
        .map(|(path, message)| format!("`{path}`: {message}"))
        .collect()
}

/// A variable key as words: `ssid_name` becomes "Ssid name".
fn readable_key(key: &str) -> String {
    let spaced = key.replace(['_', '-'], " ");
    let mut chars = spaced.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Whether a template text has a `{{…}}` tag that names `key`.
fn mentions_tag(text: &str, key: &str) -> bool {
    tag_mention(text, key).is_some()
}

/// Where in `text` (a byte offset) the first `{{…}}` tag that names `key` does so.
fn tag_mention(text: &str, key: &str) -> Option<usize> {
    let mut offset = 0;
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let end = after.find("}}")?;
        if let Some(at) = mention_at(&after[..end], key) {
            return Some(offset + start + 2 + at);
        }
        offset += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    None
}

/// Whether an expression (a tag's inside or a `print_if`) names `key` as a
/// bare word. Quoted string literals are skipped; a key inside one is data.
fn mentions(expr: &str, key: &str) -> bool {
    mention_at(expr, key).is_some()
}

/// The byte offset in `expr` of the first bare-word use of `key`.
fn mention_at(expr: &str, key: &str) -> Option<usize> {
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = expr.char_indices();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if word == key {
            return Some(i - word.len());
        }
        word.clear();
        if c == '"' || c == '\'' {
            quote = Some(c);
        }
    }
    (word == key).then(|| expr.len() - word.len())
}

/// Whether `text` is one `{{…}}` tag and nothing else (spaces around it aside),
/// for example `{{number price "#,##0.00"}}`.
fn is_single_tag(text: &str) -> bool {
    text.trim()
        .strip_prefix("{{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .is_some_and(|inside| !inside.contains("{{") && !inside.contains("}}"))
}

/// `expr` with every bare-word use of `old` changed to `new`; quoted string
/// literals are left alone, as in [`mentions`]. The scan is the same one, so a
/// use that `mentions` finds is a use this changes.
fn rename_word(expr: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(expr.len());
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let flush = |word: &mut String, out: &mut String| {
        out.push_str(if word == old { new } else { word });
        word.clear();
    };
    let mut chars = expr.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == q {
                quote = None;
            }
        } else if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
            if c == '"' || c == '\'' {
                quote = Some(c);
            }
        }
    }
    flush(&mut word, &mut out);
    out
}

/// A template text with `old` renamed to `new` inside its `{{…}}` tags.
fn rename_in_template(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        out.push_str(&rest[..start + 2]);
        out.push_str(&rename_word(&after[..end], old, new));
        out.push_str("}}");
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Rename `old` to `new` in every templated field of `elements`, groups
/// included. This walk mirrors `reyin_templates::document_fields`; the caller
/// checks afterwards that no use of `old` is left, so a field added there and
/// missed here is refused rather than broken.
fn rename_in_elements(elements: &mut [Element], old: &str, new: &str) {
    let tpl = |text: &mut String| *text = rename_in_template(text, old, new);
    for el in elements {
        let c = el.common_mut();
        if let Some(cond) = &mut c.print_if {
            *cond = rename_word(cond, old, new);
        }
        match el {
            Element::Text(e) => {
                let text = rename_in_template(&e.text, old, new);
                crate::text_runs::set_text(e, &text);
            }
            Element::Barcode(e) => tpl(&mut e.data),
            Element::Matrix2d(e) => tpl(&mut e.data),
            Element::Image(e) => tpl(&mut e.source),
            Element::Qr(e) => {
                e.logo.iter_mut().for_each(tpl);
                rename_in_payload(&mut e.payload, old, new);
            }
            Element::Counter(e) => {
                tpl(&mut e.prefix);
                tpl(&mut e.suffix);
            }
            Element::Table(e) => e
                .rows
                .iter_mut()
                .flatten()
                .for_each(|cell| tpl(&mut cell.text)),
            Element::Group(e) => rename_in_elements(&mut e.children, old, new),
            _ => {}
        }
    }
}

/// Rename `old` in the strings of a QR payload (its keys are never templates).
fn rename_in_payload(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::String(s) if s.contains("{{") => *s = rename_in_template(s, old, new),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|v| rename_in_payload(v, old, new)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|v| rename_in_payload(v, old, new)),
        _ => {}
    }
}

impl Editor {
    /// Why `decl` cannot be added (or cannot replace `old_key`'s declaration),
    /// if it cannot. The message is written for the person; the caller shows it
    /// next to the form.
    pub fn variable_problem(&self, decl: &VariableDecl, old_key: Option<&str>) -> Option<String> {
        declaration_problem(&self.engine, &self.document, decl, old_key)
    }

    /// The places in the document that print or read `key`, as sentences; empty
    /// when it is unused. A used variable cannot be renamed or deleted.
    pub fn variable_places(&self, key: &str) -> Vec<String> {
        places(&self.document, key)
    }

    /// The declared variables whose value `text` prints, in the order they
    /// first appear in it. A text with no such variable shows the same words
    /// whatever the values are.
    pub fn variables_shown_by(&self, text: &str) -> Vec<String> {
        let mut found: Vec<(usize, &str)> = self
            .document
            .variables
            .iter()
            .filter_map(|v| Some((tag_mention(text, &v.key)?, v.key.as_str())))
            .collect();
        found.sort_by_key(|(at, _)| *at);
        found.into_iter().map(|(_, key)| key.to_string()).collect()
    }

    /// A template text as plain words for a name or a list: each `{{…}}` tag
    /// becomes the readable names of the variables it prints ("Price" for
    /// `{{number price "0.00"}}`), set apart by spaces so adjacent tags stay
    /// separate words; a tag with no declared variable is left out. An unclosed
    /// `{{` has its braces dropped and the rest kept as typed words (the text
    /// is only a label, and braces would look like a raw template). It never
    /// holds a value, so a Secret's value cannot leak into it.
    pub fn plain_template_text(&self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push(' ');
                out.push_str(after);
                rest = "";
                break;
            };
            let tag = &rest[start..start + 2 + end + 2];
            for key in self.variables_shown_by(tag) {
                out.push(' ');
                out.push_str(&readable_key(&key));
                out.push(' ');
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// [`Editor::variables_shown_by`] for a text that is nothing but one tag
    /// (a value with optional formatting); empty for words around a tag, where
    /// the words are part of what is typed.
    pub fn variables_shown_alone(&self, text: &str) -> Vec<String> {
        if is_single_tag(text) {
            self.variables_shown_by(text)
        } else {
            Vec::new()
        }
    }

    /// Check and then declare `variable` at `index` (the variables panel's
    /// "New variable"), as one undoable edit.
    pub fn add_variable(
        &mut self,
        variable: VariableDecl,
        index: usize,
    ) -> Result<(), crate::EditError> {
        if let Some(problem) = self.variable_problem(&variable, None) {
            return Err(crate::EditError::BadVariable(problem));
        }
        self.apply(crate::Command::AddVariable {
            variable,
            index,
            runtime: None,
        })
    }

    /// Check and then replace `key`'s declaration with `variable` (the variables
    /// panel's "Edit"), as one undoable edit. A new key is written into every
    /// `{{…}}` that used the old one (in the same undo step); only a name that
    /// another variable already has is refused.
    pub fn update_variable(
        &mut self,
        key: &str,
        variable: VariableDecl,
    ) -> Result<(), crate::EditError> {
        self.update_variable_with(key, variable, rename_in_elements)
    }

    /// [`Editor::update_variable`] with the rewrite of a rename passed in, so a
    /// test can show that a rewrite that misses a use is refused.
    fn update_variable_with(
        &mut self,
        key: &str,
        variable: VariableDecl,
        rewrite: fn(&mut [Element], &str, &str),
    ) -> Result<(), crate::EditError> {
        if let Some(problem) = self.variable_problem(&variable, Some(key)) {
            return Err(crate::EditError::BadVariable(problem));
        }
        let before = engine_errors(&self.engine, &self.document);
        let mut probe = self.document.clone();
        let Some(index) = probe.variables.iter().position(|v| v.key == *key) else {
            return Err(crate::EditError::BadVariable(format!(
                "there is no variable named `{key}`"
            )));
        };
        let old = std::mem::replace(&mut probe.variables[index], variable.clone());
        let renamed = variable.key != key;
        if renamed {
            rewrite(&mut probe.elements, key, &variable.key);
        }
        // Defence in depth: the rewrite above and the field scan are written
        // apart, so a use the rewrite missed is caught by the scan, and a change
        // must never leave a reference the engine cannot resolve. Compare the
        // engine's errors before and after the candidate.
        let mut broken = new_errors(&before, &engine_errors(&self.engine, &probe));
        if renamed {
            broken.extend(places(&probe, key));
        }
        if !broken.is_empty() {
            // The details name elements and paths of the file; the person gets a
            // sentence that says what to do.
            return Err(crate::EditError::BadVariable(if renamed {
                format!(
                    "The name \"{key}\" could not be changed everywhere it is used, so nothing was changed. Choose another name, or change the texts that use it first."
                )
            } else {
                "This change would stop the label from printing, so nothing was changed.".into()
            }));
        }
        if !renamed {
            return self.apply(crate::Command::UpdateVariable {
                key: key.to_string(),
                variable,
                runtime: None,
            });
        }
        // The typed value follows the new name, as in `Command::UpdateVariable`.
        let mut values = self.variables().clone();
        crate::follow_declaration(&mut values, key, &old.kind, &variable, None);
        self.apply(crate::Command::ReplaceDocument {
            document: Box::new(probe),
            variables: Box::new(values),
        })
    }

    /// Remove `key`'s declaration (the variables panel's "Delete"), as one
    /// undoable edit. Refused while the key is used in the document.
    pub fn remove_variable(&mut self, key: &str) -> Result<(), crate::EditError> {
        let places = self.variable_places(key);
        if !places.is_empty() {
            return Err(crate::EditError::VariableInUse {
                key: key.to_string(),
                places,
            });
        }
        let before = engine_errors(&self.engine, &self.document);
        let mut probe = self.document.clone();
        let Some(index) = probe.variables.iter().position(|v| v.key == *key) else {
            return Err(crate::EditError::BadVariable(format!(
                "there is no variable named `{key}`"
            )));
        };
        probe.variables.remove(index);
        let broken = new_errors(&before, &engine_errors(&self.engine, &probe));
        if !broken.is_empty() {
            return Err(crate::EditError::VariableInUse {
                key: key.to_string(),
                places: broken,
            });
        }
        self.apply(crate::Command::RemoveVariable {
            key: key.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::corpus::XSS_CORPUS;
    use crate::{Command, EditError, Editor, store};

    fn doc() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"test",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                    {"type":"text","id":"greeting","text":"Hello, {{name}}",
                     "frame":{"x":1000,"y":1000,"w":30000,"h":5000}}
                ]}"#,
        )
        .expect("label parses")
    }

    fn number(key: &str) -> VariableDecl {
        VariableDecl {
            key: key.into(),
            kind: VariableKind::Number { pattern: None },
            label: key.into(),
            required: false,
            default: Some(serde_json::json!(1)),
        }
    }

    fn text(key: &str, default: &str) -> VariableDecl {
        VariableDecl {
            key: key.into(),
            kind: VariableKind::Text { max_len: None },
            label: key.into(),
            required: false,
            default: Some(Value::String(default.into())),
        }
    }

    #[test]
    fn a_used_variable_is_found_in_tags_and_quoted_text_is_ignored() {
        let ed = Editor::new(doc());
        assert_eq!(
            ed.variable_places("name"),
            vec!["text element `greeting`".to_string()]
        );
        assert!(ed.variable_places("other").is_empty());

        let mut quoted = doc();
        quoted.elements[0] = serde_json::from_value(serde_json::json!({
            "type": "text", "id": "prose", "text": "{{concat \"name\" \" x\"}}",
            "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}
        }))
        .expect("text");
        assert!(Editor::new(quoted).variable_places("name").is_empty());
    }

    #[test]
    fn a_template_text_reads_as_plain_words_without_values() {
        let mut ed = Editor::new(doc());
        let secret = VariableDecl {
            key: "wifi_password".into(),
            kind: VariableKind::Secret { multiline: false },
            label: "Wi-Fi password".into(),
            required: false,
            default: None,
        };
        ed.add_variable(secret, 0).expect("add");
        ed.add_variable(text("price", "9"), 1).expect("add");
        ed.add_variable(text("first", "Ada"), 2).expect("add");
        ed.add_variable(text("last", "Lovelace"), 3).expect("add");
        assert_eq!(
            ed.plain_template_text("Pay {{number price \"0.00\"}} now"),
            "Pay Price now"
        );
        assert_eq!(ed.plain_template_text("{{wifi_password}}"), "Wifi password");
        assert_eq!(ed.plain_template_text("{{unknown}} plain"), "plain");
        assert_eq!(ed.plain_template_text("{{first}}{{last}}"), "First Last");
        assert_eq!(
            ed.plain_template_text("{{concat first last}}"),
            "First Last"
        );
        assert_eq!(ed.plain_template_text("open {{price"), "open price");
        assert_eq!(ed.plain_template_text("{{"), "");
    }

    #[test]
    fn a_text_names_the_declared_variables_it_shows() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("name", "World"), 0).expect("add");
        ed.add_variable(text("other", "x"), 1).expect("add");
        assert_eq!(ed.variables_shown_by("Hi {{name}}"), ["name"]);
        assert!(
            ed.variables_shown_by("{{concat \"name\" x}} name")
                .is_empty()
        );
        // By position in the text, not in the declaration list.
        assert_eq!(
            ed.variables_shown_by("{{other}} {{name}}"),
            ["other", "name"]
        );
        // Only a lone tag is shown alone: words around it are typed.
        assert_eq!(
            ed.variables_shown_alone(" {{number name \"0.0\"}} "),
            ["name"]
        );
        assert_eq!(
            ed.variables_shown_alone("{{concat other name}}"),
            ["other", "name"]
        );
        assert!(ed.variables_shown_alone("Hi {{name}}").is_empty());
        assert!(ed.variables_shown_alone("{{name}} {{other}}").is_empty());
    }

    #[test]
    fn a_used_variable_cannot_be_deleted() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("name", "World"), 0).expect("add");

        let delete = ed.remove_variable("name");
        match delete {
            Err(EditError::VariableInUse { places, .. }) => {
                assert_eq!(places, vec!["text element `greeting`".to_string()]);
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(ed.document().variables.len(), 1);
        // The failed edit added no history: undo takes the variable away again.
        assert!(matches!(ed.undo(), Some(Command::AddVariable { .. })));
        assert!(ed.document().variables.is_empty());
    }

    #[test]
    fn renaming_a_used_variable_rewrites_every_use_in_one_undo_step() {
        let mut d = doc();
        d.elements = serde_json::from_value(serde_json::json!([
            {"type": "text", "id": "greeting", "text": "Hi {{name}} {{concat name \"name\"}} {{name2}} {{name_old}} {{number name \"#,##0.00\"}}",
             "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}, "printIf": "name"},
            {"type": "group", "id": "box", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
             "children": [
               {"type": "barcode", "id": "bc", "symbology": "code128", "data": "{{name}}",
                "moduleUm": 200, "heightUm": 5000,
                "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}}
             ]},
            {"type": "qr", "id": "qr", "payload": {"format": "url", "url": "https://x.test/{{name}}"},
             "minModuleUm": 400, "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}}
        ]))
        .expect("elements");
        let mut ed = Editor::new(d);
        for (i, key) in ["name", "name2", "name_old"].into_iter().enumerate() {
            ed.add_variable(number(key), i).expect("add");
        }
        ed.apply(Command::SetVariable {
            name: "name".into(),
            value: Some(serde_json::json!(7)),
        })
        .expect("value");
        ed.update_variable("name", number("title")).expect("rename");
        assert!(ed.variable_places("name").is_empty());
        assert_eq!(ed.variable_places("title").len(), 4);
        assert_eq!(ed.variables().get("title"), Some(&serde_json::json!(7)));
        let Element::Text(t) = &ed.document().elements[0] else {
            panic!("text");
        };
        // Quoted data and a longer name stay as they were.
        assert_eq!(
            t.text,
            "Hi {{title}} {{concat title \"name\"}} {{name2}} {{name_old}} {{number title \"#,##0.00\"}}"
        );
        assert_eq!(t.common.print_if.as_deref(), Some("title"));
        let before = ed.document().clone();
        ed.undo().expect("one undo");
        assert_eq!(ed.document().variables[0].key, "name");
        assert_eq!(ed.variable_places("name").len(), 4);
        assert_eq!(ed.variables().get("name"), Some(&serde_json::json!(7)));
        ed.redo().expect("redo");
        assert_eq!(ed.document(), &before);
    }

    #[test]
    fn a_rewrite_that_misses_a_use_makes_the_rename_refuse() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("name", "World"), 0).expect("add");
        let before = ed.document().clone();
        let refused = ed.update_variable_with("name", text("title", "World"), |_, _, _| {});
        match refused {
            Err(EditError::BadVariable(m)) => {
                assert!(m.contains("nothing was changed"), "{m}");
                assert!(!m.contains("greeting"), "no element names: {m}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(ed.document(), &before, "the label is untouched");
        assert!(
            ed.undo()
                .is_some_and(|c| matches!(c, Command::AddVariable { .. }))
        );
    }

    #[test]
    fn a_rename_onto_another_name_in_use_is_refused() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("name", "World"), 0).expect("add");
        ed.add_variable(text("title", "Dr"), 1).expect("add");
        let refused = ed.update_variable("name", text("title", "World"));
        assert!(
            matches!(refused, Err(EditError::BadVariable(m)) if m.contains("already has the name"))
        );
        assert_eq!(ed.document().variables[0].key, "name");
    }

    #[test]
    fn an_unused_variable_renames_and_deletes_with_undo() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("nickname", "Reyin"), 0).expect("add");
        ed.update_variable("nickname", text("short_name", "Reyin"))
            .expect("rename");
        assert_eq!(ed.document().variables[0].key, "short_name");
        ed.undo().expect("undo rename");
        assert_eq!(ed.document().variables[0].key, "nickname");
        ed.remove_variable("nickname").expect("delete");
        assert!(ed.document().variables.is_empty());
        ed.undo().expect("undo delete");
        assert_eq!(ed.document().variables[0].key, "nickname");
        ed.redo().expect("redo delete");
        assert!(ed.document().variables.is_empty());
    }

    #[test]
    fn names_must_be_addressable_and_unique() {
        let mut ed = Editor::new(doc());
        for key in ["Name", "1name", "na me", "name-2", "", "na\u{202E}me"] {
            assert!(
                !VariableDecl::key_is_valid(key),
                "the key rule accepts {key:?}"
            );
            assert!(
                matches!(
                    ed.add_variable(text(key, "x"), 0),
                    Err(EditError::BadVariable(_))
                ),
                "{key:?} is refused"
            );
        }
        ed.add_variable(text("name", "World"), 0).expect("first");
        assert!(matches!(
            ed.add_variable(text("name", "Again"), 1),
            Err(EditError::BadVariable(_))
        ));
        assert_eq!(ed.document().variables.len(), 1);
    }

    #[test]
    fn empty_and_wrong_defaults_are_refused() {
        let mut ed = Editor::new(doc());
        let number = VariableDecl {
            key: "qty".into(),
            kind: VariableKind::Number { pattern: None },
            label: "Qty".into(),
            required: false,
            default: Some(Value::String("three".into())),
        };
        let choice = VariableDecl {
            key: "size".into(),
            kind: VariableKind::Choice {
                options: vec!["S".into(), "M".into()],
            },
            label: "Size".into(),
            required: false,
            default: Some(Value::String("XL".into())),
        };
        let date = VariableDecl {
            key: "due".into(),
            kind: VariableKind::Date { rule: None },
            label: "Due".into(),
            required: false,
            default: None,
        };
        let blank = text("note", "   ");
        for (name, decl) in [
            ("empty text", blank),
            ("number as text", number),
            ("choice not offered", choice),
            ("date without rule or default", date),
        ] {
            assert!(
                matches!(
                    ed.add_variable(decl.clone(), 0),
                    Err(EditError::BadVariable(_))
                ),
                "{name} is refused: {:?}",
                ed.variable_problem(&decl, None)
            );
        }
        assert!(ed.document().variables.is_empty());

        let too_long = VariableDecl {
            key: "code".into(),
            kind: VariableKind::Text { max_len: Some(3) },
            label: "Code".into(),
            required: false,
            default: Some(Value::String("ABCD".into())),
        };
        assert!(ed.variable_problem(&too_long, None).is_some());
    }

    #[test]
    fn a_date_variable_with_a_rule_resolves_through_the_document() {
        use crate::DateClock;
        use reyin_templates::Record;
        use time::macros::datetime;
        let mut document = doc();
        document.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "text", "id": "due", "text": "{{date due \"dd/MM/yyyy\"}}",
                "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 5000}
            }))
            .expect("text"),
        ];
        let mut ed = Editor::new(document)
            .with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        ed.add_variable(
            VariableDecl {
                key: "due".into(),
                kind: VariableKind::Date {
                    rule: Some("today+3d".into()),
                },
                label: "Due".into(),
                required: false,
                default: None,
            },
            0,
        )
        .expect("the rule supplies the date, so no default is needed");
        let record: Record = serde_json::Map::new();
        let resolved = ed.resolve(&record).expect("resolves");
        assert_eq!(resolved.text_of("due"), Some("07/03/2026"));
    }

    #[test]
    fn hostile_corpus_names_and_defaults_are_refused_or_kept_as_text() {
        for raw in XSS_CORPUS {
            let mut ed = Editor::new(doc());
            let decl = text(raw, "value");
            let added = ed.add_variable(decl.clone(), 0);
            if VariableDecl::key_is_valid(raw) {
                assert!(added.is_ok(), "the key rule accepts {raw:?}");
                assert!(ed.document().variables[0].default.is_some());
            } else {
                assert!(
                    matches!(added, Err(EditError::BadVariable(_))),
                    "the key rule refuses {raw:?}"
                );
            }

            let decl = text("value", raw);
            let added = ed.add_variable(decl.clone(), 0);
            match added {
                Ok(()) => {
                    let stored = ed.document().variables[0]
                        .default
                        .as_ref()
                        .and_then(Value::as_str)
                        .expect("string default");
                    assert_eq!(stored, *raw, "the literal text is kept as it was typed");
                }
                Err(EditError::BadVariable(problem)) => {
                    assert!(
                        problem.contains("control or invisible") || problem.contains("empty"),
                        "the refusal says why: {problem}"
                    );
                }
                Err(other) => panic!("unexpected refusal: {other:?}"),
            }
        }
    }

    fn document_with_elements(elements: Vec<serde_json::Value>) -> LabelDocument {
        let mut document = doc();
        document.elements = elements
            .into_iter()
            .map(|element| serde_json::from_value(element).expect("element parses"))
            .collect();
        document
    }

    fn frame() -> serde_json::Value {
        serde_json::json!({"x": 1000, "y": 1000, "w": 30000, "h": 5000})
    }

    #[test]
    fn every_templated_field_is_found_renamed_and_guarded() {
        use serde_json::json;
        let cases = vec![
            (
                "text",
                json!({"type": "text", "id": "t", "text": "{{field}}", "frame": frame()}),
                "text element `t`",
            ),
            (
                "barcode",
                json!({"type": "barcode", "id": "bar", "data": "{{field}}",
                    "symbology": "code128", "moduleUm": 200, "heightUm": 5000,
                    "frame": frame()}),
                "barcode element `bar`",
            ),
            (
                "2D code",
                json!({"type": "matrix2d", "id": "dm", "data": "{{field}}",
                    "symbology": "datamatrix", "moduleUm": 250, "frame": frame()}),
                "2D code element `dm`",
            ),
            (
                "image source",
                json!({"type": "image", "id": "pic", "source": "{{field}}",
                    "frame": frame()}),
                "image element `pic`",
            ),
            (
                "QR logo",
                json!({"type": "qr", "id": "qr", "logo": "{{field}}",
                    "payload": {"format": "text", "text": "x"},
                    "minModuleUm": 400, "frame": frame()}),
                "QR logo of element `qr`",
            ),
            (
                "QR payload",
                json!({"type": "qr", "id": "qr",
                    "payload": {"format": "url", "url": "https://example.test/{{field}}"},
                    "minModuleUm": 400, "frame": frame()}),
                "QR code payload of element `qr`",
            ),
            (
                "counter prefix",
                json!({"type": "counter", "id": "counter", "name": "counter",
                    "start": 1, "step": 1, "prefix": "{{field}}",
                    "frame": frame()}),
                "counter prefix of element `counter`",
            ),
            (
                "counter suffix",
                json!({"type": "counter", "id": "counter", "name": "counter",
                    "start": 1, "step": 1, "suffix": "{{field}}",
                    "frame": frame()}),
                "counter suffix of element `counter`",
            ),
            (
                "table cell",
                json!({"type": "table", "id": "tbl", "columns": [10000, 10000],
                    "rows": [[{"text": "a"}, {"text": "{{field}}"}]],
                    "frame": frame()}),
                "table element `tbl`",
            ),
            (
                "print condition",
                json!({"type": "text", "id": "cond", "text": "x",
                    "printIf": "field", "frame": frame()}),
                "print condition of element `cond`",
            ),
            (
                "group child",
                json!({"type": "group", "id": "group",
                    "frame": {"x": 0, "y": 0, "w": 30000, "h": 10000},
                    "children": [{"type": "text", "id": "child", "text": "{{field}}",
                        "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000}}]}),
                "text element `child`",
            ),
        ];
        for (name, element, expected) in cases {
            let mut ed = Editor::new(document_with_elements(vec![element]));
            ed.add_variable(text("field", "x"), 0)
                .unwrap_or_else(|e| panic!("{name}: add failed: {e:?}"));
            ed.update_variable("field", text("renamed", "x"))
                .unwrap_or_else(|e| panic!("{name}: rename failed: {e:?}"));
            assert!(
                ed.variable_places("field").is_empty(),
                "{name}: a use is left"
            );
            assert!(
                ed.variable_places("renamed")
                    .iter()
                    .any(|place| place == expected),
                "{name}: the new name is not used in {expected}"
            );
            ed.undo().unwrap_or_else(|| panic!("{name}: undo"));
            let delete = ed.remove_variable("field").expect_err("delete is refused");
            match delete {
                EditError::VariableInUse { places, .. } => assert!(
                    places.iter().any(|place| place == expected),
                    "{name}: places {places:?} do not name {expected}"
                ),
                other => panic!("{name}: expected VariableInUse, got {other:?}"),
            }
        }
    }

    #[test]
    fn deleting_a_variable_clears_its_runtime_value_and_undo_restores_it() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("nickname", "Default"), 0)
            .expect("add");
        ed.apply(Command::SetVariable {
            name: "nickname".into(),
            value: Some(Value::String("typed".into())),
        })
        .expect("value");
        ed.remove_variable("nickname").expect("delete");
        assert!(
            ed.variables().get("nickname").is_none(),
            "the value is gone"
        );
        ed.undo().expect("undo delete");
        assert_eq!(
            ed.variables().get("nickname"),
            Some(&Value::String("typed".into())),
            "undo restores the value"
        );
        ed.remove_variable("nickname").expect("delete again");
        ed.add_variable(text("nickname", "New default"), 0)
            .expect("re-add");
        assert!(
            ed.variables().get("nickname").is_none(),
            "a re-added key starts from its default, not the deleted value"
        );
    }

    #[test]
    fn a_renames_value_follows_the_new_key_and_the_old_key_starts_clean() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("nickname", "Default"), 0)
            .expect("add");
        ed.apply(Command::SetVariable {
            name: "nickname".into(),
            value: Some(Value::String("typed".into())),
        })
        .expect("value");
        ed.update_variable("nickname", text("short_name", "Default"))
            .expect("rename");
        assert_eq!(
            ed.variables().get("short_name"),
            Some(&Value::String("typed".into())),
            "the typed value moves to the new key"
        );
        assert!(
            ed.variables().get("nickname").is_none(),
            "the old key keeps nothing"
        );
        // Re-creating the old key must show its own default, never the value
        // that moved away with the rename.
        ed.add_variable(text("nickname", "Fresh"), 1)
            .expect("re-create the old key");
        assert!(
            ed.variables().get("nickname").is_none(),
            "a re-created key starts from its default, not the renamed value"
        );
        assert_eq!(
            ed.variables().get("short_name"),
            Some(&Value::String("typed".into())),
            "the renamed key still holds the value"
        );
        // Undo the re-creation and the rename: the value is back under the key
        // the person typed it for.
        ed.undo().expect("undo re-create");
        ed.undo().expect("undo rename");
        assert_eq!(
            ed.variables().get("nickname"),
            Some(&Value::String("typed".into())),
            "undo restores the value under the old key"
        );
        assert!(ed.variables().get("short_name").is_none());
    }

    #[test]
    fn a_kind_change_or_secret_drops_the_value_and_undo_restores_it() {
        use serde_json::json;
        let mut ed = Editor::new(doc());
        ed.add_variable(text("code", "x"), 0).expect("add");
        ed.apply(Command::SetVariable {
            name: "code".into(),
            value: Some(Value::String("typed".into())),
        })
        .expect("value");
        let number = VariableDecl {
            key: "code".into(),
            kind: VariableKind::Number { pattern: None },
            label: "code".into(),
            required: false,
            default: Some(json!(1)),
        };
        ed.update_variable("code", number).expect("kind change");
        assert!(
            ed.variables().get("code").is_none(),
            "a different kind drops the value"
        );
        ed.undo().expect("undo kind change");
        assert_eq!(
            ed.variables().get("code"),
            Some(&Value::String("typed".into())),
            "undo restores the value of the old kind"
        );
        let secret = VariableDecl {
            key: "code".into(),
            kind: VariableKind::Secret { multiline: false },
            label: "code".into(),
            required: false,
            default: None,
        };
        ed.update_variable("code", secret).expect("make it secret");
        assert!(
            ed.variables().get("code").is_none(),
            "a secret drops the value"
        );
        ed.undo().expect("undo the secret change");
        assert_eq!(
            ed.variables().get("code"),
            Some(&Value::String("typed".into())),
            "undo restores the value after a secret change"
        );
    }

    #[test]
    fn a_bad_number_pattern_or_date_rule_is_refused_by_add_variable() {
        let mut ed = Editor::new(doc());
        let bad_pattern = VariableDecl {
            key: "price".into(),
            kind: VariableKind::Number {
                pattern: Some("0.0.0".into()),
            },
            label: "Price".into(),
            required: false,
            default: Some(serde_json::json!(1.0)),
        };
        match ed.add_variable(bad_pattern, 0) {
            Err(EditError::BadVariable(problem)) => {
                assert!(problem.contains("number pattern"), "{problem}");
            }
            other => panic!("expected the number pattern to be refused: {other:?}"),
        }

        let bad_rule = VariableDecl {
            key: "due".into(),
            kind: VariableKind::Date {
                rule: Some("tomorrow".into()),
            },
            label: "Due".into(),
            required: false,
            default: None,
        };
        match ed.add_variable(bad_rule, 0) {
            Err(EditError::BadVariable(problem)) => {
                assert!(problem.contains("date rule"), "{problem}");
            }
            other => panic!("expected the date rule to be refused: {other:?}"),
        }
    }

    #[test]
    fn choice_options_keep_exact_strings_and_refuse_hidden_characters() {
        let mut ed = Editor::new(doc());
        let decl = VariableDecl {
            key: "size".into(),
            kind: VariableKind::Choice {
                options: vec!["Small, red".into(), "Medium".into()],
            },
            label: "Size".into(),
            required: false,
            default: Some(Value::String("Medium".into())),
        };
        ed.add_variable(decl, 0)
            .expect("a comma stays in one option");
        let VariableKind::Choice { options } = &ed.document().variables[0].kind else {
            panic!("choice");
        };
        assert_eq!(options, &["Small, red".to_string(), "Medium".to_string()]);

        let hostile = VariableDecl {
            key: "hostile".into(),
            kind: VariableKind::Choice {
                options: vec!["Medium".into(), "bad\u{202E}option".into()],
            },
            label: "Hostile".into(),
            required: false,
            default: Some(Value::String("Medium".into())),
        };
        match ed.add_variable(hostile, 1) {
            Err(EditError::BadVariable(problem)) => {
                assert!(problem.contains("option contains a control"), "{problem}");
            }
            other => panic!("expected the option to be refused: {other:?}"),
        }
    }

    #[test]
    fn a_new_engine_error_is_the_difference_between_the_two_checks() {
        let mut before = std::collections::BTreeSet::new();
        before.insert(("old".to_string(), "old error".to_string()));
        let mut after = before.clone();
        after.insert(("new".to_string(), "new error".to_string()));
        assert_eq!(new_errors(&before, &after), vec!["`new`: new error"]);
        assert!(new_errors(&before, &before).is_empty());
    }

    #[test]
    fn a_created_variable_survives_a_save_and_load_round_trip() {
        let mut ed = Editor::new(doc());
        ed.add_variable(text("name", "World"), 0).expect("add");
        let saved = store::label_to_json(ed.document());
        let loaded = store::label_from_json(&saved).expect("the saved label loads");
        assert_eq!(loaded.variables, ed.document().variables);
        assert_eq!(loaded.variables[0].key, "name");
        assert_eq!(
            loaded.variables[0].default,
            Some(Value::String("World".into()))
        );
    }
}
