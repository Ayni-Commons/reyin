//! The toolbar entry for the whole label's properties.

use dioxus::prelude::*;
use reyin_editor_core::Editor;

const TRIGGER_ID: &str = "label-properties-trigger";
pub(crate) static OPEN: GlobalSignal<bool> = Signal::global(|| false);

pub(crate) fn open() {
    crate::paper_picker::close();
    *OPEN.write() = true;
    crate::library_panel::focus_after_render(TRIGGER_ID);
}

pub(crate) fn close() {
    *OPEN.write() = false;
}

fn dismiss() {
    close();
    crate::library_panel::focus_after_render(TRIGGER_ID);
}

/// A size in millimetres for the button: whole numbers stay whole, a fraction
/// keeps one decimal (a label may be 40.5 mm wide).
pub(crate) fn mm_text(value: f64) -> String {
    if (value.fract()).abs() < 0.05 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// The words on the Label button: the current size (or its width alone when the
/// length is automatic) and the resolution in use. This is the readable copy the
/// old rail flyout lacked.
pub(crate) fn label_summary(width_mm: f64, length_mm: Option<f64>, dpi: u16) -> String {
    match length_mm {
        Some(length) => format!("{} × {} mm · {dpi} dpi", mm_text(width_mm), mm_text(length)),
        None => format!("{} mm wide · {dpi} dpi", mm_text(width_mm)),
    }
}

/// The accessible name of the button, spelling out the size and resolution.
pub(crate) fn label_aria(width_mm: f64, length_mm: Option<f64>, dpi: u16) -> String {
    match length_mm {
        Some(length) => format!(
            "Label properties. Size: {} by {} millimetres. Resolution: {dpi} dpi",
            mm_text(width_mm),
            mm_text(length)
        ),
        None => format!(
            "Label properties. Size: {} millimetres wide, length automatic. Resolution: {dpi} dpi",
            mm_text(width_mm)
        ),
    }
}

/// The toolbar button and its size/resolution flyout.
#[component]
pub(crate) fn LabelButton(editor: Signal<Editor>, selected: Signal<Option<usize>>) -> Element {
    let printer_dpi = use_context::<crate::PrinterDpi>().0;
    let (width_mm, length_mm, dpi) = {
        let ed = editor.read();
        let size = &ed.document().media.size;
        (
            f64::from(size.width.0) / 1_000.0,
            size.length.map(|l| f64::from(l.0) / 1_000.0),
            reyin_editor_core::effective_dpi(ed.document().media.dpi, printer_dpi()).x,
        )
    };
    let summary = label_summary(width_mm, length_mm, dpi);
    let aria = label_aria(width_mm, length_mm, dpi);
    rsx! {
        div {
            class: "label-menu",
            onkeydown: move |e| {
                if OPEN() && e.key() == Key::Escape {
                    e.stop_propagation();
                    dismiss();
                }
            },
            button {
                id: "{TRIGGER_ID}",
                class: "label-button",
                r#type: "button",
                title: "Label properties",
                "aria-label": "{aria}",
                "aria-expanded": "{OPEN()}",
                "aria-controls": "label-properties",
                onclick: move |_| {
                    if OPEN() { close(); } else { open(); }
                },
                span { class: "label-button-caption", "Label" }
                span { class: "label-button-text", "{summary}" }
            }
            div { id: "label-properties", class: "label-menu-body", hidden: !OPEN(), role: "group", "aria-labelledby": "label-properties-title",
                h2 { id: "label-properties-title", "Label properties" }
                crate::LabelSettings { editor, selected }
                div { class: "label-menu-foot",
                    button {
                        r#type: "button",
                        class: "secondary",
                        onclick: move |_| dismiss(),
                        "Done"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_shows_the_size_and_resolution_readably() {
        assert_eq!(label_summary(40.0, Some(30.0), 203), "40 × 30 mm · 203 dpi");
        assert_eq!(
            label_summary(40.5, Some(30.0), 300),
            "40.5 × 30 mm · 300 dpi"
        );
        assert_eq!(
            label_summary(62.0, None, 203),
            "62 mm wide · 203 dpi",
            "an automatic length says so instead of reporting 0 mm"
        );
        assert_eq!(mm_text(50.0), "50");
        assert_eq!(mm_text(50.04), "50");
        assert_eq!(mm_text(50.1), "50.1");
    }

    #[test]
    fn the_accessible_name_spells_out_the_numbers() {
        let name = label_aria(40.0, Some(30.0), 203);
        assert!(name.contains("40 by 30 millimetres"), "{name}");
        assert!(name.contains("203 dpi"), "{name}");
        let automatic = label_aria(62.0, None, 300);
        assert!(automatic.contains("length automatic"), "{automatic}");
    }

    /// On a phone the panel is anchored to the toolbar and stretched between its edges: anchored
    /// to its button, a 340 px panel ran past the right edge of a 412 px screen.
    #[test]
    fn on_a_phone_the_label_panel_takes_the_toolbar_width_not_its_buttons_edge() {
        let css = include_str!("styles/workspace.css");
        let phone = r#":root:is([data-layout="narrow"],[data-layout="compact"])"#;
        // The last phone rule for the selector wins, as it does in the style sheet.
        let rule = |selector: &str| {
            let at = css
                .rfind(&format!("{phone} {selector} {{"))
                .unwrap_or_else(|| panic!("no phone rule for {selector}"));
            &css[at..at + css[at..].find('}').expect("closed rule")]
        };
        assert!(rule(".canvas-toolbar").contains("position:relative"));
        assert!(rule(".label-menu").contains("position:static"));
        let body = rule(".label-menu-body");
        // Under its own button, and no taller than the screen at any Interface scale.
        for needed in [
            "left:",
            "right:",
            "width:auto",
            "max-width:none",
            "top:auto",
            "max-height:calc(100dvh / var(--ui-scale)",
        ] {
            assert!(body.contains(needed), "{needed}: {body}");
        }
        assert!(!body.contains("right:auto"), "{body}");
        // The paper panel shares both rules.
        for shared in [".paper-menu,", ".paper-menu-body,"] {
            assert!(css.contains(&format!("{phone} {shared}")), "{shared}");
        }
    }

    #[test]
    fn the_label_menu_mounts_with_the_size_and_dpi_fields() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            rsx! { LabelButton { editor, selected } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("aria-expanded=\"false\""),
            "the flyout starts closed: {html}"
        );
        for needed in [
            "label-menu",
            "label-button",
            "50 × 30 mm",
            "label-width",
            "label-dpi",
            "insp-label-name",
            "label-stock-kind",
            "label-saved-state",
        ] {
            assert!(html.contains(needed), "missing {needed}: {html}");
        }
    }

    #[test]
    fn opening_label_or_paper_properties_closes_its_neighbour() {
        fn app() -> Element {
            let editor = use_signal(|| Editor::new(crate::test_label_document(50_000, 30_000)));
            let selected = use_signal(|| None::<usize>);
            let dpi = use_signal(|| None::<u16>);
            use_context_provider(move || crate::PrinterDpi(dpi));
            rsx! {
                LabelButton { editor, selected }
                crate::paper_picker::PaperButton { editor }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let expanded = |dom: &VirtualDom, id: &str| {
            let html = dioxus_ssr::render(dom);
            let button = html.split_once(&format!("id=\"{id}\"")).expect("trigger").1;
            button
                .split_once('>')
                .expect("button attributes")
                .0
                .contains("aria-expanded=\"true\"")
        };
        dom.in_scope(ScopeId::ROOT, open);
        dom.render_immediate_to_vec();
        assert!(expanded(&dom, "label-properties-trigger"));
        assert!(!expanded(&dom, "paper-preview-trigger"));
        dom.in_scope(ScopeId::ROOT, crate::paper_picker::open_picker);
        dom.render_immediate_to_vec();
        assert!(!expanded(&dom, "label-properties-trigger"));
        assert!(expanded(&dom, "paper-preview-trigger"));
    }
}
