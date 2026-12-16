//! Pure preset helpers for the Presets surface and the library browser
//!: the combined list, topics, printer fit and the one undoable
//! preset apply.

use crate::safe_area::Pulled;
use dioxus::prelude::*;
use reyin_editor_core::library::{self, Preset, PresetSource, PrinterLimits};
use reyin_editor_core::topics::{Topic, topics_of};
use reyin_editor_core::{DataRecord, Editor};
use reyin_model::ids::DocumentId;

thread_local! {
    /// The built-in presets are parsed once per app run.
    static BUILTIN: std::rc::Rc<Vec<Preset>> = std::rc::Rc::new(library::builtin_presets());
}

/// The built-in presets, parsed once per app run.
pub(crate) fn builtin() -> std::rc::Rc<Vec<Preset>> {
    BUILTIN.with(|b| b.clone())
}

/// The combined list the UI offers: the user's saved presets first, then the
/// built-in ones (the library order from the spec).
pub(crate) fn all(user: &[Preset], builtin: &[Preset]) -> Vec<Preset> {
    user.iter().chain(builtin.iter()).cloned().collect()
}

/// The human name for where a preset comes from.
pub(crate) fn source_label(source: PresetSource) -> &'static str {
    match source {
        PresetSource::Blank => "Blank",
        PresetSource::Template => "Template",
        PresetSource::User => "Saved",
    }
}

/// The topic names for a preset, for the detail pane.
pub(crate) fn topics_text(preset: &Preset) -> String {
    topics_of(preset)
        .iter()
        .map(|t| t.label())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a printer can print a preset (no printer means no filter).
pub(crate) fn fits(printer: Option<&PrinterLimits>, preset: &Preset) -> bool {
    printer.is_none_or(|p| p.fits(preset))
}

/// The fit sentence for the detail pane.
pub(crate) fn fit_text(printer: Option<&PrinterLimits>, preset: &Preset) -> String {
    match printer {
        None => "No printer filter".to_string(),
        Some(printer) if printer.fits(preset) => {
            format!(
                "Fits {}",
                super::display::printer_display_name(&printer.name)
            )
        }
        Some(printer) => format!(
            "Needs resizing for {} (prints up to {} mm wide)",
            super::display::printer_display_name(&printer.name),
            printer.max_width.0 / 1000
        ),
    }
}

/// Presets matching the search and the printer filter, in library order.
pub(crate) fn matching<'a>(
    presets: &'a [Preset],
    printer: Option<&PrinterLimits>,
    query: &str,
) -> Vec<&'a Preset> {
    library::filter(presets, printer, query)
}

/// Narrow an already-filtered list to one topic (All when none is chosen).
pub(crate) fn with_topic<'a>(presets: &[&'a Preset], topic: Option<Topic>) -> Vec<&'a Preset> {
    presets
        .iter()
        .copied()
        .filter(|p| topic.is_none_or(|t| topics_of(p).contains(&t)))
        .collect()
}

/// A new editor holding the preset, with its sample values set, for previews
/// and the start-up template. The applied path uses the undoable replace instead. Content
/// past the margins is already moved in, so a preview shows what Use would give.
pub(crate) fn editor_from_preset(preset: &Preset) -> Editor {
    let mut document = preset.document.clone();
    document.id = DocumentId::new();
    crate::safe_area::pull_inside(&mut document);
    let mut editor = Editor::new(document);
    for (name, value) in &preset.sample {
        editor
            .apply(reyin_editor_core::Command::SetVariable {
                name: name.clone(),
                value: Some(value.clone()),
            })
            .ok();
    }
    editor
}

/// Apply a preset to an existing editor as one undoable replace_document
/// command (D-07). The caller owns the selection and the recents list. Content past the
/// margins is moved in before the replace, so it is still one undo step; the result says how
/// much moved.
pub(crate) fn apply(editor: &mut Editor, preset: &Preset) -> Result<Pulled, String> {
    let mut document = preset.document.clone();
    document.id = DocumentId::new();
    let pulled = crate::safe_area::pull_inside(&mut document);
    editor
        .replace_document(document, preset.sample.clone())
        .map_err(|e| e.to_string())?;
    Ok(pulled)
}

/// Undo the preset apply only if the label is still exactly what the preset
/// applied. A later edit changes the fingerprint, so a stale Undo toast can
/// never delete that newer edit.
pub(crate) fn undo_preset_if_unchanged(
    mut editor: Signal<Editor>,
    applied: u64,
    previous_source: Option<String>,
) -> bool {
    if crate::file_bar::fingerprint(&editor.read()) != applied {
        // The label is no longer the template's copy, so it came from nowhere in
        // particular again: put back where it came from before the apply.
        *crate::library::mine::STARTED_FROM.write() = previous_source;
        crate::ui::toast::push(
            crate::ui::toast::ToastKind::Warning,
            "The label changed after the preset was applied; Undo will not remove a newer edit.",
        );
        return false;
    }
    if editor.write().undo().is_some() {
        // The label is the one the apply replaced, and that is where it came
        // from: a later Remove must judge that template, not the applied one.
        *crate::library::mine::STARTED_FROM.write() = previous_source;
        crate::ui::toast::push(
            crate::ui::toast::ToastKind::Info,
            "Restored the previous label.",
        );
        true
    } else {
        false
    }
}

/// The toast text for a used template, with the margins note when content moved.
fn using_text(name: &str, pulled: Pulled) -> String {
    let moved = pulled.message().map_or(String::new(), |m| format!(" {m}"));
    format!("Using {name}.{moved}")
}

/// Apply a preset through the UI signals and push the "Using name. Undo."
/// toast. Returns the applied name on success; the caller closes its overlay
/// and hands the screen to Design when on_use is set.
pub(crate) fn apply_with_undo(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    preset: &Preset,
    on_use: Option<EventHandler<()>>,
) -> Result<String, String> {
    let pulled = apply(&mut editor.write(), preset)?;
    selected.set(None);
    crate::file_bar::label_replaced();
    crate::recent::remember(&preset.id);
    // Remember where the label came from, so Remove can tell the person when a
    // template is the only saved copy of the label they are editing. The old
    // value goes with the Undo: undoing the apply puts the label back as it was,
    // including what it came from.
    let previous_source = crate::library::mine::STARTED_FROM.peek().clone();
    crate::library::mine::remember_started_from(preset);
    let name = preset.name.clone();
    let applied = crate::file_bar::fingerprint(&editor.read());
    let undo_editor = editor;
    crate::ui::toast::push_with_action(
        crate::ui::toast::ToastKind::Success,
        using_text(&name, pulled),
        Some("Undo"),
        Some(EventHandler::new(move |_| {
            undo_preset_if_unchanged(undo_editor, applied, previous_source.clone());
        })),
    );
    if let Some(on_use) = on_use {
        on_use.call(());
        // The dialog that held focus closes and the screen changes; put focus
        // on the stable Design mode tab instead of dropping it to the body.
        crate::focus_design_tab();
    }
    Ok(name)
}

/// A PNG data link of the preset's label, for the browser's detail preview.
/// The image is rendered from the same 1-bit preview path as the canvas; a
/// preset that fails to draw falls back to the text preview in the UI. The
/// result is cached per preset content so typing in the search box does not
/// re-render the picture.
pub(crate) fn preview_href(preset: &Preset) -> Option<String> {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};

    thread_local! {
        static CACHE: std::cell::RefCell<HashMap<u64, Option<String>>> =
            std::cell::RefCell::new(HashMap::new());
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    preset.id.hash(&mut hasher);
    reyin_editor_core::store::label_to_json(&preset.document).hash(&mut hasher);
    serde_json::to_string(&preset.sample)
        .unwrap_or_default()
        .hash(&mut hasher);
    let key = hasher.finish();
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let rendered = render_preview_href(preset);
    CACHE.with(|c| c.borrow_mut().insert(key, rendered.clone()));
    rendered
}

fn render_preview_href(preset: &Preset) -> Option<String> {
    use base64::Engine as _;
    let editor = editor_from_preset(preset);
    let resolved = editor.resolve(&DataRecord::new()).ok()?;
    let png = crate::preview_png(&resolved).ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin() -> Vec<Preset> {
        library::builtin_presets()
    }

    #[test]
    fn applying_a_preset_is_one_undoable_edit() {
        let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
        ed.set_name("before");
        let preset = builtin()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a template preset");
        apply(&mut ed, &preset).expect("applies");
        assert_eq!(ed.document().name, preset.document.name);
        assert_ne!(ed.document().id, preset.document.id, "a fresh document id");
        assert_eq!(ed.variables(), &preset.sample, "sample values are set");
        assert!(ed.undo().is_some());
        assert_eq!(ed.document().name, "before", "undo restores the label");
    }

    #[test]
    fn the_using_toast_carries_the_margins_note_only_when_content_moved() {
        assert_eq!(using_text("Shop", Pulled::default()), "Using Shop.");
        let pulled = Pulled {
            moved: 2,
            shrunk: 0,
        };
        assert_eq!(
            using_text("Shop", pulled),
            "Using Shop. Moved 2 items inside the margins."
        );
    }

    /// A template whose content sits past the margins is moved in when used: one undo step that
    /// restores the previous label, with the same note as opening a file. Hidden items
    /// stay, locked ones move.
    #[test]
    fn using_a_template_moves_content_inside_the_margins_in_one_undo_step() {
        let mut preset = builtin()
            .into_iter()
            .find(|p| p.source == PresetSource::Template)
            .expect("a template preset");
        let rect = |x: i32| -> reyin_model::label::Element {
            serde_json::from_value(serde_json::json!({
                "type": "rect", "id": "r", "strokeUm": 300,
                "frame": {"x": x, "y": 10_000, "w": 5_000, "h": 5_000}
            }))
            .expect("rect parses")
        };
        let mut doc = crate::test_label_document(50_000, 30_000);
        let (mut hidden, mut locked) = (rect(0), rect(1_000));
        hidden.common_mut().hidden = true;
        locked.common_mut().locked = true;
        doc.elements = vec![locked, rect(20_000), rect(500), hidden];
        preset.document = doc;

        let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
        let pulled = apply(&mut ed, &preset).expect("applies");
        assert_eq!(
            pulled.message().as_deref(),
            Some("Moved 2 items inside the margins.")
        );
        assert!(crate::safe_area::outside(ed.document()).is_empty());
        assert_eq!(
            ed.document().elements[3].common().frame.x.0,
            0,
            "the hidden item stays where it was"
        );
        assert_ne!(ed.document().id, preset.document.id, "a fresh document id");
        assert!(ed.undo().is_some(), "one undo step");
        assert!(ed.undo().is_none(), "and it was the only one");
        // A preview or start-up editor holds the moved content too.
        assert!(crate::safe_area::outside(editor_from_preset(&preset).document()).is_empty());
    }

    /// Every built-in label with a QR code passes the print path at 203 and 300 dpi: the
    /// drawn symbol is decoded back (a code that does not decode fails) and its frame keeps
    /// clear of the label edges. The decode is of the drawn picture: it proves the code is
    /// valid, not that a given printer and phone will scan it.
    #[test]
    fn every_builtin_qr_decodes_and_is_safe_to_print() {
        use reyin_model::label::Element;
        let mut report = Vec::new();
        for preset in builtin() {
            let mut qrs = Vec::new();
            for el in &preset.document.elements {
                if let Element::Qr(q) = el {
                    qrs.push(q.clone());
                }
            }
            if qrs.is_empty() {
                continue;
            }
            for dpi in [203u16, 300] {
                let mut ed = editor_from_preset(&preset);
                ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(
                    reyin_model::units::Dpi::square(dpi),
                ));
                let resolved = ed
                    .resolve(&preset.sample)
                    .unwrap_or_else(|e| panic!("{} resolves: {e}", preset.id));
                let printed = crate::preview::render_print_png(&resolved);
                let w = preset.document.media.size.width.0;
                let l = preset.document.media.size.length.map_or(i32::MAX, |l| l.0);
                for q in &qrs {
                    let f = q.common.frame;
                    let edge =
                        f.x.0
                            .min(f.y.0)
                            .min(w - f.x.0 - f.w.0)
                            .min(l - f.y.0 - f.h.0);
                    report.push(format!(
                        "{} @{dpi}: print {} frame {}x{} um edge {} um",
                        preset.id,
                        if printed.is_ok() { "OK" } else { "FAIL" },
                        f.w.0,
                        f.h.0,
                        edge
                    ));
                    if let Err(e) = &printed {
                        report.push(format!("   reason: {e}"));
                    }
                    // The quiet zone is inside the frame; the frame itself keeps clear of the edge.
                    assert!(
                        edge >= 2_000,
                        "{}: QR frame {edge} um from the label edge",
                        preset.id
                    );
                }
            }
        }
        let text = report.join("\n");
        assert!(!text.contains("FAIL"), "\n{text}");
    }

    #[test]
    fn every_builtin_has_a_topic_resolves_and_previews() {
        for preset in builtin() {
            assert!(!topics_of(&preset).is_empty(), "{} has no topic", preset.id);
            let ed = editor_from_preset(&preset);
            assert!(
                ed.resolve(&DataRecord::new()).is_ok(),
                "{} resolves",
                preset.id
            );
            assert!(preview_href(&preset).is_some(), "{} previews", preset.id);
        }
    }

    #[test]
    fn search_and_topic_narrow_the_list() {
        let all = builtin();
        let found = matching(&all, None, "address");
        assert!(!found.is_empty());
        assert!(found.iter().all(|p| p.matches("address")));
        let topic = Topic::Shipping;
        let refs: Vec<&Preset> = all.iter().collect();
        let narrowed = with_topic(&refs, Some(topic));
        assert!(narrowed.iter().all(|p| topics_of(p).contains(&topic)));
        assert_eq!(with_topic(&refs, None).len(), all.len());
        assert!(!source_label(PresetSource::User).is_empty());
    }

    #[test]
    fn a_stale_undo_toast_does_not_remove_a_newer_edit() {
        fn app() -> Element {
            let mut editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let preset = builtin()
                .into_iter()
                .find(|p| p.source == PresetSource::Template)
                .expect("a template preset");
            apply_with_undo(editor, selected, &preset, None).expect("applies");
            let applied = crate::file_bar::fingerprint(&editor.read());
            // A later edit: the stale Undo must not delete it.
            editor
                .write()
                .apply(reyin_editor_core::Command::AddElement {
                    element: serde_json::from_value(serde_json::json!({
                        "type": "text", "id": "later", "text": "later",
                        "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
                    }))
                    .expect("text"),
                    index: 0,
                })
                .expect("add");
            assert!(
                !undo_preset_if_unchanged(editor, applied, None),
                "stale Undo is refused"
            );
            assert!(
                editor
                    .read()
                    .document()
                    .elements
                    .iter()
                    .any(|e| e.common().id == "later"),
                "the newer edit stayed"
            );
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    /// The A-applied-then-undone-then-remove-B case: the apply records that the
    /// label came from A, and undoing it puts back what it came from (B), so the
    /// "only saved copy" guard judges B again instead of drifting to A.
    #[test]
    fn undoing_an_applied_template_restores_where_the_label_came_from() {
        fn app() -> Element {
            let mut editor = use_signal(|| Editor::new(crate::test_label_document(40_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let base = builtin()
                .into_iter()
                .find(|p| p.source == PresetSource::Template)
                .expect("a built-in template");
            let mut b = base.clone();
            b.id = "user:1".into();
            b.name = "B".into();
            b.source = PresetSource::User;
            // B's content is the label's, so removing B is the only-copy case.
            crate::library::presets::apply(&mut editor.write(), &b).expect("applies B");
            let mut a = base.clone();
            a.id = "user:2".into();
            a.name = "A".into();
            a.source = PresetSource::User;
            a.document.name = "A label".into();
            *crate::library::mine::STARTED_FROM.write() = Some(b.id.clone());
            apply_with_undo(editor, selected, &a, None).expect("applies A");
            assert_eq!(
                crate::library::mine::STARTED_FROM(),
                Some(a.id.clone()),
                "the apply records A"
            );
            let applied = crate::file_bar::fingerprint(&editor.read());
            assert!(undo_preset_if_unchanged(
                editor,
                applied,
                Some(b.id.clone())
            ));
            assert_eq!(
                crate::library::mine::STARTED_FROM(),
                Some(b.id.clone()),
                "the Undo puts B back as where the label came from"
            );
            // The guard now judges B: removing it would lose the label's copy.
            assert!(crate::library::mine::removal_needs_confirm(
                &b,
                &editor.read(),
                crate::library::mine::STARTED_FROM().as_deref(),
                true
            ));
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }

    #[test]
    fn focus_and_aria_targets_exist_after_apply() {
        let lib = include_str!("../lib.rs");
        assert!(
            lib.contains("focus_design_tab") && lib.contains(".canvas-root"),
            "the apply path focuses the Design canvas"
        );
        let browser = include_str!("browser.rs");
        for needle in [
            "aria-activedescendant",
            "aria-controls",
            "library-browse-announce",
            "role: \"option\"",
        ] {
            assert!(browser.contains(needle), "{needle}");
        }
    }

    #[test]
    fn an_unchanged_preset_undo_still_restores_the_previous_label() {
        fn app() -> Element {
            let editor = use_signal(|| {
                let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
                ed.set_name("before");
                ed
            });
            let selected = use_signal(|| None::<usize>);
            let preset = builtin()
                .into_iter()
                .find(|p| p.source == PresetSource::Template)
                .expect("a template preset");
            apply_with_undo(editor, selected, &preset, None).expect("applies");
            let applied = crate::file_bar::fingerprint(&editor.read());
            assert!(undo_preset_if_unchanged(editor, applied, None));
            assert_eq!(editor.read().document().name, "before");
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
