//! Shape and line fields: stroke, fill, corner radius and the line's own
//! thickness, length and angle (0 = right, 90 = down). Changing the length or
//! angle moves the frame to the end point, so the line stays drawable.

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps};
use reyin_model::label::{Element as LabelElement, Fill};
use reyin_model::units::Um;

use crate::fold::Fold;
use crate::inspector::fields::NumberField;
use crate::inspector::selection::kind_key;
use crate::props_panel::{
    change_props, element_with_settle, line_box, line_end, line_polar, um_to_mm,
};

fn fill_key(f: Fill) -> &'static str {
    match f {
        Fill::None => "none",
        Fill::Black => "black",
        Fill::Hatch => "hatch",
    }
}

fn fill_from(v: &str) -> Fill {
    match v {
        "black" => Fill::Black,
        "hatch" => Fill::Hatch,
        _ => Fill::None,
    }
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(v, t)| ((*v).to_string(), (*t).to_string()))
        .collect()
}

fn set_line_end(
    editor: Signal<Editor>,
    note: Signal<String>,
    index: usize,
    printer_dpi: Option<u16>,
    length: f64,
    angle: f64,
) {
    let Some(LabelElement::Line(mut l)) = editor.read().document().elements.get(index).cloned()
    else {
        return;
    };
    let (x2, y2) = line_end(length, angle);
    l.x2 = x2;
    l.y2 = y2;
    let (w, h) = line_box(x2, y2);
    l.common.frame.w = w;
    l.common.frame.h = h;
    element_with_settle(editor, note, index, LabelElement::Line(l), printer_dpi);
}

/// The Rectangle/Ellipse/Line settings for the element at `index`.
#[component]
pub(crate) fn ShapeSettings(editor: Signal<Editor>, index: usize, note: Signal<String>) -> Element {
    let printer_dpi = try_consume_context::<crate::PrinterDpi>().and_then(|p| *p.0.peek());
    let (kind, stroke, fill, corner, line_len, line_angle) = {
        let ed = editor.read();
        let kind = ed
            .document()
            .elements
            .get(index)
            .map(kind_key)
            .unwrap_or("element");
        match ed.document().elements.get(index) {
            Some(LabelElement::Line(l)) => {
                let (len, angle) = line_polar(l.x2, l.y2);
                (kind, l.thickness_um, Fill::None, Um(0), len, angle)
            }
            Some(LabelElement::Rect(r)) => {
                (kind, r.stroke_um, r.fill, r.corner_radius_um, 0.0, 0.0)
            }
            Some(LabelElement::Ellipse(e)) => (kind, e.stroke_um, e.fill, Um(0), 0.0, 0.0),
            _ => return rsx! {},
        }
    };
    rsx! {
        if kind == "line" {
            Fold { id: "insp-line", title: "Look", class: "edit",
                div { class: "insp-grid2",
                    NumberField {
                        id: "insp-line-thickness",
                        label: "Thickness",
                        value: Some(um_to_mm(stroke)),
                        step: 0.05,
                        min: 0.05,
                        max: 50.0,
                        slider_max: Some(3.0),
                        unit: "mm",
                        on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                            if let ElementProps::Line { thickness_um, .. } = p {
                                *thickness_um = crate::inspector::fields::mm_to_um(v);
                            }
                        }),
                    }
                    NumberField {
                        id: "insp-line-length",
                        label: "Length",
                        value: Some(line_len),
                        step: 1.0,
                        min: 0.1,
                        max: 2000.0,
                        unit: "mm",
                        hint: "The frame follows the end point.",
                        on_value: move |v: f64| set_line_end(editor, note, index, printer_dpi, v, line_angle),
                    }
                    NumberField {
                        id: "insp-line-angle",
                        label: "Angle",
                        value: Some((line_angle * 10.0).round() / 10.0),
                        step: 5.0,
                        min: -360.0,
                        max: 360.0,
                        unit: "deg",
                        hint: "0 points right, 90 points down.",
                        on_value: move |v: f64| set_line_end(editor, note, index, printer_dpi, line_len, v),
                    }
                }
            }
        } else {
            Fold { id: "insp-shape", title: "Look", class: "edit",
                div { class: "insp-grid2",
                    NumberField {
                        id: "insp-shape-stroke",
                        label: "Stroke",
                        value: Some(um_to_mm(stroke)),
                        step: 0.05,
                        min: 0.05,
                        max: 50.0,
                        slider_max: Some(3.0),
                        unit: "mm",
                        on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                            let stroke = crate::inspector::fields::mm_to_um(v);
                            match p {
                                ElementProps::Rect { stroke_um, .. } | ElementProps::Ellipse { stroke_um, .. } => {
                                    *stroke_um = stroke;
                                }
                                _ => {}
                            }
                        }),
                    }
                    if kind == "rect" {
                        NumberField {
                            id: "insp-shape-corner",
                            label: "Corner radius",
                            value: Some(um_to_mm(corner)),
                            step: 0.5,
                            min: 0.0,
                            max: 100.0,
                            slider_max: Some(10.0),
                            unit: "mm",
                            on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                                if let ElementProps::Rect { corner_radius_um, .. } = p {
                                    *corner_radius_um = crate::inspector::fields::mm_to_um(v);
                                }
                            }),
                        }
                    }
                }
                crate::inspector::fields::SegmentedField {
                    id: "insp-shape-fill",
                    label: "Fill",
                    value: fill_key(fill).to_string(),
                    options: opts(&[("none", "None"), ("black", "Black"), ("hatch", "Hatched")]),
                    on_select: move |v: String| change_props(editor, note, index, printer_dpi, false, |p| {
                        let next = fill_from(&v);
                        match p {
                            ElementProps::Rect { fill, .. } | ElementProps::Ellipse { fill, .. } => {
                                *fill = next;
                            }
                            _ => {}
                        }
                    }),
                }
            }
        }
    }
}
