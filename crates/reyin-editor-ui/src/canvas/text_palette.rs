//! The anchored formatting controls edit the same draft as the canvas textarea.
//!
//! Bold, Italic, Underline and Strikethrough act on the part of the text that is
//! selected in the typing box. With a caret and no selection they set the style of
//! what is typed next (the pending style) and change nothing until a letter is
//! typed; with the whole text selected, or an empty text, they set the whole text.
//! The typing box owns the selection; `text_palette.js` reports it and this module
//! turns a report into a range of characters. Every change of a style goes through
//! `reyin_editor_core::text_runs`, never through the fields of the draft.
use std::ops::Range;

use dioxus::prelude::*;
use reyin_editor_core::EditError;
use reyin_editor_core::text_runs::{
    self, AttrState, BOLD_WEIGHT, REGULAR_WEIGHT, TextAttr, TextSnapshot,
};
use reyin_model::label::{TextElement, TextRun};

use crate::inspector::style_presets::{TEXT_PRESETS, set_text_preset};

/// Whether the typing box draws the styled parts while typing, on a layer behind
/// the transparent text of the box. Off, the box shows plain text and the styled
/// result appears when the edit is applied; the buttons work either way.
pub(super) const RUN_MIRROR: bool = true;

/// Said when a text cannot take one more separately formatted part.
pub(super) const TOO_MANY_PARTS: &str = "This text has too many separately formatted parts. Select the whole text and press B, I, U or S to make it one style.";

/// Said when a style change is refused for any other reason (the formatting the
/// text came with is not valid).
pub(super) const CANNOT_FORMAT: &str =
    "The formatting of this text could not be changed. Use Clear formatting, then try again.";

/// The selection of the typing box as it reports it: UTF-16 offsets
/// (`selectionStart` and `selectionEnd`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TextSelection {
    pub(super) start: u32,
    pub(super) end: u32,
}

/// What `text_palette.js` sends while the typing box is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteMessage {
    /// `{t:"sel", s, e, n}`: the selection changed; `n` is the length of the text
    /// in the box at that moment, in UTF-16 units.
    Selection(TextSelection, Option<u32>),
    /// `{t:"fmt", k, s, e}`: Cmd/Ctrl+B, I or U was pressed with this selection.
    Format(TextAttr, TextSelection),
    /// `{t:"end"}`: a click or the keyboard focus went outside the editing controls.
    End,
}

impl PaletteMessage {
    /// Read one message. Anything else (a missing field, a wrong type, a negative
    /// or huge offset, an unknown kind) is no message.
    pub(super) fn parse(value: &serde_json::Value) -> Option<Self> {
        let selection = || {
            let offset = |key: &str| u32::try_from(value.get(key)?.as_u64()?).ok();
            Some(TextSelection {
                start: offset("s")?,
                end: offset("e")?,
            })
        };
        match value.get("t")?.as_str()? {
            "sel" => Some(Self::Selection(
                selection()?,
                value
                    .get("n")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()),
            )),
            "fmt" => Some(Self::Format(
                format_key(value.get("k")?.as_str()?)?,
                selection()?,
            )),
            "end" => Some(Self::End),
            _ => None,
        }
    }
}

/// The style a formatting shortcut toggles in the typing box: Cmd/Ctrl+B, I, U.
/// Strikethrough has a button only.
pub(super) fn format_key(key: &str) -> Option<TextAttr> {
    match key {
        "b" | "B" => Some(TextAttr::Bold),
        "i" | "I" => Some(TextAttr::Italic),
        "u" | "U" => Some(TextAttr::Underline),
        _ => None,
    }
}

/// What a style button acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    /// The whole text: everything is selected, the text is empty, or the box has
    /// not reported a selection yet.
    Whole,
    /// A selected part, in characters; it never cuts a grapheme cluster or a
    /// `{{…}}` tag.
    Part(Range<usize>),
    /// A caret before this character: the style of what is typed next.
    Caret(usize),
}

/// What the selection of the typing box means for a style button.
pub(super) fn target(text: &str, selection: Option<TextSelection>) -> Target {
    let Some(selection) = selection else {
        return Target::Whole;
    };
    let chars = text.chars().count();
    if chars == 0 {
        return Target::Whole;
    }
    let range = text_runs::snap_range(text, selection.start as usize, selection.end as usize);
    if selection.start == selection.end {
        Target::Caret(range.start.min(chars))
    } else if range == (0..chars) {
        Target::Whole
    } else {
        Target::Part(range)
    }
}

/// The styles a caret holds for the next typed text, where they differ from what
/// typing there would give anyway. It belongs to one caret position and to the
/// session: moving the caret or selecting drops it, and it is never stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pending {
    /// The caret it belongs to, as the box reports it (UTF-16 units).
    pub(super) at: u32,
    /// On or off for bold, italic, underline and strikethrough; `None` leaves the
    /// style typing gives.
    wanted: [Option<bool>; 4],
}

const ATTRS: [TextAttr; 4] = [
    TextAttr::Bold,
    TextAttr::Italic,
    TextAttr::Underline,
    TextAttr::Strikethrough,
];

fn slot(attr: TextAttr) -> usize {
    match attr {
        TextAttr::Bold => 0,
        TextAttr::Italic => 1,
        TextAttr::Underline => 2,
        TextAttr::Strikethrough => 3,
    }
}

/// Whether text typed at a caret before character `at` gets `attr` without a
/// pending style: the style of the character before the caret, or of the first
/// character at the start of the text (what `text_runs::rebase_after_edit` gives).
fn caret_style(text: &TextElement, at: usize, attr: TextAttr) -> bool {
    let before = at.saturating_sub(1);
    text_runs::range_state(text, before..before + 1, attr) == AttrState::On
}

/// Whether the selected part, the caret or the whole text has `attr`: all, none or
/// some. A caret shows its pending style, or the style at the caret.
pub(super) fn selection_state(
    text: &TextElement,
    selection: Option<TextSelection>,
    pending: Option<Pending>,
    attr: TextAttr,
) -> AttrState {
    match target(&text.text, selection) {
        // An empty range asks about the whole text.
        Target::Whole => text_runs::range_state(text, 0..0, attr),
        Target::Part(range) => text_runs::range_state(text, range, attr),
        Target::Caret(at) => {
            let on = pending
                .and_then(|pending| pending.wanted[slot(attr)])
                .unwrap_or_else(|| caret_style(text, at, attr));
            if on { AttrState::On } else { AttrState::Off }
        }
    }
}

/// A style button or shortcut was pressed. A selected part is toggled; the whole
/// text is set as one (which removes that attribute from every styled part); a
/// caret only flips its pending style, and the text does not change.
pub(super) fn press(
    text: &mut TextElement,
    selection: Option<TextSelection>,
    pending: &mut Option<Pending>,
    attr: TextAttr,
) -> Result<(), EditError> {
    match target(&text.text, selection) {
        Target::Part(range) => text_runs::toggle_range(text, range, attr).map(|_| ()),
        Target::Whole => {
            let on = text_runs::range_state(text, 0..0, attr) != AttrState::On;
            text_runs::set_whole(text, attr, on);
            Ok(())
        }
        Target::Caret(at) => {
            let caret = selection.map_or(0, |selection| selection.start);
            let natural = caret_style(text, at, attr);
            let mut next = pending
                .filter(|pending| pending.at == caret)
                .unwrap_or(Pending {
                    at: caret,
                    wanted: [None; 4],
                });
            let flipped = !next.wanted[slot(attr)].unwrap_or(natural);
            // Back to what typing gives anyway: nothing is pending for it.
            next.wanted[slot(attr)] = (flipped != natural).then_some(flipped);
            *pending = next.wanted.iter().any(Option::is_some).then_some(next);
            Ok(())
        }
    }
}

/// The characters of `new` that were put in at the caret `caret` (UTF-16 units of
/// `old`), and the caret after them (UTF-16 units of `new`): only when the edit is
/// an insertion exactly there, so that `new` is the text before the caret, the new
/// characters and the text after the caret. Anything else (a deletion, a
/// replacement, text that the box's undo, redo or a drag put somewhere else, a
/// caret that is not where it was thought to be) is `None`.
fn inserted(old: &str, new: &str, caret: u32) -> Option<(Range<usize>, u32)> {
    let caret = text_runs::snap_range(old, caret as usize, caret as usize).start;
    let at = old
        .char_indices()
        .nth(caret)
        .map_or(old.len(), |(byte, _)| byte);
    let (before, after) = (old.get(..at)?, old.get(at..)?);
    if new.len() <= old.len() || !new.starts_with(before) || !new.ends_with(after) {
        return None;
    }
    let put_in = new.get(at..new.len() - after.len())?;
    let end = caret + put_in.chars().count();
    let units: usize = new.chars().take(end).map(char::len_utf16).sum();
    Some((caret..end, u32::try_from(units).ok()?))
}

/// The box's text changed: keep the styled parts on their characters. Text typed
/// or pasted at the caret of a pending style gets that style, which then follows
/// the caret. Any other edit drops the pending style and styles nothing, and so
/// does a refusal, so it is said once.
pub(super) fn type_text(
    text: &mut TextElement,
    new_text: &str,
    pending: &mut Option<Pending>,
) -> Result<(), EditError> {
    let put_in = pending.and_then(|waiting| inserted(&text.text, new_text, waiting.at));
    text_runs::set_text(text, new_text);
    let (Some(mut waiting), Some((range, caret))) = (*pending, put_in) else {
        *pending = None;
        return Ok(());
    };
    for attr in ATTRS {
        if let Some(on) = waiting.wanted[slot(attr)]
            && let Err(refused) = text_runs::set_range(text, range.clone(), attr, on)
        {
            *pending = None;
            return Err(refused);
        }
    }
    waiting.at = caret;
    *pending = Some(waiting);
    Ok(())
}

/// The box reported its selection: a pending style lives only at its caret. A
/// report whose text length is not the draft's yet is the caret moving because of
/// typing that has not arrived here; the pending style waits for that text.
pub(super) fn selection_reported(
    pending: &mut Option<Pending>,
    reported: TextSelection,
    box_len: Option<u32>,
    draft_text: &str,
) {
    let Some(waiting) = *pending else {
        return;
    };
    let caret = reported.start == reported.end;
    if caret && reported.start == waiting.at {
        return;
    }
    let typing_on_its_way =
        caret && box_len.is_some_and(|len| len as usize != draft_text.encode_utf16().count());
    if !typing_on_its_way {
        *pending = None;
    }
}

/// Remove every separately formatted part: the whole text gets the element's own
/// weight, italic, underline and strikethrough.
pub(super) fn clear_parts(text: &mut TextElement) {
    text_runs::set_whole_weight(text, text.weight);
    text_runs::set_whole(text, TextAttr::Italic, text.italic);
    text_runs::set_whole(text, TextAttr::Underline, text.underline);
    text_runs::set_whole(text, TextAttr::Strikethrough, text.strikethrough);
}

/// Say a refusal in plain words: the limit of parts, or anything else.
fn say_refusal(before: &TextElement) {
    let message = if before.validate_runs().is_ok() {
        TOO_MANY_PARTS
    } else {
        CANNOT_FORMAT
    };
    crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, message);
}

/// Press a style button on the draft; a refusal is said in plain words and changes
/// nothing.
pub(super) fn press_draft(
    mut draft: Signal<TextElement>,
    mut pending: Signal<Option<Pending>>,
    selection: Option<TextSelection>,
    attr: TextAttr,
) {
    let mut next = draft.peek().clone();
    let mut waiting = *pending.peek();
    match press(&mut next, selection, &mut waiting, attr) {
        Ok(()) => {
            if next != *draft.peek() {
                draft.set(next);
            }
            if waiting != *pending.peek() {
                pending.set(waiting);
            }
        }
        Err(_) => say_refusal(&draft.peek()),
    }
}

/// The typing box has a new text: the draft follows, with the pending style on
/// what was typed. When the style is refused the text is still taken.
pub(super) fn type_draft(
    mut draft: Signal<TextElement>,
    mut pending: Signal<Option<Pending>>,
    new_text: &str,
) {
    let mut next = draft.peek().clone();
    let mut waiting = *pending.peek();
    let result = type_text(&mut next, new_text, &mut waiting);
    if result.is_err() {
        say_refusal(&draft.peek());
    }
    if next != *draft.peek() {
        draft.set(next);
    }
    if waiting != *pending.peek() {
        pending.set(waiting);
    }
}

/// Give a text the line endings the typing box uses. A textarea reports `\r\n` and
/// a lone `\r` as `\n`, so its selection offsets count one character per line
/// break. One pass: each styled part keeps its characters, moved left by the
/// number of `\r` removed before them.
pub(super) fn unix_newlines(text: &mut TextElement) {
    if !text.text.contains('\r') {
        return;
    }
    let mut next = String::with_capacity(text.text.len());
    // The positions (in characters of the old text) of each removed `\r`.
    let mut removed: Vec<usize> = Vec::new();
    let mut chars = text.text.chars().enumerate().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '\r' {
            next.push(c);
        } else if chars.peek().is_some_and(|(_, after)| *after == '\n') {
            removed.push(at);
        } else {
            next.push('\n');
        }
    }
    if text.runs.is_empty() || removed.is_empty() {
        text.text = next;
        return;
    }
    // A position moves left by the number of characters removed before it.
    let moved = |at: u32| {
        let before = removed.partition_point(|gone| *gone < at as usize);
        at.saturating_sub(u32::try_from(before).unwrap_or(u32::MAX))
    };
    let runs = text
        .runs
        .iter()
        .filter_map(|run| {
            let start = moved(run.start);
            let len = moved(run.start.saturating_add(run.len)).saturating_sub(start);
            (len > 0).then_some(TextRun { start, len, ..*run })
        })
        .collect();
    // The core's snapshot puts text and runs back together, then the element's own
    // rule brings the runs to their canonical form.
    TextSnapshot {
        text: next,
        runs,
        ..TextSnapshot::of(text)
    }
    .restore(text);
    text.normalize();
}

/// The tooltip of a button that has a shortcut: "Bold (Cmd+B)" on macOS and
/// "Bold (Ctrl+B)" elsewhere. The crate has no helper that knows the platform of a
/// browser, so the web build names both keys, as its menus and Help do.
fn shortcut_title(name: &str, key: &str) -> String {
    let modifier = if !cfg!(feature = "desktop") {
        "Cmd/Ctrl"
    } else if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    format!("{name} ({modifier}+{key})")
}

/// The value of `aria-pressed` for a state.
fn pressed(state: AttrState) -> &'static str {
    match state {
        AttrState::On => "true",
        AttrState::Off => "false",
        AttrState::Mixed => "mixed",
    }
}

/// The class names of a styled part in the mirror layer, by bold, italic, underline
/// and strikethrough. Fixed words: nothing from the label reaches a class name.
const RUN_CLASSES: [&str; 16] = [
    "",
    "run-b",
    "run-i",
    "run-b run-i",
    "run-u",
    "run-b run-u",
    "run-i run-u",
    "run-b run-i run-u",
    "run-s",
    "run-b run-s",
    "run-i run-s",
    "run-b run-i run-s",
    "run-u run-s",
    "run-b run-u run-s",
    "run-i run-u run-s",
    "run-b run-i run-u run-s",
];

fn run_class(bold: bool, italic: bool, underline: bool, strikethrough: bool) -> &'static str {
    RUN_CLASSES[usize::from(bold)
        | (usize::from(italic) << 1)
        | (usize::from(underline) << 2)
        | (usize::from(strikethrough) << 3)]
}

/// The weight the typing box and its mirror layer are set in while the text has
/// styled parts. Bold parts are drawn with a stroke over this one weight, so a bold
/// word is exactly as wide as the plain one and the caret stays on its letter.
pub(super) fn mirror_weight(text: &TextElement) -> u16 {
    if text.weight < BOLD_WEIGHT {
        text.weight
    } else {
        REGULAR_WEIGHT
    }
}

/// The text cut into the parts the mirror layer draws, each with its class names.
/// Empty when the text has no styled parts (or the mirror is off, or the runs are
/// not valid): the typing box then shows its own text.
///
/// An italic part is cut at white space, because the slant is drawn on each word as
/// a block and a block cannot wrap; the white space between words stays upright.
pub(super) fn mirror_pieces(text: &TextElement) -> Vec<(String, &'static str)> {
    if !RUN_MIRROR {
        return Vec::new();
    }
    let Ok(runs) = text.effective_runs() else {
        return Vec::new();
    };
    let mut pieces = Vec::with_capacity(runs.len());
    for (range, style) in runs {
        let Some(part) = text.text.get(range) else {
            return Vec::new();
        };
        let bold = style.weight >= BOLD_WEIGHT;
        if !style.italic {
            pieces.push((
                part.to_string(),
                run_class(bold, false, style.underline, style.strikethrough),
            ));
            continue;
        }
        let mut rest = part;
        while let Some(first) = rest.chars().next() {
            let space = first.is_whitespace();
            let end = rest
                .find(|c: char| c.is_whitespace() != space)
                .unwrap_or(rest.len());
            pieces.push((
                rest[..end].to_string(),
                run_class(bold, !space, style.underline, style.strikethrough),
            ));
            rest = &rest[end..];
        }
    }
    pieces
}

/// The styled parts of the draft, drawn behind the typing box. The parts are text
/// nodes in spans with fixed class names; the script gives the layer the font, size
/// and alignment of the box.
#[component]
pub(super) fn TextMirror(draft: Signal<TextElement>) -> Element {
    let current = draft.read();
    let pieces = mirror_pieces(&current);
    rsx! {
        div {
            id: "canvas-text-mirror",
            class: if current.invert { "canvas-text-mirror invert" } else { "canvas-text-mirror" },
            "aria-hidden": "true",
            for (part, class) in pieces {
                span { class: class, "{part}" }
            }
            // A last empty line has a height in the box; this gives it one here too.
            span { "\u{200b}" }
        }
    }
}

#[component]
pub(super) fn TextPalette(
    mut draft: Signal<TextElement>,
    max_pt: f32,
    selection: Signal<Option<TextSelection>>,
    pending: Signal<Option<Pending>>,
) -> Element {
    let current = draft.read().clone();
    let preset = TEXT_PRESETS.iter().position(|(_, size, weight, fit)| {
        size.min(max_pt) == current.size_pt
            && *weight == current.weight
            && *fit == current.fit
            && !current.italic
    });
    let font = current.font.as_deref().unwrap_or("").trim();
    // The list names the nine standard weights; a weight between two of them shows
    // the nearest. Each option carries `selected` because a select's own value is
    // set before its options exist and would otherwise show the first one.
    let shown_weight = ((current.weight.clamp(100, 900) + 50) / 100) * 100;
    let chosen = selection();
    let waiting = pending();
    let state = |attr| pressed(selection_state(&current, chosen, waiting, attr));
    let has_parts = !current.runs.is_empty();
    rsx! {
        div {
            id: "canvas-text-palette", class: "canvas-text-palette",
            role: "group", "aria-label": "Text formatting",
            onmousedown: move |event| event.stop_propagation(),
            onpointerdown: move |event| event.stop_propagation(),
            ondoubleclick: move |event| event.stop_propagation(),
            div { class: "text-palette-row",
                select {
                    "aria-label": "Text style preset (whole text)",
                    title: "Text style preset (whole text)",
                    value: preset.map_or(String::new(), |id| id.to_string()),
                    onchange: move |event| {
                        if let Ok(index) = event.value().parse::<usize>() {
                            let _ = set_text_preset(&mut draft.write(), index, max_pt);
                        }
                    },
                    option { value: "", disabled: true, selected: preset.is_none(), "Custom" }
                    for (index, (name, ..)) in TEXT_PRESETS.iter().enumerate() {
                        option { value: "{index}", selected: preset == Some(index), "{name}" }
                    }
                }
                select {
                    "aria-label": "Font", value: "{font}",
                    onchange: move |event| {
                        let value = event.value();
                        draft.write().font = (!value.trim().is_empty()).then_some(value);
                    },
                    for (value, name) in crate::text_style::font_options(font) {
                        option { value: "{value}", selected: value == font, "{name}" }
                    }
                }
            }
            div { class: "text-palette-row",
                input {
                    r#type: "number", "aria-label": "Font size in points",
                    min: "1", max: "{max_pt}", step: "0.5", value: "{current.size_pt}",
                    oninput: move |event| {
                        if let Ok(value) = event.value().parse::<f32>() && value.is_finite() {
                            draft.write().size_pt = value.clamp(1.0, max_pt);
                        }
                    }
                }
                select {
                    "aria-label": "Font weight (whole text)",
                    title: "Font weight (whole text)", value: "{shown_weight}",
                    onchange: move |event| {
                        if let Ok(value) = event.value().parse::<u16>() {
                            // The list sets the weight of the whole text.
                            text_runs::set_whole_weight(&mut draft.write(), value);
                        }
                    },
                    for (weight, name) in [(100, "Thin"), (200, "Extra light"), (300, "Light"), (400, "Regular"), (500, "Medium"), (600, "Semibold"), (700, "Bold"), (800, "Extra bold"), (900, "Black")] {
                        option { value: "{weight}", selected: weight == shown_weight, "{name}" }
                    }
                }
            }
            div { class: "text-palette-row text-palette-toggles",
                button { r#type: "button", "aria-label": "Bold", title: shortcut_title("Bold", "B"), "aria-pressed": state(TextAttr::Bold),
                    onclick: move |_| press_draft(draft, pending, *selection.peek(), TextAttr::Bold),
                    strong { "B" }
                }
                button { r#type: "button", "aria-label": "Italic", title: shortcut_title("Italic", "I"), "aria-pressed": state(TextAttr::Italic),
                    onclick: move |_| press_draft(draft, pending, *selection.peek(), TextAttr::Italic),
                    em { "I" }
                }
                button { r#type: "button", "aria-label": "Underline", title: shortcut_title("Underline", "U"), "aria-pressed": state(TextAttr::Underline),
                    onclick: move |_| press_draft(draft, pending, *selection.peek(), TextAttr::Underline),
                    u { "U" }
                }
                button { r#type: "button", "aria-label": "Strikethrough", title: "Strikethrough", "aria-pressed": state(TextAttr::Strikethrough),
                    onclick: move |_| press_draft(draft, pending, *selection.peek(), TextAttr::Strikethrough),
                    s { "S" }
                }
                button { r#type: "button", "aria-label": "Inverted: white text on black", title: "Inverted: white text on black", "aria-pressed": "{current.invert}", onclick: move |_| {
                    let mut text = draft.write();
                    text.invert = !text.invert;
                }, "Inverted" }
                button {
                    r#type: "button", disabled: !has_parts,
                    title: "Clear formatting: the whole text gets one style",
                    onclick: move |_| clear_parts(&mut draft.write()),
                    "Clear formatting"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_editor_core::{Command, Editor};
    use reyin_model::label::{Element as LabelElement, MAX_TEXT_RUNS};
    use serde_json::json;
    use text_runs::range_state;

    fn text(content: &str) -> TextElement {
        serde_json::from_value(json!({
            "id": "t1", "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 8000},
            "text": content, "sizePt": 10.0
        }))
        .expect("a text element")
    }

    fn sel(start: u32, end: u32) -> Option<TextSelection> {
        Some(TextSelection { start, end })
    }

    /// "Hello world" with "world" in bold.
    fn hello_world() -> TextElement {
        let mut el = text("Hello world");
        text_runs::set_range(&mut el, 6..11, TextAttr::Bold, true).expect("bold");
        el
    }

    /// Press a button with no pending style around.
    fn press_plain(
        el: &mut TextElement,
        selection: Option<TextSelection>,
        attr: TextAttr,
    ) -> Result<(), EditError> {
        let mut pending = None;
        let result = press(el, selection, &mut pending, attr);
        assert_eq!(pending, None, "only a caret leaves a pending style");
        result
    }

    #[test]
    fn messages_are_read_by_kind_and_anything_else_is_ignored() {
        use PaletteMessage::{End, Format, Selection};
        let parse = |value| PaletteMessage::parse(&value);
        let at = |start, end| TextSelection { start, end };
        assert_eq!(
            parse(json!({"t": "sel", "s": 2, "e": 5, "n": 9})),
            Some(Selection(at(2, 5), Some(9)))
        );
        // The length is extra: a report without it (or with a broken one) still counts.
        assert_eq!(
            parse(json!({"t": "sel", "s": 2, "e": 5})),
            Some(Selection(at(2, 5), None))
        );
        assert_eq!(
            parse(json!({"t": "sel", "s": 2, "e": 5, "n": -4})),
            Some(Selection(at(2, 5), None))
        );
        assert_eq!(
            parse(json!({"t": "fmt", "k": "b", "s": 0, "e": 3})),
            Some(Format(TextAttr::Bold, at(0, 3)))
        );
        assert_eq!(
            parse(json!({"t": "fmt", "k": "i", "s": 1, "e": 1})),
            Some(Format(TextAttr::Italic, at(1, 1)))
        );
        assert_eq!(
            parse(json!({"t": "fmt", "k": "u", "s": 4, "e": 2})),
            Some(Format(TextAttr::Underline, at(4, 2)))
        );
        assert_eq!(parse(json!({"t": "end"})), Some(End));
        // Hostile or broken messages: no message, no panic.
        for bad in [
            json!(true),
            json!(null),
            json!("end"),
            json!([]),
            json!({}),
            json!({"t": 1}),
            json!({"t": "other"}),
            json!({"t": "sel"}),
            json!({"t": "sel", "s": 1}),
            json!({"t": "sel", "s": -1, "e": 2}),
            json!({"t": "sel", "s": 1.5, "e": 2}),
            json!({"t": "sel", "s": "1", "e": 2}),
            json!({"t": "sel", "s": 0, "e": 4_294_967_296_u64}),
            json!({"t": "fmt", "s": 0, "e": 1}),
            json!({"t": "fmt", "k": "s", "s": 0, "e": 1}),
            json!({"t": "fmt", "k": 7, "s": 0, "e": 1}),
            json!({"t": "fmt", "k": "b"}),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
    }

    #[test]
    fn the_shortcut_keys_are_bold_italic_and_underline_only() {
        assert_eq!(format_key("b"), Some(TextAttr::Bold));
        assert_eq!(format_key("B"), Some(TextAttr::Bold));
        assert_eq!(format_key("i"), Some(TextAttr::Italic));
        assert_eq!(format_key("u"), Some(TextAttr::Underline));
        assert_eq!(format_key("s"), None, "strikethrough has a button only");
        assert_eq!(format_key(""), None);
    }

    #[test]
    fn a_selection_is_a_part_a_caret_or_the_whole_text() {
        use Target::{Caret, Part, Whole};
        assert_eq!(target("Hello world", sel(6, 11)), Part(6..11));
        // Backwards is the same selection.
        assert_eq!(target("Hello world", sel(11, 6)), Part(6..11));
        // A caret is a place, not the whole text.
        assert_eq!(target("Hello world", sel(3, 3)), Caret(3));
        assert_eq!(target("Hello world", sel(0, 0)), Caret(0));
        assert_eq!(target("Hello world", sel(11, 11)), Caret(11));
        assert_eq!(target("Hello world", sel(900, 900)), Caret(11));
        // Everything selected, an empty text, and no report yet: the whole text.
        assert_eq!(target("Hello world", sel(0, 11)), Whole);
        assert_eq!(target("Hello", sel(0, u32::MAX)), Whole);
        assert_eq!(target("", sel(0, 0)), Whole);
        assert_eq!(target("Hello world", None), Whole);
        // Offsets past the text are clamped.
        assert_eq!(target("Hello", sel(2, 900)), Part(2..5));
    }

    #[test]
    fn utf16_offsets_count_an_emoji_as_two_and_never_cut_it() {
        use Target::{Caret, Part};
        // An emoji between two letters: one character, two UTF-16 units.
        let content = "a\u{1F600}b";
        assert_eq!(target(content, sel(3, 4)), Part(2..3), "the b");
        assert_eq!(target(content, sel(1, 3)), Part(1..2), "the emoji");
        // Half of the pair selects the whole emoji.
        assert_eq!(target(content, sel(1, 2)), Part(1..2));
        assert_eq!(target(content, sel(2, 4)), Part(1..3));
        assert_eq!(
            target(content, sel(3, 3)),
            Caret(2),
            "a caret after the emoji"
        );
        // A family emoji (joined people) stays one piece.
        let family = "x\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}y";
        assert_eq!(target(family, sel(3, 6)), Part(1..6));
    }

    #[test]
    fn a_selection_inside_a_tag_takes_the_whole_tag() {
        let content = "Dear {{name}}, hi";
        // "na" inside the tag.
        assert_eq!(target(content, sel(7, 9)), Target::Part(5..13));
        // From "ar" into the tag.
        assert_eq!(target(content, sel(2, 8)), Target::Part(2..13));
        let mut el = text(content);
        press_plain(&mut el, sel(7, 9), TextAttr::Bold).expect("formats");
        assert_eq!(el.runs.len(), 1);
        assert_eq!((el.runs[0].start, el.runs[0].len), (5, 8));
        assert_eq!(el.validate_runs(), Ok(()));
    }

    #[test]
    fn the_typing_box_line_endings_keep_offsets_and_styled_parts_in_step() {
        // The model text has Windows and old Mac line ends; the box reports "\n".
        let mut el = text("one\r\ntwo\rthree\r\nfour");
        // "two" is bold and "four" is underlined before the box opens.
        text_runs::set_range(&mut el, 5..8, TextAttr::Bold, true).expect("bold");
        text_runs::set_range(&mut el, 16..20, TextAttr::Underline, true).expect("underline");
        unix_newlines(&mut el);
        assert_eq!(el.text, "one\ntwo\nthree\nfour");
        assert_eq!(el.validate_runs(), Ok(()));
        assert_eq!(range_state(&el, 4..7, TextAttr::Bold), AttrState::On);
        assert_eq!(range_state(&el, 0..4, TextAttr::Bold), AttrState::Off);
        assert_eq!(range_state(&el, 7..18, TextAttr::Bold), AttrState::Off);
        assert_eq!(range_state(&el, 14..18, TextAttr::Underline), AttrState::On);
        assert_eq!(range_state(&el, 0..14, TextAttr::Underline), AttrState::Off);
        // The box says "three" is at 8..13: that is "three" here too.
        let Target::Part(range) = target(&el.text, sel(8, 13)) else {
            panic!("a part");
        };
        let picked: String = el
            .text
            .chars()
            .skip(range.start)
            .take(range.len())
            .collect();
        assert_eq!(picked, "three");
        // A part that was only a removed character is gone; one over a line end stays.
        let mut ends = text("a\r\nb\rc");
        text_runs::set_range(&mut ends, 1..3, TextAttr::Italic, true).expect("italic");
        text_runs::set_range(&mut ends, 4..5, TextAttr::Bold, true).expect("bold");
        unix_newlines(&mut ends);
        assert_eq!(ends.text, "a\nb\nc");
        assert_eq!(ends.validate_runs(), Ok(()));
        assert_eq!(range_state(&ends, 1..2, TextAttr::Italic), AttrState::On);
        assert_eq!(range_state(&ends, 3..4, TextAttr::Bold), AttrState::On);
        assert_eq!(range_state(&ends, 2..3, TextAttr::Bold), AttrState::Off);
        // Without runs it is a plain replacement.
        let mut plain = text("a\r\nb\rc\r");
        unix_newlines(&mut plain);
        assert_eq!((plain.text.as_str(), plain.runs.len()), ("a\nb\nc\n", 0));
        // A text without such line ends is left alone, runs included.
        let mut same = text("a\nb");
        text_runs::set_range(&mut same, 0..1, TextAttr::Italic, true).expect("italic");
        let before = same.clone();
        unix_newlines(&mut same);
        assert_eq!(same, before);
    }

    #[test]
    fn many_windows_lines_with_a_styled_part_open_fast() {
        let lines = 200_000;
        let mut el = text(&"ab\r\n".repeat(lines));
        // The last "ab" is bold: every line end before it moves it left by one.
        let last = (lines - 1) * 4;
        text_runs::set_range(&mut el, last..last + 2, TextAttr::Bold, true).expect("bold");
        let started = std::time::Instant::now();
        unix_newlines(&mut el);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
        assert_eq!(el.text.len(), lines * 3);
        assert!(!el.text.contains('\r'));
        let moved = (lines - 1) * 3;
        assert_eq!(el.runs.len(), 1);
        assert_eq!((el.runs[0].start as usize, el.runs[0].len), (moved, 2));
        assert_eq!(el.validate_runs(), Ok(()));
    }

    #[test]
    fn a_button_formats_the_selected_part_or_the_whole_selected_text() {
        let mut el = text("Hello world");
        // A selected word: only that word.
        press_plain(&mut el, sel(6, 11), TextAttr::Bold).expect("bold");
        assert_eq!(el.weight, 400);
        let state =
            |el: &TextElement, selection| selection_state(el, selection, None, TextAttr::Bold);
        assert_eq!(state(&el, sel(6, 11)), AttrState::On);
        assert_eq!(state(&el, sel(0, 5)), AttrState::Off);
        assert_eq!(state(&el, sel(3, 8)), AttrState::Mixed);
        // The whole text selected (or no report yet) shows the whole text: mixed.
        for whole in [None, sel(0, 11)] {
            assert_eq!(state(&el, whole), AttrState::Mixed);
        }
        // The same button again takes it away from the word.
        let mut off = el.clone();
        press_plain(&mut off, sel(6, 11), TextAttr::Bold).expect("bold off");
        assert!(off.runs.is_empty());
        assert_eq!(off.weight, 400);
        // The whole text selected: mixed becomes on, and no part is left.
        press_plain(&mut el, sel(0, 11), TextAttr::Bold).expect("bold");
        assert_eq!(el.weight, 700);
        assert!(el.runs.is_empty(), "{:?}", el.runs);
        // Again: off for everything.
        press_plain(&mut el, sel(0, 11), TextAttr::Bold).expect("bold");
        assert_eq!((el.weight, el.runs.len()), (400, 0));
        // The same for the other three.
        for attr in [
            TextAttr::Italic,
            TextAttr::Underline,
            TextAttr::Strikethrough,
        ] {
            let mut el = text("Hello world");
            press_plain(&mut el, sel(0, 5), attr).expect("part");
            assert_eq!(el.runs.len(), 1, "{attr:?}");
            press_plain(&mut el, sel(0, 11), attr).expect("whole");
            assert!(el.runs.is_empty(), "{attr:?}");
            assert_eq!(selection_state(&el, None, None, attr), AttrState::On);
            assert!(match attr {
                TextAttr::Italic => el.italic,
                TextAttr::Underline => el.underline,
                _ => el.strikethrough,
            });
        }
        // An empty text has no caret style to hold: its own style changes.
        let mut empty = text("");
        press_plain(&mut empty, sel(0, 0), TextAttr::Italic).expect("whole");
        assert!(empty.italic);
    }

    #[test]
    fn a_caret_shows_the_style_typing_would_get() {
        let el = hello_world();
        let bold = |at| selection_state(&el, sel(at, at), None, TextAttr::Bold);
        assert_eq!(bold(11), AttrState::On, "after the bold word");
        assert_eq!(bold(8), AttrState::On, "inside the bold word");
        assert_eq!(bold(3), AttrState::Off, "inside the plain word");
        assert_eq!(
            bold(6),
            AttrState::Off,
            "before the bold word: after the space"
        );
        assert_eq!(bold(0), AttrState::Off, "at the start: the first letter");
        // Never the whole-text "mixed".
        for at in 0..=11 {
            assert_ne!(bold(at), AttrState::Mixed, "{at}");
        }
        // At the very start the first letter answers, as typing there takes its style.
        let mut first = text("Hello world");
        text_runs::set_range(&mut first, 0..5, TextAttr::Italic, true).expect("italic");
        assert_eq!(
            selection_state(&first, sel(0, 0), None, TextAttr::Italic),
            AttrState::On
        );
    }

    #[test]
    fn a_button_at_a_caret_styles_what_is_typed_next_and_nothing_before() {
        // Partly bold, the caret at the end, B, then "x".
        let mut el = hello_world();
        let before = el.clone();
        let mut pending = None;
        let caret = sel(11, 11);
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("pending");
        assert_eq!(el, before, "nothing changes until a letter is typed");
        let waiting = pending.expect("bold is pending off");
        assert_eq!(waiting.at, 11);
        // The button shows what the next letter gets.
        assert_eq!(
            selection_state(&el, caret, pending, TextAttr::Bold),
            AttrState::Off
        );
        assert_eq!(
            selection_state(&el, caret, pending, TextAttr::Italic),
            AttrState::Off
        );
        type_text(&mut el, "Hello worldx", &mut pending).expect("typed");
        assert_eq!(el.text, "Hello worldx");
        assert_eq!(
            range_state(&el, 11..12, TextAttr::Bold),
            AttrState::Off,
            "x"
        );
        assert_eq!(
            range_state(&el, 6..11, TextAttr::Bold),
            AttrState::On,
            "world"
        );
        assert_eq!(range_state(&el, 0..6, TextAttr::Bold), AttrState::Off);
        assert_eq!(el.validate_runs(), Ok(()));
        // The pending style follows the caret: the next letter is plain too.
        assert_eq!(pending.map(|p| p.at), Some(12));
        type_text(&mut el, "Hello worldxy", &mut pending).expect("typed");
        assert_eq!(range_state(&el, 11..13, TextAttr::Bold), AttrState::Off);
        assert_eq!(range_state(&el, 6..11, TextAttr::Bold), AttrState::On);

        // Without a pending style the letter takes the style before the caret.
        let mut el = hello_world();
        let mut none = None;
        type_text(&mut el, "Hello worldx", &mut none).expect("typed");
        assert_eq!(range_state(&el, 6..12, TextAttr::Bold), AttrState::On);
        assert_eq!(none, None);

        // In the plain word: I and U pending, then a pasted word in the middle.
        let mut el = hello_world();
        let mut pending = None;
        press(&mut el, sel(5, 5), &mut pending, TextAttr::Italic).expect("pending");
        press(&mut el, sel(5, 5), &mut pending, TextAttr::Underline).expect("pending");
        type_text(&mut el, "Hello big world", &mut pending).expect("pasted");
        for attr in [TextAttr::Italic, TextAttr::Underline] {
            assert_eq!(range_state(&el, 5..9, attr), AttrState::On, "{attr:?}");
            assert_eq!(range_state(&el, 0..5, attr), AttrState::Off, "{attr:?}");
            assert_eq!(range_state(&el, 9..15, attr), AttrState::Off, "{attr:?}");
        }
        assert_eq!(
            range_state(&el, 10..15, TextAttr::Bold),
            AttrState::On,
            "world"
        );
        assert_eq!(range_state(&el, 0..10, TextAttr::Bold), AttrState::Off);
        assert_eq!(pending.map(|p| p.at), Some(9));

        // Among equal letters the caret says where the new one went.
        let mut el = text("aab");
        let mut pending = None;
        press(&mut el, sel(0, 0), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut el, "aaab", &mut pending).expect("typed");
        assert_eq!(range_state(&el, 0..1, TextAttr::Bold), AttrState::On);
        assert_eq!(range_state(&el, 1..4, TextAttr::Bold), AttrState::Off);

        // An emoji is one character and two units for the caret.
        let mut el = text("Hell");
        let mut pending = None;
        press(&mut el, sel(4, 4), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut el, "Hell\u{1F600}", &mut pending).expect("typed");
        assert_eq!(range_state(&el, 4..5, TextAttr::Bold), AttrState::On);
        assert_eq!(pending.map(|p| p.at), Some(6));
    }

    #[test]
    fn a_pending_style_only_lands_on_text_put_in_at_its_caret() {
        // A deletion always drops it, and styles nothing.
        let mut el = text("Hello");
        let mut pending = None;
        press(&mut el, sel(5, 5), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut el, "Hell", &mut pending).expect("deleted");
        assert!(el.runs.is_empty());
        assert_eq!(pending, None);
        type_text(&mut el, "Hellx", &mut pending).expect("typed");
        assert!(el.runs.is_empty(), "the next letter is plain");

        // A word was deleted, B is pressed at a caret, and the box's own undo puts
        // the word back somewhere else: it comes back as it was, not bold.
        let mut el = text("one  three");
        let mut pending = None;
        press(&mut el, sel(10, 10), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut el, "one two three", &mut pending).expect("undone");
        assert_eq!(el.text, "one two three");
        assert!(el.runs.is_empty(), "{:?}", el.runs);
        assert_eq!(pending, None);
        // Before the caret too.
        let mut el = text("one  three");
        let mut pending = None;
        press(&mut el, sel(2, 2), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut el, "one two three", &mut pending).expect("undone");
        assert!(el.runs.is_empty(), "{:?}", el.runs);
        assert_eq!(pending, None);

        // A stale position (the caret went on, the report was not seen): text put
        // in elsewhere is not styled, and neither are the letters that were there.
        let mut el = hello_world();
        let before = el.runs.clone();
        let mut pending = None;
        press(&mut el, sel(2, 2), &mut pending, TextAttr::Italic).expect("pending");
        type_text(&mut el, "Hello worldz", &mut pending).expect("typed at the end");
        assert_eq!(range_state(&el, 0..12, TextAttr::Italic), AttrState::Off);
        assert_eq!(range_state(&el, 6..12, TextAttr::Bold), AttrState::On);
        assert_eq!(el.runs.len(), before.len());
        assert_eq!(pending, None);

        // A replacement (text dragged over a selection, a word rewritten) is not an
        // insertion either.
        let mut el = text("Hello world");
        let mut pending = None;
        press(&mut el, sel(5, 5), &mut pending, TextAttr::Underline).expect("pending");
        type_text(&mut el, "Help! world", &mut pending).expect("replaced");
        assert!(el.runs.is_empty(), "{:?}", el.runs);
        assert_eq!(pending, None);

        // Pasting at the caret is an insertion there: it takes the style.
        let mut el = text("Hello world");
        let mut pending = None;
        press(&mut el, sel(5, 5), &mut pending, TextAttr::Underline).expect("pending");
        type_text(&mut el, "Hello big wide world", &mut pending).expect("pasted");
        assert_eq!(range_state(&el, 5..14, TextAttr::Underline), AttrState::On);
        assert_eq!(range_state(&el, 0..5, TextAttr::Underline), AttrState::Off);
        assert_eq!(
            range_state(&el, 14..20, TextAttr::Underline),
            AttrState::Off
        );
        assert_eq!(pending.map(|p| p.at), Some(14));
    }

    #[test]
    fn pressing_twice_at_a_caret_returns_to_no_pending_style() {
        let mut el = hello_world();
        let before = el.clone();
        let mut pending = None;
        let caret = sel(11, 11);
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("once");
        assert!(pending.is_some());
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("twice");
        assert_eq!(pending, None);
        assert_eq!(el, before);
        // Two styles are held one by one.
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("bold");
        press(&mut el, caret, &mut pending, TextAttr::Italic).expect("italic");
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("bold back");
        assert_eq!(
            selection_state(&el, caret, pending, TextAttr::Italic),
            AttrState::On
        );
        assert_eq!(
            selection_state(&el, caret, pending, TextAttr::Bold),
            AttrState::On
        );
        press(&mut el, caret, &mut pending, TextAttr::Italic).expect("italic back");
        assert_eq!(pending, None);
        // A pending style of another caret is not carried along.
        press(&mut el, caret, &mut pending, TextAttr::Bold).expect("bold");
        press(&mut el, sel(3, 3), &mut pending, TextAttr::Italic).expect("italic");
        let waiting = pending.expect("italic at 3");
        assert_eq!(waiting.at, 3);
        assert_eq!(
            selection_state(&el, sel(3, 3), pending, TextAttr::Bold),
            AttrState::Off
        );
    }

    #[test]
    fn moving_the_caret_or_selecting_drops_the_pending_style() {
        let mut el = hello_world();
        let mut start = None;
        press(&mut el, sel(11, 11), &mut start, TextAttr::Bold).expect("pending");
        let at = |start, end| TextSelection { start, end };
        let after = |reported, box_len| {
            let mut pending = start;
            selection_reported(&mut pending, reported, box_len, &el.text);
            pending
        };
        // The same caret reported again: kept.
        assert_eq!(after(at(11, 11), Some(11)), start);
        assert_eq!(after(at(11, 11), None), start);
        // The caret moved, or something is selected: dropped.
        assert_eq!(after(at(5, 5), Some(11)), None);
        assert_eq!(after(at(5, 5), None), None);
        assert_eq!(after(at(6, 11), Some(11)), None);
        assert_eq!(after(at(0, 11), Some(11)), None);
        // The caret moved because a letter was typed that has not arrived yet (the
        // box is one longer than the draft): the style waits for that letter.
        assert_eq!(after(at(12, 12), Some(12)), start);
        // A selection is never typing.
        assert_eq!(after(at(3, 12), Some(12)), None);
        // Nothing pending: nothing to do.
        let mut none = None;
        selection_reported(&mut none, at(1, 1), Some(11), &el.text);
        assert_eq!(none, None);
    }

    #[test]
    fn one_part_too_many_is_refused_and_changes_nothing() {
        // 256 separate bold letters with a plain letter between each.
        let mut el = text(&"ab".repeat(MAX_TEXT_RUNS + 1));
        for i in 0..MAX_TEXT_RUNS {
            text_runs::set_range(&mut el, i * 2..i * 2 + 1, TextAttr::Bold, true).expect("a part");
        }
        assert_eq!(el.runs.len(), MAX_TEXT_RUNS);
        let before = el.clone();
        let last = (MAX_TEXT_RUNS * 2) as u32;
        assert!(press_plain(&mut el, sel(last, last + 1), TextAttr::Bold).is_err());
        assert_eq!(el, before);
        assert_eq!(
            TOO_MANY_PARTS,
            "This text has too many separately formatted parts. Select the whole text and press B, I, U or S to make it one style."
        );
        assert_ne!(CANNOT_FORMAT, TOO_MANY_PARTS);
        // A letter typed with a pending style there is still taken, without the style.
        let mut typed = el.clone();
        let mut pending = None;
        let end = last + 2;
        press(&mut typed, sel(end, end), &mut pending, TextAttr::Bold).expect("pending");
        let longer = format!("{}x", typed.text);
        assert!(type_text(&mut typed, &longer, &mut pending).is_err());
        assert_eq!(typed.text, longer);
        // Said once: the next letters are typed without the style and without it.
        assert_eq!(pending, None);
        let longest = format!("{longer}y");
        type_text(&mut typed, &longest, &mut pending).expect("typed");
        assert_eq!(typed.text, longest);
        assert_eq!(typed.validate_runs(), Ok(()));
        // The whole text still works: it never adds a part.
        press_plain(&mut el, sel(0, last + 2), TextAttr::Bold).expect("whole");
        assert!(el.runs.is_empty());
    }

    #[test]
    fn clear_formatting_leaves_the_elements_own_style() {
        let mut el = hello_world();
        text_runs::set_whole(&mut el, TextAttr::Italic, true);
        text_runs::set_range(&mut el, 0..3, TextAttr::Underline, true).expect("underline");
        text_runs::set_range(&mut el, 2..8, TextAttr::Strikethrough, true).expect("strike");
        text_runs::set_range(&mut el, 4..6, TextAttr::Italic, false).expect("upright");
        assert!(el.runs.len() > 1);
        let own = (el.weight, el.italic, el.underline, el.strikethrough);
        clear_parts(&mut el);
        assert!(el.runs.is_empty());
        assert_eq!((el.weight, el.italic, el.underline, el.strikethrough), own);
        assert_eq!(own, (400, true, false, false));
        assert_eq!(el.text, "Hello world");
    }

    #[test]
    fn the_mirror_has_fixed_class_names_and_cuts_italic_at_white_space() {
        let mut el = text("Hello big world");
        assert!(
            mirror_pieces(&el).is_empty(),
            "plain text: the box shows it"
        );
        text_runs::set_range(&mut el, 6..9, TextAttr::Bold, true).expect("bold");
        let piece = |part: &str, class: &'static str| (part.to_string(), class);
        assert_eq!(
            mirror_pieces(&el),
            vec![
                piece("Hello ", ""),
                piece("big", "run-b"),
                piece(" world", "")
            ]
        );
        text_runs::set_range(&mut el, 6..15, TextAttr::Italic, true).expect("italic");
        text_runs::set_range(&mut el, 10..15, TextAttr::Underline, true).expect("underline");
        text_runs::set_range(&mut el, 10..15, TextAttr::Strikethrough, true).expect("strike");
        assert_eq!(
            mirror_pieces(&el),
            vec![
                piece("Hello ", ""),
                piece("big", "run-b run-i"),
                piece(" ", ""),
                piece("world", "run-i run-u run-s"),
            ]
        );
        // The parts are the text, whole and in order.
        let joined: String = mirror_pieces(&el)
            .into_iter()
            .map(|(part, _)| part)
            .collect();
        assert_eq!(joined, el.text);
        // Every combination has its own fixed words.
        assert_eq!(run_class(true, true, true, true), "run-b run-i run-u run-s");
        assert_eq!(run_class(false, false, true, true), "run-u run-s");
        assert_eq!(run_class(false, false, false, false), "");
        // One weight for the box and the layer: the element's own unless it is bold.
        assert_eq!(mirror_weight(&el), 400);
        text_runs::set_whole_weight(&mut el, 300);
        assert_eq!(mirror_weight(&el), 300);
        text_runs::set_whole_weight(&mut el, 800);
        assert_eq!(mirror_weight(&el), 400);
        // Runs that do not fit the text draw nothing instead of panicking.
        TextSnapshot {
            runs: vec![TextRun {
                start: 900,
                len: 5,
                italic: Some(true),
                ..TextRun::default()
            }],
            ..TextSnapshot::of(&el)
        }
        .restore(&mut el);
        assert!(mirror_pieces(&el).is_empty());
    }

    /// The mirror layer and the palette as HTML, for a draft, the last reported
    /// selection and a pending style.
    fn palette_html(
        el: TextElement,
        chosen: Option<TextSelection>,
        waiting: Option<Pending>,
    ) -> String {
        #[component]
        fn Host(
            el: TextElement,
            chosen: Option<TextSelection>,
            waiting: Option<Pending>,
        ) -> Element {
            let draft = use_signal(|| el.clone());
            let selection = use_signal(|| chosen);
            let pending = use_signal(|| waiting);
            rsx! {
                TextMirror { draft }
                TextPalette { draft, max_pt: 100.0, selection, pending }
            }
        }
        let mut dom = VirtualDom::new_with_props(
            Host,
            HostProps {
                el,
                chosen,
                waiting,
            },
        );
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    /// The opening tag of the button with this label.
    fn button_tag<'a>(html: &'a str, label: &str) -> &'a str {
        let at = html
            .find(&format!("aria-label=\"{label}\""))
            .unwrap_or_else(|| panic!("no {label} button in {html}"));
        let start = html[..at].rfind("<button").expect("a button");
        let end = at + html[at..].find('>').expect("the tag ends");
        &html[start..end]
    }

    /// The `aria-pressed` value of the button with this label.
    fn pressed_of<'a>(html: &'a str, label: &str) -> &'a str {
        let tag = button_tag(html, label);
        let value = tag.split("aria-pressed=\"").nth(1).expect("aria-pressed");
        &value[..value.find('"').expect("a closing quote")]
    }

    /// S5: white text on black is called Inverted, not Highlight (which suggests a
    /// marker colour).
    #[test]
    fn white_text_on_black_is_called_inverted() {
        let html = palette_html(hello_world(), sel(0, 5), None);
        let tag = button_tag(&html, "Inverted: white text on black");
        assert!(
            tag.contains("title=\"Inverted: white text on black\""),
            "{tag}"
        );
        assert!(html.contains(">Inverted</button>"), "{html}");
        assert!(!html.contains("Highlight"), "{html}");
    }

    #[test]
    fn the_buttons_show_pressed_not_pressed_and_mixed_for_the_selection() {
        let mut el = hello_world();
        text_runs::set_range(&mut el, 0..5, TextAttr::Underline, true).expect("underline");
        // The bold word is selected.
        let html = palette_html(el.clone(), sel(6, 11), None);
        assert_eq!(pressed_of(&html, "Bold"), "true", "{html}");
        assert_eq!(pressed_of(&html, "Underline"), "false");
        assert_eq!(pressed_of(&html, "Italic"), "false");
        assert_eq!(pressed_of(&html, "Strikethrough"), "false");
        // The underlined word is selected.
        let html = palette_html(el.clone(), sel(0, 5), None);
        assert_eq!(pressed_of(&html, "Bold"), "false");
        assert_eq!(pressed_of(&html, "Underline"), "true");
        // A selection across both.
        let html = palette_html(el.clone(), sel(3, 8), None);
        assert_eq!(pressed_of(&html, "Bold"), "mixed");
        assert_eq!(pressed_of(&html, "Underline"), "mixed");
        assert_eq!(pressed_of(&html, "Italic"), "false");
        // Everything selected (or no report yet): the whole text answers.
        for whole in [None, sel(0, 11)] {
            let html = palette_html(el.clone(), whole, None);
            assert_eq!(pressed_of(&html, "Bold"), "mixed", "{whole:?}");
            assert_eq!(pressed_of(&html, "Underline"), "mixed", "{whole:?}");
            assert_eq!(pressed_of(&html, "Strikethrough"), "false", "{whole:?}");
        }
        // A caret shows the style there, never mixed.
        let html = palette_html(el.clone(), sel(8, 8), None);
        assert_eq!(pressed_of(&html, "Bold"), "true");
        assert_eq!(pressed_of(&html, "Underline"), "false");
        let html = palette_html(el.clone(), sel(3, 3), None);
        assert_eq!(pressed_of(&html, "Bold"), "false");
        assert_eq!(pressed_of(&html, "Underline"), "true");
        // A pending style shows as pressed (or not) before a letter is typed.
        let mut pending = None;
        let mut same = el.clone();
        press(&mut same, sel(11, 11), &mut pending, TextAttr::Bold).expect("pending");
        press(&mut same, sel(11, 11), &mut pending, TextAttr::Italic).expect("pending");
        let html = palette_html(el.clone(), sel(11, 11), pending);
        assert_eq!(pressed_of(&html, "Bold"), "false");
        assert_eq!(pressed_of(&html, "Italic"), "true");
        // A text without styled parts shows the element's own style, as before.
        let mut bold = text("Hello");
        text_runs::set_whole(&mut bold, TextAttr::Bold, true);
        text_runs::set_whole(&mut bold, TextAttr::Italic, true);
        let html = palette_html(bold, None, None);
        assert_eq!(pressed_of(&html, "Bold"), "true");
        assert_eq!(pressed_of(&html, "Italic"), "true");
        assert_eq!(pressed_of(&html, "Underline"), "false");
    }

    #[test]
    fn the_tools_name_their_shortcuts_their_reach_and_clear_formatting() {
        let html = palette_html(hello_world(), None, None);
        // The tooltips name the shortcut; strikethrough has none.
        for (label, key) in [("Bold", "B"), ("Italic", "I"), ("Underline", "U")] {
            let tag = button_tag(&html, label);
            assert!(
                tag.contains(&format!("+{key})\"")) && tag.contains(&format!("title=\"{label} (")),
                "{tag}"
            );
        }
        assert!(button_tag(&html, "Strikethrough").contains("title=\"Strikethrough\""));
        assert_eq!(shortcut_title("Bold", "B"), {
            if !cfg!(feature = "desktop") {
                "Bold (Cmd/Ctrl+B)"
            } else if cfg!(target_os = "macos") {
                "Bold (Cmd+B)"
            } else {
                "Bold (Ctrl+B)"
            }
        });
        // The lists say they are for the whole text.
        assert!(
            html.contains("aria-label=\"Text style preset (whole text)\""),
            "{html}"
        );
        assert!(
            html.contains("aria-label=\"Font weight (whole text)\""),
            "{html}"
        );
        // Clear formatting is there, and off when there is nothing to clear.
        let clear = |html: &str| {
            let at = html.find(">Clear formatting<").expect("the button");
            let start = html[..at].rfind("<button").expect("a button");
            html[start..at].to_string()
        };
        assert!(!clear(&html).contains("disabled"), "{}", clear(&html));
        let plain = palette_html(text("Hello"), None, None);
        assert!(clear(&plain).contains("disabled"), "{}", clear(&plain));
    }

    #[test]
    fn the_mirror_draws_the_parts_as_text_in_spans_with_fixed_classes() {
        let mut el = text("a <b>&</b> c");
        text_runs::set_range(&mut el, 2..5, TextAttr::Bold, true).expect("bold");
        let html = palette_html(el, None, None);
        assert!(html.contains("id=\"canvas-text-mirror\""), "{html}");
        assert!(html.contains("aria-hidden=\"true\""), "{html}");
        // The label's text is text, never markup.
        assert!(
            html.contains("<span class=\"run-b\">&#60;b&#62;</span>")
                || html.contains("<span class=\"run-b\">&lt;b&gt;</span>"),
            "{html}"
        );
        assert!(!html.contains("<b>"), "{html}");
        // No style comes from the label.
        let mirror = &html[..html.find("canvas-text-palette").expect("the palette")];
        assert!(!mirror.contains("style="), "{mirror}");
    }

    #[test]
    fn the_weight_list_and_the_preset_set_the_whole_text() {
        let mut el = hello_world();
        text_runs::set_range(&mut el, 0..5, TextAttr::Italic, true).expect("italic");
        let mut by_weight = el.clone();
        text_runs::set_whole_weight(&mut by_weight, 300);
        assert_eq!(by_weight.weight, 300);
        assert!(by_weight.runs.iter().all(|run| run.weight.is_none()));
        assert_eq!(
            selection_state(&by_weight, sel(0, 5), None, TextAttr::Italic),
            AttrState::On
        );
        // A preset sets weight and italic for everything: no part keeps its own.
        set_text_preset(&mut el, 0, 100.0).expect("a preset");
        assert!(el.runs.is_empty(), "{:?}", el.runs);
        assert!(!el.italic);
        assert_eq!(el.validate_runs(), Ok(()));
    }

    #[test]
    fn a_draft_with_styled_parts_commits_as_one_step_and_undo_restores() {
        let mut doc = crate::test_label_document(50_000, 30_000);
        let mut added = text("Hello world");
        added.common.id = "styled".to_string();
        doc.elements.push(LabelElement::Text(added));
        let before = doc.clone();
        let mut ed = Editor::new(doc);
        let index = ed.document().elements.len() - 1;
        // The session: select "world", press B; at the end press B and type "!";
        // select "Hello" and underline it.
        let Some(LabelElement::Text(mut draft)) = ed.document().elements.get(index).cloned() else {
            panic!("a text");
        };
        let mut pending = None;
        press(&mut draft, sel(6, 11), &mut pending, TextAttr::Bold).expect("bold");
        press(&mut draft, sel(11, 11), &mut pending, TextAttr::Bold).expect("pending");
        type_text(&mut draft, "Hello world!", &mut pending).expect("typed");
        press(&mut draft, sel(0, 5), &mut pending, TextAttr::Underline).expect("underline");
        ed.apply(Command::UpdateElement {
            index,
            element: LabelElement::Text(draft.clone()),
        })
        .expect("the draft commits");
        assert_eq!(ed.document().validate(), Vec::<String>::new());
        let Some(LabelElement::Text(stored)) = ed.document().elements.get(index) else {
            panic!("a text");
        };
        assert_eq!(stored.text, "Hello world!");
        assert_eq!(stored.runs, draft.runs, "the runs are kept as given");
        assert_eq!(range_state(stored, 6..11, TextAttr::Bold), AttrState::On);
        assert_eq!(range_state(stored, 11..12, TextAttr::Bold), AttrState::Off);
        assert_eq!(range_state(stored, 0..5, TextAttr::Bold), AttrState::Off);
        assert_eq!(
            range_state(stored, 0..5, TextAttr::Underline),
            AttrState::On
        );
        assert_eq!(
            range_state(stored, 5..12, TextAttr::Underline),
            AttrState::Off
        );
        assert_eq!(
            ed.document().schema_version,
            4,
            "styled parts need version 4"
        );
        // One undo step brings back the label exactly.
        assert!(ed.undo().is_some());
        assert_eq!(ed.document(), &before);
        assert!(ed.undo().is_none(), "it was one step");
    }
}
