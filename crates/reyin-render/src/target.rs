//! The device a label is laid out for.

use reyin_model::document::Language;
use reyin_model::geometry::Rotation;
use reyin_model::media::MediaProfile;
use reyin_model::options::ResolvedOptions;
use reyin_model::units::{Dots, Dpi};

/// The rendering target: a device, its loaded media and the resolved job options.
///
/// Built by the core engine from the device profile, the media profile and the merged
/// print options; validated by [`Renderer::layout`](crate::Renderer::layout).
#[derive(Clone, Debug)]
pub struct DeviceTarget {
    /// Print resolution; both components must be > 0.
    pub dpi: Dpi,
    /// Printable width, bounded by the print head.
    pub head_width: Dots,
    /// Rotation applied by the printer's feed path (from the device profile). Composed
    /// with the label `orientation` as the final transform of the page.
    pub feed_rotation: Rotation,
    /// The loaded stock. `size` describes one label cell (see multi-up in the spec);
    /// `margins` are the safe area for `LayoutWarning::OutsideSafeArea`.
    pub media: MediaProfile,
    /// Driver language; `RawPassthrough` elements in another language fail layout.
    pub language: Language,
    /// Resolved options for the job.
    pub options: ResolvedOptions,
}

/// Options for [`Renderer::preview_png`](crate::Renderer::preview_png).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PreviewOptions {
    /// Integer upscale of the preview (1 = device dots map 1:1 to PNG pixels).
    pub scale: u8,
    /// Draw guides: the safe area (dashed) and the print-head limit (solid).
    pub guides: bool,
    /// Shade the region the head cannot print (beyond `head_width`) in gray.
    pub show_unprintable: bool,
}

impl Default for PreviewOptions {
    /// `scale: 1`, no guides, unprintable region not shaded.
    fn default() -> Self {
        Self {
            scale: 1,
            guides: false,
            show_unprintable: false,
        }
    }
}
