//! Benchmarks: render a realistic 4x6 in shipping label at 300 dpi.
#![allow(clippy::unwrap_used)]
#![allow(missing_docs)]
//!
//! The spec targets (≤ 50 ms on a Pixel 7a / iPhone 13, ≤ 10 ms on a MacBook Air
//! M1, excluding first font load) are checked on those devices before release; CI
//! runs these benchmarks for regression only (> 20 % slower fails).

use std::collections::BTreeMap;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use reyin_model::document::Language;
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::{
    BarcodeElement, DocumentMeta, Element, ElementCommon, Fill, LabelDocument, LabelMedia,
    QrElement, RectElement, Symbology1d, TextElement,
};
use reyin_model::media::{DpiChoice, MediaKind, MediaProfile, MediaSize};
use reyin_model::options::PrintOptions;
use reyin_model::units::{Dots, Dpi, Um};
use reyin_render::{DeviceTarget, FontSet, NoAssets, Renderer};
use time::macros::datetime;

fn common(id: &str, x: i32, y: i32, w: i32, h: i32) -> ElementCommon {
    ElementCommon {
        id: id.into(),
        frame: Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        },
        rotation: Rotation::R0,
        locked: false,
        hidden: false,
        print_if: None,
    }
}

/// A carrier-label-shaped document: title, address block, QR and a Code 128.
fn shipping_label() -> LabelDocument {
    let mut elements = vec![
        Element::Text(TextElement {
            common: common("title", 2_000, 1_500, 96_000, 10_000),
            text: "SHIP TO: Reyin Labs".into(),
            font: None,
            size_pt: 14.0,
            weight: 700,
            italic: false,
            underline: false,
            strikethrough: false,
            align: Default::default(),
            valign: Default::default(),
            line_spacing: 1.0,
            fit: Default::default(),
            invert: false,
            runs: Vec::new(),
        }),
        Element::Text(TextElement {
            common: common("address", 2_000, 12_000, 96_000, 50_000),
            text: "Attn: Inventory\n1234 Label Street\nPortland, OR 97201\nUnited States".into(),
            font: None,
            size_pt: 10.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: Default::default(),
            valign: Default::default(),
            line_spacing: 1.2,
            fit: Default::default(),
            invert: false,
            runs: Vec::new(),
        }),
    ];
    let qr_payload = serde_json::json!({
        "format": "url",
        "url": "https://reyin.example/track/1Z999AA10123456784",
    });
    elements.push(Element::Qr(QrElement {
        common: common("qr", 2_000, 64_000, 50_000, 50_000),
        payload: qr_payload,
        ecc: Default::default(),
        min_module_um: Um(400),
        version: None,
        logo: None,
    }));
    elements.push(Element::Barcode(BarcodeElement {
        common: common("barcode", 56_000, 74_000, 44_000, 18_000),
        symbology: Symbology1d::Code128,
        data: "1Z999AA10123456784".into(),
        module_um: Um(200),
        height_um: Um(12_000),
        human_readable: Default::default(),
        check_digit: false,
        gs1: false,
    }));

    LabelDocument {
        schema_version: 1,
        id: reyin_model::ids::DocumentId::new(),
        name: "bench".into(),
        media: LabelMedia {
            size: MediaSize {
                width: Um(101_600),
                length: Some(Um(152_400)),
            },
            kind: MediaKind::DieCut,
            dpi: DpiChoice::UsePrinter,
        },
        orientation: Rotation::R0,
        margins: Default::default(),
        variables: vec![],
        elements,
        print_defaults: PrintOptions::default(),
        length_mode: Default::default(),
        repeat: None,
        meta: DocumentMeta {
            created: datetime!(2026-01-01 00:00 UTC),
            modified: datetime!(2026-01-01 00:00 UTC),
            tags: vec![],
            template: false,
            paper: None,
            images: Default::default(),
        },
    }
}

/// The shipping label plus 400 small rectangles spread down the stock: the
/// per-strip traversal cost grows with item count, even though most items are
/// far outside any given strip.
fn many_elements_label() -> LabelDocument {
    let mut doc = shipping_label();
    for index in 0..400 {
        doc.elements.push(Element::Rect(RectElement {
            common: common(
                &format!("r{index}"),
                1_000,
                1_000 + index * 300,
                2_000,
                2_000,
            ),
            fill: Fill::Black,
            stroke_um: Um(0),
            corner_radius_um: Um(0),
        }));
    }
    doc
}

fn device() -> DeviceTarget {
    let media = MediaProfile {
        schema_version: 1,
        id: reyin_model::ids::ProfileId("media-1".into()),
        name: "4x6".into(),
        kind: MediaKind::DieCut,
        size: MediaSize {
            width: Um(101_600),
            length: Some(Um(152_400)),
        },
        gap_or_mark: None,
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(0),
        margins: Default::default(),
        dpi: DpiChoice::UsePrinter,
        options: PrintOptions::default(),
        pinned_printer: None,
        vendor_code: None,
    };
    let options = PrintOptions {
        media_size: Some(media.size),
        ..Default::default()
    }
    .resolve(&test_capabilities())
    .expect("options resolve");
    DeviceTarget {
        dpi: Dpi::square(300),
        head_width: Dots(1200),
        feed_rotation: Rotation::R0,
        media,
        language: Language::Zpl,
        options,
    }
}

fn render_4x6_300dpi(c: &mut Criterion) {
    let mut group = c.benchmark_group("render");
    group.measurement_time(Duration::from_secs(10));
    // The renderer construction loads fonts (the "first font load" the spec
    // excludes); measure layout + rasterize + preview on a reused renderer.
    let renderer = Renderer::new(FontSet::bundled());
    let doc = shipping_label();
    let device = device();
    let now = datetime!(2026-06-01 12:00 UTC);
    group.bench_function("layout_4x6_300dpi", |b| {
        b.iter(|| {
            renderer
                .layout(&doc, &NoAssets, &device, now)
                .expect("layout")
        })
    });
    let layout = renderer
        .layout(&doc, &NoAssets, &device, now)
        .expect("layout");
    group.bench_function("rasterize_4x6_300dpi", |b| {
        b.iter(|| {
            renderer
                .rasterize(&layout, 256, &mut |band| {
                    band.validate()?;
                    Ok(())
                })
                .expect("rasterize")
        })
    });
    group.bench_function("preview_4x6_300dpi", |b| {
        b.iter(|| {
            renderer
                .preview_png(&layout, Default::default())
                .expect("preview")
        })
    });
    group.finish();
}

fn render_many_elements(c: &mut Criterion) {
    let mut group = c.benchmark_group("render");
    group.measurement_time(Duration::from_secs(5));
    let renderer = Renderer::new(FontSet::bundled());
    let doc = many_elements_label();
    let device = device();
    let now = datetime!(2026-06-01 12:00 UTC);
    let layout = renderer
        .layout(&doc, &NoAssets, &device, now)
        .expect("layout");
    group.bench_function("rasterize_many_elements_4x6_300dpi", |b| {
        b.iter(|| {
            renderer
                .rasterize(&layout, 256, &mut |band| {
                    band.validate()?;
                    Ok(())
                })
                .expect("rasterize")
        })
    });
    group.finish();
}

criterion_group!(benches, render_4x6_300dpi, render_many_elements);
criterion_main!(benches);

#[allow(unused)]
fn unused(_: &BTreeMap<u8, u8>) {}

fn test_capabilities() -> reyin_model::capabilities::Capabilities {
    use reyin_model::capabilities::{Capabilities, Features, IntRange};
    use reyin_model::options::{LabelMode, MediaTracking, PrintMethod};
    use reyin_model::units::{Dots, Dpi, Um};
    Capabilities {
        resolutions: vec![Dpi::square(203)],
        max_width: Dots(812),
        min_length: Um(5000),
        max_length: Um(1_000_000),
        label_modes: vec![LabelMode::TearOff],
        media_tracking: vec![MediaTracking::Gap],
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
        features: Features::empty(),
        bidirectional: true,
    }
}
