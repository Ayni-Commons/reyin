//! Date and counter fields: format/offset or start/step/pad/prefix/suffix,
//! plus the shared text style fields.

use dioxus::prelude::*;
use reyin_editor_core::{Editor, ElementProps, max_text_size_pt};
use reyin_model::label::{Element as LabelElement, TextStyle};

use crate::fold::Fold;
use crate::inspector::fields::{NumberField, ValueField};
use crate::inspector::refusal;
use crate::props_panel::{change_props, try_change_props};
use crate::text_style::StyleFields;

/// Check a typed counter step: zero is refused with a plain reason.
pub(crate) fn counter_step(value: f64) -> Result<i64, String> {
    let step = value.round() as i64;
    if step == 0 {
        Err("the counter step cannot be 0".to_string())
    } else {
        Ok(step)
    }
}

fn max_pt(editor: &Editor, printer_dpi: Option<u16>) -> f32 {
    max_text_size_pt(reyin_editor_core::effective_dpi(editor.document().media.dpi, printer_dpi).y)
}

/// The date patterns offered as one-tap presets (Unicode TR35).
pub(crate) const DATE_PRESETS: &[(&str, &str)] = &[
    ("dd/MM/yyyy", "DD/MM/YYYY"),
    ("MM/dd/yyyy", "MM/DD/YYYY"),
    ("yyyy-MM-dd", "YYYY-MM-DD"),
    ("d MMM yyyy", "D MMM YYYY"),
];

/// The text a Date or Counter element resolves to in the editor preview, or the
/// reason it cannot be resolved. A Date element resolves with today's date in this
/// machine's time zone (or its own time zone when one is set).
pub(crate) fn resolved_example(
    editor: &Editor,
    index: usize,
    printer_dpi: Option<u16>,
) -> Result<String, String> {
    let id = editor
        .document()
        .elements
        .get(index)
        .map(|e| e.common().id.clone())
        .ok_or_else(|| "no element".to_string())?;
    let (resolved, _) = crate::resolve_for_view(editor, printer_dpi)?;
    resolved
        .elements
        .iter()
        .find_map(|e| match e {
            LabelElement::Text(t) if t.common.id == id => Some(t.text.clone()),
            _ => None,
        })
        .ok_or_else(|| "this element has no example".to_string())
}

/// The first `n` labels a counter prints: `prefix`, padded number, `suffix`.
pub(crate) fn counter_examples(
    start: i64,
    step: i64,
    pad: u8,
    prefix: &str,
    suffix: &str,
    n: usize,
) -> Vec<String> {
    (0..n as i64)
        .map(|i| {
            let value = start.saturating_add(step.saturating_mul(i));
            let width = usize::from(pad);
            let digits = value.unsigned_abs().to_string();
            let sign = if value < 0 { "-" } else { "" };
            let zeros = width.saturating_sub(digits.len() + sign.len());
            format!("{prefix}{sign}{}{digits}{suffix}", "0".repeat(zeros))
        })
        .collect()
}

/// Date content and style for the element at `index`.
#[component]
pub(crate) fn DateSettings(
    editor: Signal<Editor>,
    index: usize,
    note: Signal<String>,
    printer_dpi: Option<u16>,
) -> Element {
    let (format, offset, timezone, style, max) = {
        let ed = editor.read();
        match ed.document().elements.get(index) {
            Some(LabelElement::Date(d)) => (
                d.format.clone(),
                d.offset.clone().unwrap_or_default(),
                d.timezone.clone().unwrap_or_default(),
                d.style.clone(),
                max_pt(&ed, printer_dpi),
            ),
            _ => return rsx! {},
        }
    };
    let example = resolved_example(&editor.read(), index, printer_dpi);
    rsx! {
        Fold { id: "insp-date", title: "Date", class: "edit",
            ValueField {
                id: "insp-date-format",
                label: "Date format",
                value: format,
                placeholder: "dd/MM/yyyy",
                hint: "The label prints today's date in this format.",
                on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                    if let ElementProps::Date { format, .. } = p { *format = value.trim().to_string() }
                }).map_err(refusal),
            }
            div { class: "insp-chips", role: "group", "aria-label": "Format presets",
                for (pattern, name) in DATE_PRESETS.iter().copied() {
                    button {
                        key: "{pattern}",
                        r#type: "button",
                        class: "chip",
                        disabled: crate::inspector::fields::read_only(),
                        onclick: move |_| {
                            let result = try_change_props(editor, index, printer_dpi, false, |p| {
                                if let ElementProps::Date { format, .. } = p { *format = pattern.to_string() }
                            });
                            let mut note = note;
                            match result {
                                Ok(()) => note.set(String::new()),
                                Err(e) => note.set(refusal(e)),
                            }
                        },
                        "{name}"
                    }
                }
            }
            match example {
                Ok(text) => rsx! {
                    div { id: "insp-date-example", class: "insp-preview", "aria-label": "Example", "{text}" }
                    p { class: "field-hint", "Example with today's date in this computer's time zone, unless the element sets one." }
                },
                Err(msg) => rsx! { p { id: "insp-date-example", class: "field-hint error", role: "alert", "{msg}" } },
            }
            ValueField {
                id: "insp-date-offset",
                label: "Add or subtract",
                value: offset,
                placeholder: "+7d",
                hint: "Empty means today; +7d is a week from now, -1d is yesterday. For use-by dates.",
                on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                    if let ElementProps::Date { offset, .. } = p {
                        *offset = Some(value.trim().to_string()).filter(|s| !s.is_empty());
                    }
                }).map_err(refusal),
            }
            ValueField {
                id: "insp-date-timezone",
                label: "Time zone",
                value: timezone,
                placeholder: "Europe/Lisbon",
                hint: "Empty uses this computer's zone. Type an IANA name such as Europe/Lisbon or America/Sao_Paulo.",
                on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                    if let ElementProps::Date { timezone, .. } = p {
                        *timezone = Some(value.trim().to_string()).filter(|s| !s.is_empty());
                    }
                }).map_err(refusal),
            }
        }
        Fold { id: "insp-date-style", title: "Font", class: "edit",
            StyleFields { style, max_pt: max, on_style: move |s: TextStyle| try_change_props(editor, index, printer_dpi, false, |p| {
                if let ElementProps::Date { style, .. } = p { *style = s.clone() }
            }).map_err(refusal) }
        }
    }
}

/// Counter content and style for the element at `index`.
#[component]
pub(crate) fn CounterSettings(
    editor: Signal<Editor>,
    index: usize,
    mut note: Signal<String>,
    printer_dpi: Option<u16>,
) -> Element {
    let (name, start, step, pad, prefix, suffix, style, max) = {
        let ed = editor.read();
        match ed.document().elements.get(index) {
            Some(LabelElement::Counter(c)) => (
                c.name.clone(),
                c.start,
                c.step,
                c.pad,
                c.prefix.clone(),
                c.suffix.clone(),
                c.style.clone(),
                max_pt(&ed, printer_dpi),
            ),
            _ => return rsx! {},
        }
    };
    let examples = counter_examples(start, step, pad, &prefix, &suffix, 3).join("   ");
    rsx! {
        Fold { id: "insp-counter", title: "Number", class: "edit",
            div { class: "insp-grid2",
                NumberField {
                    id: "insp-counter-start",
                    label: "Start at",
                    value: Some(start as f64),
                    step: 1.0,
                    min: -1.0e9,
                    max: 1.0e9,
                    on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                        if let ElementProps::Counter { start, .. } = p { *start = v.round() as i64 }
                    }),
                }
                NumberField {
                    id: "insp-counter-step",
                    label: "Step",
                    value: Some(step as f64),
                    step: 1.0,
                    min: -1.0e6,
                    max: 1.0e6,
                    hint: "Cannot be 0.",
                    on_value: move |v: f64| match counter_step(v) {
                        Ok(step) => change_props(editor, note, index, printer_dpi, false, |p| {
                            if let ElementProps::Counter { step: current, .. } = p {
                                *current = step;
                            }
                        }),
                        Err(message) => note.set(refusal(message)),
                    },
                }
                NumberField {
                    id: "insp-counter-pad",
                    label: "Digits",
                    value: Some(f64::from(pad)),
                    step: 1.0,
                    min: 0.0,
                    max: 20.0,
                    hint: "Zero padding; at most 20.",
                    on_value: move |v: f64| change_props(editor, note, index, printer_dpi, false, |p| {
                        if let ElementProps::Counter { pad, .. } = p { *pad = v.round() as u8 }
                    }),
                }
            }
            div { class: "insp-grid2",
                ValueField {
                    id: "insp-counter-prefix",
                    label: "Text before",
                    value: prefix,
                    on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                        if let ElementProps::Counter { prefix, .. } = p { *prefix = value }
                    }).map_err(refusal),
                }
                ValueField {
                    id: "insp-counter-suffix",
                    label: "Text after",
                    value: suffix,
                    on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                        if let ElementProps::Counter { suffix, .. } = p { *suffix = value }
                    }).map_err(refusal),
                }
            }
            div { id: "insp-counter-example", class: "insp-preview", "aria-label": "First labels", "{examples}" }
            ValueField {
                id: "insp-counter-name",
                label: "Counter name",
                value: name,
                placeholder: "counter",
                hint: "Elements with the same name share one count.",
                on_commit: move |value: String| try_change_props(editor, index, printer_dpi, false, |p| {
                    if let ElementProps::Counter { name, .. } = p { *name = value.trim().to_string() }
                }).map_err(refusal),
            }
        }
        Fold { id: "insp-counter-style", title: "Font", class: "edit",
            StyleFields { style, max_pt: max, on_style: move |s: TextStyle| try_change_props(editor, index, printer_dpi, false, |p| {
                if let ElementProps::Counter { style, .. } = p { *style = s.clone() }
            }).map_err(refusal) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn counter_steps_of_zero_are_refused() {
        assert_eq!(counter_step(2.0), Ok(2));
        assert!(counter_step(0.0).is_err());
    }

    #[test]
    fn a_chosen_time_zone_wins_over_this_computers_zone() {
        let mut document = crate::test_label_document(50_000, 30_000);
        document.elements = vec![
            serde_json::from_value(serde_json::json!({
                "type": "date", "id": "day", "format": "HH",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 5000}
            }))
            .expect("date element"),
        ];
        let mut editor = Editor::new(document).with_date_clock(reyin_editor_core::DateClock::utc(
            datetime!(2026-03-04 12:00:00 UTC),
        ));
        assert_eq!(
            resolved_example(&editor, 0, None).expect("resolves"),
            "12",
            "the computer's zone (pinned to UTC here)"
        );
        // The Inspector's field writes the element's own IANA zone.
        crate::props_panel::try_change_props_ed(&mut editor, 0, None, false, |p| {
            if let ElementProps::Date { timezone, .. } = p {
                *timezone = Some("Pacific/Kiritimati".into());
            }
        })
        .expect("set the zone");
        assert_eq!(
            resolved_example(&editor, 0, None).expect("resolves"),
            "02",
            "UTC+14 makes it the next day"
        );
        let saved = serde_json::to_value(editor.document()).expect("the label serialises");
        assert_eq!(
            saved["elements"][0]["timezone"], "Pacific/Kiritimati",
            "the chosen zone is saved with the document"
        );
        // One undo step covers the field.
        editor.undo().expect("undo the zone");
        assert_eq!(
            resolved_example(&editor, 0, None).expect("resolves"),
            "12",
            "undo goes back to this computer's zone"
        );
        editor.redo().expect("redo the zone");
        // Clearing the field goes back to this computer's zone.
        crate::props_panel::try_change_props_ed(&mut editor, 0, None, false, |p| {
            if let ElementProps::Date { timezone, .. } = p {
                *timezone = None;
            }
        })
        .expect("clear the zone");
        assert_eq!(
            resolved_example(&editor, 0, None).expect("resolves"),
            "12",
            "an empty field follows this computer"
        );
    }

    #[test]
    fn an_unknown_iana_time_zone_is_refused() {
        let mut editor = Editor::new(crate::test_label_document(50_000, 30_000));
        let index = crate::palette::add(&mut editor, crate::palette::Kind::Date).expect("date");
        let error = crate::props_panel::try_change_props_ed(&mut editor, index, None, false, |p| {
            if let ElementProps::Date { timezone, .. } = p {
                *timezone = Some("Mars/Olympus".into());
            }
        })
        .expect_err("not an IANA name");
        assert!(
            error.contains("IANA name"),
            "the refusal names the rule: {error}"
        );
        let LabelElement::Date(kept) = &editor.document().elements[index] else {
            panic!("a date element")
        };
        assert_eq!(kept.timezone, None, "the element kept its zone");
    }
}
