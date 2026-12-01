//! Printer selection and print call (desktop only, via the fake print path).

use dioxus::prelude::*;
use reyin_editor_core::{DataRecord, Editor};

/// The printer selection + print panel.
#[component]
pub fn PrintPanel(mut editor: Signal<Editor>) -> Element {
    let printers = reyin_fake::list_fake_printers();
    let mut selected = use_signal(|| 0usize);
    let mut status = use_signal(String::new);

    rsx! {
        div { class: "print-panel",
            h2 { "Print" }
            select {
                onchange: move |e| { if let Ok(i) = e.value().parse::<usize>() { selected.set(i); } },
                for (i, name) in printers.iter().enumerate() {
                    option { value: "{i}", "{name}" }
                }
            }
            button {
                onclick: move |_| {
                    let name = printers.get(selected()).cloned().unwrap_or_default();
                    let ed = editor.read();
                    let result = match ed.resolve(&DataRecord::new()).ok().and_then(|r| crate::preview_png(&r).ok()) {
                        Some(png) => reyin_fake::print_to_fake_device(&png, &name).map(|s| format!("{s:?}")).map_err(|e| e.to_string()),
                        None => Err("resolve/render failed".to_string()),
                    };
                    status.set(match result { Ok(s) => format!("Printed to {name}: {s}"), Err(e) => format!("Print failed: {e}") });
                },
                "Print"
            }
            if !status().is_empty() {
                p { "{status}" }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use reyin_editor_core::{Command, ElementPatch};
    use reyin_model::label::LabelDocument;

    fn sample() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"flow",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
        )
        .expect("sample")
    }

    #[test]
    fn editor_flow_draws_resolves_and_prints() {
        let mut ed = Editor::new(sample());
        let el = serde_json::from_value(serde_json::json!({
            "type": "text", "id": "e1", "text": "Hello",
            "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
        }))
        .expect("element");
        ed.apply(Command::AddElement {
            element: el,
            index: 0,
        })
        .expect("add");
        ed.apply(Command::PatchElement {
            index: 0,
            patch: ElementPatch::Text {
                text: "Reyin".into(),
            },
        })
        .expect("edit");
        let resolved = ed.resolve(&DataRecord::new()).expect("resolve");
        let png = crate::preview_png(&resolved).expect("preview");
        let state = reyin_fake::print_to_fake_device(&png, "Zebra ZD421").expect("print");
        assert_eq!(format!("{state:?}"), "Completed");
    }
}
