//! The Templates gallery UI: the Templates surface bodies, the full
//! browser dialog and their pure helpers. The shell mounts only the bodies.
//!
//! - reyin_editor_core::library owns the preset data, printer catalog and filter.
//! - presets.rs: combined list, topics, fit text and the one undoable apply.
//! - recent.rs: the Recent 4 x 4 grid.
//! - browser.rs: the modal with search, topics, printer filter, detail and Use.
//! - mine.rs: your own templates — save the label as a template, rename, remove,
//!   and the dialog that names it.

pub(crate) mod browser;
pub(crate) mod display;
pub(crate) mod mine;
pub(crate) mod presets;
pub(crate) mod recent;
pub(crate) mod size;
pub(crate) mod thumb;
