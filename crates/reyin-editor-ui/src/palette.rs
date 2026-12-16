//! The elements palette: add a new element of any supported kind to the label.

use crate::ui::icons::ToolIcon;
use crate::ui::toolbar::{ToolGroup, ToolItem};
use dioxus::prelude::*;
use reyin_editor_core::{Command, Editor};
use reyin_model::label::Element as LabelElement;

/// The kinds of element the palette can add.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Qr,
    Barcode,
    Rect,
    Ellipse,
    Line,
    Date,
    Counter,
    Table,
}

/// The toolbar icon for an element kind.
pub(crate) fn kind_icon(kind: Kind) -> ToolIcon {
    match kind {
        Kind::Text => ToolIcon::Text,
        Kind::Qr => ToolIcon::Qr,
        Kind::Barcode => ToolIcon::Barcode,
        Kind::Rect => ToolIcon::Rect,
        Kind::Ellipse => ToolIcon::Ellipse,
        Kind::Line => ToolIcon::Line,
        Kind::Date => ToolIcon::Date,
        Kind::Counter => ToolIcon::Counter,
        Kind::Table => ToolIcon::Table,
    }
}

/// What the palette offers, in display order.
pub(crate) const KINDS: [(Kind, &str, &str); 9] = [
    (Kind::Text, "Text", "text"),
    (Kind::Qr, "QR code", "qr"),
    (Kind::Barcode, "Barcode", "barcode"),
    (Kind::Rect, "Rectangle", "rect"),
    (Kind::Ellipse, "Ellipse", "ellipse"),
    (Kind::Line, "Line", "line"),
    (Kind::Date, "Date", "date"),
    (Kind::Counter, "Counter", "counter"),
    (Kind::Table, "Table", "table"),
];

#[cfg(test)]
/// A new element of `kind` with id `id`, sized to sit inside a label of
/// `width_um` x `length_um` (a small label gets a smaller element).
pub(crate) fn new_element(kind: Kind, width_um: i32, length_um: i32, id: &str) -> LabelElement {
    let margin = 1_000.min(width_um / 10).min(length_um / 10).max(0);
    let room_w = (width_um - 2 * margin).max(1_000);
    let room_h = (length_um - 2 * margin).max(1_000);
    element_in(kind, (room_w, room_h), margin, id)
}

/// A new element of `kind` sized to fit a `room` (width, height in µm), with its corner at
/// `(margin, margin)`.
fn element_in(kind: Kind, room: (i32, i32), margin: i32, id: &str) -> LabelElement {
    let (room_w, room_h) = room;
    let (w, h) = match kind {
        Kind::Text | Kind::Date | Kind::Counter => (room_w.min(20_000), room_h.min(6_000)),
        Kind::Qr => {
            let side = room_w.min(room_h).min(30_000);
            (side, side)
        }
        Kind::Barcode => (room_w.min(30_000), room_h.min(14_000)),
        Kind::Rect | Kind::Ellipse => (room_w.min(16_000), room_h.min(10_000)),
        Kind::Line => (room_w.min(20_000), room_h.min(1_000)),
        Kind::Table => (room_w.min(40_000), room_h.min(12_000)),
    };
    let frame = serde_json::json!({"x": margin, "y": margin, "w": w, "h": h});
    let json = match kind {
        Kind::Text => {
            serde_json::json!({"type": "text", "id": id, "text": "Hello", "frame": frame})
        }
        Kind::Qr => serde_json::json!({
            "type": "qr", "id": id, "frame": frame,
            "payload": {"format": "url", "url": "https://reyin.example.com"},
            "ecc": "M", "minModuleUm": 400
        }),
        Kind::Barcode => serde_json::json!({
            "type": "barcode", "id": id, "frame": frame, "symbology": "code128",
            "data": "12345678", "moduleUm": (room_w / 120).clamp(130, 250), "heightUm": (h - 3_000).max(2_000)
        }),
        Kind::Rect => serde_json::json!({
            "type": "rect", "id": id, "frame": frame, "strokeUm": 300
        }),
        Kind::Ellipse => serde_json::json!({
            "type": "ellipse", "id": id, "frame": frame, "strokeUm": 300
        }),
        Kind::Line => serde_json::json!({
            "type": "line", "id": id, "frame": frame, "x2": w, "y2": 0, "thicknessUm": 300
        }),
        Kind::Date => serde_json::json!({
            "type": "date", "id": id, "frame": frame, "format": "dd/MM/yyyy"
        }),
        Kind::Counter => serde_json::json!({
            "type": "counter", "id": id, "frame": frame, "name": id,
            "start": 1, "step": 1, "pad": 4
        }),
        // Two columns by two rows, sized to the frame; the Inspector edits the cells.
        Kind::Table => serde_json::json!({
            "type": "table", "id": id, "frame": frame,
            "columns": [w / 2, w - w / 2],
            "rows": [
                [{"text": "Item"}, {"text": "Qty"}],
                [{"text": ""}, {"text": ""}]
            ],
            "borders": true
        }),
    };
    serde_json::from_value(json).expect("palette element parses")
}

/// Add an element of `kind` on top of the stack and return its index.
pub(crate) fn add(editor: &mut Editor, kind: Kind) -> Option<usize> {
    try_add(editor, kind).ok()
}

/// Like [`add`], but says why nothing was added (a barcode too long for the label).
pub(crate) fn try_add(editor: &mut Editor, kind: Kind) -> Result<usize, &'static str> {
    let doc = editor.document().clone();
    // A new element is sized to the safe area, not to the whole label.
    let area = crate::safe_area::area_of(&doc);
    let base = KINDS
        .iter()
        .find(|k| k.0 == kind)
        .map_or("element", |k| k.2);
    let id = editor.unique_id(base);
    let room_h = doc.media.size.length.map_or(30_000, |_| area.h.0);
    let mut element = element_in(kind, (area.w.0, room_h), area.x.0, &id);
    // Put it in the first free area, then make a barcode a size that draws.
    crate::fit::place_in_free_area(&doc, &mut element, |candidate| match candidate {
        reyin_model::label::Element::Barcode(b) => {
            crate::fit::fit_barcode_module(&doc, &mut b.clone())
        }
        other => crate::fit::draws_alone(&doc, other).is_ok(),
    })?;
    if let reyin_model::label::Element::Barcode(barcode) = &mut element
        && !crate::fit::fit_barcode_module(&doc, barcode)
    {
        return Err(crate::fit::BARCODE_TOO_LONG);
    }
    let index = editor.document().elements.len();
    editor
        .apply(Command::AddElement { element, index })
        .map(|_| index)
        .map_err(|_| "The element could not be added.")
}

/// Add an element of `kind` and select it: the one insert path of the tool
/// rail (the Insert menu uses `add` directly).
pub(crate) fn insert(mut editor: Signal<Editor>, selected: Signal<Option<usize>>, kind: Kind) {
    let added = try_add(&mut editor.write(), kind);
    match added {
        Ok(i) => crate::canvas::selection::publish(
            selected,
            crate::canvas::selection::Selection::single(i),
        ),
        Err(why) => {
            crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, why);
        }
    }
}

/// The canvas view tools: snap, grid, guides, rulers and the two guide
/// commands. They live in their own group so the Canvas can mount the same
/// group at 1000-1199 px, where the shell's canvas toolbar (and its palette
/// mount) is not rendered.
pub(crate) fn view_tool_items(settings: crate::canvas::snap::SnapSettings) -> Vec<ToolItem> {
    vec![
        ToolItem::toggle("snap", "Snap", settings.enabled).icon(ToolIcon::Snap),
        ToolItem::toggle("grid", settings.grid_label(), settings.grid_mm > 0).icon(ToolIcon::Grid),
        ToolItem::toggle("guides", "Guides", settings.guides).icon(ToolIcon::Guides),
        ToolItem::toggle("rulers", "Rulers", settings.rulers).icon(ToolIcon::Rulers),
    ]
}

/// Apply one view tool (shared by the toolbar group and its medium-width mount).
pub(crate) fn apply_view_tool(tool: &'static str) {
    // The view options have one owner, `canvas::snap`, whose setters also keep
    // snap, grid and rulers between runs.
    use crate::canvas::snap;
    let view = *snap::SNAP.peek();
    match tool {
        "snap" => snap::set_snap_enabled(!view.enabled),
        "grid" => snap::cycle_grid(),
        "guides" => snap::set_guides_shown(!view.guides),
        "rulers" => snap::set_rulers(!view.rulers),
        _ => {}
    }
}

/// The canvas view tool group. Mount it in the shell toolbar (wide) and in the
/// Canvas itself at 1000-1199 px so the tools are never missing.
pub(crate) fn view_tools(shown: Vec<&'static str>) -> Element {
    let settings = crate::canvas::snap::SNAP();
    let tools: Vec<ToolItem> = view_tool_items(settings)
        .into_iter()
        .filter(|tool| shown.contains(&tool.id))
        .collect();
    if tools.is_empty() {
        return rsx! {};
    }
    rsx! {
        ToolGroup {
            id: "canvas-view-tools",
            label: "Canvas view",
            tools,
            on_tool: move |tool: &'static str| apply_view_tool(tool),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_and_view_tool_has_an_icon() {
        for (kind, _, _) in KINDS {
            assert!(
                ToolItem::command("x", "X", false, "")
                    .icon(kind_icon(kind))
                    .icon
                    .is_some(),
                "{kind:?}"
            );
        }
        for tool in view_tool_items(crate::canvas::snap::SnapSettings::default()) {
            assert!(tool.icon.is_some(), "{} has no icon", tool.label);
        }
    }

    #[test]
    fn the_view_tools_are_four_toggles_and_guide_commands_stay_in_the_menu() {
        let tools = view_tool_items(crate::canvas::snap::SnapSettings::default());
        let labels: Vec<&str> = tools.iter().map(|tool| tool.label).collect();
        assert_eq!(labels, ["Snap", "Grid off", "Guides", "Rulers"]);
        assert!(tools.iter().all(|tool| tool.toggle && !tool.disabled));
    }

    #[test]
    fn every_kind_parses_fits_and_has_a_unique_id() {
        for (w, l) in [(50_000, 30_000), (20_000, 12_000), (100_000, 150_000)] {
            let mut ed = Editor::new(crate::test_label_document(w, l));
            for (kind, _, _) in KINDS {
                let added = try_add(&mut ed, kind);
                // A QR code needs about 10 mm: the 9.6 mm safe area of a 20 x 12 mm label
                // refuses it rather than add one that cannot be scanned.
                if kind == Kind::Qr && w == 20_000 {
                    assert_eq!(added, Err(crate::fit::NO_ROOM));
                    continue;
                }
                let i = added.unwrap_or_else(|e| panic!("{kind:?} on {w}x{l}: {e}"));
                let c = ed.document().elements[i].common().clone();
                assert!(c.frame.x.0 >= 0 && c.frame.y.0 >= 0, "{kind:?}");
                assert!(c.frame.x.0 + c.frame.w.0 <= w, "{kind:?} wide {w}x{l}");
                assert!(c.frame.y.0 + c.frame.h.0 <= l, "{kind:?} tall {w}x{l}");
            }
            // Twice over: ids stay unique.
            for (kind, _, _) in KINDS {
                if kind == Kind::Qr && w == 20_000 {
                    continue;
                }
                add(&mut ed, kind).expect("added again");
            }
            let mut ids: Vec<_> = ed
                .document()
                .elements
                .iter()
                .map(|e| e.common().id.clone())
                .collect();
            let n = ids.len();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), n);
        }
    }

    #[test]
    fn a_counter_goes_into_the_free_part_of_a_template() {
        // Product / price with its promo flag and barcode taken away: a third of the label is free.
        let mut doc = reyin_templates::builtin::get("builtin:product-price").expect("template");
        doc.elements
            .retain(|e| !matches!(e.common().id.as_str(), "promo-flag" | "sku-barcode"));
        let mut ed = Editor::new(doc);
        let i = try_add(&mut ed, Kind::Counter).expect("room for a counter");
        let frame = ed.document().elements[i].common().frame;
        assert!(
            frame.y.0 >= 13_000 + 8_000,
            "below the product line: {frame:?}"
        );
    }

    #[test]
    fn every_kind_draws() {
        let mut ed = Editor::new(crate::test_label_document(50_000, 30_000));
        for (kind, name, _) in KINDS {
            add(&mut ed, kind).expect("added");
            let resolved = ed.resolve(&reyin_editor_core::DataRecord::new());
            let resolved = resolved.unwrap_or_else(|e| panic!("{name}: {e}"));
            crate::preview_png(&resolved).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}
