//! Opening a bundled demo document in capture mode.
//!
//! The demo is the editor the page starts with, in place of the sample label. It is not an
//! "Open": nothing here touches the library, the recent files, the last-saved name or any
//! storage, and no file, path or address is read. The id comes from the parser as an enum value
//! and is looked up in the fixed table of `reyin_templates::demo`.

use reyin_editor_core::{DateClock, Editor};

use super::DemoId;

/// The editor of a demo: its document, with the clock pinned to the demo's instant and zone.
/// Every other document keeps `DateClock::Live`.
pub(crate) fn editor(id: DemoId) -> Option<Editor> {
    let demo = reyin_templates::demo::get(id.key())?;
    let mut editor = Editor::new(demo.document);
    editor.set_date_clock(DateClock::fixed(demo.now, demo.timezone));
    Some(editor)
}

/// The demo this page asked for, opened; `None` outside capture mode, without `demo=`, and when
/// the table has no such demo.
pub(crate) fn start_editor() -> Option<Editor> {
    editor(super::current()?.demo?)
}

/// Whether the page opens a demo. The page then starts on the Design screen, as after an Open.
pub(crate) fn opens_demo() -> bool {
    super::current().is_some_and(|capture| capture.demo.is_some())
}

#[cfg(test)]
mod tests;
