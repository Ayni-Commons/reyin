//! The library on the pack list: the buttons of the list step, the screens the buttons
//! open, and the events they raise.
//!
//! Nothing here reads or writes a file. "Import a pack" and "Export" only ask the host, which opens
//! the native window; "Delete" only asks the host, which asks the person in a window of the
//! operating system. The page holds typed drafts, counts and cleaned text, and passes the host a
//! number it issued ([`PackRef`]) or a typed draft, never an id, a path or bytes.

use super::PackEvent;
use super::editor::EditorScreen;
use dioxus::prelude::*;
use reyin_editor_core::screens::pack::draft::PackDraft;
use reyin_editor_core::screens::pack::import::ImportState;
use reyin_editor_core::screens::pack::library::{MatchingBasis, NOT_SAVED_SENTENCE};
use reyin_editor_core::screens::pack::list::PackRow;
use reyin_editor_core::screens::text::DisplayText;

/// What the library opened in place of the steps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LibraryScreen {
    /// Create or edit a pack.
    Editor(Box<EditorScreen>),
    /// Bring a pack file in.
    Import(Box<ImportState>),
}

/// What the person did in the library.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LibEvent {
    /// New pack.
    New,
    /// Import a pack.
    Import,
    /// Edit the pack of this row.
    Edit(usize),
    /// Export the pack of this row.
    Export(usize),
    /// Delete the pack of this row (the host asks in a window).
    Delete(usize),
    /// Put back the previous version of the pack of this row (the host asks in a window).
    Restore(usize),
    /// Check the draft.
    EditorCheck(Box<PackDraft>),
    /// Save the draft.
    EditorSave(Box<PackDraft>),
    /// Leave the editor.
    EditorClose,
    /// Choose another pack file.
    ImportChoose,
    /// Save the reviewed pack (the host asks in a window first).
    ImportConfirm,
    /// Do not save it.
    ImportCancel,
    /// Leave the import.
    ImportClose,
    /// Open the save panel of the Match step.
    SavePanelOpen,
    /// Save the pack and its matching under this name.
    SavePanelSave(String),
    /// Close the panel.
    SavePanelClose,
}

/// The save panel of the Match step (P-31 state 10).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavePanel {
    /// Whether the panel is open.
    pub open: bool,
    /// How the columns would be saved.
    pub basis: MatchingBasis,
    /// The name of the pack that was saved, when it was.
    pub saved: Option<DisplayText>,
}

/// The buttons above the list: "New pack" and "Import a pack".
#[component]
pub(crate) fn ListActions(on_event: EventHandler<PackEvent>) -> Element {
    rsx! {
        div { class: "pk-actions", role: "group", "aria-label": "Make or bring in a pack",
            button {
                class: "secondary",
                r#type: "button",
                onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::New)),
                "New pack"
            }
            button {
                class: "secondary",
                r#type: "button",
                onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::Import)),
                "Import a pack\u{2026}"
            }
        }
    }
}

/// The buttons of one row: Edit, Export, Restore the previous version, Delete. A built-in pack has Export only (Duplicate is the
/// copy box below the list), and says so.
#[component]
pub(crate) fn RowActions(
    index: usize,
    pack: PackRow,
    on_event: EventHandler<PackEvent>,
) -> Element {
    let editable = pack.badge.editable();
    let readable = pack.state == reyin_editor_core::screens::pack::list::PackRowState::Ready;
    if !readable {
        return rsx! {
            div { class: "pk-row-actions",
                button {
                    class: "secondary",
                    r#type: "button",
                    "aria-label": "Delete {pack.name}",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_event.call(PackEvent::Lib(LibEvent::Delete(index)));
                    },
                    "Delete"
                }
            }
        };
    }
    rsx! {
        div { class: "pk-row-actions",
            if editable {
                button {
                    class: "secondary",
                    r#type: "button",
                    "aria-label": "Edit {pack.name}",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_event.call(PackEvent::Lib(LibEvent::Edit(index)));
                    },
                    "Edit"
                }
            }
            button {
                class: "secondary",
                r#type: "button",
                "aria-label": "Export {pack.name}",
                onclick: move |e| {
                    e.stop_propagation();
                    on_event.call(PackEvent::Lib(LibEvent::Export(index)));
                },
                "Export\u{2026}"
            }
            if editable {
                button {
                    class: "secondary",
                    r#type: "button",
                    "aria-label": "Restore the previous version of {pack.name}",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_event.call(PackEvent::Lib(LibEvent::Restore(index)));
                    },
                    "Restore the previous version"
                }
                button {
                    class: "secondary",
                    r#type: "button",
                    "aria-label": "Delete {pack.name}",
                    onclick: move |e| {
                        e.stop_propagation();
                        on_event.call(PackEvent::Lib(LibEvent::Delete(index)));
                    },
                    "Delete"
                }
            } else {
                span { class: "pk-chip", "Read only: duplicate it to change a copy" }
            }
        }
    }
}

/// "Save the pack" on the Match step (P-31 state 10).
#[component]
pub(crate) fn SavePanelView(panel: SavePanel, on_event: EventHandler<PackEvent>) -> Element {
    let mut name = use_signal(String::new);
    rsx! {
        section { class: "pk-save-panel", "aria-label": "Save the pack",
            h3 { "Save the pack" }
            if let Some(saved) = &panel.saved {
                p { class: "pk-ok", role: "status", "Saved as \u{201c}{saved}\u{201d}. It is in your list." }
            }
            if panel.open {
                p { class: "pk-sub", "{panel.basis.sentence()}" }
                p { class: "pk-sub", "{NOT_SAVED_SENTENCE}" }
                label { r#for: "pk-save-name", "Name of the saved pack" }
                input {
                    id: "pk-save-name",
                    r#type: "text",
                    maxlength: "120",
                    autocomplete: "off",
                    value: "{name}",
                    oninput: move |e| name.set(e.value()),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            e.stop_propagation();
                            on_event.call(PackEvent::Lib(LibEvent::SavePanelSave(name())));
                        } else if e.key() == Key::Escape {
                            e.stop_propagation();
                            on_event.call(PackEvent::Lib(LibEvent::SavePanelClose));
                        }
                    },
                }
                div { class: "pk-nav",
                    button {
                        class: "secondary",
                        r#type: "button",
                        onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::SavePanelClose)),
                        "Cancel"
                    }
                    button {
                        class: "primary",
                        r#type: "button",
                        onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::SavePanelSave(name()))),
                        "Save the pack"
                    }
                }
            } else {
                p { class: "pk-sub", "Keep this pack and how its columns match this file, as a pack of your own." }
                button {
                    class: "secondary",
                    r#type: "button",
                    onclick: move |_| on_event.call(PackEvent::Lib(LibEvent::SavePanelOpen)),
                    "Save the pack\u{2026}"
                }
            }
        }
    }
}
