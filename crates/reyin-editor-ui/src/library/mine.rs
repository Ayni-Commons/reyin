//! Your own templates: saving the label you are editing
//! as a template in your library, starting a new label from one, and renaming or
//! removing one.
//!
//! A template lives only in the user library (`library.json`, see
//! `reyin_editor_core::store`), never among the built-in presets, so saving,
//! renaming or removing one can never touch a built-in template.
//!
//! Saving a template is not saving the label: the label keeps its own file and
//! Save, and a template is the starting point a later label is copied from. That
//! is the existing document model (a label file and a template are different
//! things, and one template starts many labels), so "Use" a template creates a
//! new editable document and saving the template back is the explicit
//! "Save as template" with the same name, which updates it.
//!
//! The rules that do not need the screen are plain functions here, so they are
//! unit tested: the name the library will store, a rename, a removal, and whether
//! removing a template would throw away the only saved copy of the label being
//! edited.

use dioxus::prelude::*;
use reyin_editor_core::DataRecord;
use reyin_editor_core::Editor;
use reyin_editor_core::library::{Preset, PresetSource};
use reyin_editor_core::store::{self, UserLibrary};
use reyin_model::label::LabelDocument;

/// Whether the "Save as template" dialog is open (the File menu and the Templates
/// surface set it).
pub(crate) static SAVE_TEMPLATE_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// The user template the current label was copied from, if any. It lets Remove
/// say that this template is the only saved copy of the label on screen.
pub(crate) static STARTED_FROM: GlobalSignal<Option<String>> = Signal::global(|| None);

/// The description every template saved from the editor carries.
pub(crate) const SAVED_DESCRIPTION: &str =
    "Saved from a label you made; it opens with the values it was saved with.";

/// Open the Save-as-template dialog.
pub(crate) fn open_save_template() {
    *SAVE_TEMPLATE_OPEN.write() = true;
}

/// Forget where the current label came from (a new label, or one opened from a
/// file): only a label copied from a template can be described that way.
pub(crate) fn forget_started_from() {
    if STARTED_FROM.peek().is_some() {
        *STARTED_FROM.write() = None;
    }
}

/// Note that the label now comes from `preset`. A built-in clears the note: only
/// your own templates can be renamed or removed.
pub(crate) fn remember_started_from(preset: &Preset) {
    *STARTED_FROM.write() = (preset.source == PresetSource::User).then(|| preset.id.clone());
}

/// The name a save will store, for the field's preview: the shared display rule,
/// trimmed, at most 80 characters, "Untitled" when nothing visible is left.
pub(crate) fn stored_name(typed: &str) -> String {
    store::clean_preset_name(typed)
}

/// Why a typed name cannot be saved yet, if it cannot. A name with no visible
/// character is refused instead of being stored as "Untitled": the person would
/// not find it again in the list.
pub(crate) fn name_problem(typed: &str) -> Option<&'static str> {
    if !store::preset_name_is_blank(typed) {
        // "Untitled" typed on purpose is a real name, like any other.
        return None;
    }
    if typed.trim().is_empty() {
        Some("Give the template a name.")
    } else {
        Some("That name has no visible characters. Type letters or digits.")
    }
}

/// A note for a name the shared display rule changes, so the person sees the name
/// they will get before saving (a hidden character can make two names look alike).
pub(crate) fn name_note(typed: &str) -> Option<String> {
    let cleaned = stored_name(typed);
    if typed.trim() == cleaned {
        None
    } else {
        Some(format!(
            "Control and invisible characters are removed: it is saved as \"{cleaned}\"."
        ))
    }
}

/// What a save stored.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedTemplate {
    /// The library id (`user:<n>`).
    pub id: String,
    /// The name stored after cleaning.
    pub name: String,
    /// The template this save replaced, kept exactly so the update can be undone.
    pub previous: Option<Preset>,
}

impl SavedTemplate {
    /// Whether this save replaced an existing template (the dialog's primary
    /// action then says "Update template", not "Save template").
    pub(crate) fn replaced(&self) -> bool {
        self.previous.is_some()
    }
}

/// The template called `name` (as it will be stored) that a save would update.
pub(crate) fn existing_template(library: &UserLibrary, name: &str) -> Option<Preset> {
    let name = stored_name(name);
    library.presets.iter().find(|p| p.name == name).cloned()
}

/// The built-in template called `name` (as it will be stored), if any: a save is
/// a separate copy, and the person is told the built-in stays as it is.
pub(crate) fn builtin_with_name(name: &str) -> Option<String> {
    let name = stored_name(name);
    crate::library::presets::builtin()
        .iter()
        .find(|p| p.source != PresetSource::User && p.name == name)
        .map(|p| p.name.clone())
}

/// Save `document` (with `sample` variable values) as a template called `name` in
/// `library`; returns what was stored. A template with the same name is updated
/// (the library format replaces by name). A built-in is never touched: built-in
/// presets are not in the library at all.
pub(crate) fn save_template(
    library: &mut UserLibrary,
    name: &str,
    document: &LabelDocument,
    sample: &DataRecord,
) -> Result<SavedTemplate, String> {
    let name = stored_name(name);
    let previous = library.presets.iter().find(|p| p.name == name).cloned();
    let id = library
        .save_preset(&name, SAVED_DESCRIPTION, document.clone(), sample.clone())
        .map_err(|e| e.to_string())?;
    Ok(SavedTemplate { id, name, previous })
}

/// Save the label as a template through the library signal: write the library and
/// update the signal, or return why it could not be kept.
pub(crate) fn save_from_editor(
    mut library: Signal<(UserLibrary, Option<String>)>,
    name: &str,
    document: &LabelDocument,
    sample: &DataRecord,
) -> Result<SavedTemplate, String> {
    let mut lib = library.read().0.clone();
    let saved = save_template(&mut lib, name, document, sample)?;
    crate::storage::save_library(&lib)
        .map_err(|e| format!("the template could not be written: {e}"))?;
    library.set((lib, None));
    Ok(saved)
}

/// Rename the template `id` to `name` through the library signal. Refuses a name
/// another template already has, because renaming onto it would silently replace
/// that template.
pub(crate) fn rename_template(
    mut library: Signal<(UserLibrary, Option<String>)>,
    id: &str,
    name: &str,
) -> Result<String, String> {
    let mut lib = library.read().0.clone();
    let renamed = lib.rename_preset(id, name).map_err(|e| match e {
        store::StoreError::NameTaken(name) => format!(
            "A template called \"{name}\" already exists. Choose another name, or save over it with Save as template."
        ),
        other => other.to_string(),
    })?;
    crate::storage::save_library(&lib)
        .map_err(|e| format!("the rename could not be written: {e}"))?;
    library.set((lib, None));
    Ok(renamed)
}

/// Whether two documents are the same label: the same size, elements, variables
/// and print settings. The id, the name and the timestamps differ (a copy for
/// editing gets a fresh id; a template saved from a label may have been renamed),
/// so they are left out.
pub(crate) fn same_label(a: &LabelDocument, b: &LabelDocument) -> bool {
    a.media == b.media
        && a.orientation == b.orientation
        && a.margins == b.margins
        && a.variables == b.variables
        && a.elements == b.elements
        && a.print_defaults == b.print_defaults
        && a.length_mode == b.length_mode
        && a.repeat == b.repeat
}

/// Whether removing `preset` would throw away the only saved copy of the label
/// being edited: the label was copied from that template (or still holds exactly
/// its content) and has unsaved edits. Then Remove asks first.
pub(crate) fn removal_needs_confirm(
    preset: &Preset,
    editor: &Editor,
    started_from: Option<&str>,
    unsaved: bool,
) -> bool {
    if !unsaved || preset.source != PresetSource::User {
        return false;
    }
    started_from == Some(preset.id.as_str()) || same_label(&preset.document, editor.document())
}

/// Put a removed template back (the toast's Undo): only when the id is still
/// free, and with the write reported if the library cannot be written.
pub(crate) fn restore_removed_template(
    mut library: Signal<(UserLibrary, Option<String>)>,
    preset: Preset,
) -> bool {
    let mut lib = library.read().0.clone();
    if lib.presets.iter().any(|p| p.id == preset.id) {
        return false;
    }
    lib.presets.insert(0, preset.clone());
    match crate::storage::save_library(&lib) {
        Ok(()) => {
            library.set((lib, None));
            crate::ui::toast::push(
                crate::ui::toast::ToastKind::Success,
                format!("Put {} back.", preset.name),
            );
            true
        }
        Err(e) => {
            // The in-memory library keeps the removal: the write is the record.
            crate::ui::toast::push(
                crate::ui::toast::ToastKind::Error,
                format!("Could not put {} back: {e}", preset.name),
            );
            false
        }
    }
}

/// Remove `preset` from the library, keep it for the toast's Undo, and update
/// the library signal. The label itself is untouched: saving it is the person's
/// own action, and the template is only its starting point. The toast carries an
/// action, so it stays until it is dismissed (the Undo is not lost after five
/// seconds).
pub(crate) fn remove_template(
    mut library: Signal<(UserLibrary, Option<String>)>,
    preset: Preset,
    mut note: Signal<String>,
) -> bool {
    let mut lib = library.read().0.clone();
    if !lib.remove_preset(&preset.id) {
        return false;
    }
    match crate::storage::save_library(&lib) {
        Ok(()) => {
            library.set((lib, None));
            // Set even when this was the last template: the surface shows the
            // note whether or not a card is left.
            note.set(format!("Removed {}.", preset.name));
            let message = format!("Removed {}. Undo is available.", preset.name);
            let undo_preset = preset;
            crate::ui::toast::push_with_action(
                crate::ui::toast::ToastKind::Info,
                message,
                Some("Undo"),
                Some(EventHandler::new(move |_| {
                    restore_removed_template(library, undo_preset.clone());
                })),
            );
            true
        }
        Err(e) => {
            note.set(format!("Not removed: {e}"));
            false
        }
    }
}

/// Put the template a save replaced back, if it was not changed since (the same
/// rule as the preset apply undo): the save's update is reversible and a later
/// edit is never thrown away.
pub(crate) fn restore_updated_template(
    mut library: Signal<(UserLibrary, Option<String>)>,
    previous: Preset,
    saved_json: String,
) -> bool {
    let mut lib = library.read().0.clone();
    let Some(current) = lib.preset(&previous.id).cloned() else {
        crate::ui::toast::push(
            crate::ui::toast::ToastKind::Warning,
            "That template was removed after it was updated; the earlier copy was not put back.",
        );
        return false;
    };
    if serde_json::to_string(&current).ok().as_deref() != Some(saved_json.as_str()) {
        crate::ui::toast::push(
            crate::ui::toast::ToastKind::Warning,
            "That template changed after it was updated; the earlier copy was not put back.",
        );
        return false;
    }
    let at = lib
        .presets
        .iter()
        .position(|p| p.id == previous.id)
        .expect("the preset was just found");
    lib.presets[at] = previous.clone();
    match crate::storage::save_library(&lib) {
        Ok(()) => {
            library.set((lib, None));
            crate::ui::toast::push(
                crate::ui::toast::ToastKind::Success,
                format!("Put the earlier {} back.", previous.name),
            );
            true
        }
        Err(e) => {
            crate::ui::toast::push(
                crate::ui::toast::ToastKind::Error,
                format!("Could not put the earlier template back: {e}"),
            );
            false
        }
    }
}

/// Save the label from the dialog (and from Enter in its name field): the whole
/// document plus its variable values go through the one library save.
fn save_now(
    editor: Signal<Editor>,
    library: Signal<(UserLibrary, Option<String>)>,
    name: Signal<String>,
    mut note: Signal<String>,
) {
    let (document, sample) = {
        let ed = editor.read();
        (ed.document().clone(), ed.variables().clone())
    };
    match save_from_editor(library, &name.peek(), &document, &sample) {
        Ok(saved) => {
            *SAVE_TEMPLATE_OPEN.write() = false;
            // The label is now the one that template starts: Remove asks before
            // it throws this copy away.
            *STARTED_FROM.write() = Some(saved.id.clone());
            if saved.replaced() {
                let previous = saved
                    .previous
                    .clone()
                    .expect("a replaced save keeps the earlier copy");
                // An update replaced a template the person already had: keep the
                // old copy exactly, and offer it back.
                let saved_json = library
                    .peek()
                    .0
                    .preset(&saved.id)
                    .and_then(|p| serde_json::to_string(p).ok())
                    .unwrap_or_default();
                crate::ui::toast::push_with_action(
                    crate::ui::toast::ToastKind::Info,
                    format!("Updated your template {}.", saved.name),
                    Some("Undo"),
                    Some(EventHandler::new(move |_| {
                        restore_updated_template(library, previous.clone(), saved_json.clone());
                    })),
                );
            } else {
                crate::ui::toast::push(
                    crate::ui::toast::ToastKind::Success,
                    format!("Saved {} to your templates.", saved.name),
                );
            }
        }
        Err(e) => note.set(format!("Not saved: {e}")),
    }
}

/// The **Save as template** dialog: the label's name, editable, with what the
/// library will store and whether it updates a template. Mounted once by the
/// app's DialogHost; it renders nothing while closed.
#[component]
pub(crate) fn SaveAsTemplateDialog(
    editor: Signal<Editor>,
    library: Signal<(UserLibrary, Option<String>)>,
) -> Element {
    let open = SAVE_TEMPLATE_OPEN();
    // The field starts with the label's current name; every later opening
    // refreshes it through the effect below.
    let mut name = use_signal(|| editor.peek().document().name.clone());
    let mut note = use_signal(String::new);
    // The hooks run in the same order whether the dialog is open or closed;
    // only the returned tree is empty while it is closed.
    use_effect(move || {
        if SAVE_TEMPLATE_OPEN() {
            name.set(editor.peek().document().name.clone());
            note.set(String::new());
        }
    });
    if !open {
        return rsx! {};
    }
    let typed = name();
    let problem = name_problem(&typed);
    let cleaning = name_note(&typed);
    let existing = existing_template(&library.peek().0, &typed);
    let builtin_same = builtin_with_name(&typed);
    let (value_count, secret_count) = {
        let ed = editor.read();
        let variables = &ed.document().variables;
        let secret = variables
            .iter()
            .filter(|v| matches!(v.kind, reyin_model::label::VariableKind::Secret { .. }))
            .count();
        (variables.len() - secret, secret)
    };
    let name_ok = problem.is_none();
    let has_hint = problem.is_some() || cleaning.is_some();
    // Replacing a template the person already has is a deliberate second action,
    // not something "Save" does quietly.
    let primary = if existing.is_some() {
        "Update template"
    } else {
        "Save template"
    };
    let close = move |_| *SAVE_TEMPLATE_OPEN.write() = false;
    rsx! {
        crate::ui::dialog::Dialog {
            id: "save-template",
            title: "Save as template",
            focus_id: "template-name",
            on_close: move |_| close(()),
            footer: rsx! {
                button {
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| close(()),
                    "Cancel"
                }
                button {
                    id: "template-save",
                    class: "primary",
                    r#type: "button",
                    disabled: !name_ok,
                    onclick: move |_| save_now(editor, library, name, note),
                    "{primary}"
                }
            },
            div { class: "field",
                label { r#for: "template-name", "Template name" }
                input {
                    id: "template-name",
                    r#type: "text",
                    "aria-describedby": if has_hint { Some("template-name-hint") } else { None },
                    value: "{name}",
                    placeholder: "For example: Garage shelf tag",
                    oninput: move |e| name.set(e.value()),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter && name_ok {
                            e.prevent_default();
                            save_now(editor, library, name, note);
                        }
                    },
                }
                if let Some(hint) = problem {
                    p { id: "template-name-hint", class: "field-hint", role: "status", "{hint}" }
                } else if let Some(text) = cleaning {
                    p { id: "template-name-hint", class: "field-hint", "{text}" }
                }
            }
            p { class: "field-hint", "The template is saved in your own library and appears in Templates. The built-in templates stay read-only." }
            if let Some(template) = existing {
                p { class: "hint", role: "status", "A template called \"{template.name}\" already exists: updating replaces it, and Undo brings the earlier copy back." }
            }
            if let Some(template) = builtin_same {
                p { class: "hint", "The built-in \"{template}\" stays as it is; yours is saved as a separate template." }
            }
            if value_count > 0 {
                p { class: "field-hint", "{value_count} variable value(s) are kept so the preview draws at once." }
            }
            if secret_count > 0 {
                p { class: "field-hint", "{secret_count} secret variable(s): their values are never saved with a template." }
            }
            p { class: "field-hint", "Saving a template does not save the label file: keep the label with Save when you want a file of it." }
            if !note().is_empty() {
                p { class: "status", role: "status", "{note()}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_editor_core::library::blank_document;

    fn doc() -> LabelDocument {
        blank_document("Shelf tag", 40, 30).expect("blank")
    }

    /// A throwaway app-data root for a test that writes the library: the
    /// desktop build would otherwise write (and clear) the person's real
    /// `<data dir>/Reyin/library.json`. Dropped even when an assertion fails.
    #[cfg(feature = "desktop")]
    struct TempRoot(std::path::PathBuf);

    #[cfg(feature = "desktop")]
    impl TempRoot {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("reyin-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&root).expect("temp root");
            crate::storage::set_test_root(Some(root.clone()));
            Self(root)
        }
    }

    #[cfg(feature = "desktop")]
    impl Drop for TempRoot {
        fn drop(&mut self) {
            crate::storage::set_test_root(None);
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_saved_label_becomes_a_user_template_with_its_sample_values() {
        let mut lib = UserLibrary::new();
        let mut document = doc();
        document.variables = vec![reyin_model::label::VariableDecl {
            key: "name".to_string(),
            kind: reyin_model::label::VariableKind::Text { max_len: None },
            label: "Name".to_string(),
            required: true,
            default: None,
        }];
        document.elements.push(
            serde_json::from_value(serde_json::json!({
                "type": "text", "id": "t", "text": "{{name}}",
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
            }))
            .expect("text"),
        );
        let mut sample = DataRecord::new();
        sample.insert("name".into(), "Ana".into());
        let saved = save_template(&mut lib, "Garage shelf", &document, &sample).expect("saved");
        assert_eq!(saved.name, "Garage shelf");
        assert!(!saved.replaced());
        assert!(saved.previous.is_none());
        let preset = lib.preset(&saved.id).expect("the template");
        assert_eq!(preset.source, PresetSource::User);
        assert_eq!(preset.document.elements, document.elements);
        assert_eq!(
            preset.sample.get("name").and_then(|v| v.as_str()),
            Some("Ana")
        );
        // A template with the same name is updated, not duplicated.
        let mut changed = document.clone();
        changed.elements.clear();
        let again = save_template(&mut lib, "Garage shelf", &changed, &sample).expect("updated");
        assert!(again.replaced());
        assert_eq!(
            again
                .previous
                .as_ref()
                .expect("the earlier copy")
                .document
                .name,
            "Shelf tag"
        );
        assert_eq!(again.id, saved.id);
        assert_eq!(lib.presets.len(), 1);
        assert!(
            lib.preset(&saved.id)
                .expect("kept")
                .document
                .elements
                .is_empty()
        );
    }

    #[test]
    fn a_hostile_name_is_shown_cleaned_and_never_stored_as_typed() {
        // The field says what will be stored, and the stored name has no hidden
        // characters; a name with nothing visible cannot be saved from the field.
        assert_eq!(stored_name("\u{202E}Shop\u{200B} tag"), "Shop tag");
        assert_eq!(
            name_note("\u{202E}Shop\u{200B} tag").as_deref(),
            Some("Control and invisible characters are removed: it is saved as \"Shop tag\".")
        );
        assert_eq!(name_note("Shop tag"), None);
        assert_eq!(name_problem("   "), Some("Give the template a name."));
        assert_eq!(
            name_problem("\u{202E}\u{200B}"),
            Some("That name has no visible characters. Type letters or digits.")
        );
        assert_eq!(name_problem("Shop tag"), None);
        // A name typed on purpose is allowed even when it is the fallback word.
        assert_eq!(name_problem("Untitled"), None);
        assert!(!store::preset_name_is_blank("Untitled"));
        let mut lib = UserLibrary::new();
        let saved = save_template(
            &mut lib,
            "\u{202E}Shop\u{200B} tag",
            &doc(),
            &DataRecord::new(),
        )
        .expect("saved");
        assert_eq!(saved.name, "Shop tag");
        assert_eq!(lib.preset(&saved.id).expect("kept").name, "Shop tag");
    }

    #[test]
    fn a_save_never_touches_a_builtin_template() {
        let builtins = crate::library::presets::builtin();
        let builtin = builtins
            .iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a built-in template");
        assert!(builtin_with_name(&builtin.name).is_some());
        let mut lib = UserLibrary::new();
        let saved = save_template(&mut lib, &builtin.name, &builtin.document, &builtin.sample)
            .expect("saved");
        // Ours is a different, user-owned preset; the built-in is untouched.
        assert!(saved.id.starts_with("user:"));
        assert_eq!(
            builtins
                .iter()
                .find(|p| p.id == builtin.id)
                .expect("still there")
                .source,
            PresetSource::Template
        );
        assert!(!lib.presets.iter().any(|p| p.id == builtin.id));
    }

    #[test]
    fn renaming_refuses_a_name_another_template_has() {
        let mut lib = UserLibrary::new();
        let first = save_template(&mut lib, "Shelf tag", &doc(), &DataRecord::new())
            .expect("saved")
            .id;
        let second = save_template(&mut lib, "Price tag", &doc(), &DataRecord::new())
            .expect("saved")
            .id;
        assert_eq!(
            lib.rename_preset(&first, "Price tag"),
            Err(store::StoreError::NameTaken("Price tag".into()))
        );
        assert_eq!(lib.preset(&first).expect("kept").name, "Shelf tag");
        assert_eq!(lib.preset(&second).expect("kept").name, "Price tag");
    }

    #[test]
    fn removing_asks_only_when_it_is_the_only_copy_of_the_label_being_edited() {
        fn app() -> Element {
            let mut lib = UserLibrary::new();
            let document = crate::test_label_document(40_000, 30_000);
            let saved =
                save_template(&mut lib, "Mine", &document, &DataRecord::new()).expect("saved");
            let preset = lib.preset(&saved.id).expect("kept").clone();
            // A label copied from the template, with unsaved edits: the template
            // is the only saved copy, so removing it asks first.
            let mut ed = Editor::new(document.clone());
            ed.set_name("Edited");
            assert!(removal_needs_confirm(&preset, &ed, Some(&saved.id), true));
            // A label that still holds exactly the template's content is the
            // same case even without the provenance note.
            assert!(!removal_needs_confirm(&preset, &ed, None, false));
            let untouched = Editor::new(document);
            assert!(removal_needs_confirm(&preset, &untouched, None, true));
            // A different label, a saved label, or a built-in never asks.
            let other = Editor::new(crate::test_label_document(50_000, 30_000));
            assert!(!removal_needs_confirm(&preset, &other, None, true));
            assert!(!removal_needs_confirm(&preset, &untouched, None, false));
            let builtins = crate::library::presets::builtin();
            let builtin = builtins
                .iter()
                .find(|p| p.source == PresetSource::Template)
                .cloned()
                .expect("built-in");
            assert!(!removal_needs_confirm(
                &builtin,
                &untouched,
                Some("x"),
                true
            ));
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// The whole path: save the label being edited as a
    /// template, keep the library where the app keeps it, read it back after a
    /// restart, list it, start a label from it, rename it and remove it.
    #[test]
    fn a_saved_template_is_kept_across_a_restart_and_can_be_used_renamed_and_removed() {
        fn app() -> Element {
            let _guard = crate::storage::TEST_SETTINGS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // The desktop test build must never touch the real library: the whole
            // test clears and writes it. The root is restored on drop.
            #[cfg(feature = "desktop")]
            let _root = TempRoot::new("template-lifecycle");
            crate::storage::save_library(&UserLibrary::new()).expect("clear the library");
            let library = use_signal(|| (UserLibrary::new(), None));
            let note = use_signal(String::new);

            // 1. Save the label being edited as a template, with its values.
            let mut document = crate::test_label_document(40_000, 30_000);
            document.name = "Shop tag".to_string();
            document.variables = vec![reyin_model::label::VariableDecl {
                key: "name".to_string(),
                kind: reyin_model::label::VariableKind::Text { max_len: None },
                label: "Name".to_string(),
                required: true,
                default: None,
            }];
            let mut sample = DataRecord::new();
            sample.insert("name".into(), "Ana".into());
            let saved = save_from_editor(library, "Shop tag", &document, &sample).expect("saved");
            assert_eq!(saved.name, "Shop tag");

            // 2. Restart: the library is read back from the place the app stores it.
            let (loaded, problem) = crate::storage::load_library();
            assert!(problem.is_none(), "the library reads back: {problem:?}");
            assert_eq!(loaded.presets.len(), 1);
            let stored = loaded.presets[0].clone();
            assert_eq!(stored.name, "Shop tag");
            assert_eq!(stored.source, PresetSource::User);
            assert_eq!(stored.document.elements, document.elements);
            assert_eq!(
                stored.sample.get("name").and_then(|v| v.as_str()),
                Some("Ana")
            );

            // 3. The list shows it first (your own templates come first) and it
            //    is found by the search.
            let listed =
                crate::library::presets::all(&loaded.presets, &crate::library::presets::builtin());
            assert_eq!(listed[0].id, saved.id);
            assert!(
                crate::library::presets::matching(&listed, None, "shop")
                    .iter()
                    .any(|p| p.id == saved.id)
            );

            // 4. New from the template: the same content and values, a fresh id,
            //    and an editable document (its own undo history).
            let mut editor = Editor::new(crate::test_label_document(50_000, 30_000));
            crate::library::presets::apply(&mut editor, &stored).expect("applies");
            assert_eq!(editor.document().elements, document.elements);
            assert_eq!(editor.variables(), &sample);
            assert_ne!(editor.document().id, document.id, "a fresh document id");
            assert!(same_label(&stored.document, editor.document()));
            assert!(editor.rename("Edited shop tag"), "the copy is editable");
            assert!(editor.undo().is_some(), "the edit is undoable");
            assert_eq!(editor.document().name, "Shop tag");

            // 5. Rename the template: the label on the canvas keeps its own name.
            let renamed = rename_template(library, &saved.id, "Shelf tag").expect("renamed");
            assert_eq!(renamed, "Shelf tag");
            assert_eq!(
                library.read().0.preset(&saved.id).expect("kept").name,
                "Shelf tag"
            );
            assert_eq!(editor.document().name, "Shop tag");

            // 6. Remove it: the library and the stored file agree, and the label
            //    being edited is not touched.
            let preset = library.read().0.preset(&saved.id).expect("kept").clone();
            assert!(remove_template(library, preset, note));
            assert!(library.read().0.presets.is_empty());
            let (after, _) = crate::storage::load_library();
            assert!(after.presets.is_empty());
            assert_eq!(editor.document().name, "Shop tag");
            assert!(!editor.document().elements.is_empty());

            // Leave the shared in-memory store empty for the other tests.
            crate::storage::save_library(&UserLibrary::new()).expect("clear");
            rsx! { span { "template lifecycle" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// The dialog names the action: a second save under an existing name is
    /// "Update template", said before it happens, and the earlier copy is kept
    /// for Undo.
    #[test]
    fn the_dialog_says_when_it_will_update_an_existing_template() {
        fn open_with(label_name: &'static str, saved: bool) -> Element {
            let mut lib = UserLibrary::new();
            if saved {
                save_template(&mut lib, "Shop tag", &doc(), &DataRecord::new()).expect("saved");
            }
            let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
            ed.set_name(label_name);
            let editor = use_signal(|| ed);
            let library = use_signal(move || (lib, None));
            *SAVE_TEMPLATE_OPEN.write() = true;
            rsx! { SaveAsTemplateDialog { editor, library } }
        }
        let mut dom = VirtualDom::new(|| open_with("Shop tag", true));
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("already exists: updating replaces it"),
            "the update is said before it happens: {html}"
        );
        assert!(html.contains("Update template"), "{html}");
        assert!(!html.contains(">Save template<"), "{html}");
        let mut dom = VirtualDom::new(|| open_with("A different tag", true));
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("already exists"), "{html}");
        assert!(html.contains("Save template"), "{html}");
        let mut dom = VirtualDom::new(|| open_with("Shop tag", false));
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            !html.contains("already exists"),
            "nothing to update: {html}"
        );
    }

    /// The removal Undo puts the template back in the library and in the stored
    /// file, and a write that fails is reported instead of looking successful.
    #[test]
    fn the_removal_undo_restores_the_template_and_a_failed_write_is_reported() {
        fn app() -> Element {
            let _guard = crate::storage::TEST_SETTINGS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "desktop")]
            let _root = TempRoot::new("template-removal-undo");
            crate::storage::save_library(&UserLibrary::new()).expect("clear the library");
            let mut library = use_signal(|| (UserLibrary::new(), None));
            let note = use_signal(String::new);
            let mut lib = UserLibrary::new();
            let saved =
                save_template(&mut lib, "Shop tag", &doc(), &DataRecord::new()).expect("saved");
            library.set((lib, None));
            crate::storage::save_library(&library.read().0).expect("write");
            let preset = library.read().0.preset(&saved.id).expect("kept").clone();

            assert!(remove_template(library, preset.clone(), note));
            assert!(library.read().0.presets.is_empty());
            assert_eq!(
                note(),
                "Removed Shop tag.",
                "the note is set even when no card is left"
            );
            assert!(
                crate::storage::load_library().0.presets.is_empty(),
                "the removal is stored"
            );

            // Undo: back in the library and in the stored file.
            assert!(restore_removed_template(library, preset.clone()));
            assert_eq!(library.read().0.presets.len(), 1);
            assert_eq!(
                crate::storage::load_library().0.presets[0].name,
                "Shop tag",
                "the Undo is written, not only shown"
            );

            // A write that fails keeps the removal and says so.
            assert!(remove_template(library, preset.clone(), note));
            #[cfg(feature = "desktop")]
            {
                crate::storage::fail_next_library_rename();
                assert!(
                    !restore_removed_template(library, preset.clone()),
                    "the failed write is not reported as restored"
                );
                assert!(
                    library.read().0.presets.is_empty(),
                    "the in-memory library keeps the removal when the write fails"
                );
                assert!(
                    crate::storage::load_library().0.presets.is_empty(),
                    "the stored library keeps the removal when the write fails"
                );
            }
            #[cfg(not(feature = "desktop"))]
            {
                // The in-memory backend cannot fail; put it back for a clean end.
                assert!(restore_removed_template(library, preset.clone()));
            }
            rsx! { span { "removal undo" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// An update keeps the replaced template exactly; its Undo puts it back, but
    /// only while the template has not been changed again.
    #[test]
    fn the_update_undo_puts_the_earlier_copy_back() {
        fn app() -> Element {
            let _guard = crate::storage::TEST_SETTINGS_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "desktop")]
            let _root = TempRoot::new("template-update-undo");
            crate::storage::save_library(&UserLibrary::new()).expect("clear the library");
            let mut library = use_signal(|| (UserLibrary::new(), None));
            let mut lib = UserLibrary::new();
            let saved =
                save_template(&mut lib, "Shop tag", &doc(), &DataRecord::new()).expect("saved");
            library.set((lib, None));
            crate::storage::save_library(&library.read().0).expect("write");

            let mut changed = doc();
            changed.name = "Shop tag, wide".to_string();
            let again = save_from_editor(library, "Shop tag", &changed, &DataRecord::new())
                .expect("updated");
            assert_eq!(again.id, saved.id, "the same template is updated");
            let previous = again.previous.clone().expect("the earlier copy is kept");
            assert_eq!(previous.document.name, "Shelf tag");
            let saved_json =
                serde_json::to_string(library.peek().0.preset(&again.id).expect("kept"))
                    .expect("json");
            assert!(restore_updated_template(library, previous, saved_json));
            assert_eq!(
                library
                    .read()
                    .0
                    .preset(&saved.id)
                    .expect("kept")
                    .document
                    .name,
                "Shelf tag",
                "the earlier copy is back"
            );

            // A later change makes the stale Undo refuse, not overwrite it.
            let newer =
                save_from_editor(library, "Shop tag", &changed, &DataRecord::new()).expect("saved");
            let stale_previous = newer.previous.clone().expect("kept");
            let stale_json =
                serde_json::to_string(library.peek().0.preset(&saved.id).expect("kept"))
                    .expect("json");
            // Change the template after the save (a rename is enough).
            let mut lib = library.read().0.clone();
            lib.rename_preset(&saved.id, "Renamed after")
                .expect("rename");
            crate::storage::save_library(&lib).expect("write");
            library.set((lib, None));
            assert!(
                !restore_updated_template(library, stale_previous, stale_json),
                "a changed template is not overwritten by a stale Undo"
            );
            assert_eq!(
                library.read().0.preset(&saved.id).expect("kept").name,
                "Renamed after"
            );
            rsx! { span { "update undo" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn the_dialog_mounts_open_and_renders_nothing_closed() {
        fn opened() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let library = use_signal(|| (UserLibrary::new(), None));
            *SAVE_TEMPLATE_OPEN.write() = true;
            rsx! { SaveAsTemplateDialog { editor, library } }
        }
        fn closed() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let library = use_signal(|| (UserLibrary::new(), None));
            *SAVE_TEMPLATE_OPEN.write() = false;
            rsx! { SaveAsTemplateDialog { editor, library } }
        }
        let mut dom = VirtualDom::new(opened);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Save as template"), "{html}");
        assert!(html.contains("template-name"), "{html}");
        assert!(html.contains("Save template"), "{html}");
        assert!(html.contains("built-in templates stay read-only"), "{html}");
        let mut dom = VirtualDom::new(closed);
        dom.rebuild_in_place();
        assert!(!dioxus_ssr::render(&dom).contains("Save as template"));
    }
}
