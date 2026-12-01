//! Document-size limits shared by every decoder.

/// Maximum dimensions for a decoded document.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum page width in pixels.
    pub max_width_px: u32,
    /// Maximum page height in pixels.
    pub max_height_px: u32,
    /// Maximum number of pages.
    pub max_pages: u32,
    /// Maximum number of bytes to read from the source.
    pub max_bytes: u64,
}

impl Limits {
    /// A limit set large enough for continuous-label jobs.
    pub fn large() -> Self {
        Self {
            max_width_px: 2400,
            max_height_px: 24_000,
            max_pages: 1,
            max_bytes: 256 * 1024 * 1024,
        }
    }
}

impl Default for Limits {
    /// Conservative defaults for office label sizes (4×6 in at 600 dpi).
    fn default() -> Self {
        Self {
            max_width_px: 2400,
            max_height_px: 3600,
            max_pages: 100,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}
