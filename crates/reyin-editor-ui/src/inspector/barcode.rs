//! Barcode element fields: data, symbology, module width, bar height,
//! human-readable text and the check digit. A wider code widens its frame when
//! it still fits (the existing settle behaviour).

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps};
use reyin_model::label::{Element as LabelElement, HumanReadable, Symbology1d};
use reyin_model::units::Um;

use crate::fold::Fold;
use crate::inspector::fields::{NumberField, ValueField, mm_to_um, um_to_mm};
use crate::inspector::refusal;
use crate::props_panel::{change_props, element_with_settle, frame_h_for_bars, try_change_props};

const SYMBOLOGIES: [(Symbology1d, &str); 9] = [
    (Symbology1d::Code128, "Code 128"),
    (Symbology1d::Gs1_128, "GS1-128"),
    (Symbology1d::Ean13, "EAN-13"),
    (Symbology1d::Ean8, "EAN-8"),
    (Symbology1d::UpcA, "UPC-A"),
    (Symbology1d::UpcE, "UPC-E"),
    (Symbology1d::Code39, "Code 39"),
    (Symbology1d::Itf14, "ITF-14"),
    (Symbology1d::Codabar, "Codabar"),
];

fn hr_key(h: HumanReadable) -> &'static str {
    match h {
        HumanReadable::None => "none",
        HumanReadable::Below => "below",
        HumanReadable::Above => "above",
    }
}

fn hr_from(v: &str) -> HumanReadable {
    match v {
        "below" => HumanReadable::Below,
        "above" => HumanReadable::Above,
        _ => HumanReadable::None,
    }
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, t)| ((*v).to_string(), (*t).to_string()))
        .collect()
}

fn set_bar_height(
    editor: Signal<Editor>,
    note: Signal<String>,
    index: usize,
    printer_dpi: Option<u16>,
    bar: Um,
) {
    let Some(LabelElement::Barcode(mut b)) = editor.read().document().elements.get(index).cloned()
    else {
        return;
    };
    b.height_um = bar;
    b.common.frame.h = frame_h_for_bars(bar, b.human_readable);
    element_with_settle(editor, note, index, LabelElement::Barcode(b), printer_dpi);
}

/// Barcode content and settings for the element at `index`.
#[component]
pub(crate) fn BarcodeSettings(
    editor: Signal<Editor>,
    index: usize,
    note: Signal<String>,
    printer_dpi: Option<u16>,
) -> Element {
    let (
        symbology,
        data,
        module_um,
        height_um,
        human_readable,
        check_digit,
        frame_w,
        label_w,
        frame_x,
    ) = {
        let ed = editor.read();
        match ed.document().elements.get(index) {
            Some(LabelElement::Barcode(b)) => (
                b.symbology,
                b.data.clone(),
                b.module_um,
                b.height_um,
                b.human_readable,
                b.check_digit,
                b.common.frame.w,
                ed.document().media.size.width,
                b.common.frame.x,
            ),
            _ => return rsx! {},
        }
    };
    let sym_index = SYMBOLOGIES
        .iter()
        .position(|(s, _)| *s == symbology)
        .unwrap_or(0);
    let sym_options: Vec<(String, String)> = SYMBOLOGIES
        .iter()
        .enumerate()
        .map(|(i, (_, n))| (i.to_string(), (*n).to_string()))
        .collect();
    let room = reyin_model::units::Um(label_w.0 - frame_x.0);
    let fits = frame_x.0 >= 0 && frame_w.0 <= room.0;
    rsx! {
        Fold { id: "insp-barcode", title: "Content", class: "edit",
            ValueField {
                id: "insp-barcode-data",
                label: "Data",
                value: data,
                placeholder: "digits or text",
                hint: "The content encoded in the bars.",
                on_commit: move |value: String| try_change_props(editor, index, printer_dpi, true, |p| {
                    if let ElementProps::Barcode { data, .. } = p { *data = value }
                }).map_err(refusal),
            }
            crate::inspector::fields::SelectField {
                id: "insp-barcode-symbology",
                label: "Type",
                value: sym_index.to_string(),
                options: sym_options,
                on_select: move |v: String| change_props(editor, note, index, printer_dpi, true, |p| {
                    let pick = v.parse::<usize>().ok().and_then(|i| SYMBOLOGIES.get(i));
                    if let (ElementProps::Barcode { symbology, .. }, Some((s, _))) = (p, pick) {
                        *symbology = *s;
                    }
                }),
            }
            crate::inspector::fields::CheckField {
                id: "insp-barcode-check",
                label: "Calculate the check digit",
                checked: check_digit,
                on_toggle: move |c: bool| change_props(editor, note, index, printer_dpi, true, |p| {
                    if let ElementProps::Barcode { check_digit, .. } = p { *check_digit = c }
                }),
            }
        }
        Fold { id: "insp-barcode-settings", title: "Bars", class: "edit",
            div { class: "insp-grid2",
                NumberField {
                    id: "insp-barcode-module",
                    label: "Bar width (narrowest bar)",
                    value: Some(um_to_mm(module_um)),
                    step: 0.05,
                    min: 0.05,
                    max: 5.0,
                    unit: "mm",
                    hint: "The narrowest bar.",
                    on_value: move |v: f64| change_props(editor, note, index, printer_dpi, true, |p| {
                        if let ElementProps::Barcode { module_um, .. } = p { *module_um = mm_to_um(v) }
                    }),
                }
                NumberField {
                    id: "insp-barcode-height",
                    label: "Bar height",
                    value: Some(um_to_mm(height_um)),
                    step: 1.0,
                    min: 1.0,
                    max: 2000.0,
                    unit: "mm",
                    hint: "The frame follows the bar height.",
                    on_value: move |v: f64| set_bar_height(editor, note, index, printer_dpi, mm_to_um(v)),
                }
            }
            crate::inspector::fields::SegmentedField {
                id: "insp-barcode-readable",
                label: "Text position",
                value: hr_key(human_readable).to_string(),
                options: opts(&[("none", "No text"), ("below", "Below"), ("above", "Above")]),
                on_select: move |v: String| change_props(editor, note, index, printer_dpi, true, |p| {
                    if let ElementProps::Barcode { human_readable, .. } = p {
                        *human_readable = hr_from(&v);
                    }
                }),
            }
            if fits {
                p { id: "insp-barcode-fit", class: "field-hint ok", "✓ Fits: {um_to_mm(frame_w):.1} of {um_to_mm(room):.1} mm" }
            } else {
                p { id: "insp-barcode-fit", class: "field-hint error", role: "alert", "Wider than the label: {um_to_mm(frame_w):.1} mm of {um_to_mm(room):.1} mm are left from the left edge of the frame. Move it left or use a narrower bar." }
            }
            p { class: "field-hint", "A code that needs more width grows the frame when it still fits; otherwise the edit is refused." }
        }
    }
}
