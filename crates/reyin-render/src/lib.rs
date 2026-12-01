//! Label layout and 1-bit rendering for Reyin.
//!
//! Draws a resolved `LabelDocument` (the [`ResolvedLabel`] alias: no `{{…}}` left,
//! `print_if` evaluated, counters and dates concrete — produced by `reyin-templates`)
//! into packed 1-bit bands at device resolution. The same renderer produces the
//! editor preview, so **the preview is the print**.
//!
//! ```
//! use reyin_model::document::Language;
//! use reyin_model::geometry::Rotation;
//! use reyin_model::media::{DpiChoice, MediaKind, MediaProfile, MediaSize};
//! use reyin_model::options::{PrintOptions, ResolvedOptions};
//! use reyin_model::units::{Dpi, Dots, Um};
//! use reyin_render::{AssetSource, DeviceTarget, FontSet, NoAssets, Renderer};
//! use time::macros::datetime;
//!
//! # fn build() -> Result<(), Box<dyn std::error::Error>> {
//! // An empty 50x30 mm die-cut label at 203 dpi.
//! let doc = reyin_model::label::LabelDocument {
//!     schema_version: 1,
//!     id: reyin_model::ids::DocumentId::new(),
//!     name: "demo".into(),
//!     media: reyin_model::label::LabelMedia {
//!         size: MediaSize { width: Um::from_mm(50), length: Some(Um::from_mm(30)) },
//!         kind: MediaKind::DieCut,
//!         dpi: DpiChoice::UsePrinter,
//!     },
//!     orientation: Rotation::R0,
//!     margins: Default::default(),
//!     variables: vec![],
//!     elements: vec![reyin_model::label::Element::Text(reyin_model::label::TextElement {
//!         common: reyin_model::label::ElementCommon {
//!             id: "t1".into(),
//!             frame: reyin_model::geometry::Rect {
//!                 x: Um::from_mm(5), y: Um::from_mm(5),
//!                 w: Um::from_mm(40), h: Um::from_mm(10),
//!             },
//!             rotation: Rotation::R0,
//!             locked: false,
//!             hidden: false,
//!             print_if: None,
//!         },
//!         text: "Hello, label".into(),
//!         font: None,
//!         size_pt: 12.0,
//!         weight: 400,
//!         italic: false,
//!         underline: false,
//!         strikethrough: false,
//!         align: Default::default(),
//!         valign: Default::default(),
//!         line_spacing: 1.0,
//!         fit: Default::default(),
//!         invert: false,
//!         runs: Vec::new(),
//!     })],
//!     print_defaults: PrintOptions::default(),
//!     length_mode: Default::default(),
//!     repeat: None,
//!     meta: reyin_model::label::DocumentMeta {
//!         created: datetime!(2026-01-01 00:00 UTC),
//!         modified: datetime!(2026-01-01 00:00 UTC),
//!         tags: vec![],
//!         template: false,
//!         paper: None,
//!         images: Default::default(),
//!     },
//! };
//!
//! let media = MediaProfile {
//!     schema_version: 1,
//!     id: reyin_model::ids::ProfileId("media-1".into()),
//!     name: "50x30".into(),
//!     kind: MediaKind::DieCut,
//!     size: MediaSize { width: Um::from_mm(50), length: Some(Um::from_mm(30)) },
//!     gap_or_mark: None,
//!     labels_across: 1,
//!     column_gap: Um(0),
//!     corner_radius: Um(0),
//!     margins: Default::default(),
//!     dpi: DpiChoice::UsePrinter,
//!     options: PrintOptions::default(),
//!     pinned_printer: None,
//!     vendor_code: None,
//! };
//! fn test_capabilities() -> reyin_model::capabilities::Capabilities {
//! #   reyin_model::capabilities::Capabilities {
//! #       resolutions: vec![Dpi::square(203)],
//! #       max_width: Dots(812),
//! #       min_length: Um(5000),
//! #       max_length: Um(1_000_000),
//! #       label_modes: vec![reyin_model::options::LabelMode::TearOff],
//! #       media_tracking: vec![reyin_model::options::MediaTracking::Gap],
//! #       print_methods: vec![reyin_model::options::PrintMethod::DirectThermal],
//! #       darkness_pct: reyin_model::capabilities::IntRange { min: 0, max: 100, default: 50 },
//! #       speed_ips_x10: reyin_model::capabilities::IntRange { min: 10, max: 100, default: 40 },
//! #       tear_offset: None,
//! #       media_offset: None,
//! #       rolls: vec![],
//! #       features: reyin_model::capabilities::Features::empty(),
//! #       bidirectional: true,
//! #   }
//! # }
//! let options = PrintOptions {
//!     media_size: Some(media.size),
//!     ..Default::default()
//! }
//! .resolve(&test_capabilities())
//! .map_err(|v| format!("option violations: {v:?}"))?;
//!
//! let device = DeviceTarget {
//!     dpi: Dpi::square(203),
//!     head_width: Dots(812),
//!     feed_rotation: Rotation::R0,
//!     media,
//!     language: Language::Zpl,
//!     options,
//! };
//!
//! let renderer = Renderer::new(FontSet::bundled());
//! let layout = renderer.layout(&doc, &NoAssets, &device, datetime!(2026-06-01 12:00 UTC))?;
//! assert!(layout.warnings.is_empty());
//!
//! // Rasterize band by band; the sink receives packed 1-bit rows (1 = black).
//! let mut rows = 0u32;
//! renderer.rasterize(&layout, 64, &mut |band| {
//!     band.validate()?;
//!     rows += band.rows;
//!     Ok(())
//! })?;
//! assert_eq!(rows, layout.page.length.0);
//!
//! // The preview is the exact same raster as a PNG.
//! let png = renderer.preview_png(&layout, Default::default())?;
//! assert!(png.starts_with(b"\x89PNG"));
//! # Ok(())
//! # }
//! # build().unwrap();
//! ```
#![forbid(unsafe_code)]

mod assets;
mod barcode;
mod bitmap;
mod dates;
mod error;
mod fonts;
mod image;
mod layout;
mod preview;
mod qr;
mod raster;
mod scale;
mod target;
mod text;

use std::sync::Mutex;

use reyin_model::Error;
use reyin_model::raster::RasterBand;
use time::OffsetDateTime;

pub use assets::{AssetSource, NoAssets};
pub use error::RenderError;
pub use fonts::{FontId, FontSet};
pub use layout::{Layout, LayoutWarning, ResolvedLabel};
pub use target::{DeviceTarget, PreviewOptions};

use crate::fonts::Fonts;
use crate::layout::ImageCache;

/// Renders resolved label documents into 1-bit device rasters.
///
/// Holds the font database (behind a mutex: shaping needs `&mut`) and the decoded
/// image cache. Construct once per process and reuse; `FontSet::bundled()` is
/// deterministic and hermetic, `FontSet::with_system()` adds host fonts.
pub struct Renderer {
    fonts: Mutex<Fonts>,
    cache: Mutex<ImageCache>,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").finish_non_exhaustive()
    }
}

impl Renderer {
    /// Build a renderer with the given font set.
    pub fn new(fonts: FontSet) -> Self {
        Self {
            fonts: Mutex::new(Fonts::new(&fonts)),
            cache: Mutex::new(ImageCache::default()),
        }
    }

    /// Add a font from raw data (TTF/OTF/TTC). The font is available by its family
    /// name in subsequent layouts. Only load trusted font files: the fontdb
    /// dependency uses an unmaintained font parser (RUSTSEC-2026-0192), and this
    /// in-process API does not sandbox hostile font input.
    pub fn add_font(&mut self, data: Vec<u8>) -> Result<FontId, RenderError> {
        self.fonts
            .lock()
            .map_err(|_| RenderError::Font("font lock poisoned".into()))?
            .add_font(data)
    }

    /// Lay out a document for a device. Validates geometry, measures auto-length
    /// pages, encodes barcodes/QR, shapes text and decodes images into the display
    /// list. `now` is the pinned render time used by `Date` elements (and any other
    /// time-dependent content), so rendering stays a pure function of its inputs.
    pub fn layout(
        &self,
        doc: &ResolvedLabel,
        assets: &dyn AssetSource,
        device: &DeviceTarget,
        now: OffsetDateTime,
    ) -> Result<Layout, RenderError> {
        let mut fonts = self
            .fonts
            .lock()
            .map_err(|_| RenderError::Font("font lock poisoned".into()))?;
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| RenderError::Image("image cache lock poisoned".into()))?;
        layout::layout_document(&mut fonts, &mut cache, &[doc], assets, device, now, true)
    }

    /// Data merge: lay out one page of a multi-record job. `docs` are consecutive
    /// records (1..=`repeat.across`); record *i* renders in cell *i* of the
    /// document's `repeat` spec. Cells without a record print blank.
    pub fn layout_merge(
        &self,
        docs: &[ResolvedLabel],
        assets: &dyn AssetSource,
        device: &DeviceTarget,
        now: OffsetDateTime,
    ) -> Result<Layout, RenderError> {
        if docs.is_empty() {
            return Err(RenderError::InvalidDocument(
                "layout_merge needs at least one record".into(),
            ));
        }
        let mut fonts = self
            .fonts
            .lock()
            .map_err(|_| RenderError::Font("font lock poisoned".into()))?;
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| RenderError::Image("image cache lock poisoned".into()))?;
        let refs: Vec<&ResolvedLabel> = docs.iter().collect();
        layout::layout_document(&mut fonts, &mut cache, &refs, assets, device, now, false)
    }

    /// Rasterize the laid-out page band by band (packed MSB-first, 1 = black).
    /// `band_rows` bounds the rows per sink call; the final band may be shorter.
    ///
    /// Every drawn QR symbol is decoded from the composed raster before bands are
    /// emitted; a symbol that does not decode fails with `EQrVerifyFailed`.
    pub fn rasterize(
        &self,
        layout: &Layout,
        band_rows: u32,
        sink: &mut dyn FnMut(RasterBand<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let page = raster::compose_page(layout, true)?;
        raster::bands(&page, band_rows, &mut *sink)
    }

    /// Check, without emitting a raster, that every drawn QR symbol of `layout` decodes
    /// to its payload on the composed page: the same decode [`Self::rasterize`] runs
    /// before it releases bands, so a label this accepts cannot fail the symbol check at
    /// print time for the same layout. Text, shapes and images that run over a symbol
    /// are part of the composed page, so an overlap is found here and not only when the
    /// label is printed.
    ///
    /// A layout without a QR symbol returns at once. Otherwise the page is composed in
    /// memory (bounded by the page size limit); an unknown or oversized page is an error,
    /// never a pass. Fails with `EQrVerifyFailed`, or `EDocumentTooLarge` when the page or
    /// the verification budget is over its limit.
    pub fn verify_symbols(&self, layout: &Layout) -> Result<(), Error> {
        if layout.qr_checks.is_empty() {
            return Ok(());
        }
        raster::compose_page(layout, true).map(drop)
    }

    /// Preview: the exact 1-bit raster as a PNG (never a re-render), optionally
    /// upscaled and with guides. See [`PreviewOptions`]. Previews skip the drawn-QR
    /// decode so the editor can show an overlapped or mid-edit symbol.
    pub fn preview_png(&self, layout: &Layout, opts: PreviewOptions) -> Result<Vec<u8>, Error> {
        preview::preview_png(layout, opts)
    }

    /// The print raster as a PNG: the same pixels as [`Self::preview_png`], but
    /// every drawn QR symbol is decoded first and a symbol that does not scan
    /// fails with `EQrVerifyFailed`.
    pub fn print_png(&self, layout: &Layout) -> Result<Vec<u8>, Error> {
        preview::print_png(layout, PreviewOptions::default())
    }
}
