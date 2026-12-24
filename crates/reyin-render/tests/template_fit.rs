//! Built-in templates filled with long values: every piece of text stays inside its own
//! frame, so nothing runs off the label or over a barcode or QR code.
#![allow(clippy::unwrap_used)]
mod common;
use common::*;
use reyin_model::geometry::DotRect;
use reyin_model::label::{Element, LabelDocument, VariableKind};
use reyin_render::{FontSet, NoAssets, Renderer};
use reyin_templates::{Engine, Record, RenderContext, builtin};

/// A long but ordinary value of at most `max` characters.
fn words(max: usize) -> String {
    let text = "Roasted vegetable stock for the market stall ".repeat(8);
    text.chars().take(max).collect::<String>().trim_end().into()
}

fn long_record(id: &str) -> Record {
    let mut record = builtin::sample(id).unwrap();
    for variable in &builtin::get(id).unwrap().variables {
        let value = match variable.kind {
            VariableKind::Text { max_len } => words(max_len.map_or(40, |n| n as usize)),
            // A bounded field is one long paragraph; an address is a few short lines.
            VariableKind::Multiline { max_len } => max_len.map_or_else(
                || [words(36), words(36), words(36)].join("\n"),
                |n| words(n as usize),
            ),
            // 63 characters is the longest Wi-Fi password.
            VariableKind::Secret { .. } if variable.key == "wifi_key" => words(63),
            VariableKind::Secret { .. } => words(32),
            _ => continue,
        };
        // The barcode templates limit these to what their symbol can hold.
        if !matches!(variable.key.as_str(), "order_no" | "asset_id" | "sku") {
            record.insert(variable.key.clone(), value.into());
        }
    }
    record
}

/// Lay out on stock wider and longer than the label, so ink past its edge still shows.
fn draw(renderer: &Renderer, doc: &LabelDocument, dpi: u16) -> (DotRect, Page) {
    let width = doc.media.size.width.0 / 1000 + 60;
    let length = doc.media.size.length.unwrap().0 / 1000 + 30;
    let layout = renderer
        .layout(doc, &NoAssets, &device(media(width, length, dpi), dpi), NOW)
        .unwrap();
    let (w, h, stride, data) = render_page(renderer, &layout);
    let frame = layout.element_boxes.first().unwrap().1;
    (frame, Page { w, h, stride, data })
}

fn spills(renderer: &Renderer, id: &str, record: Record) -> Vec<String> {
    let template = builtin::get(id).unwrap();
    let mut ctx = RenderContext::fixed();
    let resolved = Engine::new()
        .resolve(&template, &[record], &mut ctx)
        .unwrap()
        .labels
        .remove(0)
        .document;
    let mut found = Vec::new();
    for element in &resolved.elements {
        let text = matches!(
            element,
            Element::Text(_) | Element::Date(_) | Element::Counter(_)
        );
        if !text || element.common().hidden {
            continue;
        }
        for dpi in [203, 300] {
            let mut alone = resolved.clone();
            alone.elements = vec![element.clone()];
            let (frame, page) = draw(renderer, &alone, dpi);
            let Some((_, _, right, bottom)) = page.ink_bbox() else {
                continue;
            };
            if right >= frame.x + frame.w || bottom >= frame.y + frame.h {
                found.push(format!(
                    "{id} {dpi} {}: ink to {right},{bottom} leaves frame {frame:?}",
                    element.common().id
                ));
            }
        }
    }
    found
}

#[test]
fn long_values_stay_inside_their_frames() {
    let renderer = Renderer::new(FontSet::bundled());
    let mut found = Vec::new();
    for info in builtin::list() {
        found.extend(spills(&renderer, info.id, long_record(info.id)));
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

/// A network name may be 32 characters, the widest ones included.
#[test]
fn the_widest_network_name_stays_off_the_qr_code() {
    let renderer = Renderer::new(FontSet::bundled());
    for id in ["builtin:wifi", "builtin:wifi-card-50x80"] {
        let mut record = builtin::sample(id).unwrap();
        record.insert("network".into(), "W".repeat(32).into());
        record.insert("wifi_key".into(), words(63).into());
        // Drawing the whole label also reads the QR code back from the dots.
        let mut ctx = RenderContext::fixed();
        let template = builtin::get(id).unwrap();
        let labels = Engine::new().resolve(&template, &[record.clone()], &mut ctx);
        for dpi in [203, 300] {
            draw(&renderer, &labels.as_ref().unwrap().labels[0].document, dpi);
        }
        let found = spills(&renderer, id, record);
        assert!(found.is_empty(), "{}", found.join("\n"));
    }
}
