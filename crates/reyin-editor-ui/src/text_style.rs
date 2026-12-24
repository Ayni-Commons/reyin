//! Text size/weight/italic controls for the selected text element, plus the
//! shared style fields used by Date and Counter.

use dioxus::prelude::*;
use reyin_editor_core::text_runs::{self, AttrState, BOLD_WEIGHT, TextAttr};
use reyin_editor_core::{Command, Editor, ElementPatch, max_text_size_pt};
use reyin_model::label::{Element as LabelElement, HAlign, TextStyle};

use crate::inspector::fields::NumberField;

fn align_key(a: HAlign) -> &'static str {
    match a {
        HAlign::Left => "left",
        HAlign::Center => "center",
        HAlign::Right => "right",
        HAlign::Justify => "justify",
    }
}

fn align_from(v: &str) -> HAlign {
    match v {
        "center" => HAlign::Center,
        "right" => HAlign::Right,
        "justify" => HAlign::Justify,
        _ => HAlign::Left,
    }
}

/// The size one step up (`dir` 1) or down (-1) from `size` pt: 1 pt below 20 pt,
/// 2 pt below 48 pt, 4 pt above; kept between 1 pt and `max`.
pub(crate) fn step_size(size: f32, dir: i32, max: f32) -> f32 {
    let step = |s: f32| {
        if s < 20.0 {
            1.0
        } else if s < 48.0 {
            2.0
        } else {
            4.0
        }
    };
    let next = if dir >= 0 {
        size + step(size)
    } else {
        size - step(size - 0.001)
    };
    ((next * 10.0).round() / 10.0).clamp(1.0, max)
}

/// Parse a typed size in points: above 0 and at most `max`.
pub(crate) fn parse_size(text: &str, max: f32) -> Result<f32, String> {
    let v: f32 = text
        .trim()
        .replace(',', ".")
        .parse()
        .map_err(|_| "Type the size as a number of points, for example 12.".to_string())?;
    if !v.is_finite() || v <= 0.0 {
        return Err("The size must be more than 0 points.".into());
    }
    let v = (v * 10.0).round() / 10.0;
    if v > max {
        return Err(format!(
            "The largest size is {max:.1} points on this label."
        ));
    }
    if v <= 0.0 {
        return Err("The size must be more than 0 points.".into());
    }
    Ok(v)
}

/// Said in the Inspector when parts of the text have a style of their own.
pub(crate) const PARTS_NOTE: &str =
    "Parts of this text have their own style. A change here applies to the whole text.";

/// Turn Bold or Italic on or off for the whole text at `index`, as one undo step:
/// no part keeps a value of its own. Nothing happens (and no step is added) when
/// the whole text already is that way.
pub(crate) fn set_whole_style(
    ed: &mut Editor,
    index: usize,
    attr: TextAttr,
    on: bool,
) -> Result<(), String> {
    let Some(LabelElement::Text(mut text)) = ed.document().elements.get(index).cloned() else {
        return Ok(());
    };
    let before = text.clone();
    text_runs::set_whole(&mut text, attr, on);
    if text == before {
        return Ok(());
    }
    ed.apply(Command::UpdateElement {
        index,
        element: LabelElement::Text(text),
    })
    .map_err(|e| e.to_string())
}

/// Font size, weight and italic for the text element at `index`.
#[component]
pub(crate) fn TextStyleControls(
    mut editor: Signal<Editor>,
    index: usize,
    printer_dpi: Option<u16>,
) -> Element {
    let mut note = use_signal(String::new);
    let mut typed = use_signal(|| None::<String>);
    let (size, max, has_parts, bold, italic) = {
        let ed = editor.read();
        let max = max_text_size_pt(
            reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi).y,
        );
        match ed.document().elements.get(index) {
            // Bold is a weight of 700 or more, here as in the text tools on the
            // canvas; a part of the text can differ from the rest.
            Some(LabelElement::Text(t)) => (
                t.size_pt,
                max,
                !t.runs.is_empty(),
                text_runs::range_state(t, 0..0, TextAttr::Bold),
                text_runs::range_state(t, 0..0, TextAttr::Italic),
            ),
            _ => return rsx! {},
        }
    };
    // Always start from the element's current style, never from what was drawn at
    // render time (a typed value may have been committed a moment ago).
    let mut change = move |f: &dyn Fn(f32, u16, bool) -> (f32, u16, bool)| {
        let current = match editor.read().document().elements.get(index) {
            Some(LabelElement::Text(t)) => (t.size_pt, t.weight, t.italic),
            _ => return,
        };
        let (size_pt, weight, italic) = f(current.0, current.1, current.2);
        if (size_pt, weight, italic) == current {
            typed.set(None);
            return;
        }
        let result = editor.write().apply(Command::PatchElement {
            index,
            patch: ElementPatch::TextStyle {
                size_pt,
                weight,
                italic,
            },
        });
        note.set(result.err().map(|e| e.to_string()).unwrap_or_default());
        typed.set(None);
    };
    let mut set_whole = move |attr: TextAttr, on: bool| {
        let result = set_whole_style(&mut editor.write(), index, attr, on);
        note.set(result.err().unwrap_or_default());
    };
    rsx! {
        div { class: "text-style",
            label { class: "hint", r#for: "text-size", "Text size (points)" }
            div { class: "insp-row",
                button {
                    r#type: "button",
                    "aria-label": "Smaller text",
                    disabled: size <= 1.0,
                    onclick: move |_| change(&|s, w, i| (step_size(s, -1, max), w, i)),
                    "−"
                }
                input {
                    id: "text-size",
                    r#type: "text",
                    inputmode: "decimal",
                    value: typed().unwrap_or_else(|| format!("{size}")),
                    "aria-invalid": "{!note().is_empty()}",
                    oninput: move |e| typed.set(Some(e.value())),
                    onchange: move |e| match parse_size(&e.value(), max) {
                        Ok(v) => change(&|_, w, i| (v, w, i)),
                        Err(m) => note.set(m),
                    },
                }
                button {
                    r#type: "button",
                    "aria-label": "Larger text",
                    disabled: size >= max,
                    onclick: move |_| change(&|s, w, i| (step_size(s, 1, max), w, i)),
                    "+"
                }
            }
            div { class: "insp-row",
                label { class: "hint",
                    input {
                        r#type: "checkbox",
                        id: "text-bold",
                        class: if bold == AttrState::Mixed { "mixed" },
                        "aria-checked": if bold == AttrState::Mixed { "mixed" },
                        checked: bold == AttrState::On,
                        onchange: move |e| set_whole(TextAttr::Bold, e.checked()),
                    }
                    " Bold"
                }
                label { class: "hint",
                    input {
                        r#type: "checkbox",
                        id: "text-italic",
                        class: if italic == AttrState::Mixed { "mixed" },
                        "aria-checked": if italic == AttrState::Mixed { "mixed" },
                        checked: italic == AttrState::On,
                        onchange: move |e| set_whole(TextAttr::Italic, e.checked()),
                    }
                    " Italic"
                }
            }
            if has_parts { p { class: "field-hint", "{PARTS_NOTE}" } }
            if !note().is_empty() { p { class: "status bad", role: "alert", "{note}" } }
        }
    }
}

/// The font, size, weight and alignment of a Date or Counter style.
#[component]
pub(crate) fn StyleFields(
    style: TextStyle,
    max_pt: f32,
    on_style: Callback<TextStyle, crate::inspector::fields::CommitResult>,
) -> Element {
    let s1 = style.clone();
    let s2 = style.clone();
    let s3 = style.clone();
    let s4 = style.clone();
    let font = style.font.clone().unwrap_or_default();
    rsx! {
        crate::inspector::fields::SelectField {
            id: "insp-style-font",
            label: "Font",
            value: font.trim().to_string(),
            options: font_options(&font),
            on_select: move |v: String| {
                let mut next = s1.clone();
                next.font = Some(v.trim().to_string()).filter(|s| !s.is_empty());
                let _ = on_style.call(next);
            },
        }
        div { class: "insp-grid2",
            NumberField {
                id: "insp-style-size",
                label: "Text size",
                value: Some(f64::from(style.size_pt)),
                step: 1.0,
                min: 1.0,
                max: f64::from(max_pt),
                slider_max: Some(48.0),
                unit: "pt",
                on_value: move |v: f64| {
                    let mut next = s2.clone();
                    next.size_pt = v as f32;
                    let _ = on_style.call(next);
                },
            }
            crate::inspector::fields::SelectField {
                id: "insp-style-align",
                label: "Align",
                value: align_key(style.align).to_string(),
                options: vec![
                    ("left".to_string(), "Left".to_string()),
                    ("center".to_string(), "Centre".to_string()),
                    ("right".to_string(), "Right".to_string()),
                    ("justify".to_string(), "Justify".to_string()),
                ],
                on_select: move |v: String| {
                    let mut next = s3.clone();
                    next.align = align_from(&v);
                    let _ = on_style.call(next);
                },
            }
        }
        crate::inspector::fields::CheckField {
            id: "insp-style-bold",
            label: "Bold",
            checked: style.weight >= BOLD_WEIGHT,
            on_toggle: move |c: bool| {
                let mut next = s4.clone();
                next.weight = if c { 700 } else { 400 };
                let _ = on_style.call(next);
            },
        }
        p { class: "field-hint", "Date and counter text use the system font stack; there is no web font download." }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_and_italic_checkboxes_keep_their_own_size_inside_an_edit_row() {
        let css = include_str!("styles/inspector.css");
        // `.edit input` stretches every input to 120 px or more; a checkbox must opt out.
        assert!(css.contains(".edit input { flex:1; min-width:120px; }"));
        assert!(css.contains(
            ".edit input[type=checkbox], .edit input[type=radio] { flex:none; min-width:0; }"
        ));
    }

    #[test]
    fn steps_grow_with_the_size() {
        assert_eq!(step_size(10.0, 1, 700.0), 11.0);
        assert_eq!(step_size(10.0, -1, 700.0), 9.0);
        assert_eq!(step_size(20.0, 1, 700.0), 22.0);
        assert_eq!(step_size(20.0, -1, 700.0), 19.0);
        assert_eq!(step_size(48.0, 1, 700.0), 52.0);
        assert_eq!(step_size(48.0, -1, 700.0), 46.0);
        assert_eq!(step_size(10.5, 1, 700.0), 11.5);
        assert_eq!(step_size(1.0, -1, 700.0), 1.0);
        assert_eq!(step_size(699.0, 1, 700.0), 700.0);
    }

    #[test]
    fn typed_sizes_are_checked() {
        assert_eq!(parse_size(" 12 ", 720.0), Ok(12.0));
        assert_eq!(parse_size("7,5", 720.0), Ok(7.5));
        assert_eq!(parse_size("12.34", 720.0), Ok(12.3));
        assert!(parse_size("0", 720.0).is_err());
        assert!(parse_size("-3", 720.0).is_err());
        assert!(parse_size("abc", 720.0).is_err());
        assert!(parse_size("NaN", 720.0).is_err());
        assert!(parse_size("inf", 720.0).is_err());
        assert!(parse_size("721", 720.0).is_err());
        assert_eq!(parse_size("720", 720.0), Ok(720.0));
    }

    /// The style controls as HTML for one text element (given as JSON).
    fn controls_html(text: serde_json::Value) -> String {
        #[component]
        fn Host(text: serde_json::Value) -> Element {
            let editor = use_signal(|| one_text(text.clone()));
            rsx! { TextStyleControls { editor, index: 0, printer_dpi: None } }
        }
        let mut dom = VirtualDom::new_with_props(Host, HostProps { text });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    fn one_text(text: serde_json::Value) -> Editor {
        let mut doc = crate::test_label_document(50_000, 30_000);
        doc.elements.clear();
        doc.elements
            .push(serde_json::from_value(text).expect("a text element"));
        doc.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        Editor::new(doc)
    }

    /// The opening tag of the checkbox with this id.
    fn checkbox<'a>(html: &'a str, id: &str) -> &'a str {
        let at = html
            .find(&format!("id=\"{id}\""))
            .unwrap_or_else(|| panic!("no {id} in {html}"));
        let start = html[..at].rfind("<input").expect("an input");
        &html[start..at + html[at..].find('>').expect("the tag ends")]
    }

    fn frame() -> serde_json::Value {
        serde_json::json!({"x": 1000, "y": 1000, "w": 30000, "h": 9000})
    }

    #[test]
    fn a_partly_formatted_text_is_said_and_shown_as_mixed() {
        // "world" is bold and "Hello" is italic.
        let html = controls_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": frame(), "text": "Hello world",
            "runs": [{"start": 0, "len": 5, "italic": true}, {"start": 6, "len": 5, "weight": 700}]
        }));
        assert!(html.contains(PARTS_NOTE), "{html}");
        for id in ["text-bold", "text-italic"] {
            let tag = checkbox(&html, id);
            assert!(tag.contains("aria-checked=\"mixed\""), "{tag}");
            assert!(tag.contains("class=\"mixed\""), "{tag}");
            assert!(
                !tag.contains("checked=true") && !tag.contains(" checked "),
                "{tag}"
            );
        }
        // One part only: the other control is plainly off.
        let html = controls_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": frame(), "text": "Hello world",
            "runs": [{"start": 6, "len": 5, "weight": 700}]
        }));
        assert!(html.contains(PARTS_NOTE));
        assert!(checkbox(&html, "text-bold").contains("aria-checked=\"mixed\""));
        assert!(!checkbox(&html, "text-italic").contains("mixed"));
        // A text in one style: no note, no mixed state.
        let html = controls_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": frame(), "text": "Hello", "weight": 700
        }));
        assert!(!html.contains(PARTS_NOTE), "{html}");
        assert!(!html.contains("mixed"), "{html}");
        let bold = checkbox(&html, "text-bold").to_string();
        // Semibold is not Bold, here as in the text tools on the canvas.
        let html = controls_html(serde_json::json!({
            "type": "text", "id": "t1", "frame": frame(), "text": "Hello", "weight": 600
        }));
        assert_ne!(
            checkbox(&html, "text-bold"),
            bold,
            "700 is checked, 600 is not"
        );
        assert!(
            !checkbox(&html, "text-bold").contains("checked=true"),
            "{html}"
        );
        assert!(bold.contains("checked"), "{bold}");
    }

    #[test]
    fn bold_and_italic_in_the_inspector_set_the_whole_text() {
        // The element is bold and "Hello" is regular and italic.
        let mut ed = one_text(serde_json::json!({
            "type": "text", "id": "t1", "frame": frame(), "text": "Hello world", "weight": 700,
            "runs": [{"start": 0, "len": 5, "weight": 400, "italic": true}]
        }));
        let text = |ed: &Editor| match &ed.document().elements[0] {
            LabelElement::Text(t) => t.clone(),
            _ => panic!("text"),
        };
        // Bold on: the element was bold already, yet the regular part must go.
        set_whole_style(&mut ed, 0, TextAttr::Bold, true).expect("bold");
        let now = text(&ed);
        assert_eq!(now.weight, 700);
        assert!(
            now.runs.iter().all(|run| run.weight.is_none()),
            "{:?}",
            now.runs
        );
        assert_eq!(now.runs.len(), 1, "the italic part stays");
        set_whole_style(&mut ed, 0, TextAttr::Italic, false).expect("italic");
        assert!(text(&ed).runs.is_empty());
        assert!(ed.document().validate().is_empty());
        // Already that way: no undo step.
        set_whole_style(&mut ed, 0, TextAttr::Italic, false).expect("nothing");
        assert!(ed.undo().is_some());
        assert!(ed.undo().is_some());
        assert!(ed.undo().is_none(), "two changes, two steps");
        assert_eq!(text(&ed).runs.len(), 1);
    }

    #[test]
    fn the_style_fields_mount() {
        fn app() -> Element {
            let mut style = use_signal(TextStyle::default);
            rsx! {
                StyleFields { style: style(), max_pt: 720.0, on_style: move |s: TextStyle| { style.set(s); Ok(()) } }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}

/// The font families the label renderer has (it draws with its own bundled fonts,
/// never the computer's): the choices of every font list. A label that names another
/// family keeps it, marked as not available, because it prints in the default font.
pub(crate) fn font_options(current: &str) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = [
        ("", "Inter (default)"),
        ("Noto Sans Mono", "Noto Sans Mono (fixed width)"),
        ("Noto Sans SC", "Noto Sans SC (Chinese, Japanese)"),
        ("Noto Sans Arabic", "Noto Sans Arabic"),
    ]
    .iter()
    .map(|(value, name)| ((*value).to_string(), (*name).to_string()))
    .collect();
    let current = current.trim();
    let known = current.is_empty()
        || current.eq_ignore_ascii_case("Inter")
        || options
            .iter()
            .any(|(value, _)| value.eq_ignore_ascii_case(current));
    if current.eq_ignore_ascii_case("Inter") {
        // A label may name the default family outright: show it as itself.
        options.insert(1, (current.to_string(), "Inter".to_string()));
    } else if !known {
        options.push((current.to_string(), format!("{current} (prints as Inter)")));
    } else if let Some(option) = options
        .iter_mut()
        .find(|(value, _)| !value.is_empty() && value.eq_ignore_ascii_case(current))
    {
        // Keep the label's own spelling as the value, so the list selects it.
        option.0 = current.to_string();
    }
    options
}

#[cfg(test)]
mod font_option_tests {
    use super::font_options;

    #[test]
    fn the_font_list_names_the_bundled_families_and_keeps_an_unknown_one() {
        let plain = font_options("");
        assert_eq!(plain.len(), 4);
        assert_eq!(plain[0].0, "");
        assert_eq!(font_options("Noto Sans Mono").len(), 4);
        // A bundled family in another spelling is selected, not marked.
        let spelled = font_options(" noto sans sc ");
        assert_eq!(spelled.len(), 4);
        assert!(spelled.iter().any(|(value, _)| value == "noto sans sc"));
        // The default family named outright is not called unavailable.
        let inter = font_options("Inter");
        assert!(inter.iter().all(|(_, name)| !name.contains("prints as")));
        let other = font_options("Arial");
        assert_eq!(other.len(), 5);
        assert_eq!(other[4].1, "Arial (prints as Inter)");
    }
}
