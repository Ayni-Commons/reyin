//! Whole-label stock presets and resize rules.

use reyin_editor_core::{Command, Editor};
use reyin_model::label::LengthMode;
use reyin_model::media::MediaKind;
use reyin_model::units::Um;

/// Common label stocks: (key, text, width mm, length mm; None = continuous).
const SIZES: &[(&str, &str, f64, Option<f64>)] = &[
    ("40x30", "40 x 30 mm", 40.0, Some(30.0)),
    ("50x30", "50 x 30 mm", 50.0, Some(30.0)),
    ("50x25", "50 x 25 mm", 50.0, Some(25.0)),
    ("58x40", "58 x 40 mm", 58.0, Some(40.0)),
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

/// The option the current size matches, or "custom".
pub(crate) fn size_key(width: f64, length: Option<f64>) -> String {
    SIZES
        .iter()
        .find(|(_, _, w, l)| {
            (*w - width).abs() < 0.01 && *l == length.map(|v| (v * 100.0).round() / 100.0)
        })
        .map_or_else(|| "custom".to_string(), |(k, ..)| (*k).to_string())
}

/// The document resized to `width` mm and (when fixed) `length` mm. A
/// continuous label stays continuous when only its width changes. The undo
/// history starts over, the same rule as the Label menu.
pub(crate) fn label_size_edit(editor: &Editor, width: f64, length: Option<f64>) -> Option<Editor> {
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
