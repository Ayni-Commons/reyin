//! Text shaping and 1-bit thresholding via `cosmic-text`.
//!
//! Glyph coverage (the alpha channel of swash mask pixels) is thresholded at 50 %:
//! covered pixels become black, everything else white. No dithering of text. Text
//! size converts points to dots once, at the device DPI (`dpi.y`); the line height is
//! 1.2 × the font size, scaled by the element's `line_spacing`. When the device
//! resolution is non-square, the shaped mask is stretched horizontally by
//! `dpi.x / dpi.y`, so glyphs keep their physical size and alignment in both axes.

use std::ops::Range;

use cosmic_text::{
    Align, Attrs, AttrsList, Buffer, Color, Family, Metrics, Shaping, Style, UnderlineStyle, Wrap,
};
use reyin_model::label::{HAlign, ResolvedStyle, TextFit};
use reyin_model::units::Dpi;

use crate::bitmap::Bitmap;
use crate::error::RenderError;
use crate::fonts::Fonts;
use crate::layout::past_tolerance;

/// How a text run fits its frame (the element `TextFit` plus `invert`).
#[derive(Copy, Clone, Debug)]
pub(crate) struct TextSpec {
    pub fit: TextFit,
    /// White on black inside the frame.
    pub invert: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

/// Everything shaping needs to know about a text element's style.
pub(crate) struct TextStyle<'a> {
    pub family: Option<&'a str>,
    pub size_pt: f32,
    pub weight: u16,
    pub italic: bool,
    pub align: HAlign,
    pub line_spacing: f32,
    pub dpi: Dpi,
}

/// The laid-out text block: a 1-bit mask and its content height (for `valign`).
pub(crate) struct TextMask {
    pub mask: Bitmap,
    /// Content height in dots; equals `mask.height()` unless the text is inverted,
    /// where the mask spans the whole frame.
    pub content_h: u32,
    /// `true` when `Shrink` reduced the size below the requested one.
    pub shrunk: bool,
    /// The size actually used, in points.
    pub used_pt: f32,
    /// Columns of the mask that lie left of the text's origin: the mask is drawn
    /// at the frame's left edge minus this. It is 0 unless the text has an italic
    /// character and ink before its origin, and then at most the lean one slanted
    /// letter can have (`lean_cap`): the tail of a slanted first letter, or that
    /// many columns of a text that overflows on the left.
    pub left: u32,
    /// Glyphs the shaper had to substitute with a font's notdef glyph: the
    /// character is not covered by any bundled font and prints as a tofu box.
    pub missing_glyphs: u32,
    /// A line starts before the mask and dots of it are never drawn, by more than
    /// rounding (right-to-left text, mostly).
    pub cut_at_start: bool,
    /// `cut_at_start`, or a line ends past the mask and dots of it are lost there.
    pub cut_at_side: bool,
    /// `cut_at_side`, or dots lie above or below the mask: the box of
    /// inverted or clipped text, or above the top of any box.
    pub cut_anywhere: bool,
}

/// One styled piece of a text: a byte range and the style of its characters, as
/// `TextElement::effective_runs` returns them.
pub(crate) type StyledPiece = (Range<usize>, ResolvedStyle);

const MIN_SHRINK_PT: f32 = 4.0;
/// Line height as a multiple of the font size (Inter's default metrics ≈ 1.21).
const LINE_HEIGHT_FACTOR: f32 = 1.2;
/// Per-mask byte cap; page-level caps bound total memory.
const MAX_MASK_BYTES: usize = 64 * 1024 * 1024;

impl Fonts {
    /// Shape `text` and rasterize it to a 1-bit mask in *frame-local* coordinates
    /// (mask origin = frame top-left).
    ///
    /// `runs` is empty for a text in one style (the element's own). Otherwise it
    /// is the text cut into styled pieces that cover it in order without gaps;
    /// each piece then draws with its own weight, italic, underline and
    /// strikethrough, and the `style` and `spec` values of those four apply only
    /// to lines without characters. The size, family and line height are always
    /// the element's, so mixed styles never change the line height.
    pub(crate) fn shape_text(
        &mut self,
        text: &str,
        style: &TextStyle<'_>,
        runs: &[StyledPiece],
        frame: (u32, u32),
        spec: TextSpec,
    ) -> Result<TextMask, RenderError> {
        validate_style(style)?;
        validate_runs(text, runs)?;
        let frame_w = frame.0.max(1);
        let frame_h = frame.1.max(1);
        // Shaping runs at the vertical resolution; a non-square device stretches
        // the mask horizontally by this factor afterwards, so a glyph keeps its
        // physical width and height.
        let x_scale = f32::from(style.dpi.x) / f32::from(style.dpi.y);
        // The shaping width in vertical-resolution pixels that maps to the frame.
        let shaped_frame_w = (frame_w as f32 / x_scale).ceil().max(1.0) as u32;

        // Sizes to try: the requested size, then geometric steps down to 4 pt when
        // shrinking. The first size that fits wins; if none fits, the smallest is
        // used (with a TextShrunk warning emitted by the caller).
        let mut sizes = vec![style.size_pt];
        if spec.fit == TextFit::Shrink {
            let mut s = style.size_pt;
            loop {
                s = (s * 0.8).max(MIN_SHRINK_PT);
                sizes.push(s);
                if s <= MIN_SHRINK_PT {
                    break;
                }
            }
        }

        let mut chosen: Option<(Buffer, f32)> = None;
        for (i, &pt) in sizes.iter().enumerate() {
            let buffer = build_buffer(self, text, style, runs, pt, shaped_frame_w, spec);
            let fits = fits_frame(&buffer, frame_w, frame_h, x_scale);
            let is_last = i + 1 == sizes.len();
            if fits || is_last {
                chosen = Some((buffer, pt));
                break;
            }
        }
        let (mut buffer, used_pt) = chosen
            .ok_or_else(|| RenderError::InvalidDocument("text layout produced no buffer".into()))?;
        let shrunk = spec.fit == TextFit::Shrink && used_pt < style.size_pt;
        let missing_glyphs = buffer
            .layout_runs()
            .flat_map(|run| run.glyphs.iter())
            .filter(|glyph| glyph.glyph_id == 0)
            .count();
        let missing_glyphs = missing_glyphs.min(u32::MAX as usize) as u32;

        // Measure the laid-out content.
        let mut content_w: f32 = 0.0;
        let mut content_h: f32 = 0.0;
        for run in buffer.layout_runs() {
            content_w = content_w.max(run.line_w);
            content_h = content_h.max(run.line_top + run.line_height);
        }
        let content_w = content_w.ceil().max(0.0) as u32;
        let content_h = content_h.ceil().max(0.0) as u32;

        // Inverted text is a frame-sized black box with the glyphs cleared;
        // `Clip` also uses a frame-sized mask (that is the point of clipping).
        // Ordinary aligned glyphs retain frame-local X coordinates, so their
        // mask must include the alignment offset as well as the line width.
        // Keep overflow for None/Wrap/Shrink; this must not impose Clip semantics.
        let clip = spec.invert || spec.fit == TextFit::Clip;
        let (layout_w, mask_h) = if clip {
            (shaped_frame_w, frame.1)
        } else {
            (
                if style.align == HAlign::Left {
                    content_w
                } else {
                    shaped_frame_w.max(content_w)
                },
                content_h,
            )
        };
        // A slanted (synthesized italic) letter leans past the end of its own
        // advance above the baseline and before its start below it, so at the
        // ends of a line its ink lies outside the width the layout knows. The
        // mask grows by that ink, at most one letter's lean on each side, on the
        // right and (reported as `left`) on the left; the layout width and origin, and with them fitting,
        // wrapping and alignment, stay as they are. `Clip` and inverted text
        // end at the frame. Text without italic never takes this path, so its
        // mask is the one it always had.
        let (left, lean) = if !clip && has_italic(style, runs) {
            let (before, end) = ink_span(&mut buffer, self, mask_h.max(1));
            let font_px = used_pt / 72.0 * f32::from(style.dpi.y);
            lean_columns(before, end, layout_w, lean_cap(font_px))
        } else {
            (0, 0)
        };
        let shaped_mask_w = left.saturating_add(layout_w).saturating_add(lean);
        let mut mask = Bitmap::new(shaped_mask_w.max(1), mask_h.max(1), MAX_MASK_BYTES)
            .map_err(|e| RenderError::TooLarge(format!("text mask: {e}")))?;
        if spec.invert {
            mask.fill_rect(0, 0, shaped_mask_w.max(1), mask_h.max(1));
        }

        // How far the lines' own advance boxes reach before the text's origin and
        // past the width it is shaped in.
        let (mut line_before, mut line_past) = (0f32, 0f32);
        for glyph in buffer.layout_runs().flat_map(|run| run.glyphs.iter()) {
            line_before = line_before.max(-glyph.x);
            line_past = line_past.max(glyph.x + glyph.w - shaped_frame_w as f32);
        }
        // How far the farthest dot lies outside the mask: before its start, past
        // its end, and above or below it.
        let (mut before, mut past_end, mut above_below) = (0i64, 0i64, 0i64);
        let (bound_w, bound_h) = (i64::from(mask.width()), i64::from(mask.height()));
        buffer.draw(
            &mut self.system,
            &mut self.swash,
            Color(0xFF_00_00_00),
            |x, y, width, height, color| {
                // `left` is 0 unless a slanted first letter leans before the origin.
                let x = i64::from(x) + i64::from(left);
                if (color.0 >> 24) < 128 {
                    return;
                }
                if width > 0 && height > 0 {
                    let y = i64::from(y);
                    before = before.max(-x);
                    past_end = past_end.max(x + i64::from(width) - bound_w);
                    above_below = above_below.max(-y).max(y + i64::from(height) - bound_h);
                }
                if x < 0 || y < 0 {
                    return;
                }
                let (x, y) = (x.min(i64::from(u32::MAX)) as u32, y as u32);
                if clip && (x >= shaped_mask_w || y >= mask_h) {
                    return;
                }
                if spec.invert {
                    let end_x = x.saturating_add(width).min(mask.width());
                    let end_y = y.saturating_add(height).min(mask.height());
                    for row in y..end_y {
                        for col in x..end_x {
                            mask.clear_dot(col, row);
                        }
                    }
                } else {
                    mask.fill_rect(x, y, width, height);
                }
            },
        );

        // A glyph can hang outside its own advance box (the tail of a large "j",
        // the tip of a slanted "f"). That is how the font draws it and no size of
        // box keeps it, so dots lost at a side count only when the line itself
        // also lies outside there. Shaping pixels are dots of the vertical
        // resolution on both axes.
        let lost_at =
            |dots: i64, line: f32| past_tolerance(dots.min(line.round() as i64), style.dpi.y);
        let cut_at_start = lost_at(before, line_before);
        let cut_at_side = cut_at_start || lost_at(past_end, line_past);
        let cut_anywhere = cut_at_side || past_tolerance(above_below, style.dpi.y);

        // A non-square device stretches the shaped mask horizontally, so the
        // glyphs are physically sized in the right proportion. Clip and invert
        // stay exactly frame-sized; other fits scale with the ink.
        let (mask, left) = if (x_scale - 1.0).abs() > 1e-6 {
            // The width without the italic lean decides the scale, so the lean
            // never moves the letters left of it.
            let layout_w = layout_w.max(1);
            let target_w = if clip {
                frame_w
            } else {
                let scaled = ((layout_w as f32) * x_scale).round().max(1.0) as u32;
                // The shaping width is ceil(frame_w / x_scale); rounding back can
                // exceed the frame by one dot. Content that fits the shaped frame
                // must stay inside the physical frame.
                if layout_w <= shaped_frame_w {
                    scaled.min(frame_w)
                } else {
                    scaled
                }
            };
            stretch_x(&mask, left, layout_w, target_w)?
        } else {
            (mask, left)
        };

        Ok(TextMask {
            mask,
            content_h,
            shrunk,
            used_pt,
            left,
            missing_glyphs,
            cut_at_start,
            cut_at_side,
            cut_anywhere,
        })
    }
}

/// Largest accepted font size in points.
const MAX_SIZE_PT: f32 = 1000.0;
/// Largest accepted font size in device pixels. A glyph mask grows with its
/// square, and the glyph cache is kept across jobs, so a huge size is a memory
/// lever even when the glyph is clipped away.
const MAX_FONT_PX: f32 = 2048.0;
/// Largest accepted line-spacing multiple.
const MAX_LINE_SPACING: f32 = 20.0;

/// Reject styles the shaping engine cannot handle. A zero size panics inside
/// cosmic-text (poisoning the shared renderer for every later label) and a
/// negative size never finishes, so both are refused here.
fn validate_style(style: &TextStyle<'_>) -> Result<(), RenderError> {
    if !(style.size_pt.is_finite() && style.size_pt > 0.0 && style.size_pt <= MAX_SIZE_PT) {
        return Err(RenderError::InvalidDocument(format!(
            "text size {} pt is outside 0 to {MAX_SIZE_PT} pt",
            style.size_pt
        )));
    }
    if style.size_pt * f32::from(style.dpi.y) / 72.0 > MAX_FONT_PX {
        return Err(RenderError::InvalidDocument(format!(
            "text size {} pt is over {MAX_FONT_PX} device pixels at {} dpi",
            style.size_pt, style.dpi.y
        )));
    }
    if !(style.line_spacing.is_finite()
        && style.line_spacing > 0.0
        && style.line_spacing <= MAX_LINE_SPACING)
    {
        return Err(RenderError::InvalidDocument(format!(
            "text line spacing {} is outside 0 to {MAX_LINE_SPACING}",
            style.line_spacing
        )));
    }
    if !reyin_model::label::TEXT_WEIGHT_RANGE.contains(&style.weight) {
        return Err(RenderError::InvalidDocument(format!(
            "text weight {} is outside 1 to 1000",
            style.weight
        )));
    }
    if style.dpi.x == 0 || style.dpi.y == 0 {
        return Err(RenderError::InvalidDocument("text dpi is zero".into()));
    }
    Ok(())
}

/// Reject styled pieces the shaping path cannot take as they are. The pieces come
/// from `TextElement::effective_runs`, which already guarantees all of this; the
/// check is here so a broken caller gets an error instead of a panic on a slice.
fn validate_runs(text: &str, runs: &[StyledPiece]) -> Result<(), RenderError> {
    if runs.is_empty() {
        return Ok(());
    }
    let mut cursor = 0usize;
    for (range, piece) in runs {
        if range.start != cursor || range.end < range.start || text.get(range.clone()).is_none() {
            return Err(RenderError::InvalidDocument(format!(
                "text run {}..{} does not continue the text at byte {cursor}",
                range.start, range.end
            )));
        }
        if !reyin_model::label::TEXT_WEIGHT_RANGE.contains(&piece.weight) {
            return Err(RenderError::InvalidDocument(format!(
                "text run weight {} is outside 1 to 1000",
                piece.weight
            )));
        }
        cursor = range.end;
    }
    if cursor != text.len() {
        return Err(RenderError::InvalidDocument(format!(
            "text runs end at byte {cursor} of {}",
            text.len()
        )));
    }
    Ok(())
}

/// The shaping attributes of one style in the element's family.
fn attrs_for<'a>(
    family: Option<&'a str>,
    weight: u16,
    italic: bool,
    underline: bool,
    strikethrough: bool,
) -> Attrs<'a> {
    let mut attrs = Attrs::new();
    if let Some(family) = family {
        attrs = attrs.family(Family::Name(family));
    }
    attrs = attrs.weight(cosmic_text::Weight(weight));
    if italic {
        attrs = attrs.style(Style::Italic);
    }
    if underline {
        attrs = attrs.underline(UnderlineStyle::Single);
    }
    if strikethrough {
        attrs = attrs.strikethrough();
    }
    attrs
}

/// The parts of `runs` inside one line, as byte ranges of that line. `line` is
/// the line's byte range in the whole text, without its line ending. `runs` is in
/// text order, so the scan stops at the first piece that starts after the line;
/// the caller drops the pieces that end before it.
fn line_pieces(
    runs: &[StyledPiece],
    line: Range<usize>,
) -> impl Iterator<Item = (Range<usize>, &ResolvedStyle)> {
    let line_end = line.end;
    runs.iter()
        .take_while(move |(range, _)| range.start < line_end)
        .filter_map(move |(range, piece)| {
            let start = range.start.max(line.start);
            let end = range.end.min(line.end);
            (start < end).then(|| (start - line.start..end - line.start, piece))
        })
}

fn build_buffer(
    fonts: &mut Fonts,
    text: &str,
    style: &TextStyle<'_>,
    runs: &[StyledPiece],
    pt: f32,
    frame_w: u32,
    spec: TextSpec,
) -> Buffer {
    let font_px = pt / 72.0 * f32::from(style.dpi.y);
    let metrics = Metrics {
        font_size: font_px,
        line_height: font_px * LINE_HEIGHT_FACTOR * style.line_spacing.max(0.1),
    };
    let mut buffer = Buffer::new(&mut fonts.system, metrics);
    let attrs = attrs_for(
        style.family,
        style.weight,
        style.italic,
        spec.underline,
        spec.strikethrough,
    );
    let align = Some(match style.align {
        HAlign::Left => Align::Left,
        HAlign::Center => Align::Center,
        HAlign::Right => Align::Right,
        HAlign::Justify => Align::Justified,
    });
    if runs.is_empty() {
        buffer.set_text(text, &attrs, Shaping::Advanced, align);
    } else {
        // The lines are split exactly as for a text without runs (same call), so
        // a run can never change where a line ends; each line then gets the
        // pieces that fall inside it. cosmic-text's own rich-text call splits
        // lines differently (a final newline, a bare carriage return, U+2029).
        buffer.set_text(text, &attrs, Shaping::Advanced, align);
        let mut line_start = 0usize;
        // Pieces before `first` end before the current line: lines and pieces are
        // both in text order, so the whole pass is linear in lines plus pieces.
        let mut first = 0usize;
        for line in &mut buffer.lines {
            let line_end = line_start + line.text().len();
            while runs
                .get(first)
                .is_some_and(|(range, _)| range.end <= line_start)
            {
                first += 1;
            }
            let mut list = AttrsList::new(&attrs);
            for (range, piece) in
                line_pieces(runs.get(first..).unwrap_or(&[]), line_start..line_end)
            {
                // A range that does not slice the line is left in the element's
                // style instead of reaching the shaper.
                if line.text().get(range.clone()).is_some() {
                    list.add_span(
                        range,
                        &attrs_for(
                            style.family,
                            piece.weight,
                            piece.italic,
                            piece.underline,
                            piece.strikethrough,
                        ),
                    );
                }
            }
            line_start = line_end + line.ending().as_str().len();
            line.set_attrs_list(list);
        }
        // The lines and their endings add up to the text; if a cosmic-text change
        // ever breaks that, styles would land on the wrong characters.
        debug_assert_eq!(line_start, text.len());
    }
    buffer.set_wrap(match spec.fit {
        TextFit::Wrap => Wrap::WordOrGlyph,
        _ => Wrap::None,
    });
    // Alignment positions lines within the buffer width, so the buffer needs the
    // frame width whenever wrapping or centre/right alignment can apply.
    buffer.set_size(Some(frame_w as f32), None);
    buffer.shape_until_scroll(&mut fonts.system, true);
    buffer
}

/// Whether any character of the text is drawn italic. With runs, the element's
/// own italic applies only to lines without characters, so the pieces decide.
fn has_italic(style: &TextStyle<'_>, runs: &[StyledPiece]) -> bool {
    if runs.is_empty() {
        style.italic
    } else {
        runs.iter().any(|(_, piece)| piece.italic)
    }
}

/// The slant of the italic the shaper synthesizes: 14 degrees, tan 14 = 0.2493,
/// rounded up.
const ITALIC_SLANT: f32 = 0.25;

/// The most columns the lean of one slanted letter can take: the slant times
/// the natural line height (ascent plus descent), plus one dot for rounding.
/// The element's line spacing does not count; it moves lines, not letters.
fn lean_cap(font_px: f32) -> u32 {
    (font_px * LINE_HEIGHT_FACTOR * ITALIC_SLANT)
        .ceil()
        .max(0.0) as u32
        + 1
}

/// The columns a mask gains for the lean of slanted letters: on the left for ink
/// before the origin, on the right for ink past the layout width, each at most
/// `cap` columns. The cap keeps this to a letter's lean: text that overflows
/// its frame on the left (right-to-left text with no fit) stays cut at the
/// origin, as it is without italic.
fn lean_columns(before: u32, end: u32, layout_w: u32, cap: u32) -> (u32, u32) {
    (before.min(cap), end.saturating_sub(layout_w).min(cap))
}

/// Where the ink of the first `rows` rows of the laid-out text lies, in shaping
/// pixels: the number of columns with ink left of the origin, and one past the
/// last column with ink (0 when nothing is drawn). Counts what the drawing pass
/// marks (coverage of 50 % or more), so a mask that spans this loses no ink.
fn ink_span(buffer: &mut Buffer, fonts: &mut Fonts, rows: u32) -> (u32, u32) {
    let mut start = 0i32;
    let mut end = 0u32;
    buffer.draw(
        &mut fonts.system,
        &mut fonts.swash,
        Color(0xFF_00_00_00),
        |x, y, width, _height, color| {
            if (color.0 >> 24) < 128 || width == 0 || y < 0 || y as u32 >= rows {
                return;
            }
            start = start.min(x);
            let right = i64::from(x) + i64::from(width);
            end = end.max(right.clamp(0, i64::from(u32::MAX)) as u32);
        },
    );
    (start.unsigned_abs(), end)
}

fn fits_frame(buffer: &Buffer, frame_w: u32, frame_h: u32, x_scale: f32) -> bool {
    let mut content_w: f32 = 0.0;
    let mut content_h: f32 = 0.0;
    for run in buffer.layout_runs() {
        content_w = content_w.max(run.line_w);
        content_h = content_h.max(run.line_top + run.line_height);
    }
    content_w * x_scale <= frame_w as f32 && content_h <= frame_h as f32
}

/// Stretch a 1-bit mask horizontally with nearest-neighbour sampling. Text masks
/// are bounded by MAX_MASK_BYTES, and the caller only uses this when the device
/// resolution is non-square.
///
/// The `layout_w` columns of `src` after its first `left` map to `layout_dst_w`
/// columns. The columns before and after them (the lean of a slanted first or
/// last letter) are stretched by the same ratio and added to the output, so they
/// never change where the rest lands. Returns the mask and its own `left`.
fn stretch_x(
    src: &Bitmap,
    left: u32,
    layout_w: u32,
    layout_dst_w: u32,
) -> Result<(Bitmap, u32), RenderError> {
    let layout_dst_w = layout_dst_w.max(1);
    let layout_w = layout_w.max(1);
    let ratio = layout_w as f32 / layout_dst_w as f32;
    let lean = src.width().saturating_sub(left.saturating_add(layout_w));
    let dst_left = (left as f32 / ratio).ceil() as u32;
    let dst_w = dst_left
        .saturating_add(layout_dst_w)
        .saturating_add((lean as f32 / ratio).ceil() as u32);
    let mut out = Bitmap::new(dst_w, src.height(), MAX_MASK_BYTES)
        .map_err(|e| RenderError::TooLarge(format!("text mask: {e}")))?;
    if src.width() == 0 || src.height() == 0 {
        return Ok((out, dst_left));
    }
    let last = i64::from(src.width() - 1);
    for y in 0..src.height() {
        for x in 0..dst_w {
            // Sampled from the layout origin, so a mask without a left lean
            // takes the columns it always took.
            let from_origin = (x as f32 - dst_left as f32 + 0.5) * ratio;
            let sx = (from_origin.floor() as i64 + i64::from(left)).clamp(0, last) as u32;
            if src.dot(sx, y) {
                out.set_dot(x, y);
            }
        }
    }
    Ok((out, dst_left))
}

#[cfg(test)]
mod alignment_tests {
    use super::*;
    use crate::fonts::FontSet;

    fn style(align: HAlign, dpi: u16) -> TextStyle<'static> {
        TextStyle {
            family: None,
            size_pt: 13.0,
            weight: 700,
            italic: false,
            align,
            line_spacing: 1.0,
            dpi: Dpi::square(dpi),
        }
    }
    #[test]
    fn printable_decorations_mark_more_dots_even_inverted() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let style = style(HAlign::Left, 300);
        let frame = (220, 110);
        for invert in [false, true] {
            let spec = TextSpec {
                fit: TextFit::Clip,
                invert,
                underline: false,
                strikethrough: false,
            };
            let plain = fonts
                .shape_text("Hello", &style, &[], frame, spec)
                .expect("shape printable text");
            for (underline, strikethrough) in [(true, false), (false, true)] {
                let decorated = fonts
                    .shape_text(
                        "Hello",
                        &style,
                        &[],
                        frame,
                        TextSpec {
                            underline,
                            strikethrough,
                            ..spec
                        },
                    )
                    .expect("shape printable text");
                let changed = (0..frame.1)
                    .flat_map(|y| (0..frame.0).map(move |x| (x, y)))
                    .filter(|&(x, y)| decorated.mask.dot(x, y) != plain.mask.dot(x, y))
                    .count();
                assert!(changed > 2, "a decoration is a printed line");
            }
        }
    }

    #[test]
    fn fitting_aligned_text_retains_the_same_ink_as_frame_clipping() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        for dpi in [203, 300, 600] {
            // Exact shipping service-badge dimensions and style, plus unequal
            // multiline widths. Clip is an independent existing allocation path.
            let frame = (
                reyin_model::units::Um(43_000).to_dots(dpi).0,
                reyin_model::units::Um(6_000).to_dots(dpi).0,
            );
            for align in [HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Justify] {
                for text in ["STANDARD", "A19\nSTANDARD"] {
                    let height = if text.contains('\n') {
                        frame.1 * 3
                    } else {
                        frame.1
                    };
                    let s = style(align, dpi);
                    let ordinary = fonts
                        .shape_text(
                            text,
                            &s,
                            &[],
                            (frame.0, height),
                            TextSpec {
                                fit: TextFit::None,
                                invert: false,
                                underline: false,
                                strikethrough: false,
                            },
                        )
                        .expect("ordinary");
                    let clipped = fonts
                        .shape_text(
                            text,
                            &s,
                            &[],
                            (frame.0, height),
                            TextSpec {
                                fit: TextFit::Clip,
                                invert: false,
                                underline: false,
                                strikethrough: false,
                            },
                        )
                        .expect("clip");
                    assert!(
                        (0..height).any(|y| (0..frame.0).any(|x| clipped.mask.dot(x, y))),
                        "oracle contains glyph ink"
                    );
                    assert!(
                        (0..height).all(|y| (0..frame.0)
                            .all(|x| ordinary.mask.dot(x, y) == clipped.mask.dot(x, y))),
                        "lost aligned ink: {align:?}, {dpi}, {text:?}"
                    );
                    assert!(!ordinary.shrunk);
                    assert_eq!(ordinary.used_pt, 13.0);
                    if align == HAlign::Left {
                        assert!(ordinary.mask.width() < frame.0);
                    }
                    assert_eq!(
                        (clipped.mask.width(), clipped.mask.height()),
                        (frame.0, height)
                    );
                }
            }
        }
    }
    #[test]
    fn invert_stays_frame_sized_and_none_does_not_gain_clipping_or_shrink() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let frame = (300, 60);
        for align in [HAlign::Center, HAlign::Right] {
            let s = style(align, 203);
            let normal = fonts
                .shape_text(
                    "STANDARD",
                    &s,
                    &[],
                    frame,
                    TextSpec {
                        fit: TextFit::Clip,
                        invert: false,
                        underline: false,
                        strikethrough: false,
                    },
                )
                .expect("normal");
            let invert = fonts
                .shape_text(
                    "STANDARD",
                    &s,
                    &[],
                    frame,
                    TextSpec {
                        fit: TextFit::None,
                        invert: true,
                        underline: false,
                        strikethrough: false,
                    },
                )
                .expect("invert");
            assert_eq!((invert.mask.width(), invert.mask.height()), frame);
            assert!(
                (0..frame.1)
                    .all(|y| (0..frame.0).all(|x| invert.mask.dot(x, y) != normal.mask.dot(x, y)))
            );
        }
        let s = style(HAlign::Left, 203);
        let wide = fonts
            .shape_text(
                "OVERFLOW MUST REMAIN VISIBLE",
                &s,
                &[],
                (20, 10),
                TextSpec {
                    fit: TextFit::None,
                    invert: false,
                    underline: false,
                    strikethrough: false,
                },
            )
            .expect("overflow");
        assert!(wide.mask.width() > 20 && wide.mask.height() > 10);
        assert!(
            (0..wide.mask.height()).any(|y| (20..wide.mask.width()).any(|x| wide.mask.dot(x, y)))
        );
        assert!(!wide.shrunk);
        assert_eq!(wide.used_pt, 13.0);
    }

    fn style_dpi(align: HAlign, dpi: Dpi) -> TextStyle<'static> {
        TextStyle {
            dpi,
            ..style(align, 203)
        }
    }

    #[test]
    fn non_square_dpi_keeps_text_physically_sized() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let frame = (2000, 400);
        let shape = |fonts: &mut Fonts, dpi: Dpi| {
            fonts
                .shape_text(
                    "MMM",
                    &style_dpi(HAlign::Left, dpi),
                    &[],
                    frame,
                    TextSpec {
                        fit: TextFit::None,
                        invert: false,
                        underline: false,
                        strikethrough: false,
                    },
                )
                .expect("text")
        };
        // Same physical text: 600x600, 300x600 and 600x300.
        let square = shape(&mut fonts, Dpi::square(600));
        let half_x = shape(&mut fonts, Dpi { x: 300, y: 600 });
        let half_y = shape(&mut fonts, Dpi { x: 600, y: 300 });

        // Half horizontal resolution halves the width, not the height.
        let expected_w = (square.mask.width() as f32 / 2.0).round() as i64;
        assert_eq!(half_x.mask.height(), square.mask.height());
        assert!(
            (i64::from(half_x.mask.width()) - expected_w).abs() <= 1,
            "300x600 width {} vs {}",
            half_x.mask.width(),
            square.mask.width()
        );

        // Half vertical resolution halves the height, not the width.
        let expected_h = (square.mask.height() as f32 / 2.0).round() as i64;
        assert!(
            (i64::from(half_y.mask.width()) - i64::from(square.mask.width())).abs() <= 1,
            "600x300 width {} vs {}",
            half_y.mask.width(),
            square.mask.width()
        );
        assert!(
            (i64::from(half_y.mask.height()) - expected_h).abs() <= 1,
            "600x300 height {} vs {}",
            half_y.mask.height(),
            square.mask.height()
        );
    }

    #[test]
    fn non_square_dpi_shrink_and_wrap_use_the_stretched_frame() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let dpi = Dpi { x: 300, y: 600 };
        let s = style_dpi(HAlign::Left, dpi);

        // A frame shorter than one line must shrink the text (the fit decision
        // multiplies the shaped width by x_scale, so a wrong scale would pick a
        // different size or fail to mark it shrunk).
        let shrunk = fonts
            .shape_text(
                "STANDARD",
                &s,
                &[],
                (60, 20),
                TextSpec {
                    fit: TextFit::Shrink,
                    invert: false,
                    underline: false,
                    strikethrough: false,
                },
            )
            .expect("shrink");
        assert!(shrunk.shrunk, "text must shrink in a short frame");
        assert!(shrunk.used_pt < 13.0);

        // Wrapping uses the 2x wider shaping width (300 dpi x) and the stretched
        // mask must stay inside the physical frame.
        let wrapped = fonts
            .shape_text(
                "STANDARD A19 MULTILINE",
                &s,
                &[],
                (200, 400),
                TextSpec {
                    fit: TextFit::Wrap,
                    invert: false,
                    underline: false,
                    strikethrough: false,
                },
            )
            .expect("wrap");
        assert!(
            wrapped.mask.width() <= 200,
            "wrapped mask overflows the frame"
        );
        assert!(
            wrapped.mask.height() > 110,
            "expected more than one wrapped line"
        );
    }

    #[test]
    fn non_square_dpi_clip_and_invert_fill_the_frame() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let frame = (150, 80);
        for dpi in [Dpi { x: 300, y: 600 }, Dpi { x: 600, y: 300 }] {
            let s = style_dpi(HAlign::Center, dpi);
            for spec in [
                TextSpec {
                    fit: TextFit::Clip,
                    invert: false,
                    underline: false,
                    strikethrough: false,
                },
                TextSpec {
                    fit: TextFit::None,
                    invert: true,
                    underline: false,
                    strikethrough: false,
                },
            ] {
                let mask = fonts
                    .shape_text("STANDARD", &s, &[], frame, spec)
                    .expect("mask");
                assert_eq!(
                    (mask.mask.width(), mask.mask.height()),
                    frame,
                    "dpi {dpi:?} spec {spec:?}"
                );
            }
        }
    }
}

/// Styled runs. The first two tests are the spike the design asked for:
/// they pin what cosmic-text's rich-text path does before anything relies on it.
#[cfg(test)]
mod run_tests {
    use super::*;
    use crate::fonts::FontSet;

    const REGULAR: ResolvedStyle = ResolvedStyle {
        weight: 400,
        italic: false,
        underline: false,
        strikethrough: false,
    };
    const BOLD: ResolvedStyle = ResolvedStyle {
        weight: 700,
        ..REGULAR
    };

    fn style(weight: u16, align: HAlign, dpi: u16) -> TextStyle<'static> {
        TextStyle {
            family: None,
            size_pt: 12.0,
            weight,
            italic: false,
            align,
            line_spacing: 1.0,
            dpi: Dpi::square(dpi),
        }
    }

    fn spec(fit: TextFit, invert: bool) -> TextSpec {
        TextSpec {
            fit,
            invert,
            underline: false,
            strikethrough: false,
        }
    }

    fn same_mask(a: &TextMask, b: &TextMask) -> bool {
        a.mask.width() == b.mask.width()
            && a.mask.height() == b.mask.height()
            && a.content_h == b.content_h
            && a.left == b.left
            && a.used_pt == b.used_pt
            && a.shrunk == b.shrunk
            && (0..a.mask.height())
                .all(|y| (0..a.mask.width()).all(|x| a.mask.dot(x, y) == b.mask.dot(x, y)))
    }

    fn ink(mask: &TextMask) -> usize {
        (0..mask.mask.height())
            .flat_map(|y| (0..mask.mask.width()).map(move |x| (x, y)))
            .filter(|&(x, y)| mask.mask.dot(x, y))
            .count()
    }

    #[test]
    fn spike_a_bold_span_is_wider_than_the_same_span_in_regular() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let text = "Hello world";
        let s = style(400, HAlign::Left, 300);
        let frame = (2000, 200);
        let plain = fonts
            .shape_text(text, &s, &[], frame, spec(TextFit::None, false))
            .expect("plain");
        let mixed = fonts
            .shape_text(
                text,
                &s,
                &[(0..6, REGULAR), (6..11, BOLD)],
                frame,
                spec(TextFit::None, false),
            )
            .expect("mixed");
        assert!(
            mixed.mask.width() > plain.mask.width(),
            "bold span {} is not wider than regular {}",
            mixed.mask.width(),
            plain.mask.width()
        );
        assert!(ink(&mixed) > ink(&plain));
        // The regular part is untouched: same dots left of the bold span.
        let first_word = fonts
            .shape_text("Hello", &s, &[], frame, spec(TextFit::None, false))
            .expect("word")
            .mask
            .width();
        assert!(
            (0..plain.mask.height())
                .all(|y| (0..first_word).all(|x| plain.mask.dot(x, y) == mixed.mask.dot(x, y))),
            "the regular word changed"
        );
        let all_bold = fonts
            .shape_text(
                text,
                &style(700, HAlign::Left, 300),
                &[],
                frame,
                spec(TextFit::None, false),
            )
            .expect("bold");
        assert!(mixed.mask.width() < all_bold.mask.width());
        // One line, one line height, whatever the mix.
        assert_eq!(mixed.content_h, plain.content_h);
        assert_eq!(mixed.content_h, all_bold.content_h);
    }

    /// A run over the whole text on a plain weight-400 element is the same picture
    /// as that style set on the element (weight 700, italic, underline,
    /// strikethrough): same mask, same height, same fit.
    #[test]
    fn spike_a_whole_text_run_equals_the_element_style() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let texts = [
            "Hello world",
            "Two lines\nof text",
            "Wrap this longer sentence over several lines please",
            "Olá, ação — Ελληνικά 中文",
            "Blank\n\nline",
            "Carriage\r\nreturn",
            // The three where cosmic-text's rich-text call splits lines differently.
            "Ends with a newline\n",
            "Bare\rreturn",
            "Para\u{2029}separator",
            "\n",
            "Line\u{2028}separator",
            "\nLeading newline",
            "Tab\there",
        ];
        let wholes = [
            BOLD,
            ResolvedStyle {
                italic: true,
                ..REGULAR
            },
            ResolvedStyle {
                underline: true,
                ..REGULAR
            },
            ResolvedStyle {
                strikethrough: true,
                ..REGULAR
            },
        ];
        for text in texts {
            for align in [HAlign::Left, HAlign::Center, HAlign::Right, HAlign::Justify] {
                for (fit, invert) in [
                    (TextFit::None, false),
                    (TextFit::Wrap, false),
                    (TextFit::Shrink, false),
                    (TextFit::Clip, false),
                    (TextFit::None, true),
                ] {
                    for whole in wholes {
                        let frame = (420, 260);
                        let element = fonts
                            .shape_text(
                                text,
                                &TextStyle {
                                    italic: whole.italic,
                                    ..style(whole.weight, align, 203)
                                },
                                &[],
                                frame,
                                TextSpec {
                                    underline: whole.underline,
                                    strikethrough: whole.strikethrough,
                                    ..spec(fit, invert)
                                },
                            )
                            .expect("element style");
                        let run = fonts
                            .shape_text(
                                text,
                                &style(400, align, 203),
                                &[(0..text.len(), whole)],
                                frame,
                                spec(fit, invert),
                            )
                            .expect("run style");
                        assert!(
                            same_mask(&element, &run),
                            "{text:?} {align:?} {fit:?} invert={invert} {whole:?}: element {}x{} h{} vs run {}x{} h{}",
                            element.mask.width(),
                            element.mask.height(),
                            element.content_h,
                            run.mask.width(),
                            run.mask.height(),
                            run.content_h,
                        );
                    }
                }
            }
        }
    }

    /// Many lines and the most runs a text may have: giving each line its pieces
    /// is one pass over both, not lines times pieces.
    #[test]
    fn many_lines_and_many_runs_are_one_pass() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let text = "\n".repeat(100_000);
        let pieces: Vec<StyledPiece> = (0..256usize)
            .map(|i| {
                let end = if i == 255 { text.len() } else { (i + 1) * 390 };
                (i * 390..end, if i % 2 == 0 { BOLD } else { REGULAR })
            })
            .collect();
        let started = std::time::Instant::now();
        let buffer = build_buffer(
            &mut fonts,
            &text,
            &style(400, HAlign::Left, 203),
            &pieces,
            4.0,
            100,
            spec(TextFit::None, false),
        );
        assert_eq!(buffer.lines.len(), 100_001);
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
    }

    /// One past the last column with ink.
    fn ink_width(mask: &TextMask) -> u32 {
        (0..mask.mask.width())
            .rev()
            .find(|&x| (0..mask.mask.height()).any(|y| mask.mask.dot(x, y)))
            .expect("ink")
            + 1
    }

    /// The slanted italic leans past the end of its last letter's advance. At the
    /// end of a line the mask grows by that lean, so the top of a tall slanted
    /// letter is drawn whole; the advances, and with them the place of every
    /// letter, stay as they are. Inside a line the lean runs into the next
    /// letter's space and the mask does not grow. The same for an italic element
    /// and an italic run.
    #[test]
    fn a_slanted_last_letter_is_drawn_past_its_advance() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let italic = ResolvedStyle {
            italic: true,
            ..REGULAR
        };
        for dpi in [203u16, 600] {
            let s = style(400, HAlign::Left, dpi);
            let frame = (4000, 400);
            let pieces = [(0..1, REGULAR), (1..2, italic)];
            // The slant does not change an advance: the upright text gives the
            // width of the advances. A frame-wide `Clip` mask shows all the ink.
            let upright = fonts
                .shape_text("Hf", &s, &[], frame, spec(TextFit::None, false))
                .expect("upright");
            let advances = upright.mask.width();
            assert!(ink_width(&upright) <= advances, "upright f at {dpi} dpi");
            let slanted = fonts
                .shape_text("Hf", &s, &pieces, frame, spec(TextFit::None, false))
                .expect("slanted");
            let all_ink = fonts
                .shape_text("Hf", &s, &pieces, frame, spec(TextFit::Clip, false))
                .expect("all ink");
            // The last column of ink of the final "f" lies past the advances.
            let lean = ink_width(&slanted) - advances;
            // About a seventh of the font size (5 dots at 203 dpi, 15 at 600).
            let font_px = 12.0 / 72.0 * f32::from(dpi);
            assert!(
                lean > 0 && (lean as f32) < font_px * 0.2,
                "lean {lean} at {dpi} dpi"
            );
            // The mask is exactly as wide as its ink, and no dot is lost.
            assert_eq!(slanted.mask.width(), ink_width(&slanted));
            assert_eq!(ink_width(&slanted), ink_width(&all_ink));
            assert_eq!(slanted.content_h, upright.content_h);
            assert!((0..slanted.mask.height()).all(|y| {
                (0..slanted.mask.width()).all(|x| slanted.mask.dot(x, y) == all_ink.mask.dot(x, y))
            }));
            // An italic element is the same as an italic run over all of it.
            let italic_style = TextStyle {
                italic: true,
                ..style(400, HAlign::Left, dpi)
            };
            let element = fonts
                .shape_text("f", &italic_style, &[], frame, spec(TextFit::None, false))
                .expect("element");
            let run = fonts
                .shape_text(
                    "f",
                    &s,
                    &[(0..1, italic)],
                    frame,
                    spec(TextFit::None, false),
                )
                .expect("run");
            assert!(same_mask(&element, &run));
            let upright_f = fonts
                .shape_text("f", &s, &[], frame, spec(TextFit::None, false))
                .expect("upright f");
            assert!(element.mask.width() > upright_f.mask.width());
            // Followed by an upright letter, the lean is inside the advances: the
            // mask is as wide as that of the upright text.
            let inside = fonts
                .shape_text(
                    "Hfl",
                    &s,
                    &[(0..1, REGULAR), (1..2, italic), (2..3, REGULAR)],
                    frame,
                    spec(TextFit::None, false),
                )
                .expect("inside");
            let inside_upright = fonts
                .shape_text("Hfl", &s, &[], frame, spec(TextFit::None, false))
                .expect("inside upright");
            assert_eq!(inside.mask.width(), inside_upright.mask.width());
            assert!((0..slanted.mask.height()).all(|y| {
                (0..slanted.mask.width()).all(|x| !slanted.mask.dot(x, y) || inside.mask.dot(x, y))
            }));
        }
    }

    /// The lean never moves a letter. Right-aligned and centred text keeps every
    /// dot inside the frame where it was (the frame-wide `Clip` mask is the
    /// picture without the lean) and adds the lean right of the frame; `Clip` and
    /// inverted text still end at the frame; fitting ignores the lean.
    #[test]
    fn the_lean_leaves_alignment_clipping_and_fitting_alone() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let italic = ResolvedStyle {
            italic: true,
            ..REGULAR
        };
        let text = "ends in staff";
        let pieces = [(0..8, REGULAR), (8..13, italic)];
        for dpi in [
            Dpi::square(203),
            Dpi::square(600),
            Dpi { x: 300, y: 600 },
            Dpi { x: 600, y: 300 },
        ] {
            let frame = (u32::from(dpi.x) * 2, u32::from(dpi.y) / 2);
            for align in [HAlign::Right, HAlign::Center, HAlign::Left] {
                let s = TextStyle {
                    dpi,
                    ..style(400, align, 203)
                };
                let clipped = fonts
                    .shape_text(text, &s, &pieces, frame, spec(TextFit::Clip, false))
                    .expect("clip");
                assert_eq!(
                    (clipped.mask.width(), clipped.mask.height()),
                    frame,
                    "Clip is the frame"
                );
                let inverted = fonts
                    .shape_text(text, &s, &pieces, frame, spec(TextFit::None, true))
                    .expect("invert");
                assert_eq!((inverted.mask.width(), inverted.mask.height()), frame);
                for fit in [TextFit::None, TextFit::Wrap, TextFit::Shrink] {
                    let free = fonts
                        .shape_text(text, &s, &pieces, frame, spec(fit, false))
                        .expect("free");
                    assert!(!free.shrunk, "the lean made the text shrink");
                    assert_eq!(free.content_h, clipped.content_h, "the lean wrapped");
                    // A left-aligned mask on a non-square device is stretched
                    // from its own width, not the frame's, so its dots are not
                    // comparable with the frame-wide mask one by one.
                    let comparable = align != HAlign::Left || dpi.x == dpi.y;
                    let shared_w = free.mask.width().min(frame.0);
                    assert!(
                        !comparable
                            || (0..free.mask.height()).all(|y| (0..shared_w)
                                .all(|x| free.mask.dot(x, y) == clipped.mask.dot(x, y))),
                        "a dot inside the frame moved: {align:?} {fit:?} {dpi:?}"
                    );
                    if align == HAlign::Right {
                        assert!(
                            ink_width(&free) > frame.0,
                            "no lean past the frame: {fit:?} {dpi:?}"
                        );
                    }
                }
            }
        }
    }

    /// Below the baseline the slant leans the other way: the tail of a slanted
    /// first "j" lies left of the text's origin. The mask grows on the left by
    /// that ink and says by how much (`left`), so the origin, and every dot right
    /// of it, stays where it was. Upright, `Clip` and inverted text have no such
    /// columns, and neither has a line that starts inside the frame.
    #[test]
    fn a_slanted_first_letter_is_drawn_before_the_origin() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let italic = ResolvedStyle {
            italic: true,
            ..REGULAR
        };
        let pieces = [(0..1, italic), (1..2, REGULAR)];
        for dpi in [
            Dpi::square(203),
            Dpi::square(600),
            Dpi { x: 300, y: 600 },
            Dpi { x: 600, y: 300 },
        ] {
            let s = TextStyle {
                dpi,
                ..style(400, HAlign::Left, 203)
            };
            let frame = (u32::from(dpi.x) * 2, u32::from(dpi.y) / 2);
            let slanted = fonts
                .shape_text("jH", &s, &pieces, frame, spec(TextFit::None, false))
                .expect("slanted");
            let upright = fonts
                .shape_text("jH", &s, &[], frame, spec(TextFit::None, false))
                .expect("upright");
            // What was drawn before: everything from the origin on.
            let cut = fonts
                .shape_text("jH", &s, &pieces, frame, spec(TextFit::Clip, false))
                .expect("cut");
            let font_px = 12.0 / 72.0 * f32::from(dpi.x);
            assert!(
                slanted.left > 0 && (slanted.left as f32) < font_px * 0.2,
                "left {} at {dpi:?}",
                slanted.left
            );
            assert_eq!(upright.left, 0);
            assert_eq!(cut.left, 0);
            assert_eq!(slanted.mask.width(), upright.mask.width() + slanted.left);
            assert_eq!(slanted.content_h, upright.content_h);
            // Ink in the added columns, and the rest unmoved.
            assert!(
                (0..slanted.mask.height())
                    .any(|y| (0..slanted.left).any(|x| slanted.mask.dot(x, y)))
            );
            if dpi.x == dpi.y {
                assert!(
                    (0..slanted.mask.height()).any(|y| slanted.mask.dot(0, y)),
                    "the first column is empty"
                );
                assert!((0..slanted.mask.height()).all(|y| {
                    (slanted.left..slanted.mask.width())
                        .all(|x| slanted.mask.dot(x, y) == cut.mask.dot(x - slanted.left, y))
                }));
            }
            // A line that starts inside the frame has nothing before the origin.
            for align in [HAlign::Center, HAlign::Right] {
                let aligned = fonts
                    .shape_text(
                        "jH",
                        &TextStyle { align, ..s },
                        &pieces,
                        frame,
                        spec(TextFit::None, false),
                    )
                    .expect("aligned");
                assert_eq!(aligned.left, 0);
                assert_eq!(aligned.mask.width(), frame.0);
            }
            let inverted = fonts
                .shape_text("jH", &s, &pieces, frame, spec(TextFit::None, true))
                .expect("inverted");
            assert_eq!(inverted.left, 0);
            assert_eq!((inverted.mask.width(), inverted.mask.height()), frame);
        }
    }

    /// Only a letter's lean is added. Text that overflows its frame on the left
    /// (right-to-left text with no fit) is cut at the origin whether upright or
    /// italic; with italic at most the lean of one letter is drawn before it.
    #[test]
    fn overflow_to_the_left_is_not_drawn_as_a_lean() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let text = "\u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645} \u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645}";
        for dpi in [203u16, 600] {
            let frame = (u32::from(dpi) / 10, 400);
            let font_px = 12.0 / 72.0 * f32::from(dpi);
            let cap = lean_cap(font_px);
            assert!((cap as f32) < font_px * 0.4 && (cap as f32) > font_px * 0.25);
            for align in [HAlign::Left, HAlign::Right, HAlign::Center] {
                let upright = fonts
                    .shape_text(
                        text,
                        &style(400, align, dpi),
                        &[],
                        frame,
                        spec(TextFit::None, false),
                    )
                    .expect("upright");
                let slanted = fonts
                    .shape_text(
                        text,
                        &TextStyle {
                            italic: true,
                            ..style(400, align, dpi)
                        },
                        &[],
                        frame,
                        spec(TextFit::None, false),
                    )
                    .expect("slanted");
                assert_eq!(upright.left, 0);
                assert!(
                    slanted.left <= cap,
                    "left {} over the cap {cap}: {align:?} {dpi}",
                    slanted.left
                );
                assert!(
                    slanted.mask.width() <= upright.mask.width() + 2 * cap,
                    "width {} against {}: {align:?} {dpi}",
                    slanted.mask.width(),
                    upright.mask.width()
                );
            }
        }
    }

    /// The arithmetic of the lean: ink past the layout width counts from that
    /// width (also when it is 0), and neither side grows past the cap.
    #[test]
    fn lean_columns_count_from_the_layout_width_and_stop_at_the_cap() {
        assert_eq!(lean_columns(0, 0, 0, 9), (0, 0));
        assert_eq!(lean_columns(0, 5, 0, 9), (0, 5));
        assert_eq!(lean_columns(0, 1, 0, 9), (0, 1));
        assert_eq!(lean_columns(2, 105, 100, 9), (2, 5));
        assert_eq!(lean_columns(2, 90, 100, 9), (2, 0));
        assert_eq!(lean_columns(500, 700, 100, 9), (9, 9));
        assert_eq!(lean_columns(u32::MAX, u32::MAX, 0, 9), (9, 9));
    }

    /// Text without italic does not take the lean path: its mask has the width
    /// the layout gives it (the advances, or the frame when aligned), whatever
    /// the weight, the decoration or the runs.
    #[test]
    fn text_without_italic_keeps_its_layout_width() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let underlined = ResolvedStyle {
            underline: true,
            ..REGULAR
        };
        let text = "Half off";
        let cases: [&[StyledPiece]; 3] = [
            &[],
            &[(0..5, REGULAR), (5..8, BOLD)],
            &[(0..5, underlined), (5..8, REGULAR)],
        ];
        for dpi in [203u16, 600] {
            let frame = (4000, 400);
            for runs in cases {
                for weight in [400, 700] {
                    let s = style(weight, HAlign::Left, dpi);
                    assert!(!has_italic(&s, runs));
                    let buffer = build_buffer(
                        &mut fonts,
                        text,
                        &s,
                        runs,
                        12.0,
                        frame.0,
                        spec(TextFit::None, false),
                    );
                    let advances = buffer
                        .layout_runs()
                        .map(|run| run.line_w)
                        .fold(0.0f32, f32::max)
                        .ceil() as u32;
                    let left = fonts
                        .shape_text(text, &s, runs, frame, spec(TextFit::None, false))
                        .expect("left");
                    assert_eq!(left.mask.width(), advances);
                    for align in [HAlign::Center, HAlign::Right, HAlign::Justify] {
                        let aligned = fonts
                            .shape_text(
                                text,
                                &style(weight, align, dpi),
                                runs,
                                frame,
                                spec(TextFit::None, false),
                            )
                            .expect("aligned");
                        assert_eq!(aligned.mask.width(), frame.0);
                    }
                }
            }
        }
        // An italic piece anywhere, or an italic element without runs, does.
        let italic = ResolvedStyle {
            italic: true,
            ..REGULAR
        };
        let s = style(400, HAlign::Left, 203);
        assert!(has_italic(&s, &[(0..5, REGULAR), (5..8, italic)]));
        assert!(has_italic(&TextStyle { italic: true, ..s }, &[]));
    }

    /// Inter ships as an upright and an italic variable font: bold comes from the
    /// weight axis and italic from the italic face (S9), not a slanted upright.
    /// Pinned so a font change that alters either is noticed.
    #[test]
    fn bundled_inter_has_a_weight_axis_and_a_true_italic_face() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let inter: Vec<_> = fonts
            .system
            .db()
            .faces()
            .filter(|face| face.families.iter().any(|(name, _)| name == "Inter"))
            .map(|face| face.style)
            .collect();
        assert!(!inter.is_empty(), "Inter is bundled");
        for want in [
            cosmic_text::fontdb::Style::Normal,
            cosmic_text::fontdb::Style::Italic,
        ] {
            assert!(
                inter.contains(&want),
                "Inter has no {want:?} face: {inter:?}"
            );
        }

        let text = "Hello world";
        let s = style(400, HAlign::Left, 300);
        let frame = (2000, 200);
        let italic = ResolvedStyle {
            italic: true,
            ..REGULAR
        };
        let plain = fonts
            .shape_text(text, &s, &[], frame, spec(TextFit::Clip, false))
            .expect("plain");
        let slanted = fonts
            .shape_text(
                text,
                &s,
                &[(0..6, REGULAR), (6..11, italic)],
                frame,
                spec(TextFit::Clip, false),
            )
            .expect("italic");
        let differs = |x0: u32, x1: u32| {
            (0..frame.1).any(|y| (x0..x1).any(|x| plain.mask.dot(x, y) != slanted.mask.dot(x, y)))
        };
        let first_word_end = fonts
            .shape_text("Hello", &s, &[], frame, spec(TextFit::None, false))
            .expect("word")
            .mask
            .width();
        assert!(!differs(0, first_word_end), "the regular word changed");
        assert!(differs(first_word_end, frame.0), "the italic word did not");
    }

    /// Every range handed to a line's attribute list lies inside that line, on
    /// character boundaries, and names the same characters as the run it came
    /// from, also when a run crosses line breaks, emoji and combining marks.
    #[test]
    fn line_pieces_stay_inside_their_line_and_on_character_boundaries() {
        use reyin_model::label::{TextElement, TextRun, VAlign};
        let mut fonts = Fonts::new(&FontSet::bundled());
        let texts = [
            "e\u{301}a 👨\u{200d}👩\u{200d}👧\nç🇧🇷 o\u{308}\r\nlast 中文",
            "\n\n🙂\n",
            "a\rb\u{2029}c\u{2028}d\n",
            "é",
        ];
        for text in texts {
            let chars = text.chars().count() as u32;
            // Every run of one to four characters, plus two runs side by side.
            let mut run_sets: Vec<Vec<TextRun>> = Vec::new();
            let run = |start: u32, len: u32, weight: u16| TextRun {
                start,
                len,
                weight: Some(weight),
                italic: None,
                underline: None,
                strikethrough: None,
            };
            for start in 0..chars {
                for len in 1..=4u32.min(chars - start) {
                    run_sets.push(vec![run(start, len, 700)]);
                    if start + len < chars {
                        run_sets.push(vec![run(start, len, 700), run(start + len, 1, 300)]);
                    }
                }
            }
            for runs in run_sets {
                let element = TextElement {
                    common: reyin_model::label::ElementCommon {
                        id: "t".into(),
                        frame: reyin_model::geometry::Rect {
                            x: reyin_model::units::Um(0),
                            y: reyin_model::units::Um(0),
                            w: reyin_model::units::Um(1000),
                            h: reyin_model::units::Um(1000),
                        },
                        rotation: reyin_model::geometry::Rotation::R0,
                        locked: false,
                        hidden: false,
                        print_if: None,
                    },
                    text: text.into(),
                    font: None,
                    size_pt: 12.0,
                    weight: 400,
                    italic: false,
                    underline: false,
                    strikethrough: false,
                    align: HAlign::Left,
                    valign: VAlign::Top,
                    line_spacing: 1.0,
                    fit: TextFit::Wrap,
                    invert: false,
                    runs,
                };
                let pieces = element.effective_runs().expect("valid runs");
                let buffer = build_buffer(
                    &mut fonts,
                    text,
                    &style(400, HAlign::Left, 203),
                    &pieces,
                    12.0,
                    300,
                    spec(TextFit::Wrap, false),
                );
                // Rebuild each piece's text from the lines: nothing lost, moved
                // or cut, and only line endings left out.
                let mut seen: Vec<String> = vec![String::new(); pieces.len()];
                let mut line_start = 0usize;
                for line in &buffer.lines {
                    let line_end = line_start + line.text().len();
                    assert_eq!(&text[line_start..line_end], line.text(), "{text:?}");
                    for (range, style) in line_pieces(&pieces, line_start..line_end) {
                        let part = line
                            .text()
                            .get(range.clone())
                            .unwrap_or_else(|| panic!("{range:?} cuts {:?}", line.text()));
                        let index = pieces
                            .iter()
                            .position(|(whole, _)| {
                                whole.start <= line_start + range.start
                                    && line_start + range.end <= whole.end
                            })
                            .expect("piece");
                        assert_eq!(&pieces[index].1, style);
                        seen[index].push_str(part);
                        // The line carries exactly this span.
                        assert_eq!(
                            line.attrs_list().get_span(range.start).weight.0,
                            style.weight,
                            "{text:?} {range:?}"
                        );
                    }
                    line_start = line_end + line.ending().as_str().len();
                }
                assert_eq!(line_start, text.len(), "line accounting drifted: {text:?}");
                for ((range, _), seen) in pieces.iter().zip(&seen) {
                    let expected: String = text[range.clone()]
                        .chars()
                        .filter(|c| !matches!(c, '\n' | '\r'))
                        .collect();
                    assert_eq!(&expected, seen, "{text:?} {range:?}");
                }
            }
        }
    }

    /// An underline keeps one thickness and one position across a bold/regular
    /// boundary: it is drawn from the element's size, not from the weight.
    #[test]
    fn an_underline_does_not_step_between_bold_and_regular() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let underlined = ResolvedStyle {
            underline: true,
            ..REGULAR
        };
        let underlined_bold = ResolvedStyle {
            underline: true,
            ..BOLD
        };
        for dpi in [152u16, 203, 300, 600] {
            let mask = fonts
                .shape_text(
                    "HHHH HHHH",
                    &style(400, HAlign::Left, dpi),
                    &[(0..4, underlined_bold), (4..9, underlined)],
                    (4000, 400),
                    spec(TextFit::None, false),
                )
                .expect("underlined")
                .mask;
            // Below the middle of the line a column holds the underline, plus a
            // stem where a letter stands; the columns between stems show the
            // underline alone.
            let h = mask.height();
            // The mask can be a column or two wider than the ink.
            let w = (0..mask.width())
                .rev()
                .find(|&x| (0..h).any(|y| mask.dot(x, y)))
                .expect("ink")
                + 1;
            let band = |x: u32| -> (u32, u32) {
                let rows: Vec<u32> = (h * 6 / 10..h).filter(|&y| mask.dot(x, y)).collect();
                (rows.len() as u32, rows.last().copied().unwrap_or(0))
            };
            let thinnest = |xs: std::ops::Range<u32>| xs.map(band).min().expect("columns");
            let bold_part = thinnest(0..w / 3);
            let regular_part = thinnest(w * 2 / 3..w);
            assert!(bold_part.0 > 0, "no underline at {dpi} dpi");
            assert_eq!(bold_part, regular_part, "underline steps at {dpi} dpi");
            assert!((0..w).all(|x| band(x).1 == bold_part.1), "{dpi} dpi");
        }
    }

    #[test]
    fn broken_pieces_are_an_error_not_a_panic() {
        let mut fonts = Fonts::new(&FontSet::bundled());
        let text = "aé中b";
        let s = style(400, HAlign::Left, 203);
        let heavy = ResolvedStyle {
            weight: 0,
            ..REGULAR
        };
        let too_heavy = ResolvedStyle {
            weight: 1001,
            ..REGULAR
        };
        let cases: [&[StyledPiece]; 8] = [
            &[(1..text.len(), BOLD)],                  // does not start at 0
            &[(0..2, BOLD), (3..text.len(), REGULAR)], // inside a character, and a gap
            &[(0..2, BOLD)],                           // inside a character
            &[(0..1, BOLD)],                           // stops early
            &[(0..text.len() + 1, BOLD)],              // past the end
            &[(0..3, BOLD), (1..text.len(), REGULAR)], // overlap
            &[(0..text.len(), heavy)],                 // weight 0
            &[(0..text.len(), too_heavy)],             // weight 1001
        ];
        for pieces in cases {
            #[allow(clippy::reversed_empty_ranges)]
            let result = fonts.shape_text(text, &s, pieces, (300, 100), spec(TextFit::Wrap, false));
            assert!(
                matches!(result, Err(RenderError::InvalidDocument(_))),
                "{pieces:?}"
            );
        }
        #[allow(clippy::reversed_empty_ranges)]
        let reversed: &[StyledPiece] = &[(0..3, BOLD), (3..1, REGULAR)];
        assert!(
            fonts
                .shape_text(text, &s, reversed, (300, 100), spec(TextFit::Wrap, false))
                .is_err()
        );
    }
}
