//! QR warnings and error-correction labels shared by the QR inspector.
//
// The QR Inspector itself lives in `inspector/qr.rs`; this module
// keeps the renderer-warning wording and the ECC menu labels pure and tested.

use reyin_editor_core::{Editor, ElementProps};
use reyin_model::label::{Ecc, QR_MIN_MODULE_UM};
use reyin_model::units::Um;
use reyin_render::LayoutWarning;

/// The engine's smallest QR module (µm): the one source for every number and
/// sentence about the minimum in this editor. Nothing here spells out 0.4.
pub(crate) const FLOOR_UM: i32 = QR_MIN_MODULE_UM;
/// The largest "Smallest dot" the field accepts (mm).
pub(crate) const MAX_MODULE_MM: f64 = 5.0;

/// The floor as the field shows it, for example `0.40`.
pub(crate) fn floor_text() -> String {
    format!("{:.2}", f64::from(FLOOR_UM) / 1000.0)
}

/// The help under the "Smallest dot" field.
pub(crate) fn module_help() -> String {
    format!(
        "At least {} mm; phones cannot read smaller dots. Dots close to the minimum can still scan poorly from a thermal printer.",
        floor_text()
    )
}

/// What a typed "Smallest dot" value means.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ModuleCheck {
    /// Not a number.
    NotANumber,
    /// At or above the floor and within the field's range (µm).
    Meets(i32),
    /// Below the floor (mm as typed).
    Below(f64),
    /// Above the field's range.
    TooBig,
}

/// Classify what the user typed in the "Smallest dot" box.
pub(crate) fn check_module(text: &str) -> ModuleCheck {
    let Some(mm) = crate::inspector::fields::parse_num(text) else {
        return ModuleCheck::NotANumber;
    };
    let um = crate::inspector::fields::mm_to_um(mm).0;
    if um < FLOOR_UM {
        ModuleCheck::Below(mm)
    } else if mm > MAX_MODULE_MM {
        ModuleCheck::TooBig
    } else {
        ModuleCheck::Meets(um)
    }
}

/// The positive line shown while the module size is acceptable.
pub(crate) fn meets_line(um: i32) -> String {
    let mm = f64::from(um) / 1000.0;
    // Two decimals, three when a finer value would otherwise be rounded away.
    if um % 10 == 0 {
        format!("{mm:.2} mm, meets the minimum.")
    } else {
        format!("{mm:.3} mm, meets the minimum.")
    }
}

/// The refusal for a value under the floor, in the engine's words.
pub(crate) fn below_message(typed_mm: f64) -> String {
    format!(
        "{} mm is below the {} mm minimum (the minimum module size must be at least {FLOOR_UM} µm). Phones may not read it, so it was not applied.",
        crate::inspector::fields::fmt_num(typed_mm),
        floor_text()
    )
}

/// The label for the action that sets the module size to the floor.
pub(crate) fn make_floor_label() -> String {
    format!("Make it {} mm", floor_text())
}

/// Set the smallest dot to the floor, growing the code to keep it fitting. When
/// the code cannot fit at the floor the change is rolled back and the reason is
/// returned; the label is never left blank.
pub(crate) fn make_floor_ed(
    ed: &mut Editor,
    index: usize,
    printer_dpi: Option<u16>,
) -> Result<(), String> {
    crate::props_panel::try_change_props_ed(ed, index, printer_dpi, true, |p| {
        if let ElementProps::Qr { min_module_um, .. } = p {
            *min_module_um = Um(FLOOR_UM);
        }
    })
}

/// Plain-language texts for the QR warnings that concern element `id`.
pub(crate) fn qr_warning_texts(warnings: &[LayoutWarning], id: &str, ecc: Ecc) -> Vec<String> {
    // Error correction L only helps when the code is not already at (or forced to) L.
    let dropped = warnings.iter().any(|w| {
        matches!(w, LayoutWarning::QrLowErrorCorrection { element, used, requested }
            if element == id && used < requested)
    });
    let advice = if ecc > Ecc::L && !dropped {
        "Try error correction L, a shorter text or a larger label."
    } else {
        "Try a shorter text or a larger label."
    };
    warnings
        .iter()
        .filter_map(|w| match w {
            LayoutWarning::QrLowErrorCorrection {
                element,
                used,
                requested,
            } if element == id => Some(if used < requested {
                format!(
                    "This QR code is drawn at error correction {used:?} instead of {requested:?}, because the content does not fit at {requested:?}. It may not scan from a thermal printer. Use a larger label or shorter content for a sturdier code."
                )
            } else {
                format!(
                    "Error correction {used:?} is the weakest level: it may not scan from a worn or low-resolution print."
                )
            }),
            LayoutWarning::QrDense {
                element,
                module_dots,
                module_um,
            } if element == id => Some(format!(
                "The dots of this QR code are small ({module_dots} printer dots, {:.2} mm per module; the minimum is {} mm and dots this close to it may not scan from a thermal printer). {advice}",
                f64::from(module_um.0) / 1000.0,
                floor_text()
            )),
            _ => None,
        })
        .collect()
}

/// Parse an ECC menu value.
pub(crate) fn ecc_from(value: &str) -> Option<Ecc> {
    match value {
        "L" => Some(Ecc::L),
        "M" => Some(Ecc::M),
        "Q" => Some(Ecc::Q),
        "H" => Some(Ecc::H),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::units::Um;

    #[test]
    fn warnings_are_explained_for_the_right_element_only() {
        let w = vec![
            LayoutWarning::QrLowErrorCorrection {
                element: "q".into(),
                used: reyin_qr::Ecc::L,
                requested: reyin_qr::Ecc::M,
            },
            LayoutWarning::QrDense {
                element: "q".into(),
                module_dots: 3,
                module_um: Um(450),
            },
            LayoutWarning::QrDense {
                element: "other".into(),
                module_dots: 3,
                module_um: Um(450),
            },
        ];
        let t = qr_warning_texts(&w, "q", Ecc::M);
        assert_eq!(t.len(), 2);
        assert!(t[0].contains("instead of M"), "{}", t[0]);
        assert!(
            t[1].contains("0.45 mm") && !t[1].contains("error correction L"),
            "already dropped to L: no advice to pick L: {}",
            t[1]
        );
        let dense_only = [w[1].clone()];
        assert!(qr_warning_texts(&dense_only, "q", Ecc::M)[0].contains("error correction L"));
        assert!(!qr_warning_texts(&dense_only, "q", Ecc::L)[0].contains("error correction L"));
        assert!(qr_warning_texts(&w, "none", Ecc::M).is_empty());
        let l = LayoutWarning::QrLowErrorCorrection {
            element: "q".into(),
            used: reyin_qr::Ecc::L,
            requested: reyin_qr::Ecc::L,
        };
        assert!(qr_warning_texts(&[l], "q", Ecc::L)[0].contains("weakest"));
    }

    #[test]
    fn the_selector_values_round_trip() {
        for e in [Ecc::L, Ecc::M, Ecc::Q, Ecc::H] {
            assert_eq!(ecc_from(&format!("{e:?}")), Some(e));
        }
        assert_eq!(ecc_from("X"), None);
    }

    #[test]
    fn the_floor_comes_from_the_engine_constant() {
        assert_eq!(FLOOR_UM, reyin_model::label::QR_MIN_MODULE_UM);
        // A new QR code starts at the floor.
        let el = crate::palette::new_element(crate::palette::Kind::Qr, 100_000, 150_000, "q");
        let reyin_model::label::Element::Qr(q) = el else {
            panic!("not a QR")
        };
        assert_eq!(q.min_module_um, Um(FLOOR_UM));
        assert!(module_help().contains(&floor_text()), "{}", module_help());
        assert!(!module_help().contains("0.5"), "{}", module_help());
        let dense = LayoutWarning::QrDense {
            element: "q".into(),
            module_dots: 4,
            module_um: Um(500),
        };
        let t = &qr_warning_texts(&[dense], "q", Ecc::L)[0];
        assert!(t.contains(&floor_text()) && !t.contains("0.5 mm"), "{t}");
    }

    #[test]
    fn typed_values_are_checked_against_the_floor() {
        assert_eq!(check_module("0.4"), ModuleCheck::Meets(FLOOR_UM));
        assert_eq!(check_module("0,40"), ModuleCheck::Meets(FLOOR_UM));
        assert_eq!(check_module("0.399"), ModuleCheck::Below(0.399));
        assert_eq!(check_module("0.33"), ModuleCheck::Below(0.33));
        assert_eq!(check_module("5"), ModuleCheck::Meets(5000));
        assert_eq!(check_module("5.01"), ModuleCheck::TooBig);
        assert_eq!(check_module("abc"), ModuleCheck::NotANumber);
        assert_eq!(meets_line(FLOOR_UM), "0.40 mm, meets the minimum.");
        let m = below_message(0.28);
        assert!(m.starts_with("0.28 mm is below the 0.40 mm minimum"), "{m}");
        assert!(m.contains("400 µm"), "{m}");
        assert!(below_message(0.399).starts_with("0.399 mm is below the 0.40 mm"));
        assert_eq!(meets_line(455), "0.455 mm, meets the minimum.");
        assert_eq!(make_floor_label(), "Make it 0.40 mm");
    }

    fn qr_editor(width_um: i32, length_um: i32) -> Editor {
        let mut ed = Editor::new(crate::test_label_document(width_um, length_um));
        while !ed.document().elements.is_empty() {
            ed.delete_element(0).expect("clear");
        }
        crate::palette::add(&mut ed, crate::palette::Kind::Qr).expect("add");
        ed
    }

    fn module_of(ed: &Editor) -> Um {
        match &ed.document().elements[0] {
            reyin_model::label::Element::Qr(q) => q.min_module_um,
            _ => panic!("not a QR"),
        }
    }

    #[test]
    fn the_fix_action_sets_the_floor_and_keeps_the_label_drawing() {
        let mut ed = qr_editor(100_000, 150_000);
        crate::props_panel::try_change_props_ed(&mut ed, 0, None, true, |p| {
            if let ElementProps::Qr { min_module_um, .. } = p {
                *min_module_um = Um(1500);
            }
        })
        .expect("a larger dot fits");
        assert_eq!(module_of(&ed), Um(1500));
        make_floor_ed(&mut ed, 0, None).expect("the floor fits");
        assert_eq!(module_of(&ed), Um(FLOOR_UM));
        assert!(crate::props_panel::draws(&ed, None).is_ok());
    }

    #[test]
    fn a_change_that_cannot_fit_is_reported_and_rolled_back() {
        // A 40 mm label has no room for 5 mm dots: the reason comes back and the
        // label keeps its previous, drawing state; the floor still fits afterwards.
        let mut ed = qr_editor(40_000, 40_000);
        let before = ed.document().elements.clone();
        assert!(crate::props_panel::draws(&ed, None).is_ok());
        let r = crate::props_panel::try_change_props_ed(&mut ed, 0, None, true, |p| {
            if let ElementProps::Qr { min_module_um, .. } = p {
                *min_module_um = Um(5_000);
            }
        });
        assert!(r.is_err_and(|e| !e.is_empty()), "the reason is given");
        assert_eq!(ed.document().elements, before, "nothing changed");
        make_floor_ed(&mut ed, 0, None).expect("the floor fits");
        assert_eq!(module_of(&ed), Um(FLOOR_UM));
        assert!(crate::props_panel::draws(&ed, None).is_ok());
    }
}
