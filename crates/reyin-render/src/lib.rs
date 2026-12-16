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

// Lets the unit tests share the integration tests' helpers, which name this crate.
#[cfg(test)]
extern crate self as reyin_render;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod test_common;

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

use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, MutexGuard, PoisonError};

use reyin_model::raster::RasterBand;
use reyin_model::{Error, ErrorCode};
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

/// Lock `m`; if an earlier holder panicked, reset the state with `reset` and clear the
/// poison so the renderer keeps working.
fn recover<'a, T>(m: &'a Mutex<T>, reset: impl FnOnce(&mut T)) -> MutexGuard<'a, T> {
    m.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        reset_poisoned(&mut *guard, reset);
        m.clear_poison();
        guard
    })
}

/// Reset state left behind by a panicking holder, with a warning so a silent clear
/// cannot hide the bug that caused it.
fn reset_poisoned<T>(state: &mut T, reset: impl FnOnce(&mut T)) {
    tracing::warn!(
        state = std::any::type_name::<T>(),
        "renderer lock was poisoned by an earlier panic; its caches were reset"
    );
    reset(state);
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
        let poisoned = self.fonts.is_poisoned();
        self.fonts.clear_poison();
        let fonts = self.fonts.get_mut().unwrap_or_else(PoisonError::into_inner);
        if poisoned {
            reset_poisoned(fonts, Fonts::reset_caches);
        }
        fonts.add_font(data)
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
        self.with_state(|fonts, cache| {
            layout::layout_document(fonts, cache, &[doc], assets, device, now, true)
        })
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
        let refs: Vec<&ResolvedLabel> = docs.iter().collect();
        self.with_state(|fonts, cache| {
            layout::layout_document(fonts, cache, &refs, assets, device, now, false)
        })
    }

    /// Run one layout with the font database and the image cache locked.
    ///
    /// The renderer is shared by every job of a process, so one document must not
    /// break it for the next. A panic inside `f` (a decoder or shaper bug reached by
    /// one hostile label) is caught here, while both locks are still held, so it never
    /// poisons them: the caches it may have left half-written are dropped and only this
    /// document fails, with `EInternal`. A lock poisoned some other way is recovered and
    /// reset the same way rather than failing every later layout. The catch relies on
    /// panics unwinding (`panic = "unwind"`, the default); under `panic = "abort"` the
    /// process ends instead.
    fn with_state<T>(
        &self,
        f: impl FnOnce(&mut Fonts, &mut ImageCache) -> Result<T, RenderError>,
    ) -> Result<T, RenderError> {
        let mut fonts = recover(&self.fonts, Fonts::reset_caches);
        let mut cache = recover(&self.cache, |c| *c = ImageCache::default());
        // Unwind safety: on a panic both caches are reset below before the locks are
        // released, so no state the panic interrupted is observed by a later layout.
        let run = std::panic::catch_unwind(AssertUnwindSafe(|| f(&mut fonts, &mut cache)));
        run.unwrap_or_else(|_| {
            fonts.reset_caches();
            *cache = ImageCache::default();
            Err(RenderError::Model(internal_failure()))
        })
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
        // Composition and band slicing (inside `bands`) are guarded; only the call
        // into the caller's `sink` is not, so a panic there keeps unwinding.
        let page = refuse_on_panic(|| raster::compose_page(layout, true))?;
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
    /// the verification budget is over its limit. A panic while composing or decoding
    /// refuses only this label with `EInternal`, as for every render step.
    pub fn verify_symbols(&self, layout: &Layout) -> Result<(), Error> {
        if layout.qr_checks.is_empty() {
            return Ok(());
        }
        refuse_on_panic(|| raster::compose_page(layout, true).map(drop))
    }

    /// Preview: the exact 1-bit raster as a PNG (never a re-render), optionally
    /// upscaled and with guides. See [`PreviewOptions`]. Previews skip the drawn-QR
    /// decode so the editor can show an overlapped or mid-edit symbol.
    pub fn preview_png(&self, layout: &Layout, opts: PreviewOptions) -> Result<Vec<u8>, Error> {
        refuse_on_panic(|| preview::preview_png(layout, opts))
    }

    /// The print raster as a PNG: the same pixels as [`Self::preview_png`], but
    /// every drawn QR symbol is decoded first and a symbol that does not scan
    /// fails with `EQrVerifyFailed`.
    pub fn print_png(&self, layout: &Layout) -> Result<Vec<u8>, Error> {
        refuse_on_panic(|| preview::print_png(layout, PreviewOptions::default()))
    }
}

/// The refusal for a label the renderer panicked on: only that label fails.
fn internal_failure() -> Error {
    Error::new(
        ErrorCode::EInternal,
        "the renderer failed unexpectedly on this label; the label is refused \
         and later labels are not affected",
    )
}

/// Run one lock-free render step (composition, symbol decode, PNG encoding) and turn
/// a panic inside it (a decoder or rasterizer bug reached by one hostile label) into
/// [`internal_failure`], so a shared caller such as preflight or a batch keeps going.
/// These steps read the immutable [`Layout`] and build their own page, so a caught
/// panic leaves no shared state behind (unlike [`Renderer::with_state`], no lock or
/// cache is involved). Like that guard, it needs `panic = "unwind"`.
pub(crate) fn refuse_on_panic<T>(f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(internal_failure()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::geometry::{Rect, Rotation};
    use reyin_model::label::{Ecc, Element, ElementCommon, QrElement};
    use reyin_model::units::Um;

    use super::*;
    use crate::raster::PANIC_NEXT_COMPOSE;
    use crate::test_common::*;

    /// A label with one QR code, so the symbol check composes and decodes the page.
    fn qr_layout(renderer: &Renderer) -> Layout {
        let qr = Element::Qr(QrElement {
            common: ElementCommon {
                id: "q".into(),
                frame: Rect {
                    x: Um(3000),
                    y: Um(3000),
                    w: Um(30_000),
                    h: Um(30_000),
                },
                rotation: Rotation::R0,
                locked: false,
                hidden: false,
                print_if: None,
            },
            payload: serde_json::json!({"format": "text", "text": "next label"}),
            ecc: Ecc::M,
            min_module_um: Um(400),
            version: None,
            logo: None,
        });
        let doc = doc("qr", &label_media(50, 40), vec![qr]);
        let device = device(media(50, 40, 203), 203);
        renderer.layout(&doc, &NoAssets, &device, NOW).unwrap()
    }

    /// A panic in a lock-free step (symbol check, raster, preview, print PNG) refuses
    /// only that label with `EInternal`; the same renderer and layout work next time.
    #[test]
    fn a_panicking_render_step_refuses_only_that_label() {
        let renderer = Renderer::new(FontSet::bundled());
        let layout = qr_layout(&renderer);
        type Step<'a> = (&'a str, &'a dyn Fn() -> Result<(), Error>);
        let steps: [Step<'_>; 4] = [
            ("verify_symbols", &|| renderer.verify_symbols(&layout)),
            ("rasterize", &|| {
                renderer.rasterize(&layout, 64, &mut |_| Ok(()))
            }),
            ("preview_png", &|| {
                renderer
                    .preview_png(&layout, PreviewOptions::default())
                    .map(drop)
            }),
            ("print_png", &|| renderer.print_png(&layout).map(drop)),
        ];
        for (name, step) in steps {
            PANIC_NEXT_COMPOSE.set(true);
            let err = step().unwrap_err();
            assert_eq!(err.code, ErrorCode::EInternal, "{name}: {err}");
            step().unwrap_or_else(|e| panic!("{name} after the panic: {e}"));
        }
    }
}
