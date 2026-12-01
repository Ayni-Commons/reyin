#![no_main]

//! Fuzz the template pipeline: arbitrary text in a template's fields is checked and
//! resolved against arbitrary records. Exercises the expression parser, evaluator,
//! limits and the variable-kind coercions.

use libfuzzer_sys::fuzz_target;
use reyin_model::label::LabelDocument;
use reyin_templates::{Engine, Record, RenderContext, builtin};

fn template_with(text: &str) -> Option<LabelDocument> {
    let mut tpl = builtin::get("builtin:shipping-4x6")?;
    // Replace every text field with the fuzzed string.
    fn rewrite(els: &mut [reyin_model::label::Element], text: &str) {
        for el in els.iter_mut() {
            match el {
                reyin_model::label::Element::Text(t) => t.text = text.to_string(),
                reyin_model::label::Element::Barcode(b) => b.data = text.to_string(),
                reyin_model::label::Element::Group(g) => rewrite(&mut g.children, text),
                reyin_model::label::Element::Table(t) => {
                    for row in &mut t.rows {
                        for cell in row {
                            cell.text = text.to_string();
                        }
                    }
                }
                _ => {}
            }
        }
    }
    rewrite(&mut tpl.elements, text);
    Some(tpl)
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if text.len() > 100_000 {
        return;
    }
    let Some(tpl) = template_with(text) else {
        return;
    };
    let engine = Engine::new();
    let _ = engine.check(&tpl);

    let mut ctx = RenderContext::fixed();
    let mut record = Record::new();
    record.insert(
        "recipient".into(),
        serde_json::Value::String(text.to_string()),
    );
    record.insert(
        "order_no".into(),
        serde_json::Value::String(text.to_string()),
    );
    record.insert("note".into(), serde_json::Value::String(text.to_string()));
    let _ = engine.resolve(&tpl, std::slice::from_ref(&record), &mut ctx);
});
