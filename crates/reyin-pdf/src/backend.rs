//! The backend traits and per-job options.

use bytes::Bytes;
use reyin_model::Error;
use reyin_model::units::Dpi;

/// A PDF rendering engine: PDFium, a platform system renderer, or a worker
/// process that proxies one.
///
/// Implementations must be total: malformed or hostile documents return an
/// [`Error`], never panic, and never allocate in proportion to unvalidated
/// attacker-controlled lengths.
pub trait PdfBackend: Send + Sync {
    /// Open `data` (the complete PDF file) as a document.
    ///
    /// `password` is the user password for encrypted documents. A missing or
    /// wrong password must fail with [`reyin_model::ErrorCode::EAuth`].
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error>;
}

/// One opened PDF document.
///
/// Page indices are 0-based. Size is in points (1/72 inch, ISO 32000),
/// measured after applying the page's `/Rotate`.
pub trait PdfDocument: Send {
    /// Number of pages in the document.
    fn page_count(&self) -> u32;

    /// Page size in points, after rotation, or an error for an out-of-range index.
    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error>;

    /// Render the horizontal strip `[y0_px, y0_px + rows)` of page `index`
    /// into 8-bit grey (0 = black, 255 = white).
    ///
    /// The page pixel width at `dpi` is `round(page_width_pt * dpi.x / 72)`;
    /// `out.len()` must be exactly that width times `rows`. Rows are written
    /// densely (stride = width). Pixels above, below or beside the page are
    /// white. The strip is taken from the top of the page (PDF device space).
    ///
    /// Implementations render at most `rows` pixel rows per call (banding), so
    /// peak memory stays flat in the page length.
    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error>;
}

/// Per-job options for [`source`](crate::source).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PdfOptions {
    /// User password for encrypted documents.
    pub password: Option<String>,
    /// Maximum number of pages to accept; documents with more pages fail with
    /// [`reyin_model::ErrorCode::EDocumentTooLarge`]. `0` means the default
    /// ([`MAX_PAGES`](Self::MAX_PAGES)).
    pub max_pages: u32,
    /// How to crop oversized host pages (carrier labels on Letter/A4).
    pub crop: CropMode,
}

impl PdfOptions {
    /// The default page limit (see the crate spec, "Limits").
    pub const MAX_PAGES: u32 = 500;

    /// The effective page limit.
    pub fn effective_max_pages(&self) -> u32 {
        if self.max_pages == 0 {
            Self::MAX_PAGES
        } else {
            self.max_pages.min(crate::source::MAX_PAGES_HARD_LIMIT)
        }
    }
}

/// How to treat host pages that are larger than the label.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum CropMode {
    /// Render the full page.
    #[default]
    None,
    /// Detect a label-sized content region on a Letter/A4 host page and crop
    /// to it (see the crate spec, "Auto label crop").
    AutoLabel,
}
