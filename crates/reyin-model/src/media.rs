//! Media (label stock) profiles.

use serde::{Deserialize, Serialize};

use crate::geometry::Margins;
use crate::ids::{PrinterId, ProfileId};
use crate::options::PrintOptions;
use crate::units::{Dpi, Um};

/// Kind of label stock.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaKind {
    /// Die-cut labels with gaps.
    DieCut,
    /// Labels or tags with black marks.
    BlackMark,
    /// Continuous label tape.
    Continuous,
    /// Receipt paper.
    Receipt,
    /// Tags (for example hang tags with holes).
    Tag,
}

/// Physical size of one label stock; `length: None` means continuous.
/// Raster dimensions can be smaller than the stock and belong in `PageSetup`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSize {
    /// Physical stock width, which may exceed the printable head width.
    pub width: Um,
    /// Physical length along the feed; `None` for continuous media.
    pub length: Option<Um>,
}

/// Which resolution to render at.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpiChoice {
    /// Always this resolution.
    Fixed(Dpi),
    /// The printer's resolution.
    UsePrinter,
}

/// A saved label stock with its print settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaProfile {
    /// File format version.
    pub schema_version: u16,
    /// Profile id.
    pub id: ProfileId,
    /// Display name.
    pub name: String,
    /// Kind of stock.
    pub kind: MediaKind,
    /// Label size.
    pub size: MediaSize,
    /// Gap or black-mark length.
    pub gap_or_mark: Option<Um>,
    /// Labels side by side (≥ 1).
    pub labels_across: u8,
    /// Gap between labels side by side.
    pub column_gap: Um,
    /// Corner radius, for previews only.
    pub corner_radius: Um,
    /// Safe area.
    pub margins: Margins,
    /// Resolution choice.
    pub dpi: DpiChoice,
    /// Darkness, speed, label mode, offsets, roll.
    pub options: PrintOptions,
    /// Printer this stock is loaded in, if pinned.
    pub pinned_printer: Option<PrinterId>,
    /// Vendor part number, for example `DK-22205` or `30252`.
    pub vendor_code: Option<String>,
}

impl MediaProfile {
    /// Problems with this profile (empty when valid).
    pub fn validate(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.labels_across == 0 {
            out.push("labelsAcross must be at least 1".into());
        }
        if self.size.width.0 <= 0 {
            out.push("size.width must be positive".into());
        }
        if matches!(self.size.length, Some(l) if l.0 <= 0) {
            out.push("size.length must be positive".into());
        }
        if self.kind == MediaKind::Continuous && self.size.length.is_some() {
            out.push("continuous media has no fixed length".into());
        }
        if self.name.trim().is_empty() {
            out.push("name must not be empty".into());
        }
        out
    }
}
