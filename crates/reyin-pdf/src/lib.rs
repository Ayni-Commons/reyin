//! PDF rendering at device resolution for Reyin.
//!
//! This crate turns a PDF document into a [`reyin_formats::GraySource`]
//! that emits 8-bit greyscale bands at the printer's DPI, so text and barcodes
//! stay sharp. Rendering is banded (256 rows at a time) so peak memory stays
//! flat regardless of page length. See the input contract in
//! `docs/standards/pdf.md`.
//!
//! Backends:
//!
//! - [`hayro::HayroBackend`] (feature `hayro`, default): the Rust `hayro`
//!   rasterizer. It is not fully memory-safe: `hayro-interpret` turns on
//!   `hayro-syntax`'s `unsafe` feature, and its JPEG, image-scaling and
//!   colour-management dependencies use `unsafe` and SIMD code.
//!
//! This crate is policy-free: whether a host accepts PDF at all is the host's
//! setting. Every host leaves PDF input off by default (`reyin-core` refuses a
//! PDF job until a backend is installed; known issue AR-1).
//! - [`pdfium::PdfiumBackend`] (feature `pdfium`, opt-in): Google PDFium,
//!   loaded from the binary fetched at build time (`build/pdfium.lock`),
//!   `$REYIN_PDFIUM_PATH`, or the system library search path.
//! - Apple CoreGraphics (feature `system-apple`, macOS/iOS).
//! - Android `PdfRenderer` (feature `system-android`, Android).
//! - `worker::WorkerBackend` (feature `worker`): isolation mode that renders
//!   in a short-lived child process instead of in-process.
//!
//! ```
//! use bytes::Bytes;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::{
//!     Dither, LabelMode, MediaTracking, PrintMethod, ResolvedOptions, Roll, Scaling,
//! };
//! use reyin_model::raster::PageSetup;
//! use reyin_model::units::{Dpi, Dots, Um};
//! use reyin_pdf::{CropMode, PdfBackend, PdfDocument, PdfOptions, source};
//!
//! // A backend normally comes from PDFium or a system renderer; any
//! // implementation of the traits works with `source`.
//! struct FakeBackend;
//! struct FakeDoc;
//!
//! impl PdfBackend for FakeBackend {
//!     fn open(
//!         &self,
//!         _data: Bytes,
//!         _password: Option<&str>,
//!     ) -> Result<Box<dyn PdfDocument>, reyin_model::Error> {
//!         Ok(Box::new(FakeDoc))
//!     }
//! }
//!
//! impl PdfDocument for FakeDoc {
//!     fn page_count(&self) -> u32 {
//!         1
//!     }
//!     fn page_size_pt(&self, _index: u32) -> Result<(f32, f32), reyin_model::Error> {
//!         Ok((144.0, 72.0)) // 2×1 in
//!     }
//!     fn render_band(
//!         &mut self,
//!         _index: u32,
//!         dpi: Dpi,
//!         y0_px: u32,
//!         rows: u32,
//!         out: &mut [u8],
//!     ) -> Result<(), reyin_model::Error> {
//!         // The consumer may request successive bands, not just row zero.
//!         let height = (72.0 * f64::from(dpi.y) / 72.0).round() as u32;
//!         assert!(y0_px.checked_add(rows).is_some_and(|end| end <= height));
//!         let width = (144.0 * f64::from(dpi.x) / 72.0).round() as usize;
//!         assert_eq!(out.len(), width * rows as usize);
//!         // A black page for the example.
//!         out.fill(0);
//!         Ok(())
//!     }
//! }
//!
//! let target = PageSetup {
//!     index: 0,
//!     width: Dots(406),
//!     length: Dots(203),
//!     dpi: Dpi::square(203),
//!     options: ResolvedOptions {
//!         label_mode: LabelMode::TearOff,
//!         tear_offset: Um(0),
//!         media_tracking: MediaTracking::Continuous,
//!         media_top_offset: Um(0),
//!         media_left_offset: Um(0),
//!         darkness_pct: 50,
//!         resolution: Dpi::square(203),
//!         roll: Roll::Main,
//!         speed_ips_x10: 0,
//!         media_size: MediaSize {
//!             width: Um::from_mm(110),
//!             length: None,
//!         },
//!         print_method: PrintMethod::DirectThermal,
//!         copies: 1,
//!         cut_every: None,
//!         dither: Dither::Ordered,
//!         scaling: Scaling::Fit,
//!         orientation: reyin_model::geometry::Rotation::R0,
//!     },
//!     last: true,
//! };
//! let mut src = source(
//!     &FakeBackend,
//!     Bytes::from_static(b"%PDF-fake"),
//!     &target,
//!     PdfOptions {
//!         crop: CropMode::None,
//!         ..Default::default()
//!     },
//! )?;
//! let page = src.next_page()?.expect("one page");
//! assert_eq!(page.dpi, Some(Dpi::square(203)));
//! let mut buf = Vec::new();
//! let band = src.next_band(256, &mut buf)?.expect("one band");
//! assert_eq!(band.rows, 203);
//! # Ok::<(), reyin_model::Error>(())
//! ```
#![cfg_attr(
    not(any(
        feature = "pdfium",
        feature = "system-apple",
        feature = "system-android",
        feature = "worker"
    )),
    forbid(unsafe_code)
)]
#![warn(missing_docs)]

mod backend;
pub mod crop;
mod source;

#[doc(hidden)]
pub mod testutil;

#[cfg(all(feature = "system-android", target_os = "android"))]
pub mod android;
#[cfg(all(feature = "system-apple", any(target_os = "macos", target_os = "ios")))]
pub mod apple;
#[cfg(feature = "hayro")]
pub mod hayro;
#[cfg(all(feature = "hayro", feature = "worker"))]
pub mod hybrid;
#[cfg(feature = "pdfium")]
pub mod pdfium;
#[cfg(feature = "worker")]
pub mod worker;

pub use backend::{CropMode, PdfBackend, PdfDocument, PdfOptions};
pub use source::{MAX_PAGE_PIXELS, MAX_PAGES_HARD_LIMIT, source, source_from_document};

// Re-exported error type from `reyin-model`.
pub use reyin_model::Error;
