//! The `GraySource` streaming trait and page/band descriptors.

use reyin_model::{Error, units::Dpi};

/// One page returned by a [`GraySource`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SourcePage {
    /// Width in pixels.
    pub width_px: u32,
    /// Height in pixels.
    pub height_px: u32,
    /// Resolution, if known from the file.
    pub dpi: Option<Dpi>,
    /// 1-based page index.
    pub index: u32,
}

/// Metadata returned with each band from [`GraySource::next_band`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GrayBandInfo {
    /// First row of the band, from the page top.
    pub y: u32,
    /// Rows in the band.
    pub rows: u32,
    /// Width in pixels.
    pub width: u32,
    /// Bytes per row (≥ `width`).
    pub stride: usize,
}

/// A page-by-page, band-by-band greyscale source.
///
/// Each page is advanced with [`next_page`](GraySource::next_page); once a page
/// is returned, bands are read with [`next_band`](GraySource::next_band) until
/// it returns `Ok(None)`.
pub trait GraySource: Send {
    /// Advance to the next page.
    ///
    /// Returns `Ok(None)` at end of document.
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error>;

    /// Fill `buf` with the next band of the current page.
    ///
    /// `max_rows` bounds the band height. Returns `Ok(None)` at page end.
    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error>;
}
