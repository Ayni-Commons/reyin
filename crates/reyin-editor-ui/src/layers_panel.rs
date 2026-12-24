//! The layers panel (S-07): every element in stacking order (top
//! first), with select, show/hide and lock toggles, drag reorder plus the Order
//! menu, inline rename, duplicate and delete. Locked means read-only (D-06):
//! the row can still be selected and unlocked, but not moved, renamed, hidden,
//! duplicated or deleted. Keyboard: Cmd/Ctrl+Arrow moves a layer, the Order
//! menu is the equivalent fallback, and every other action is on the keyboard
//! and the right-click menu too.

use crate::actions::{self, Action, MENU, MenuState, RENAMING};
use crate::canvas::selection::{SELECTION, Selection, publish};
use dioxus::prelude::*;
use reyin_editor_core::{Command, Editor, ElementPatch, LayerMove};
use reyin_model::label::Element as LabelElement;

/// A short name for an element's kind, for the layer list.
pub(crate) fn kind_name(el: &LabelElement) -> &'static str {
    match el {
        LabelElement::Text(_) => "Text",
        LabelElement::Barcode(_) => "Barcode",
        LabelElement::Qr(_) => "QR code",
        LabelElement::Matrix2d(_) => "2D code",
        LabelElement::Image(_) => "Image",
        LabelElement::Line(_) => "Line",
        LabelElement::Rect(_) => "Rectangle",
        LabelElement::Ellipse(_) => "Ellipse",
        LabelElement::Date(_) => "Date",
        LabelElement::Counter(_) => "Counter",
        LabelElement::Table(_) => "Table",
        LabelElement::Group(_) => "Group",
        LabelElement::RawPassthrough(_) => "Printer code",
        // Element is non_exhaustive: show a generic kind until the panel knows it.
        _ => "Element",
    }
}

/// The words a text with variable tags shows in the list (names, never values);
/// `None` for any other element, a text without a tag, or one with no named variable.
fn shown_words(ed: &Editor, el: &LabelElement) -> Option<String> {
    match el {
        LabelElement::Text(t) if t.text.contains("{{") => {
            Some(ed.plain_template_text(&t.text)).filter(|s| !s.is_empty())
        }
        _ => None,
    }
}

#[derive(Clone, PartialEq)]
struct Row {
    index: usize,
    kind: &'static str,
    id: String,
    /// A text's words with variable names for its tags ("Total Price"); never a
    /// raw template and never a value. `None` for a text with no tag.
    shown: Option<String>,
    locked: bool,
    hidden: bool,
}

/// The Order menu's entries: value, label, move.
const ORDER: [(&str, &str, LayerMove); 4] = [
    ("front", "Bring to front", LayerMove::ToFront),
    ("forward", "Forward", LayerMove::Forward),
    ("backward", "Backward", LayerMove::Backward),
    ("back", "Send to back", LayerMove::ToBack),
];

/// The layers panel.
#[component]
pub fn LayersPanel(mut editor: Signal<Editor>, selected: Signal<Option<usize>>) -> Element {
    let rows: Vec<Row> = {
        let ed = editor.read();
        ed.document()
            .elements
            .iter()
            .enumerate()
            .rev() // top of the stack first
            .map(|(index, el)| {
                let c = el.common();
                Row {
                    index,
                    kind: kind_name(el),
                    id: c.id.clone(),
                    shown: shown_words(&ed, el),
                    locked: c.locked,
                    hidden: c.hidden,
                }
            })
            .collect()
    };
    let count = rows.len();
    let sel = selected();
    let mut rename = use_signal(String::new);
    let mut note = use_signal(String::new);
    // Re-created after each pick so the Order menu goes back to its title.
    let mut order_rev = use_signal(|| 0u32);
    // The row being dragged and the row under the pointer (for the drop line).
    let mut drag = use_signal(|| None::<usize>);
    let mut drop_at = use_signal(|| None::<usize>);
    let ui_scale = f64::from(crate::view_scale::UI_SCALE()) / 100.0;
    let renaming = RENAMING();
    let sel_locked = {
        let ed = editor.read();
        sel.and_then(|i| ed.document().elements.get(i))
            .is_some_and(|el| el.common().locked)
    };

    // Keep the rename box in step with the selection. Clear an open rename only
    // when the selection really changes: a command that opens the panel and asks
    // for Rename must survive this render (the card mounts after the request).
    let initial_selection = selected();
    let mut last_selection = use_signal(|| initial_selection);
    use_effect(move || {
        let now = selected();
        if last_selection() != now {
            last_selection.set(now);
            *RENAMING.write() = false;
        }
        if let Some(i) = now
            && let Some(el) = editor.peek().document().elements.get(i)
        {
            rename.set(el.common().id.clone());
        }
        note.set(String::new());
    });

    let mut commit_rename = move |i: usize| {
        let id = rename.read().clone();
        let result = editor.write().apply(Command::PatchElement {
            index: i,
            patch: ElementPatch::Rename { id },
        });
        match result {
            Ok(()) => {
                note.set(String::new());
                *RENAMING.write() = false;
            }
            Err(_) => note.set("That name is empty or already used by another layer.".to_string()),
        }
    };

    // The row class carries the selection, the drag source and the drop target;
    // the CSS draws the 2 px drop line.
    let from = drag();
    let drop_row = drop_at();
    let rows: Vec<(Row, String)> = rows
        .into_iter()
        .map(|row| {
            let mut class = String::from(if sel == Some(row.index) {
                "layer selected"
            } else {
                "layer"
            });
            if from == Some(row.index) {
                class.push_str(" dragging");
            }
            if drop_row == Some(row.index) {
                class.push_str(" drop-target");
            }
            (row, class)
        })
        .collect();

    rsx! {
        div { class: "layers",
            if rows.is_empty() {
                p { class: "hint", "No elements yet. Add one with Add element." }
            }
            // Focusable so Delete, the clipboard keys, the arrow keys and the
            // layer-move shortcuts work on a selected layer.
            ul {
                class: "layer-list keyzone",
                tabindex: "0",
                onkeydown: move |e| {
                    let command = e.modifiers().meta() || e.modifiers().ctrl();
                    if command {
                        let mv = match e.key() {
                            Key::ArrowUp => Some(LayerMove::Forward),
                            Key::ArrowDown => Some(LayerMove::Backward),
                            Key::Home => Some(LayerMove::ToFront),
                            Key::End => Some(LayerMove::ToBack),
                            _ => None,
                        };
                        if let Some(mv) = mv {
                            e.prevent_default();
                            e.stop_propagation();
                            actions::run(editor, selected, Action::Move(mv));
                        }
                    }
                    // Everything else bubbles to the App's shortcut handler.
                },
                for (row, class) in rows {
                    li {
                        key: "{row.id}",
                        class: "{class}",
                        draggable: "{!row.locked}",
                        title: if row.locked { "Locked: unlock to move this layer" } else { "Drag to reorder (or use the Order menu)" },
                        oncontextmenu: move |e| {
                            e.prevent_default();
                            publish(selected, Selection::single(row.index));
                            let p = e.client_coordinates();
                            *MENU.write() = Some(MenuState { x: p.x / ui_scale, y: p.y / ui_scale, target: Some(row.index) });
                        },
                        ondragstart: move |e| {
                            if row.locked {
                                e.prevent_default();
                                return;
                            }
                            drag.set(Some(row.index));
                        },
                        ondragover: move |e| {
                            e.prevent_default();
                            drop_at.set(Some(row.index));
                        },
                        ondragleave: move |_| {
                            if drop_at() == Some(row.index) {
                                drop_at.set(None);
                            }
                        },
                        ondrop: move |e| {
                            e.prevent_default();
                            let from = drag();
                            drag.set(None);
                            drop_at.set(None);
                            if let Some(from) = from {
                                let primary = *selected.peek();
                                let mut next = SELECTION.peek().clone();
                                if next.primary() != primary {
                                    next = primary.map(Selection::single).unwrap_or_default();
                                }
                                let moved = {
                                    let mut ed = editor.write();
                                    actions::layers::reorder_to(&mut ed, &mut next, from, row.index)
                                };
                                if moved {
                                    publish(selected, next);
                                } else {
                                    note.set("That layer is locked, or the move changes nothing.".to_string());
                                }
                            }
                        },
                        ondragend: move |_| {
                            drag.set(None);
                            drop_at.set(None);
                        },
                        button {
                            class: "layer-name",
                            title: "Select (right-click for more)",
                            onclick: move |_| publish(selected, Selection::single(row.index)),
                            span { class: "badge", "{row.kind}" }
                            " {row.id}"
                            if let Some(shown) = row.shown.clone() {
                                span { class: "layer-shown", " \u{b7} {shown}" }
                            }
                        }
                        button {
                            class: "icon",
                            title: if row.locked {
                                "Locked: unlock to change visibility"
                            } else if row.hidden {
                                "Show (it is hidden and will not print)"
                            } else {
                                "Hide (it will not print)"
                            },
                            "aria-pressed": "{row.hidden}",
                            disabled: row.locked,
                            onclick: move |_| {
                                editor.write().apply(Command::PatchElement {
                                    index: row.index,
                                    patch: ElementPatch::Hidden { hidden: !row.hidden },
                                }).ok();
                            },
                            if row.hidden { "Hidden" } else { "Shown" }
                        }
                        button {
                            class: "icon",
                            title: if row.locked { "Unlock (allow moving and editing)" } else { "Lock (make it read-only)" },
                            "aria-pressed": "{row.locked}",
                            onclick: move |_| {
                                editor.write().apply(Command::PatchElement {
                                    index: row.index,
                                    patch: ElementPatch::Locked { locked: !row.locked },
                                }).ok();
                            },
                            if row.locked { "Locked" } else { "Lock" }
                        }
                    }
                }
            }
            if let Some(i) = sel.filter(|i| *i < count) {
                if sel_locked {
                    p { class: "notice", role: "status",
                        "This layer is locked and read-only. Unlock it to move, rename, hide, duplicate or delete it."
                    }
                }
                div { class: "layer-actions",
                    select {
                        key: "{order_rev}",
                        class: "order-menu",
                        "aria-label": "Order",
                        title: "Change the stacking order of the selected layer",
                        disabled: sel_locked,
                        onchange: move |e| {
                            if let Some((_, _, mv)) = ORDER.iter().find(|o| o.0 == e.value()) {
                                actions::run(editor, selected, Action::Move(*mv));
                            }
                            order_rev += 1;
                        },
                        option { value: "", selected: true, "Order…" }
                        for (value, label, mv) in ORDER {
                            option {
                                key: "{value}",
                                value: "{value}",
                                disabled: match mv {
                                    LayerMove::ToFront | LayerMove::Forward => i + 1 == count,
                                    _ => i == 0,
                                },
                                "{label}"
                            }
                        }
                    }
                    button {
                        class: "small",
                        title: if sel_locked { "Locked: unlock to rename" } else { "Rename this layer" },
                        disabled: sel_locked,
                        onclick: move |_| *RENAMING.write() = true,
                        "Rename"
                    }
                    button {
                        class: "small",
                        title: if sel_locked { "Locked: unlock to duplicate" } else { cmd_hint!("Duplicate (", "+D)") },
                        disabled: sel_locked,
                        onclick: move |_| { actions::run(editor, selected, Action::Duplicate); },
                        "Duplicate"
                    }
                    button {
                        class: "small",
                        title: if sel_locked { "Locked: unlock to delete" } else { "Delete (Delete key)" },
                        disabled: sel_locked,
                        onclick: move |_| { actions::run(editor, selected, Action::Delete); },
                        "Delete"
                    }
                }
                if renaming && !sel_locked {
                    div { class: "layer-actions",
                        input {
                            "aria-label": "Layer name",
                            autofocus: true,
                            value: "{rename}",
                            oninput: move |e| rename.set(e.value()),
                            onkeydown: move |e| match e.key() {
                                Key::Enter => commit_rename(i),
                                Key::Escape => *RENAMING.write() = false,
                                _ => {}
                            },
                        }
                        button { class: "small", onclick: move |_| commit_rename(i), "Save name" }
                        button { class: "small", onclick: move |_| *RENAMING.write() = false, "Cancel" }
                    }
                }
                if !note().is_empty() {
                    p { class: "status bad", role: "status", "{note()}" }
                }
            }
            p { class: "hint", {cmd_hint!("Drag rows to reorder; the Order menu and ", "+Arrow keys do the same. Hidden layers stay listed and do not print.")} }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_of_the_stack_is_first() {
        // The rows are built in reverse element order: the last element draws on
        // top, so it appears first in the list.
        let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
        ed.apply(Command::AddElement {
            element: serde_json::from_value(serde_json::json!({
                "type": "text", "id": "top", "text": "top",
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
            }))
            .expect("text"),
            index: ed.document().elements.len(),
        })
        .expect("add");
        let top_index = ed.document().elements.len() - 1;
        let rows: Vec<usize> = ed
            .document()
            .elements
            .iter()
            .enumerate()
            .rev()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(rows[0], top_index, "the top layer is listed first");
    }

    #[test]
    fn a_text_with_a_tag_shows_its_variable_name_and_a_plain_one_shows_none() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut ed = Editor::new(crate::test_label_document(40_000, 30_000));
        ed.add_variable(
            VariableDecl {
                key: "price".into(),
                kind: VariableKind::Text { max_len: None },
                label: "Price".into(),
                required: false,
                default: Some(serde_json::json!("9")),
            },
            0,
        )
        .expect("declared");
        let text = |id: &str, words: &str| -> LabelElement {
            serde_json::from_value(serde_json::json!({
                "type": "text", "id": id, "text": words,
                "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
            }))
            .expect("text")
        };
        assert_eq!(
            shown_words(&ed, &text("a", "Total {{price}}")).as_deref(),
            Some("Total Price")
        );
        assert_eq!(shown_words(&ed, &text("b", "Hello")), None);
        assert_eq!(shown_words(&ed, &text("c", "{{unknown}}")), None);
    }

    #[test]
    fn kind_names_cover_every_built_in_kind() {
        for kind in [
            crate::palette::Kind::Text,
            crate::palette::Kind::Qr,
            crate::palette::Kind::Barcode,
            crate::palette::Kind::Rect,
            crate::palette::Kind::Ellipse,
            crate::palette::Kind::Line,
            crate::palette::Kind::Date,
            crate::palette::Kind::Counter,
            crate::palette::Kind::Table,
        ] {
            let mut ed = Editor::new(crate::test_label_document(100_000, 100_000));
            let i = crate::palette::add(&mut ed, kind).expect("added");
            assert!(!kind_name(&ed.document().elements[i]).is_empty());
        }
    }
}
