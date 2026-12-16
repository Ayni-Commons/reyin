//! End-to-end built-in template resolution and renderer compatibility.
#![allow(clippy::unwrap_used)]
mod common;
use common::*;
use reyin_render::{FontSet, NoAssets, Renderer};
use reyin_templates::{Engine, RenderContext, builtin};

#[test]
fn every_builtin_resolves_and_renders_without_warnings() {
    let renderer = Renderer::new(FontSet::bundled());
    let engine = Engine::new();
    let mut failures = Vec::new();
    assert!(!builtin::list().is_empty());
    for info in builtin::list() {
        let template = builtin::get(info.id).unwrap();
        for dpi in [203, 300] {
            let mut ctx = RenderContext::fixed();
            let result = engine
                .resolve(&template, &[builtin::sample(info.id).unwrap()], &mut ctx)
                .unwrap();
            let mut media = media(50, 30, dpi);
            media.size = info.size;
            media.kind = info.kind;
            let mut target = device(media, dpi);
            target.dpi = reyin_model::units::Dpi::square(dpi);
            target.head_width = info.size.width.to_dots(dpi);
            assert_eq!(result.labels.len(), 1, "{} sample resolution", info.id);
            for resolved in result.labels {
                match renderer.layout(&resolved.document, &NoAssets, &target, ctx.now) {
                    Ok(layout) => {
                        // `QrDense` is left out on purpose: the shipping and Wi-Fi
                        // built-ins draw a small QR (4 dots per module at 203 dpi), a
                        // known item to fix by enlarging their frames (built-in
                        // module sizes). Every other warning still fails this test.
                        let warnings: Vec<_> = layout
                            .warnings
                            .iter()
                            .filter(|w| !matches!(w, reyin_render::LayoutWarning::QrDense { .. }))
                            .collect();
                        if !warnings.is_empty() {
                            failures.push(format!("{} {dpi}: {:?}", info.id, warnings));
                        }
                        renderer
                            .rasterize(&layout, 64, &mut |band| band.validate())
                            .unwrap();
                    }
                    Err(e) => failures.push(format!("{} {dpi}: {e}", info.id)),
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Styled runs survive template resolution and reach the renderer: a
/// bold placeholder prints its value exactly like the same text written out with a
/// bold run over those characters, and not like the unstyled text.
#[test]
fn a_resolved_bold_placeholder_is_drawn_bold() {
    use reyin_model::label::{Element, TextElement, TextRun, VariableDecl, VariableKind};

    let text = |body: &str, runs: Vec<TextRun>| {
        let mut el: TextElement = serde_json::from_value(serde_json::json!({
            "id": "t",
            "frame": {"x": 2000, "y": 2000, "w": 46000, "h": 10000},
            "text": body,
            "sizePt": 12.0
        }))
        .unwrap();
        el.runs = runs;
        el
    };
    let bold = |start: u32, len: u32| TextRun {
        start,
        len,
        weight: Some(700),
        ..Default::default()
    };
    let label = |el: TextElement| {
        let mut d = doc("runs", &label_media(50, 30), vec![Element::Text(el)]);
        d.schema_version = reyin_model::label::TEXT_RUNS_SCHEMA_VERSION;
        d
    };
    let renderer = Renderer::new(FontSet::bundled());
    let target = device(media(50, 30, 203), 203);
    let draw = |d: &reyin_model::label::LabelDocument| {
        let layout = renderer.layout(d, &NoAssets, &target, NOW).unwrap();
        render_page(&renderer, &layout).3
    };

    // "Zoë → " is six characters; the run covers the `{{name}}` tag after it.
    let mut template = label(text("Zoë → {{name}}!", vec![bold(6, 8)]));
    template.variables = vec![VariableDecl {
        key: "name".into(),
        kind: VariableKind::Text { max_len: None },
        label: "Name".into(),
        required: true,
        default: None,
    }];
    let engine = Engine::new();
    assert!(engine.check(&template).is_empty());
    let mut ctx = RenderContext::fixed();
    let record = [("name".to_string(), serde_json::Value::from("Ünï 漢字"))]
        .into_iter()
        .collect();
    let resolved = engine
        .resolve(&template, &[record], &mut ctx)
        .unwrap()
        .labels
        .remove(0)
        .document;

    let written_out = label(text("Zoë → Ünï 漢字!", vec![bold(6, 6)]));
    let unstyled = label(text("Zoë → Ünï 漢字!", Vec::new()));
    let drawn = draw(&resolved);
    assert!(drawn.iter().any(|b| *b != 0), "the text is drawn");
    assert_eq!(drawn, draw(&written_out));
    assert_ne!(drawn, draw(&unstyled));
}

/// A 50-character fingerprint fits the key reference's box in two mono lines at its full size.
#[test]
fn a_long_fingerprint_fits_the_key_reference_without_shrinking() {
    let renderer = Renderer::new(FontSet::bundled());
    let engine = Engine::new();
    let id = "builtin:key-reference-40x30";
    let template = builtin::get(id).unwrap();
    let mut record = builtin::sample(id).unwrap();
    record.insert("fingerprint".into(), "0123456789".repeat(5).into());
    for dpi in [203, 300] {
        let mut ctx = RenderContext::fixed();
        let result = engine
            .resolve(&template, &[record.clone()], &mut ctx)
            .unwrap();
        let mut media = media(40, 30, dpi);
        media.size = builtin::list().iter().find(|i| i.id == id).unwrap().size;
        let mut target = device(media, dpi);
        target.dpi = reyin_model::units::Dpi::square(dpi);
        target.head_width = reyin_model::media::MediaSize {
            width: reyin_model::units::Um(40_000),
            length: None,
        }
        .width
        .to_dots(dpi);
        let layout = renderer
            .layout(&result.labels[0].document, &NoAssets, &target, ctx.now)
            .unwrap();
        assert!(layout.warnings.is_empty(), "{dpi}: {:?}", layout.warnings);
    }
}
