//! `template=<id>` in the page address: open one built-in template at start-up.
//!
//! The address is untrusted input, so this follows the `demo=` rules of capture mode
//! ([`crate::capture`]): the value is only ever compared against the fixed list of built-in
//! templates and the answer is the list's own `&'static str`. No part of the address reaches the
//! page as text or markup, a storage key or value, a request, a path, a script or a log line, and an
//! unknown, malformed or overlong id opens nothing and says nothing.
//!
//! Unlike `demo=` it does not need capture mode: a link such as `?template=shipping-4x6` is for
//! people. Opening it is a start-up choice, not an Open: it adds nothing to the library or to the
//! recent files.
//!
//! This module is compiled for the web build only (the desktop build has no page address).

// The page entry (`launch_web`) exists only for the browser target, so on the host the parser and
// the store are reached by the tests alone.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::cell::Cell;

use crate::capture::{Value, query_value};

/// The prefix the built-in ids carry; the address names the id without it.
const ID_PREFIX: &str = "builtin:";

/// The built-in template (its full id, from the fixed list) that a query string asks for.
///
/// The address is read by [`query_value`], the one reader shared with `demo=`: only the first
/// `template` counts, a value over [`crate::capture::MAX_FIELD_BYTES`] bytes or a query over
/// [`crate::capture::MAX_QUERY_BYTES`] bytes asks for nothing, and an undecodable pair is skipped.
/// The value is compared byte for byte, case-sensitively, with the ids of the list.
#[must_use]
pub(crate) fn parse_template(query: &str) -> Option<&'static str> {
    let Some(Value::Text(value)) = query_value(query, "template") else {
        return None;
    };
    reyin_templates::builtin::list()
        .iter()
        .find(|info| info.id.strip_prefix(ID_PREFIX) == Some(value.as_str()))
        .map(|info| info.id)
}

thread_local! {
    /// The result of the one parse at start-up. Memory only.
    static TEMPLATE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Read the page's `search` (with its leading `?`) once and keep the result. Called in
/// `launch_web` with the capture parse, before anything reads storage.
pub(crate) fn init(search: &str) {
    let found = parse_template(search.strip_prefix('?').unwrap_or(search));
    TEMPLATE.with(|slot| slot.set(found));
}

/// The template this page asked for, opened as an editor with its sample values; `None` when it
/// asked for none.
pub(crate) fn start_editor() -> Option<reyin_editor_core::Editor> {
    let id = current()?;
    let builtin = crate::library::presets::builtin();
    let preset = builtin.iter().find(|preset| preset.id == id)?;
    Some(crate::library::presets::editor_from_preset(preset))
}

/// The template id of this page, if any.
fn current() -> Option<&'static str> {
    TEMPLATE.with(Cell::get)
}

/// Whether the page opens a template. The page then starts on the Design screen, as after an Open.
/// It is whether [`start_editor`] opens one, so the two can never disagree.
pub(crate) fn opens_template() -> bool {
    start_editor().is_some()
}

#[cfg(test)]
mod tests;
