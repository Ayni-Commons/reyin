//! Shared helpers for the reyin-render integration tests.

#![allow(dead_code)]

use std::collections::BTreeMap;

use reyin_model::capabilities::{Capabilities, Features, IntRange};
use reyin_model::document::Language;
use reyin_model::geometry::Rotation;
use reyin_model::label::{DocumentMeta, Element, LabelDocument, LabelMedia};
use reyin_model::media::{DpiChoice, MediaKind, MediaProfile, MediaSize};
use reyin_model::options::ResolvedOptions;
use reyin_model::options::{LabelMode, MediaTracking, PrintMethod, PrintOptions};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_render::{AssetSource, DeviceTarget, Renderer};
use time::OffsetDateTime;
use time::macros::datetime;

/// A fixed render time so tests and goldens are deterministic.
pub const NOW: OffsetDateTime = datetime!(2026-06-01 12:00 UTC);

pub fn caps() -> Capabilities {
    Capabilities {
        resolutions: vec![Dpi::square(203)],
        max_width: Dots(20_000),
        min_length: Um(1000),
        max_length: Um(2_000_000),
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

pub fn options(media: &MediaProfile) -> ResolvedOptions {
    PrintOptions {
        media_size: Some(media.size),
        ..Default::default()
    }
    .resolve(&caps())
    .expect("options resolve")
}

/// A die-cut media profile: `width × length` mm at the given DPI.
pub fn media(width_mm: i32, length_mm: i32, _dpi: u16) -> MediaProfile {
    MediaProfile {
        schema_version: 1,
        id: reyin_model::ids::ProfileId("test-media".into()),
        name: format!("{width_mm}x{length_mm}"),
        kind: MediaKind::DieCut,
        size: MediaSize {
            width: Um::from_mm(width_mm),
            length: Some(Um::from_mm(length_mm)),
        },
        gap_or_mark: None,
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(0),
        margins: reyin_model::geometry::Margins {
            top: Um::from_mm(2),
            right: Um::from_mm(2),
            bottom: Um::from_mm(2),
            left: Um::from_mm(2),
        },
        dpi: DpiChoice::UsePrinter,
        options: PrintOptions::default(),
        pinned_printer: None,
        vendor_code: None,
    }
}

/// Continuous media (receipt stock) for auto-length tests.
pub fn continuous_media(width_mm: i32, dpi: u16) -> MediaProfile {
    let mut m = media(width_mm, 200, dpi);
    m.kind = MediaKind::Continuous;
    m.size.length = None;
    m
}

pub fn device(media: MediaProfile, dpi: u16) -> DeviceTarget {
    let options = options(&media);
    let head = media.size.width.to_dots(dpi);
    DeviceTarget {
        dpi: Dpi::square(dpi),
        head_width: Dots(head.0),
        feed_rotation: Rotation::R0,
        media,
        language: Language::Zpl,
        options,
    }
}

pub fn doc(name: &str, media: &LabelMedia, elements: Vec<Element>) -> LabelDocument {
    LabelDocument {
        schema_version: 1,
        id: reyin_model::ids::DocumentId::new(),
        name: name.into(),
        media: media.clone(),
        orientation: Rotation::R0,
        margins: Default::default(),
        variables: vec![],
        elements,
        print_defaults: PrintOptions::default(),
        length_mode: Default::default(),
        repeat: None,
        meta: DocumentMeta {
            created: NOW,
            modified: NOW,
            tags: vec![],
            template: false,
            paper: None,
            images: Default::default(),
        },
    }
}

pub fn label_media(width_mm: i32, length_mm: i32) -> LabelMedia {
    LabelMedia {
        size: MediaSize {
            width: Um::from_mm(width_mm),
            length: Some(Um::from_mm(length_mm)),
        },
        kind: MediaKind::DieCut,
        dpi: DpiChoice::UsePrinter,
    }
}

/// Render the whole page into a packed 1-bit bitmap (stride = ceil(w/8)).
pub fn render_page(r: &Renderer, layout: &reyin_render::Layout) -> (u32, u32, usize, Vec<u8>) {
    let w = layout.page.width.0;
    let h = layout.page.length.0;
    let stride = (w as usize).div_ceil(8);
    let mut data = vec![0u8; stride * h as usize];
    r.rasterize(layout, h, &mut |band| {
        assert_eq!(band.width, w);
        assert!(band.validate().is_ok());
        for row in 0..band.rows {
            let dst = ((band.y + row) as usize) * stride;
            let src = row as usize * band.stride;
            data[dst..dst + stride].copy_from_slice(&band.data[src..src + stride]);
        }
        Ok(())
    })
    .expect("rasterize");
    (w, h, stride, data)
}

/// Packed-page dot access.
pub struct Page {
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

impl Page {
    pub fn dot(&self, x: u32, y: u32) -> bool {
        if x >= self.w || y >= self.h {
            return false;
        }
        self.data[y as usize * self.stride + (x as usize) / 8] & (0x80 >> (x % 8)) != 0
    }

    /// Bounding box of every black dot, or `None` for a blank page.
    pub fn ink_bbox(&self) -> Option<(u32, u32, u32, u32)> {
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0;
        let mut max_y = 0;
        for y in 0..self.h {
            for x in 0..self.w {
                if self.dot(x, y) {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        (min_x <= max_x).then_some((min_x, min_y, max_x, max_y))
    }
}

/// In-memory assets from (hash, bytes) pairs.
#[derive(Default)]
pub struct MemAssets(pub BTreeMap<String, Vec<u8>>);

impl AssetSource for MemAssets {
    fn asset(&self, hash: &str) -> Option<&[u8]> {
        self.0.get(hash).map(Vec::as_slice)
    }
}

/// A tiny valid PNG (4x4, two black pixels) built with the png crate.
pub fn tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 4, 4);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    let mut pixels = vec![255u8; 4 * 4 * 3];
    for (x, y) in [(1, 1), (2, 2)] {
        let i = (y * 4 + x) * 3;
        pixels[i] = 0;
        pixels[i + 1] = 0;
        pixels[i + 2] = 0;
    }
    writer.write_image_data(&pixels).expect("png data");
    drop(writer);
    out
}

/// A tiny SVG asset.
pub fn tiny_svg() -> &'static str {
    r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40" viewBox="0 0 40 40">
  <rect x="2" y="2" width="36" height="36" fill="white" stroke="black" stroke-width="4"/>
  <circle cx="20" cy="20" r="8" fill="black"/>
</svg>"#
}
