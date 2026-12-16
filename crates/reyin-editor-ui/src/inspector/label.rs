//! Whole-label stock presets and resize rules.

use crate::safe_area::Pulled;
use reyin_editor_core::{Command, Editor};
use reyin_model::label::{LabelDocument, LengthMode};
use reyin_model::media::MediaKind;
use reyin_model::units::Um;

/// Common label stocks: (key, text, width mm, length mm; None = continuous).
const SIZES: &[(&str, &str, f64, Option<f64>)] = &[
    ("40x30", "40 x 30 mm", 40.0, Some(30.0)),
    ("50x30", "50 x 30 mm", 50.0, Some(30.0)),
    ("50x25", "50 x 25 mm", 50.0, Some(25.0)),
    ("58x40", "58 x 40 mm", 58.0, Some(40.0)),
    ("62x100", "62 x 100 mm", 62.0, Some(100.0)),
    ("100x150", "100 x 150 mm (4 x 6 in)", 100.0, Some(150.0)),
    ("58c", "58 mm continuous", 58.0, None),
    ("62c", "62 mm continuous", 62.0, None),
    ("80c", "80 mm continuous", 80.0, None),
];

/// The one-click sizes for the stock kind in use: (key, short text, width mm, length mm).
/// Separate labels list width by length; a continuous roll lists widths only.
pub(crate) fn size_presets(continuous: bool) -> Vec<(String, String, f64, Option<f64>)> {
    SIZES
        .iter()
        .filter(|(_, _, _, length)| length.is_none() == continuous)
        .map(|(key, _, width, length)| {
            let text = match length {
                Some(length) => format!("{width:.0} × {length:.0}"),
                None => format!("{width:.0} mm"),
            };
            ((*key).to_string(), text, *width, *length)
        })
        .collect()
}

/// A size spoken in full, for a control that shows it in short form.
pub(crate) fn size_name(width: f64, length: Option<f64>) -> String {
    match length {
        Some(length) => format!("{width:.0} by {length:.0} millimetres"),
        None => format!("{width:.0} millimetres wide, continuous"),
    }
}

/// The key `size_key` gives a size that matches no common size, and the text
/// of the chip that says so (S3).
pub(crate) const CUSTOM_SIZE: &str = "custom";
pub(crate) const CUSTOM_SIZE_TEXT: &str = "Custom";

/// The option the current size matches, or [`CUSTOM_SIZE`].
pub(crate) fn size_key(width: f64, length: Option<f64>) -> String {
    SIZES
        .iter()
        .find(|(_, _, w, l)| {
            (*w - width).abs() < 0.01 && *l == length.map(|v| (v * 100.0).round() / 100.0)
        })
        .map_or_else(|| CUSTOM_SIZE.to_string(), |(k, ..)| (*k).to_string())
}

/// The length a roll that was always continuous gets when switched to separate
/// labels: 100 mm, a common length, so 62 mm stock becomes the common 62 × 100
/// and not a square (S2). A length the label had before is used again.
pub(crate) fn separate_length(remembered: Option<f64>) -> f64 {
    remembered
        .unwrap_or(DEFAULT_SEPARATE_LENGTH_MM)
        .clamp(5.0, 1000.0)
}

const DEFAULT_SEPARATE_LENGTH_MM: f64 = 100.0;

/// The document resized to `width` mm and (when fixed) `length` mm, or None
/// when the size is out of range. A continuous label stays continuous when only
/// its width changes.
pub(crate) fn resized_document(
    editor: &Editor,
    width: f64,
    length: Option<f64>,
) -> Option<LabelDocument> {
    if !(5.0..=300.0).contains(&width) {
        return None;
    }
    if let Some(length) = length
        && !(5.0..=1000.0).contains(&length)
    {
        return None;
    }
    let mut doc = editor.document().clone();
    doc.media.size.width = Um((width * 1000.0).round() as i32);
    doc.media.size.length = length.map(|l| Um((l * 1000.0).round() as i32));
    // The length mode and the media kind must stay a valid pair: RenderError
    // rejects Fixed without a length, and continuous stock has no fixed length.
    match length {
        Some(_) => {
            doc.length_mode = LengthMode::Fixed;
            if doc.media.kind == MediaKind::Continuous {
                doc.media.kind = MediaKind::DieCut;
            }
        }
        None => {
            doc.length_mode = LengthMode::Auto {
                end_margin: Um(2_000),
                min: Um(10_000),
                max: Um(300_000),
            };
            doc.media.kind = MediaKind::Continuous;
        }
    }
    Some(doc)
}

/// Resize the label in place as one undoable step, so a size chip never costs
/// the undo history (S4). False when the size is refused.
pub(crate) fn resize_label(editor: &mut Editor, width: f64, length: Option<f64>) -> bool {
    resize_label_report(editor, width, length).is_some()
}

/// [`resize_label`], and what it took to keep the content inside the margins of the new size
/// (`None` when the size is refused).
pub(crate) fn resize_label_report(
    editor: &mut Editor,
    width: f64,
    length: Option<f64>,
) -> Option<Pulled> {
    let mut doc = resized_document(editor, width, length)?;
    let pulled = crate::safe_area::pull_inside(&mut doc);
    let variables = editor.variables().clone();
    editor.replace_document(doc, variables).ok()?;
    Some(pulled)
}

/// A new editor on the resized label (keeps the variables and the date clock;
/// the undo history starts over). For a label that has just been created or
/// loaded; an open label uses [`resize_label`].
pub(crate) fn label_size_edit(editor: &Editor, width: f64, length: Option<f64>) -> Option<Editor> {
    let mut doc = resized_document(editor, width, length)?;
    crate::safe_area::pull_inside(&mut doc);
    let mut next = Editor::new(doc);
    next.set_date_clock(editor.date_clock());
    for (name, value) in editor.variables() {
        next.apply(Command::SetVariable {
            name: name.clone(),
            value: Some(value.clone()),
        })
        .ok();
    }
    Some(next)
}

/// Why a print stops after one label and what to do; shown in the print error and as the tip
/// next to the stock choice in Label properties. `button`: the chosen printer offers
/// "Calibrate for this roll" in Printer settings (`print::calibrate::offered`).
pub(crate) fn calibrate_advice(button: bool) -> String {
    let button = if button {
        ", or use Calibrate for this roll in Printer settings"
    } else {
        ""
    };
    format!(
        "Many printers keep the gap setting from the last roll and do not adjust on their own. Calibrate the printer for this roll (see its manual; on many models, hold the Feed button until it feeds a label){button}, then print again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continuous() -> Editor {
        let mut doc = crate::test_label_document(100_000, 150_000);
        doc.media.size.length = None;
        Editor::new(doc)
    }

    #[test]
    fn both_resizers_keep_the_pinned_date_clock() {
        use reyin_editor_core::{DataRecord, DateClock};
        use time::macros::datetime;
        let mut ed = Editor::new(crate::test_label_document(100_000, 150_000))
            .with_date_clock(DateClock::utc(datetime!(2026-03-04 12:00:00 UTC)));
        crate::palette::add(&mut ed, crate::palette::Kind::Date).expect("date");
        for (name, next) in [
            ("label_size_edit", label_size_edit(&ed, 80.0, Some(30.0))),
            ("resized", crate::resized(&ed, 80.0, 30.0)),
        ] {
            let next = next.unwrap_or_else(|| panic!("{name} resizes"));
            let resolved = next.resolve(&DataRecord::new()).expect("resolves");
            assert_eq!(
                resolved.text_of("date"),
                Some("04/03/2026"),
                "{name} keeps the pinned clock"
            );
        }
    }

    #[test]
    fn a_width_edit_keeps_continuous_media_continuous_and_drawable() {
        let ed = continuous();
        let next = label_size_edit(&ed, 80.0, None).expect("resizes");
        assert_eq!(next.document().media.size.width, Um(80_000));
        assert_eq!(next.document().media.size.length, None);
        assert_eq!(next.document().media.kind, MediaKind::Continuous);
        assert_eq!(
            next.document().length_mode,
            LengthMode::Auto {
                end_margin: Um(2_000),
                min: Um(10_000),
                max: Um(300_000)
            }
        );
        let resolved = crate::resolve_at(&next, None).expect("continuous label resolves");
        crate::preview_png(&resolved).expect("continuous label draws");
    }

    #[test]
    fn a_fixed_length_can_be_set_and_cleared_again() {
        let ed = continuous();
        let next = label_size_edit(&ed, 80.0, Some(30.0)).expect("resizes");
        assert_eq!(next.document().media.size.length, Some(Um(30_000)));
        assert_eq!(next.document().length_mode, LengthMode::Fixed);
        assert_ne!(next.document().media.kind, MediaKind::Continuous);
        let resolved = crate::resolve_at(&next, None).expect("fixed label resolves");
        crate::preview_png(&resolved).expect("fixed label draws");
        let back = label_size_edit(&next, 80.0, None).expect("resizes");
        assert_eq!(back.document().media.size.length, None);
        assert_eq!(back.document().media.kind, MediaKind::Continuous);
        let resolved = crate::resolve_at(&back, None).expect("back to continuous resolves");
        crate::preview_png(&resolved).expect("back to continuous draws");
    }

    #[test]
    fn invalid_sizes_are_refused() {
        let ed = continuous();
        assert!(label_size_edit(&ed, 0.0, None).is_none());
        assert!(label_size_edit(&ed, 80.0, Some(0.0)).is_none());
    }
}
