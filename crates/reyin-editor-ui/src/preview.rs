//! Label preview: render a resolved document to a 1-bit PNG.

use reyin_model::capabilities::{Capabilities, Features, IntRange};
use reyin_model::document::Language;
use reyin_model::geometry::{Margins, Rotation};
use reyin_model::label::LabelMedia;
use reyin_model::media::MediaProfile;
use reyin_model::options::{LabelMode, MediaTracking, PrintMethod, PrintOptions};
use reyin_model::units::{Dots, Dpi, Um};
#[cfg(feature = "native-api")]
use reyin_render::NoAssets;
use reyin_render::{DeviceTarget, FontSet, PreviewOptions, Renderer, ResolvedLabel};
use time::OffsetDateTime;
use time::macros::datetime;

/// The most dots a stock may cover (the options contract's own limit).
const MAX_STOCK_DOTS: u64 = 100_000_000;

/// The longest continuous stock the preview device accepts for this width.
///
/// Continuous stock has no length of its own, so the options contract measures it
/// with the device's longest stock. The preview device has no real limit, so it
/// takes the longest stock whose area stays inside the contract's limit (at most
/// 2 m): a wide label at a high display resolution is then drawn, not refused.
fn max_stock_length(width: Um, dpi: Dpi) -> Um {
    let width_dots = u64::from(width.to_dots(dpi.x).0.max(1));
    let length_dots = (MAX_STOCK_DOTS / width_dots).saturating_sub(1);
    let um = length_dots.saturating_mul(25_400) / u64::from(dpi.y.max(1));
    Um(i32::try_from(um.clamp(1_000, 2_000_000)).unwrap_or(2_000_000))
}

fn caps(dpi: Dpi, width: Um) -> Capabilities {
    Capabilities {
        resolutions: vec![dpi],
        max_width: Dots(20_000),
        min_length: Um(1000),
        max_length: max_stock_length(width, dpi),
        label_modes: vec![LabelMode::TearOff],
        media_tracking: vec![MediaTracking::Gap, MediaTracking::Continuous],
        print_methods: vec![PrintMethod::DirectThermal],
        darkness_pct: IntRange {
            min: 0,
            max: 100,
            default: 50,
        },
        speed_ips_x10: IntRange {
            min: 10,
            max: 100,
            default: 40,
        },
        tear_offset: None,
        media_offset: None,
        rolls: vec![],
        features: Features::CONTINUOUS,
        bidirectional: true,
    }
}

/// A media profile derived from the document's own media (size + kind).
fn media_profile(media: &LabelMedia) -> MediaProfile {
    MediaProfile {
        schema_version: 1,
        id: reyin_model::ids::ProfileId("doc-media".into()),
        name: "Document media".into(),
        kind: media.kind,
        size: media.size,
        gap_or_mark: None,
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(0),
        margins: Margins::default(),
        dpi: media.dpi,
        options: PrintOptions::default(),
        pinned_printer: None,
        vendor_code: None,
    }
}

/// The preview device for a stock, or why the stock cannot be drawn. It never
/// panics: a size the options contract refuses is an error the caller shows.
fn device(media: MediaProfile, dpi: Dpi) -> Result<DeviceTarget, String> {
    let options = PrintOptions {
        media_size: Some(media.size),
        ..Default::default()
    }
    .resolve(&caps(dpi, media.size.width))
    .map_err(|_| "The label is too large to draw at this size and resolution".to_string())?;
    let head = media.size.width.to_dots(dpi.x);
    Ok(DeviceTarget {
        dpi,
        head_width: Dots(head.0),
        feed_rotation: Rotation::R0,
        media,
        language: Language::Zpl,
        options,
    })
}

/// A fixed render time so previews are deterministic (pure render, per the contract).
const NOW: OffsetDateTime = datetime!(2026-06-01 12:00 UTC);

/// The resolved preview: the 1-bit PNG plus the laid-out page size (in pixels;
/// one pixel = one print-head dot at 203 DPI).
pub(crate) struct PreviewData {
    pub(crate) png: Vec<u8>,
    pub(crate) page_width: f64,
    pub(crate) page_height: f64,
    /// The resolution it was drawn at (dots per inch, across and along).
    pub(crate) dpi: Dpi,
    /// Layout warnings (QR error correction, dense QR, ...).
    pub(crate) warnings: Vec<reyin_render::LayoutWarning>,
}

/// Render a resolved label to a 1-bit preview PNG plus its laid-out page size,
/// using the given asset source for image elements.
pub(crate) fn render_preview_with_assets(
    doc: &ResolvedLabel,
    assets: &dyn reyin_render::AssetSource,
) -> Result<PreviewData, String> {
    let renderer = Renderer::new(FontSet::bundled());
    // The label's own resolution when it fixes one, else the default; callers that
    // know the printer put its resolution into the document first.
    let dpi = reyin_editor_core::effective_dpi(doc.media.dpi, None);
    let media = media_profile(&doc.media);
    let layout = renderer
        .layout(doc, assets, &device(media, dpi)?, NOW)
        .map_err(|e| e.to_string())?;
    let png = renderer
        .preview_png(&layout, PreviewOptions::default())
        .map_err(|e| e.to_string())?;
    Ok(PreviewData {
        png,
        page_width: layout.page.width.0 as f64,
        page_height: layout.page.length.0 as f64,
        dpi,
        warnings: layout.warnings.clone(),
    })
}

/// Text that had to shrink below this size (points) is worth a word to the person.
const SMALL_TEXT_PT: f32 = 6.0;

/// What drawing the text of the printed copies shows.
#[derive(Debug, Default)]
pub(crate) struct TextCheck {
    /// Elements with text cut off on some copy.
    pub(crate) cut_off: Vec<String>,
    /// Elements whose text shrank below [`SMALL_TEXT_PT`] on some copy, with the
    /// smallest size in points.
    pub(crate) small: Vec<(String, f32)>,
}

impl TextCheck {
    fn add(&mut self, warnings: Vec<reyin_render::LayoutWarning>) {
        use reyin_render::LayoutWarning;
        for warning in warnings {
            match warning {
                LayoutWarning::TextCutOff { element } if !self.cut_off.contains(&element) => {
                    self.cut_off.push(element);
                }
                LayoutWarning::TextShrunk { element, to_pt } if to_pt < SMALL_TEXT_PT => {
                    match self.small.iter_mut().find(|(id, _)| *id == element) {
                        Some((_, smallest)) => *smallest = smallest.min(to_pt),
                        None => self.small.push((element, to_pt)),
                    }
                }
                _ => {}
            }
        }
    }
}

/// Lay out the printed copies of one label and collect what happens to their text.
/// A label that cannot be laid out gives nothing: the drawing error already says why.
///
/// The first copy is laid out whole. A later copy differs only where a Counter
/// runs, so only its text is looked at again, without drawing its pictures and
/// codes. That keeps the longest run one press sends quick enough for the screen.
pub(crate) fn text_check(copies: &[ResolvedLabel]) -> TextCheck {
    let mut check = TextCheck::default();
    let Some((first, rest)) = copies.split_first() else {
        return check;
    };
    let Ok(assets) = reyin_model::label::decode_embedded_images(&first.meta.images) else {
        return check;
    };
    let dpi = reyin_editor_core::effective_dpi(first.media.dpi, None);
    let Ok(target) = device(media_profile(&first.media), dpi) else {
        return check;
    };
    let renderer = Renderer::new(FontSet::bundled());
    let mut lay_out = |label: &ResolvedLabel| {
        if let Ok(layout) = renderer.layout(label, &assets, &target, NOW) {
            check.add(layout.warnings);
        }
    };
    lay_out(first);
    for copy in rest {
        if let Some(changed) = changed_text(first, copy) {
            lay_out(&changed);
        }
    }
    check
}

/// What of `copy` has to be laid out to check text it does not share with `first`,
/// or `None` when they are the same. On a fixed length that is the elements with
/// different text. A length that follows its content depends on every element, so
/// all stay, with pictures and codes as plain boxes.
fn changed_text(first: &ResolvedLabel, copy: &ResolvedLabel) -> Option<ResolvedLabel> {
    use reyin_model::label::{Element, LengthMode};
    if copy.elements == first.elements {
        return None;
    }
    let mut changed = copy.clone();
    if !matches!(copy.length_mode, LengthMode::Fixed) {
        changed.elements = copy.elements.iter().map(boxed).collect();
    } else {
        changed.elements = copy
            .elements
            .iter()
            .enumerate()
            .filter(|&(index, element)| {
                first.elements.get(index) != Some(element)
                    && matches!(
                        element,
                        Element::Text(_)
                            | Element::Date(_)
                            | Element::Counter(_)
                            | Element::Table(_)
                            | Element::Group(_)
                    )
            })
            .map(|(_, element)| boxed(element))
            .collect();
    }
    Some(changed)
}

/// `element`, with a picture or a code as an empty box in the same place. The box
/// ends where the element ends, so an automatic length stays the same, and costs
/// next to nothing to lay out.
fn boxed(element: &reyin_model::label::Element) -> reyin_model::label::Element {
    use reyin_model::label::{Element, Fill, GroupElement, RectElement};
    match element {
        Element::Image(_) | Element::Barcode(_) | Element::Qr(_) | Element::Matrix2d(_) => {
            Element::Rect(RectElement {
                common: element.common().clone(),
                stroke_um: Um(0),
                fill: Fill::None,
                corner_radius_um: Um(0),
            })
        }
        Element::Group(group) => Element::Group(GroupElement {
            common: group.common.clone(),
            children: group.children.iter().map(boxed).collect(),
        }),
        other => other.clone(),
    }
}

/// Why a bounded drawing was not made (the host turns each into a fixed sentence).
#[cfg(feature = "native-api")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawFault {
    /// The page or the picture is above the caps.
    TooLarge,
    /// The renderer could not lay out or draw the label.
    Failed,
}

/// Draw a resolved label with a renderer that is shared (built once by the caller), in the same way
/// as [`render_preview`] but bounded: a page of more than `max_dots` dots, or a picture of more
/// than `max_png` bytes, is refused before or after it is made. The renderer's own error text is
/// dropped: the caller has no use for it and must not show it.
#[cfg(feature = "native-api")]
pub(crate) fn render_bounded(
    renderer: &Renderer,
    doc: &ResolvedLabel,
    max_dots: u64,
    max_png: usize,
) -> Result<PreviewData, DrawFault> {
    let dpi = reyin_editor_core::effective_dpi(doc.media.dpi, None);
    let size = &doc.media.size;
    // The stock size alone can already be too large: no layout is made for it.
    if let Some(length) = size.length {
        let dots = |um: i32| u64::try_from(um.max(0)).unwrap_or(0) * u64::from(dpi.x) / 25_400;
        if dots(size.width.0).saturating_mul(dots(length.0)) > max_dots {
            return Err(DrawFault::TooLarge);
        }
    }
    let media = media_profile(&doc.media);
    let layout = renderer
        .layout(
            doc,
            &NoAssets,
            &device(media, dpi).map_err(|_| DrawFault::TooLarge)?,
            NOW,
        )
        .map_err(|_| DrawFault::Failed)?;
    let (width, length) = (
        u64::from(layout.page.width.0),
        u64::from(layout.page.length.0),
    );
    if width.saturating_mul(length) > max_dots {
        return Err(DrawFault::TooLarge);
    }
    let png = renderer
        .preview_png(&layout, PreviewOptions::default())
        .map_err(|_| DrawFault::Failed)?;
    if png.len() > max_png {
        return Err(DrawFault::TooLarge);
    }
    Ok(PreviewData {
        png,
        page_width: width as f64,
        page_height: length as f64,
        dpi,
        warnings: Vec::new(),
    })
}

/// Render a resolved label at `k` times its own resolution and return the 1-bit PNG,
/// for showing on screen: the extra resolution lets the canvas magnify text without
/// stepping or blurring. It is a display picture only; nothing prints from it, and a
/// QR code or barcode may differ slightly from the printed one (module sizes, quiet
/// zones and the page size are rounded to whole dots at the higher resolution), so the
/// print preview and the printed label are authoritative.
pub(crate) fn render_preview_png_scaled(doc: &ResolvedLabel, k: u32) -> Result<Vec<u8>, String> {
    let renderer = Renderer::new(FontSet::bundled());
    let base = reyin_editor_core::effective_dpi(doc.media.dpi, None);
    let k = u16::try_from(k.max(1)).unwrap_or(1);
    let dpi = Dpi {
        x: base.x.saturating_mul(k),
        y: base.y.saturating_mul(k),
    };
    let media = media_profile(&doc.media);
    let assets =
        reyin_model::label::decode_embedded_images(&doc.meta.images).map_err(str::to_owned)?;
    let layout = renderer
        .layout(doc, &assets, &device(media, dpi)?, NOW)
        .map_err(|e| e.to_string())?;
    renderer
        .preview_png(&layout, PreviewOptions::default())
        .map_err(|e| e.to_string())
}

/// Render a resolved label using its embedded images.
pub(crate) fn render_preview(doc: &ResolvedLabel) -> Result<PreviewData, String> {
    let assets =
        reyin_model::label::decode_embedded_images(&doc.meta.images).map_err(str::to_owned)?;
    render_preview_with_assets(doc, &assets)
}

/// Render a resolved label to a 1-bit preview PNG (device dots map 1:1 to pixels).
///
/// Previews skip the drawn-QR decode so an overlapped or mid-edit symbol is still
/// visible.
pub fn preview_png(doc: &ResolvedLabel) -> Result<Vec<u8>, String> {
    render_preview(doc).map(|p| p.png)
}

/// Render the label for **printing**: the same raster, but every drawn QR symbol
/// is decoded first (a symbol that does not scan fails instead of printing).
pub(crate) fn render_print_png(doc: &ResolvedLabel) -> Result<Vec<u8>, String> {
    let renderer = Renderer::new(FontSet::bundled());
    let dpi = reyin_editor_core::effective_dpi(doc.media.dpi, None);
    let media = media_profile(&doc.media);
    let assets =
        reyin_model::label::decode_embedded_images(&doc.meta.images).map_err(str::to_owned)?;
    let layout = renderer
        .layout(doc, &assets, &device(media, dpi)?, NOW)
        .map_err(|e| e.to_string())?;
    renderer.print_png(&layout).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::label::LabelDocument;

    fn sample_doc() -> LabelDocument {
        LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"test",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[{"type":"text","id":"a","text":"Hello",
                    "frame":{"x":1000,"y":1000,"w":10000,"h":5000}}]}"#,
        )
        .expect("sample label parses")
    }

    #[test]
    fn preview_renders_a_png() {
        let png = preview_png(&sample_doc()).expect("preview renders");
        assert!(!png.is_empty());
        assert_eq!(&png[1..4], b"PNG", "PNG magic bytes");
    }

    #[test]
    fn a_scaled_display_picture_has_k_times_the_pixels() {
        let doc = sample_doc();
        let resolved = reyin_editor_core::Editor::new(doc)
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        let width = |png: &[u8]| u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let one = render_preview_png_scaled(&resolved, 1).expect("k=1");
        let two = render_preview_png_scaled(&resolved, 2).expect("k=2");
        let four = render_preview_png_scaled(&resolved, 4).expect("k=4");
        // The page size is rounded to whole dots at each resolution, so it may be off by
        // a dot; the canvas stretches the picture over the label, so alignment holds.
        assert!(width(&two).abs_diff(width(&one) * 2) <= 1);
        assert!(width(&four).abs_diff(width(&one) * 4) <= 2);
        // The same picture as the base preview at k = 1.
        assert_eq!(one, preview_png(&resolved).expect("base"));
    }

    /// Regression: "Make continuous" crashed the app. The
    /// display picture is drawn at several times the label's resolution, and continuous
    /// stock was measured with a 2 m device length, so the stock area passed the options
    /// limit and the preview device panicked.
    #[test]
    fn continuous_stock_draws_at_every_display_scale() {
        let editor = reyin_editor_core::Editor::new(sample_doc());
        let continuous = crate::inspector::label::label_size_edit(&editor, 40.0, None)
            .expect("40 mm continuous is a valid size");
        let resolved = continuous
            .resolve(&reyin_editor_core::DataRecord::new())
            .expect("resolves");
        for k in [1, 2, 4, 8, 16] {
            render_preview_png_scaled(&resolved, k)
                .unwrap_or_else(|e| panic!("continuous stock draws at k={k}: {e}"));
        }
    }

    /// A continuous label's length follows its content, so a later copy keeps what
    /// sets it. A picture or a code only has to end where it ends: drawing it again
    /// for every number is what made the check slow.
    #[test]
    fn a_later_copy_of_a_fixed_label_draws_no_code_again() {
        use reyin_model::label::Element;
        let json = r#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "media":{"size":{"width":50000,"length":50000},"kind":"die-cut","dpi":"use-printer"},
            "variables":[{"key":"lot","label":"Lot","kind":{"type":"counter","start":1,"step":1,"pad":0}}],
            "elements":[{"type":"group","id":"pair","frame":{"x":0,"y":0,"w":50000,"h":40000},"children":[
                {"type":"text","id":"line","frame":{"x":2000,"y":2000,"w":40000,"h":8000},"text":"Lot {{lot}}"},
                {"type":"qr","id":"code","frame":{"x":2000,"y":12000,"w":22000,"h":22000},
                 "payload":{"format":"url","url":"https://reyin.example.com"},"ecc":"M","minModuleUm":400}]}],
            "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#;
        let editor = reyin_editor_core::Editor::new(
            LabelDocument::from_json_slice(json.as_bytes()).expect("label parses"),
        );
        let copies = crate::resolve_copies_at(&editor, Some(203), 2).expect("resolves");
        let changed = changed_text(&copies[0], &copies[1]).expect("the number differs");
        let [Element::Group(group)] = changed.elements.as_slice() else {
            panic!("only the group changed");
        };
        assert_eq!(group.children.len(), 2);
        assert!(!group.children.iter().any(|e| matches!(e, Element::Qr(_))));
    }

    #[test]
    fn a_later_copy_of_a_continuous_label_draws_no_code_again() {
        let qr = r#"{"type":"qr","id":"ID","frame":{"x":2000,"y":Y,"w":22000,"h":22000},
            "payload":{"format":"url","url":"https://reyin.example.com"},"ecc":"M","minModuleUm":400}"#;
        let code = |id: &str, y: i32| qr.replace("ID", id).replace('Y', &y.to_string());
        let json = format!(
            r#"{{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "lengthMode":{{"mode":"auto","endMargin":2000,"min":10000,"max":300000}},
            "media":{{"size":{{"width":50000}},"kind":"continuous","dpi":"use-printer"}},
            "variables":[{{"key":"lot","label":"Lot","kind":{{"type":"counter","start":1,"step":1,"pad":0}}}}],
            "elements":[
                {{"type":"text","id":"line","frame":{{"x":2000,"y":2000,"w":40000,"h":8000}},"text":"Lot {{{{lot}}}}"}},
                {{"type":"group","id":"pair","frame":{{"x":0,"y":10000,"w":50000,"h":22000}},"children":[{inner}]}},
                {outer}],
            "meta":{{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}}}"#,
            inner = code("inner", 0),
            outer = code("outer", 34_000),
        );
        let editor = reyin_editor_core::Editor::new(
            LabelDocument::from_json_slice(json.as_bytes()).expect("label parses"),
        );
        let copies = crate::resolve_copies_at(&editor, Some(203), 2).expect("resolves");
        let changed = changed_text(&copies[0], &copies[1]).expect("the number differs");

        fn codes(elements: &[reyin_model::label::Element]) -> usize {
            use reyin_model::label::Element;
            elements
                .iter()
                .map(|element| match element {
                    Element::Qr(_) => 1,
                    Element::Group(group) => codes(&group.children),
                    _ => 0,
                })
                .sum()
        }
        assert_eq!(codes(&copies[1].elements), 2);
        assert_eq!(codes(&changed.elements), 0);

        // It is still as long as the label that prints, set here by the lowest code.
        let length = |label: &ResolvedLabel| {
            let target = device(media_profile(&label.media), Dpi::square(203)).expect("device");
            Renderer::new(FontSet::bundled())
                .layout(label, &reyin_render::NoAssets, &target, NOW)
                .expect("lays out")
                .page
                .length
        };
        assert_eq!(length(&changed), length(&copies[1]));
    }

    /// The preview device answers for every size and resolution the editor accepts:
    /// it never panics, whatever the stock.
    #[test]
    fn the_preview_device_never_panics_on_an_accepted_size() {
        for width_mm in [5, 40, 104, 300] {
            for length in [None, Some(5), Some(1000)] {
                for dpi in [72u16, 203, 300, 600, 1200, 4800, 9600] {
                    let mut media = sample_doc().media;
                    media.size.width = Um(width_mm * 1000);
                    media.size.length = length.map(|l| Um(l * 1000));
                    let target = device(media_profile(&media), Dpi::square(dpi));
                    if length.is_none() {
                        assert!(target.is_ok(), "continuous {width_mm} mm at {dpi} dpi");
                    } else if dpi <= 300 && length == Some(5) {
                        // A short fixed label is far inside the limit at print resolutions.
                        assert!(target.is_ok(), "{width_mm} x 5 mm at {dpi} dpi");
                    }
                }
            }
        }
    }
}
