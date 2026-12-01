//! Headless render of the sample label preview (the same path the editor window uses).
//! Run: cargo run -p reyin-editor-ui --example render_preview --features desktop -- <out.png>

use reyin_editor_core::{DataRecord, Editor};
use reyin_editor_ui::preview_png;
use reyin_model::label::{LabelDocument, VariableDecl, VariableKind};

fn sample_document() -> LabelDocument {
    let mut d = LabelDocument::from_json_slice(
        br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"sample",
            "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
            "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
    )
    .expect("sample label parses");
    d.variables = vec![VariableDecl {
        key: "name".into(),
        kind: VariableKind::Text { max_len: None },
        label: "Name".into(),
        required: true,
        default: None,
    }];
    d.elements = vec![
        serde_json::from_value(serde_json::json!({
            "type": "text",
            "id": "greeting",
            "text": "Hello, {{name}}",
            "frame": {"x": 1000, "y": 1000, "w": 30000, "h": 5000}
        }))
        .expect("text element parses"),
    ];
    d
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/reyin-preview".to_string());

    let mut editor = Editor::new(sample_document());

    // Startup state (empty variables): the required variable is unset, so the
    // editor window shows the "template is incomplete" message on launch.
    match editor.resolve(&DataRecord::new()) {
        Ok(_) => eprintln!("startup: resolved"),
        Err(e) => {
            eprintln!("startup: resolve error -> {e} (window shows 'template is incomplete')")
        }
    }

    // After SetVariable name="Reyin": resolution succeeds and the preview renders.
    editor
        .apply(reyin_editor_core::Command::SetVariable {
            name: "name".into(),
            value: Some(serde_json::Value::String("Reyin".into())),
        })
        .expect("set variable");
    let resolved = editor.resolve(&DataRecord::new()).expect("resolve");
    let png = preview_png(&resolved).expect("preview");
    let path = format!("{out}.resolved.png");
    std::fs::write(&path, &png).expect("write");
    eprintln!("resolved preview: {} bytes -> {path}", png.len());
}
