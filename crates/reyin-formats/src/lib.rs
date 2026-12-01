//! Input formats, fitting and dithering for Reyin.
//!
//! ```
//! // Sniff the format, then decode into streaming greyscale bands.
//! let head = b"\x89PNG\r\n\x1a\n";
//! assert_eq!(
//!     reyin_formats::sniff(head),
//!     Some(reyin_formats::DocumentFormat::Png),
//! );
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod dither;
pub mod fit;
pub mod limits;
pub mod sniff;
pub mod source;

mod jpeg;
mod png;
mod pwg;
mod urf;

pub use dither::{Dither, Ditherer, RasterBandInfo, ditherer};
pub use fit::{Fitter, Scaling};
pub use limits::Limits;
pub use reyin_model::document::DocumentFormat;
pub use reyin_model::geometry::Rotation;
pub use sniff::sniff;
pub use source::{GrayBandInfo, GraySource, SourcePage};

/// Re-exported error type from `reyin-model`.
pub use reyin_model::Error;

/// Decode a PNG stream into a page-by-page greyscale source.
pub fn png<R: std::io::Read + Send + 'static>(
    reader: R,
    limits: Limits,
) -> Result<Box<dyn GraySource>, Error> {
    png::PngSource::open(reader, limits)
}

/// Decode a JPEG stream into a page-by-page greyscale source.
pub fn jpeg<R: std::io::Read + Send + 'static>(
    reader: R,
    limits: Limits,
) -> Result<Box<dyn GraySource>, Error> {
    jpeg::JpegSource::open(reader, limits)
}

/// Decode a PWG Raster stream into a page-by-page greyscale source.
pub fn pwg<R: std::io::Read + Send + 'static>(
    reader: R,
    limits: Limits,
) -> Result<Box<dyn GraySource>, Error> {
    pwg::PwgSource::open(reader, limits)
}

/// Decode an Apple URF stream into a page-by-page greyscale source.
pub fn urf<R: std::io::Read + Send + 'static>(
    reader: R,
    limits: Limits,
) -> Result<Box<dyn GraySource>, Error> {
    urf::UrfSource::open(reader, limits)
}
