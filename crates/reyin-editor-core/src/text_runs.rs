//! Formatting part of a text: the pure editing logic behind styled text runs.
//!
//! A [`TextElement`] owns the style of each of its characters: its own `weight`,
//! `italic`, `underline` and `strikethrough` are the default, and its `runs` hold
//! only the differences. The functions here are the only code that writes runs:
//!
//! - [`range_state`] and [`toggle_range`] / [`set_range`] drive the bold, italic,
//!   underline and strikethrough buttons for a selection;
//! - [`set_whole`] and [`set_whole_weight`] set an attribute for the whole text;
//! - [`rebase_after_edit`] keeps runs on their characters when the text changes;
//! - [`snap_range`] turns a browser selection (UTF-16 code units) into a range of
//!   characters that never cuts a grapheme cluster or a `{{…}}` template tag.
//!
//! Ranges count Unicode scalar values (Rust `char`s), as [`TextRun`] does. Every
//! function accepts any input without panicking, and none leaves an element with
//! more than [`MAX_TEXT_RUNS`] runs that it did not already have.
//!
//! ```
//! use reyin_editor_core::text_runs::{AttrState, TextAttr, range_state, snap_range, toggle_range};
//! use reyin_model::label::TextElement;
//!
//! let mut text: TextElement = serde_json::from_value(serde_json::json!({
//!     "id": "title", "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000},
//!     "text": "Hello world"
//! }))
//! .unwrap();
//! // The text box reports its selection in UTF-16 code units.
//! let selection = snap_range(&text.text, 6, 11);
//! toggle_range(&mut text, selection.clone(), TextAttr::Bold).unwrap();
//! assert_eq!(range_state(&text, selection, TextAttr::Bold), AttrState::On);
//! assert_eq!(range_state(&text, 0..11, TextAttr::Bold), AttrState::Mixed);
//! ```

use std::ops::Range;

use reyin_model::label::{MAX_TEXT_RUNS, TextElement, TextRun};
use unicode_segmentation::UnicodeSegmentation;

use crate::EditError;

/// The weight the Bold button turns on, and the weight from which a character
/// counts as bold.
pub const BOLD_WEIGHT: u16 = 700;

/// The weight the Bold button turns a bold character back to.
pub const REGULAR_WEIGHT: u16 = 400;

/// A style attribute a part of a text can carry.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextAttr {
    /// Bold: a weight of [`BOLD_WEIGHT`] or more.
    Bold,
    /// Italic.
    Italic,
    /// A line below the glyphs.
    Underline,
    /// A line through the glyphs.
    Strikethrough,
}

/// Whether the characters of a range have an attribute.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttrState {
    /// Every character has it.
    On,
    /// No character has it.
    Off,
    /// Some characters have it and some do not.
    Mixed,
}

/// A text element's text and character style, whole: what an edit of the text or of
/// its formatting puts back when it is undone ([`crate::ElementPatch::TextSnapshot`]).
#[derive(Clone, Debug, PartialEq)]
pub struct TextSnapshot {
    /// The text.
    pub text: String,
    /// Size in points.
    pub size_pt: f32,
    /// The element's own weight.
    pub weight: u16,
    /// The element's own italic.
    pub italic: bool,
    /// The element's own underline.
    pub underline: bool,
    /// The element's own strikethrough.
    pub strikethrough: bool,
    /// The styled runs of that text.
    pub runs: Vec<TextRun>,
}

impl TextSnapshot {
    /// The text and character style `el` has now.
    pub fn of(el: &TextElement) -> Self {
        Self {
            text: el.text.clone(),
            size_pt: el.size_pt,
            weight: el.weight,
            italic: el.italic,
            underline: el.underline,
            strikethrough: el.strikethrough,
            runs: el.runs.clone(),
        }
    }

    /// Write this text and character style into `el`, as they are (nothing is
    /// checked or normalized, so a snapshot taken from an element restores it exactly).
    pub fn restore(&self, el: &mut TextElement) {
        el.text.clone_from(&self.text);
        el.size_pt = self.size_pt;
        el.weight = self.weight;
        el.italic = self.italic;
        el.underline = self.underline;
        el.strikethrough = self.strikethrough;
        el.runs.clone_from(&self.runs);
    }
}

/// The overrides of a run, without its range.
fn overrides(run: &TextRun) -> TextRun {
    TextRun {
        start: 0,
        len: 0,
        ..*run
    }
}

fn is_plain(style: &TextRun) -> bool {
    style.weight.is_none()
        && style.italic.is_none()
        && style.underline.is_none()
        && style.strikethrough.is_none()
}

fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// The overrides of each of `chars` characters. Accepts any runs: a run reaching
/// past the text is clipped, and where two overlap the one that starts first keeps
/// the shared characters (the rule of `TextElement::normalize`).
fn expand(runs: &[TextRun], chars: usize) -> Vec<TextRun> {
    let mut out = vec![TextRun::default(); chars];
    let mut sorted: Vec<&TextRun> = runs.iter().collect();
    sorted.sort_by_key(|run| run.start);
    let mut cursor = 0usize;
    for run in sorted {
        let start = to_usize(run.start).max(cursor);
        let end = to_usize(run.start)
            .saturating_add(to_usize(run.len))
            .min(chars);
        if start < end {
            out[start..end].fill(overrides(run));
            cursor = end;
        }
    }
    out
}

/// Runs from per-character overrides: sorted, not overlapping, no empty or plain
/// run, equal neighbours merged.
fn compress(styles: &[TextRun]) -> Vec<TextRun> {
    let mut out: Vec<TextRun> = Vec::new();
    for (i, style) in styles.iter().enumerate() {
        if is_plain(style) {
            continue;
        }
        // A text longer than `u32::MAX` characters cannot be addressed by a run.
        let Ok(at) = u32::try_from(i) else { break };
        if let Some(last) = out.last_mut()
            && last.start.checked_add(last.len) == Some(at)
            && overrides(last) == *style
            && let Some(len) = last.len.checked_add(1)
        {
            last.len = len;
        } else {
            out.push(TextRun {
                start: at,
                len: 1,
                ..*style
            });
        }
    }
    out
}

/// The character offsets where a grapheme cluster starts, plus the end of the text.
fn grapheme_bounds(text: &str) -> Vec<usize> {
    let mut bounds = vec![0usize];
    let mut at = 0usize;
    for cluster in text.graphemes(true) {
        at += cluster.chars().count();
        bounds.push(at);
    }
    bounds
}

/// The `{{…}}` template tags of `text` as character ranges, braces included. An
/// opening `{{` without a closing `}}` is not a tag.
fn tag_spans(text: &str) -> Vec<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let pair = |at: usize, c: char| chars.get(at) == Some(&c) && chars.get(at + 1) == Some(&c);
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i + 1 < chars.len() {
        if !pair(i, '{') {
            i += 1;
            continue;
        }
        let Some(close) = (i + 2..chars.len()).find(|k| pair(*k, '}')) else {
            break;
        };
        spans.push(i..close + 2);
        i = close + 2;
    }
    spans
}

/// The pieces of `text` that take one style each, as character ranges in order:
/// every grapheme cluster, joined with any `{{…}}` tag it overlaps. They cover the
/// text without gaps.
fn atoms(text: &str) -> Vec<Range<usize>> {
    let bounds = grapheme_bounds(text);
    let mut pieces: Vec<Range<usize>> = bounds.windows(2).map(|pair| pair[0]..pair[1]).collect();
    pieces.extend(tag_spans(text));
    pieces.sort_by_key(|piece| (piece.start, piece.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match out.last_mut() {
            Some(last) if piece.start < last.end => last.end = last.end.max(piece.end),
            _ => out.push(piece),
        }
    }
    out
}

/// `range` clamped to the text and widened outward so that neither end is inside a
/// grapheme cluster or a `{{…}}` tag. An empty range stays empty.
fn snap_chars(text: &str, range: Range<usize>) -> Range<usize> {
    let atoms = atoms(text);
    let chars = atoms.last().map_or(0, |last| last.end);
    let (mut start, mut end) = (range.start.min(chars), range.end.min(chars));
    if start > end {
        std::mem::swap(&mut start, &mut end);
    }
    let collapsed = start == end;
    // The atom that holds a position strictly inside it, if any.
    let holding = |at: usize| {
        let index = atoms.partition_point(|atom| atom.end <= at);
        atoms.get(index).filter(|atom| atom.start < at)
    };
    if let Some(atom) = holding(start) {
        start = atom.start;
    }
    if collapsed {
        return start..start;
    }
    if let Some(atom) = holding(end) {
        end = atom.end;
    }
    start..end
}

/// The character that holds UTF-16 code unit `unit` (`round_up`: the character
/// after it when the unit is inside a surrogate pair). Past the text: its length.
fn utf16_to_char(text: &str, unit: usize, round_up: bool) -> usize {
    let mut units = 0usize;
    for (index, c) in text.chars().enumerate() {
        if unit <= units {
            return index;
        }
        units += c.len_utf16();
        if unit < units {
            return if round_up { index + 1 } else { index };
        }
    }
    text.chars().count()
}

/// Turn a selection reported by a browser text box into a range of characters.
///
/// `utf16_start` and `utf16_end` are UTF-16 code-unit offsets (`selectionStart` and
/// `selectionEnd`). The result counts Unicode scalar values, as [`TextRun`] does, and
/// is widened outward so that neither end falls inside a grapheme cluster (an emoji
/// sequence, a letter with its combining marks) or inside a `{{…}}` template tag.
/// Offsets past the text are clamped, ends in the wrong order are swapped, and a
/// collapsed selection stays collapsed.
pub fn snap_range(text: &str, utf16_start: usize, utf16_end: usize) -> Range<usize> {
    let (first, last) = if utf16_start <= utf16_end {
        (utf16_start, utf16_end)
    } else {
        (utf16_end, utf16_start)
    };
    let start = utf16_to_char(text, first, false);
    // A caret stays a caret, also inside a surrogate pair.
    let end = if first == last {
        start
    } else {
        utf16_to_char(text, last, true).max(start)
    };
    snap_chars(text, start..end)
}

/// Whether a character with these overrides has `attr` in `el`.
fn has(el: &TextElement, style: &TextRun, attr: TextAttr) -> bool {
    match attr {
        TextAttr::Bold => style.weight.unwrap_or(el.weight) >= BOLD_WEIGHT,
        TextAttr::Italic => style.italic.unwrap_or(el.italic),
        TextAttr::Underline => style.underline.unwrap_or(el.underline),
        TextAttr::Strikethrough => style.strikethrough.unwrap_or(el.strikethrough),
    }
}

/// Whether the characters of `range` have `attr`: all, none or some.
///
/// The range counts characters and is snapped like [`snap_range`] does. An empty
/// range (a caret) reports the whole text, because that is what a toggle then acts on.
pub fn range_state(el: &TextElement, range: Range<usize>, attr: TextAttr) -> AttrState {
    let chars = el.text.chars().count();
    let mut range = snap_chars(&el.text, range);
    if range.is_empty() {
        range = 0..chars;
    }
    let styles = expand(&el.runs, chars);
    let mut on = 0usize;
    let mut total = 0usize;
    for style in &styles[range] {
        total += 1;
        on += usize::from(has(el, style, attr));
    }
    if total == 0 {
        // An empty text: the element's own style answers.
        return if has(el, &TextRun::default(), attr) {
            AttrState::On
        } else {
            AttrState::Off
        };
    }
    if on == total {
        AttrState::On
    } else if on == 0 {
        AttrState::Off
    } else {
        AttrState::Mixed
    }
}

/// Give (`on`) or take away `attr` for the characters of `range`.
///
/// The range counts characters and is snapped like [`snap_range`] does, so a run
/// never starts or ends inside a grapheme cluster or a `{{…}}` tag; an empty range
/// changes nothing. Bold on raises lighter characters to [`BOLD_WEIGHT`]; bold off
/// sets bold characters to [`REGULAR_WEIGHT`]. The runs are left in canonical form:
/// an attribute that ends up the same over the whole text moves into the element.
///
/// Refuses, leaving `el` untouched, when the result would have more than
/// [`MAX_TEXT_RUNS`] runs or when the element's runs are not valid to begin with.
pub fn set_range(
    el: &mut TextElement,
    range: Range<usize>,
    attr: TextAttr,
    on: bool,
) -> Result<(), EditError> {
    let chars = el.text.chars().count();
    let range = snap_chars(&el.text, range);
    if range.is_empty() {
        return Ok(());
    }
    let mut work = el.clone();
    let mut styles = expand(&work.runs, chars);
    for style in &mut styles[range] {
        match attr {
            TextAttr::Bold => {
                let weight = style.weight.unwrap_or(work.weight);
                if on && weight < BOLD_WEIGHT {
                    style.weight = Some(BOLD_WEIGHT);
                } else if !on && weight >= BOLD_WEIGHT {
                    style.weight = Some(REGULAR_WEIGHT);
                }
            }
            TextAttr::Italic => style.italic = Some(on),
            TextAttr::Underline => style.underline = Some(on),
            TextAttr::Strikethrough => style.strikethrough = Some(on),
        }
    }
    work.runs = compress(&styles);
    work.normalize();
    if work.runs.len() > MAX_TEXT_RUNS {
        return Err(EditError::BadTextStyle(format!(
            "this text already has the most differently formatted parts it can hold ({MAX_TEXT_RUNS})"
        )));
    }
    work.validate_runs().map_err(EditError::BadTextStyle)?;
    *el = work;
    Ok(())
}

/// Toggle `attr` for the characters of `range`: off when every character has it,
/// otherwise on. Returns whether the attribute is now on.
///
/// An empty range (a caret) toggles the whole text. See [`set_range`] for the
/// snapping, the weights and the refusals.
pub fn toggle_range(
    el: &mut TextElement,
    range: Range<usize>,
    attr: TextAttr,
) -> Result<bool, EditError> {
    let mut range = snap_chars(&el.text, range);
    if range.is_empty() {
        range = 0..el.text.chars().count();
    }
    let on = range_state(el, range.clone(), attr) != AttrState::On;
    if range.is_empty() {
        // An empty text has no characters to format: the element's own style changes.
        set_whole(el, attr, on);
        return Ok(on);
    }
    set_range(el, range, attr, on)?;
    Ok(on)
}

/// Set `attr` for the whole text: write the element's own field and remove that
/// attribute from every run, so no part of the text keeps a different value.
/// Bold on is [`BOLD_WEIGHT`], off is [`REGULAR_WEIGHT`]. Never adds a run.
pub fn set_whole(el: &mut TextElement, attr: TextAttr, on: bool) {
    match attr {
        TextAttr::Bold => {
            set_whole_weight(el, if on { BOLD_WEIGHT } else { REGULAR_WEIGHT });
            return;
        }
        TextAttr::Italic => {
            el.italic = on;
            el.runs.iter_mut().for_each(|run| run.italic = None);
        }
        TextAttr::Underline => {
            el.underline = on;
            el.runs.iter_mut().for_each(|run| run.underline = None);
        }
        TextAttr::Strikethrough => {
            el.strikethrough = on;
            el.runs.iter_mut().for_each(|run| run.strikethrough = None);
        }
    }
    el.runs.retain(|run| !is_plain(run));
    el.normalize();
}

/// Set the weight of the whole text: write the element's own weight and remove the
/// weight from every run. Never adds a run.
pub fn set_whole_weight(el: &mut TextElement, weight: u16) {
    el.weight = weight;
    el.runs.iter_mut().for_each(|run| run.weight = None);
    el.runs.retain(|run| !is_plain(run));
    el.normalize();
}

/// Replace the text of `el`, keeping its styled runs on their characters
/// ([`rebase_after_edit`]) and in canonical form. This is what a text box calls for
/// each input event on its draft, and what `ElementPatch::Text` does.
pub fn set_text(el: &mut TextElement, text: &str) {
    if el.text == text {
        return;
    }
    if !el.runs.is_empty() {
        el.runs = rebase_after_edit(&el.text, text, &el.runs);
    }
    text.clone_into(&mut el.text);
    el.normalize();
}

/// Move `runs` from `old_text` onto `new_text`, so each character that survived the
/// edit keeps its style.
///
/// The edit is taken to be what lies between the longest common prefix and the
/// longest common suffix of the two texts, compared by grapheme cluster (prefix
/// first, so between identical neighbours the earlier position is assumed):
///
/// - typed text takes the style of the character before it, or of the character
///   after it at the start of the text;
/// - text that replaces other text takes the style of the first character it
///   replaces (a letter that gains an accent, or a word an input method rewrites,
///   keeps its style);
/// - a deletion shortens or removes the runs it touches.
///
/// A grapheme cluster or `{{…}}` tag of the new text that the result would split
/// takes the style of its first character. The result is sorted, without overlaps,
/// empty runs or plain runs, inside `new_text`, with equal neighbours merged, so it
/// is valid whatever `runs` held. It never has more runs than valid input runs had,
/// so no formatting of a valid text is ever dropped for the [`MAX_TEXT_RUNS`] limit;
/// only a list that was already over the limit (not valid) is cut down to it.
/// Call `TextElement::normalize` after storing it to fold what became uniform into
/// the element.
pub fn rebase_after_edit(old_text: &str, new_text: &str, runs: &[TextRun]) -> Vec<TextRun> {
    if runs.is_empty() {
        return Vec::new();
    }
    let old: Vec<&str> = old_text.graphemes(true).collect();
    let new: Vec<&str> = new_text.graphemes(true).collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let count = |clusters: &[&str]| clusters.iter().map(|c| c.chars().count()).sum::<usize>();
    let (old_chars, new_chars) = (count(&old), count(&new));
    let kept_before = count(&old[..prefix]);
    let kept_after = count(&old[old.len() - suffix..]);
    let old_styles = expand(runs, old_chars);
    let removed_end = old_chars - kept_after;
    let inherited = if kept_before < removed_end {
        old_styles[kept_before]
    } else if kept_before > 0 {
        old_styles[kept_before - 1]
    } else {
        old_styles.first().copied().unwrap_or_default()
    };
    let mut styles = Vec::with_capacity(new_chars);
    styles.extend_from_slice(&old_styles[..kept_before]);
    styles.resize(new_chars - kept_after, inherited);
    styles.extend_from_slice(&old_styles[removed_end..]);
    // Keep every cluster and every tag in one style: that of its first character.
    let unify = |styles: &mut [TextRun], range: Range<usize>| {
        if let Some(first) = styles.get(range.start).copied()
            && let Some(rest) = styles.get_mut(range)
        {
            rest.fill(first);
        }
    };
    for atom in atoms(new_text) {
        unify(&mut styles, atom);
    }
    let mut out = compress(&styles);
    out.truncate(MAX_TEXT_RUNS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> TextElement {
        serde_json::from_value(serde_json::json!({
            "id": "t", "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000}, "text": text
        }))
        .expect("text element")
    }

    fn bold(start: u32, len: u32) -> TextRun {
        TextRun {
            start,
            len,
            weight: Some(BOLD_WEIGHT),
            ..Default::default()
        }
    }

    /// "Hello world" with "world" in bold.
    fn hello_world() -> TextElement {
        let mut el = text("Hello world");
        el.runs = vec![bold(6, 5)];
        el
    }

    #[test]
    fn range_state_reports_on_off_and_mixed() {
        let el = hello_world();
        assert_eq!(range_state(&el, 6..11, TextAttr::Bold), AttrState::On);
        assert_eq!(range_state(&el, 0..5, TextAttr::Bold), AttrState::Off);
        assert_eq!(range_state(&el, 3..8, TextAttr::Bold), AttrState::Mixed);
        assert_eq!(range_state(&el, 6..11, TextAttr::Italic), AttrState::Off);
        // A caret reports the whole text; an empty text reports the element.
        assert_eq!(range_state(&el, 2..2, TextAttr::Bold), AttrState::Mixed);
        let mut empty = text("");
        assert_eq!(range_state(&empty, 0..0, TextAttr::Italic), AttrState::Off);
        empty.italic = true;
        assert_eq!(range_state(&empty, 0..0, TextAttr::Italic), AttrState::On);
    }

    #[test]
    fn toggle_turns_a_range_on_then_off() {
        let mut el = text("Hello world");
        assert_eq!(toggle_range(&mut el, 6..11, TextAttr::Bold), Ok(true));
        assert_eq!(el.runs, vec![bold(6, 5)]);
        assert_eq!(el.weight, 400);
        assert_eq!(toggle_range(&mut el, 6..11, TextAttr::Bold), Ok(false));
        assert!(el.runs.is_empty());
        assert_eq!(el.weight, 400);

        assert_eq!(toggle_range(&mut el, 0..5, TextAttr::Underline), Ok(true));
        assert_eq!(
            el.runs,
            vec![TextRun {
                start: 0,
                len: 5,
                underline: Some(true),
                ..Default::default()
            }]
        );
        assert!(el.validate_runs().is_ok());
    }

    #[test]
    fn toggle_on_a_mixed_range_turns_all_of_it_on() {
        let mut el = hello_world();
        assert_eq!(toggle_range(&mut el, 3..8, TextAttr::Bold), Ok(true));
        assert_eq!(el.runs, vec![bold(3, 8)]);
        // Two attributes on overlapping ranges split into the pieces that differ.
        assert_eq!(toggle_range(&mut el, 0..5, TextAttr::Italic), Ok(true));
        let italic = |start, len, weight| TextRun {
            start,
            len,
            weight,
            italic: Some(true),
            ..Default::default()
        };
        assert_eq!(
            el.runs,
            vec![
                italic(0, 3, None),
                italic(3, 2, Some(BOLD_WEIGHT)),
                bold(5, 6)
            ]
        );
        assert!(el.validate_runs().is_ok());
    }

    #[test]
    fn toggling_the_whole_text_folds_into_the_element() {
        let mut el = text("Hello world");
        assert_eq!(toggle_range(&mut el, 0..11, TextAttr::Bold), Ok(true));
        assert!(el.runs.is_empty());
        assert_eq!(el.weight, BOLD_WEIGHT);
        // The second half of a text bolded in two steps folds as well.
        let mut el = hello_world();
        assert_eq!(toggle_range(&mut el, 0..6, TextAttr::Bold), Ok(true));
        assert!(el.runs.is_empty());
        assert_eq!(el.weight, BOLD_WEIGHT);
        let json = serde_json::to_string(&el).expect("json");
        assert!(!json.contains("runs"), "{json}");
        // A caret toggles the whole text.
        assert_eq!(toggle_range(&mut el, 4..4, TextAttr::Bold), Ok(false));
        assert_eq!((el.weight, el.runs.len()), (REGULAR_WEIGHT, 0));
        let mut empty = text("");
        assert_eq!(toggle_range(&mut empty, 0..0, TextAttr::Italic), Ok(true));
        assert!(empty.italic);
    }

    #[test]
    fn a_whole_element_change_clears_that_attribute_from_the_runs() {
        let mut el = text("Hello world");
        el.runs = vec![
            TextRun {
                start: 0,
                len: 5,
                italic: Some(true),
                ..Default::default()
            },
            TextRun {
                start: 6,
                len: 5,
                weight: Some(BOLD_WEIGHT),
                italic: Some(true),
                ..Default::default()
            },
        ];
        set_whole(&mut el, TextAttr::Bold, false);
        assert_eq!(el.weight, REGULAR_WEIGHT);
        assert!(el.runs.iter().all(|run| run.weight.is_none()));
        assert_eq!(el.runs.len(), 2, "the italic parts stay");
        set_whole_weight(&mut el, 900);
        assert_eq!(el.weight, 900);
        assert_eq!(range_state(&el, 0..11, TextAttr::Bold), AttrState::On);
        set_whole(&mut el, TextAttr::Italic, true);
        assert!(el.italic);
        assert!(el.runs.is_empty());

        let mut el = hello_world();
        set_whole(&mut el, TextAttr::Bold, true);
        assert_eq!((el.weight, el.runs.len()), (BOLD_WEIGHT, 0));
        let mut el = text("ab");
        el.runs = vec![TextRun {
            start: 0,
            len: 1,
            underline: Some(true),
            strikethrough: Some(true),
            ..Default::default()
        }];
        set_whole(&mut el, TextAttr::Underline, false);
        assert_eq!(el.runs[0].underline, None);
        assert_eq!(el.runs[0].strikethrough, Some(true));
        set_whole(&mut el, TextAttr::Strikethrough, true);
        assert!(el.strikethrough && el.runs.is_empty());
    }

    #[test]
    fn rebase_follows_insertions() {
        let runs = [bold(6, 5)];
        let rebase = |new: &str| rebase_after_edit("Hello world", new, &runs);
        assert_eq!(rebase("Oh Hello world"), vec![bold(9, 5)], "at the start");
        assert_eq!(rebase("Hello woXYrld"), vec![bold(6, 7)], "inside the run");
        assert_eq!(rebase("Hello world!"), vec![bold(6, 6)], "at the end");
        assert_eq!(rebase("Hel-lo world"), vec![bold(7, 5)], "before the run");
        // Typed just before the run: the style of the character before, not the run's.
        assert_eq!(rebase("Hello Xworld"), vec![bold(7, 5)]);
        // At the very start there is no character before: the one after decides.
        assert_eq!(
            rebase_after_edit("Hi", "XHi", &[bold(0, 2)]),
            vec![bold(0, 3)]
        );
        assert_eq!(rebase("Hello world"), vec![bold(6, 5)], "no edit");
        assert!(rebase_after_edit("a", "ab", &[]).is_empty());
    }

    #[test]
    fn rebase_clips_deletions_and_follows_replacements() {
        let runs = [bold(6, 5)];
        let rebase = |new: &str| rebase_after_edit("Hello world", new, &runs);
        // "lo wo" removed, across the start of the run.
        assert_eq!(rebase("Helrld"), vec![bold(3, 3)]);
        assert_eq!(rebase("Hello "), Vec::<TextRun>::new(), "the run is gone");
        assert_eq!(rebase("world"), vec![bold(0, 5)]);
        assert_eq!(rebase(""), Vec::<TextRun>::new());
        // Everything replaced: the new text takes the style of the first old character.
        assert_eq!(rebase("Bye"), Vec::<TextRun>::new());
        assert_eq!(
            rebase_after_edit("world", "Bye", &[bold(0, 5)]),
            vec![bold(0, 3)]
        );
        // An input method rewrites the bold word with two other characters.
        assert_eq!(rebase("Hello 世界"), vec![bold(6, 2)]);
        // A plain word rewritten next to the run stays plain.
        assert_eq!(rebase("你好 world"), vec![bold(3, 5)]);
    }

    #[test]
    fn rebase_keeps_clusters_and_tags_whole() {
        // An accent typed on the first bold letter: the letter stays bold with it.
        assert_eq!(
            rebase_after_edit("ae", "ae\u{301}", &[bold(1, 1)]),
            vec![bold(1, 2)]
        );
        // A joiner typed between a bold and a plain emoji makes one cluster, one style.
        assert_eq!(
            rebase_after_edit("👨👩", "👨\u{200d}👩", &[bold(0, 1)]),
            vec![bold(0, 3)]
        );
        // A cluster another writer left in two styles takes the style of its start.
        assert_eq!(
            rebase_after_edit("e\u{301}x", "e\u{301}xy", &[bold(0, 1)]),
            vec![bold(0, 2)]
        );
        // Closing a tag whose start is bold: the tag is bold as a whole.
        assert_eq!(
            rebase_after_edit("{{name", "{{name}}", &[bold(0, 3)]),
            vec![bold(0, 8)]
        );
    }

    #[test]
    fn rebase_accepts_any_runs_and_stays_within_the_limit() {
        let hostile = [
            TextRun {
                start: u32::MAX,
                len: u32::MAX,
                italic: Some(true),
                ..Default::default()
            },
            bold(3, u32::MAX),
            bold(0, 0),
            TextRun {
                start: 0,
                len: 2,
                ..Default::default()
            },
            bold(1, 4),
        ];
        let mut el = text("abcdefX");
        el.runs = rebase_after_edit("abcdef", "abcdefX", &hostile);
        assert_eq!(el.runs, vec![bold(2, 5)]);
        assert!(el.validate_runs().is_ok());

        // More runs than an element may hold: the result is cut to the limit.
        let old: String = "ab".repeat(300);
        let many: Vec<TextRun> = (0..300).map(|i| bold(i * 2, 1)).collect();
        let mut el = text(&format!("{old}!"));
        el.runs = rebase_after_edit(&old, &el.text, &many);
        assert_eq!(el.runs.len(), MAX_TEXT_RUNS);
        assert!(el.validate_runs().is_ok());
    }

    #[test]
    fn snap_range_converts_utf16_and_respects_surrogate_pairs() {
        assert_eq!(snap_range("Hello world", 6, 11), 6..11);
        // "😀" is two UTF-16 units and one character.
        let text = "a😀b";
        assert_eq!(snap_range(text, 1, 3), 1..2);
        assert_eq!(snap_range(text, 2, 3), 1..2, "start inside the pair");
        assert_eq!(snap_range(text, 1, 2), 1..2, "end inside the pair");
        assert_eq!(snap_range(text, 3, 4), 2..3);
        assert_eq!(snap_range(text, 0, 4), 0..3);
        // Clamped, reordered, and a caret stays a caret.
        assert_eq!(snap_range(text, 100, 200), 3..3);
        assert_eq!(snap_range(text, 2, 900), 1..3);
        assert_eq!(snap_range(text, 4, 0), 0..3);
        assert_eq!(snap_range(text, 3, 3), 2..2);
        assert_eq!(snap_range(text, 2, 2), 1..1);
        assert_eq!(snap_range("", 0, 5), 0..0);
    }

    #[test]
    fn snap_range_keeps_grapheme_clusters_whole() {
        // A family emoji: three people joined by two joiners, 5 characters, 8 units.
        let family = "x👨\u{200d}👩\u{200d}👧y";
        assert_eq!(snap_range(family, 1, 9), 1..6);
        assert_eq!(snap_range(family, 3, 4), 1..6, "inside the sequence");
        assert_eq!(snap_range(family, 0, 4), 0..6);
        assert_eq!(snap_range(family, 5, 10), 1..7);
        // A letter and its combining accent.
        assert_eq!(snap_range("e\u{301}x", 0, 1), 0..2);
        assert_eq!(snap_range("e\u{301}x", 1, 3), 0..3);
        // A flag is two regional indicators (four units).
        assert_eq!(snap_range("🇧🇷!", 2, 5), 0..3);
        // CJK characters are one unit and one character each.
        assert_eq!(snap_range("日本語", 1, 2), 1..2);
        assert_eq!(snap_range("日本語", 0, 3), 0..3);
    }

    #[test]
    fn snap_range_keeps_template_tags_whole() {
        let text = "Hi {{name}}!";
        assert_eq!(snap_range(text, 1, 6), 1..11, "ends inside the tag");
        assert_eq!(snap_range(text, 5, 12), 3..12, "starts inside the tag");
        assert_eq!(snap_range(text, 5, 7), 3..11, "wholly inside");
        assert_eq!(snap_range(text, 0, 3), 0..3, "ends just before it");
        assert_eq!(snap_range(text, 3, 11), 3..11);
        assert_eq!(snap_range(text, 11, 12), 11..12);
        // Two tags, and an opening without a closing (not a tag).
        assert_eq!(snap_range("{{a}}{{b}}", 4, 6), 0..10);
        assert_eq!(snap_range("{{a}} {{b", 7, 8), 7..8);
        assert_eq!(snap_range("{{a}} {{b", 1, 2), 0..5);
    }

    #[test]
    fn formatting_never_splits_a_cluster_or_a_tag() {
        let mut el = text("Hi {{name}}!");
        assert_eq!(toggle_range(&mut el, 1..6, TextAttr::Bold), Ok(true));
        assert_eq!(el.runs, vec![bold(1, 10)]);
        assert_eq!(range_state(&el, 5..6, TextAttr::Bold), AttrState::On);

        let mut el = text("xe\u{301}");
        assert_eq!(toggle_range(&mut el, 1..2, TextAttr::Italic), Ok(true));
        assert_eq!(el.runs.len(), 1);
        assert_eq!((el.runs[0].start, el.runs[0].len), (1, 2));
        // Out of range input is clamped.
        assert_eq!(set_range(&mut el, 50..90, TextAttr::Bold, true), Ok(()));
        assert_eq!(el.runs.len(), 1);
    }

    #[test]
    fn a_range_that_would_pass_the_run_limit_is_refused_untouched() {
        let mut el = text(&"ab".repeat(300));
        el.runs = (0..MAX_TEXT_RUNS as u32).map(|i| bold(i * 2, 1)).collect();
        assert!(el.validate_runs().is_ok());
        let before = el.clone();
        assert!(matches!(
            set_range(&mut el, 599..600, TextAttr::Italic, true),
            Err(EditError::BadTextStyle(_))
        ));
        assert_eq!(el, before);
        assert!(toggle_range(&mut el, 599..600, TextAttr::Italic).is_err());
        assert_eq!(el, before);
        // A change that needs no extra run still works at the limit.
        assert_eq!(set_range(&mut el, 0..1, TextAttr::Bold, false), Ok(()));
        assert_eq!(el.runs.len(), MAX_TEXT_RUNS - 1);

        // Runs that are not valid to begin with are refused, not built upon.
        let mut bad = text("abc");
        bad.runs = vec![TextRun {
            start: 0,
            len: 1,
            weight: Some(5000),
            ..Default::default()
        }];
        let before = bad.clone();
        assert!(set_range(&mut bad, 1..2, TextAttr::Italic, true).is_err());
        assert_eq!(bad, before);
    }

    #[test]
    fn a_snapshot_restores_text_and_style_exactly() {
        let mut el = hello_world();
        el.underline = true;
        let snapshot = TextSnapshot::of(&el);
        let before = el.clone();
        el.text = "x".into();
        el.size_pt = 30.0;
        set_whole(&mut el, TextAttr::Bold, true);
        el.italic = true;
        el.underline = false;
        el.strikethrough = true;
        snapshot.restore(&mut el);
        assert_eq!(el, before);
    }

    /// A small deterministic generator, so the property test needs no dependency.
    struct Lcg(u64);
    impl Lcg {
        fn below(&mut self, bound: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as usize) % bound.max(1)
        }
    }

    const PIECES: [&str; 14] = [
        "a",
        "b",
        " ",
        "é",
        "e\u{301}",
        "😀",
        "👨\u{200d}👩\u{200d}👧",
        "🇧🇷",
        "日",
        "{{",
        "}}",
        "{{n}}",
        "\n",
        "\u{200d}",
    ];

    fn assert_sound(el: &TextElement, what: &str) {
        assert!(
            el.validate_runs().is_ok(),
            "{what}: {:?}",
            el.validate_runs()
        );
        assert!(el.effective_runs().is_ok(), "{what}");
        assert!(el.runs.len() <= MAX_TEXT_RUNS, "{what}");
        let bounds = grapheme_bounds(&el.text);
        let tags = tag_spans(&el.text);
        for run in &el.runs {
            for at in [to_usize(run.start), to_usize(run.start + run.len)] {
                assert!(
                    bounds.binary_search(&at).is_ok(),
                    "{what}: run {run:?} cuts a cluster of {:?}",
                    el.text
                );
                assert!(
                    !tags.iter().any(|tag| tag.start < at && at < tag.end),
                    "{what}: run {run:?} cuts a tag of {:?}",
                    el.text
                );
            }
        }
    }

    /// The style each character ends up with: weight, italic, underline, strikethrough.
    fn resolved(el: &TextElement) -> Vec<(u16, bool, bool, bool)> {
        expand(&el.runs, el.text.chars().count())
            .iter()
            .map(|style| {
                (
                    style.weight.unwrap_or(el.weight),
                    style.italic.unwrap_or(el.italic),
                    style.underline.unwrap_or(el.underline),
                    style.strikethrough.unwrap_or(el.strikethrough),
                )
            })
            .collect()
    }

    /// A character's style with `attr` blanked, to compare the other attributes.
    fn without(mut style: (u16, bool, bool, bool), attr: TextAttr) -> (u16, bool, bool, bool) {
        match attr {
            TextAttr::Bold => style.0 = 0,
            TextAttr::Italic => style.1 = false,
            TextAttr::Underline => style.2 = false,
            TextAttr::Strikethrough => style.3 = false,
        }
        style
    }

    #[test]
    fn a_toggle_changes_one_attribute_of_its_range_and_nothing_else() {
        let mut el = hello_world();
        el.runs.insert(
            0,
            TextRun {
                start: 0,
                len: 4,
                underline: Some(true),
                ..Default::default()
            },
        );
        let before = resolved(&el);
        assert_eq!(toggle_range(&mut el, 2..8, TextAttr::Italic), Ok(true));
        let after = resolved(&el);
        for (at, (old, new)) in before.iter().zip(&after).enumerate() {
            let expected = (old.0, (2..8).contains(&at), old.2, old.3);
            assert_eq!(*new, expected, "character {at}");
        }
    }

    #[test]
    fn random_edits_keep_the_style_of_every_character_they_do_not_touch() {
        // Plain letters only: one character is one cluster and there are no tags, so
        // the expected result is exact for every character.
        const LETTERS: [char; 4] = ['a', 'b', 'c', ' '];
        for seed in 0..300u64 {
            let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x7F4A);
            let mut el = text("abc abc abc");
            for step in 0..40 {
                let chars: Vec<char> = el.text.chars().collect();
                if rng.below(3) == 0 {
                    let range = rng.below(chars.len() + 1)..rng.below(chars.len() + 1);
                    let attr = [TextAttr::Bold, TextAttr::Italic][rng.below(2)];
                    toggle_range(&mut el, range, attr).expect("toggle");
                    continue;
                }
                let from = rng.below(chars.len() + 1);
                let to = (from + rng.below(4)).min(chars.len());
                let mut new: Vec<char> = chars[..from].to_vec();
                for _ in 0..rng.below(4) {
                    new.push(LETTERS[rng.below(4)]);
                }
                new.extend(&chars[to..]);
                // What the function takes the edit to be.
                let prefix = chars.iter().zip(&new).take_while(|(a, b)| a == b).count();
                let suffix = chars[prefix..]
                    .iter()
                    .rev()
                    .zip(new[prefix..].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                let before = resolved(&el);
                let inherited = if prefix + suffix < chars.len() {
                    Some(before[prefix])
                } else if prefix > 0 {
                    Some(before[prefix - 1])
                } else {
                    before.first().copied()
                };
                let mut expected = before[..prefix].to_vec();
                expected.resize(
                    new.len() - suffix,
                    inherited.unwrap_or((el.weight, el.italic, el.underline, el.strikethrough)),
                );
                expected.extend_from_slice(&before[chars.len() - suffix..]);
                let new: String = new.into_iter().collect();
                set_text(&mut el, &new);
                assert_eq!(resolved(&el), expected, "seed {seed} step {step}: {new:?}");
                assert_sound(&el, "edit");
            }
        }
    }

    #[test]
    fn edits_at_the_run_limit_keep_every_run() {
        let mut el = text(&"ab".repeat(300));
        el.runs = (0..256u32).map(|i| bold(i * 2, 1)).collect();
        assert_eq!(el.runs.len(), MAX_TEXT_RUNS);
        let before = resolved(&el);
        // Typed inside a run, then between two runs.
        let mut new = el.text.clone();
        new.insert(1, 'X');
        set_text(&mut el, &new);
        new.insert(2, 'Y');
        set_text(&mut el, &new);
        assert_eq!(el.runs.len(), MAX_TEXT_RUNS, "nothing was dropped");
        let after = resolved(&el);
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1].0, BOLD_WEIGHT, "X is bold like the a before it");
        assert_eq!(after[2].0, BOLD_WEIGHT, "Y is bold like the X before it");
        assert_eq!(after[3..], before[1..]);
    }

    #[test]
    fn set_text_moves_runs_and_folds_what_became_uniform() {
        let mut el = hello_world();
        set_text(&mut el, "Hello, world");
        assert_eq!(
            (el.text.as_str(), &el.runs),
            ("Hello, world", &vec![bold(7, 5)])
        );
        set_text(&mut el, "world");
        assert_eq!((el.weight, el.runs.len()), (BOLD_WEIGHT, 0));
        let same = el.clone();
        set_text(&mut el, "world");
        assert_eq!(el, same);
        let mut plain = text("a");
        set_text(&mut plain, "ab");
        assert_eq!((plain.text.as_str(), plain.runs.len()), ("ab", 0));
    }

    #[test]
    fn random_edits_and_toggles_always_leave_valid_runs() {
        const ATTRS: [TextAttr; 4] = [
            TextAttr::Bold,
            TextAttr::Italic,
            TextAttr::Underline,
            TextAttr::Strikethrough,
        ];
        for seed in 0..300u64 {
            let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32);
            let mut el = text("");
            for step in 0..60 {
                let units = el.text.encode_utf16().count();
                match rng.below(8) {
                    0..=2 => {
                        // Replace a random slice of the text with random pieces.
                        let chars: Vec<char> = el.text.chars().collect();
                        let from = rng.below(chars.len() + 1);
                        let to = (from + rng.below(4)).min(chars.len());
                        let mut new: String = chars[..from].iter().collect();
                        for _ in 0..rng.below(4) {
                            new.push_str(PIECES[rng.below(PIECES.len())]);
                        }
                        new.extend(&chars[to..]);
                        let before = el.runs.len();
                        let rebased = rebase_after_edit(&el.text, &new, &el.runs);
                        assert!(rebased.len() <= before, "an edit never adds a run");
                        set_text(&mut el, &new);
                        assert!(el.runs.len() <= rebased.len());
                    }
                    3..=5 => {
                        let range =
                            snap_range(&el.text, rng.below(units + 2), rng.below(units + 2));
                        let attr = ATTRS[rng.below(4)];
                        let state = range_state(&el, range.clone(), attr);
                        let before = resolved(&el);
                        let on = toggle_range(&mut el, range.clone(), attr).expect("toggle");
                        assert_eq!(on, state != AttrState::On);
                        if !range.is_empty() {
                            let after = resolved(&el);
                            for (at, (old, new)) in before.iter().zip(&after).enumerate() {
                                if range.contains(&at) {
                                    assert_eq!(
                                        without(*old, attr),
                                        without(*new, attr),
                                        "seed {seed} step {step}: another attribute changed at {at}"
                                    );
                                } else {
                                    assert_eq!(
                                        old, new,
                                        "seed {seed} step {step}: outside at {at}"
                                    );
                                }
                            }
                        }
                        let expected = if on { AttrState::On } else { AttrState::Off };
                        assert_eq!(range_state(&el, range, attr), expected);
                    }
                    6 => {
                        let attr = ATTRS[rng.below(4)];
                        let before = resolved(&el);
                        set_whole(&mut el, attr, rng.below(2) == 0);
                        for (old, new) in before.iter().zip(&resolved(&el)) {
                            assert_eq!(without(*old, attr), without(*new, attr));
                        }
                    }
                    _ => {
                        let attr = ATTRS[rng.below(4)];
                        let on = rng.below(2) == 0;
                        let range = rng.below(units + 2)..rng.below(units + 2);
                        set_range(&mut el, range, attr, on).expect("set");
                    }
                }
                assert_sound(&el, &format!("seed {seed} step {step}"));
            }
        }
    }
}
