//! Job inputs.

use serde::{Deserialize, Serialize};

use crate::label::LabelDocument;

/// A printer command language.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    /// Zebra ZPL II.
    Zpl,
    /// Eltron/Zebra EPL2.
    Epl,
    /// TSC TSPL/TSPL2.
    Tspl,
    /// Zebra CPCL.
    Cpcl,
    /// ESC/POS raster.
    EscPos,
    /// Brother QL/PT raster.
    BrotherRaster,
    /// DYMO LabelWriter.
    DymoLw,
    /// Niimbot protocol.
    Niimbot,
    /// "Cat printer" (GB0x/MX0x) protocol.
    CatPrinter,
    /// Anything else, by name.
    Other(String),
}

/// Format of a job document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum DocumentFormat {
    /// Raw printer commands in a language.
    Raw(Language),
    /// PNG image.
    Png,
    /// JPEG image.
    Jpeg,
    /// PWG Raster.
    PwgRaster,
    /// Apple raster (URF).
    Urf,
    /// PDF.
    Pdf,
    /// A Reyin label document (JSON).
    Label,
}

/// A job's input.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Document {
    /// Bytes in memory.
    Bytes {
        /// Format.
        format: DocumentFormat,
        /// Content.
        data: bytes::Bytes,
    },
    /// A file on disk; `format: None` means detect from the content.
    File {
        /// Format, if known.
        format: Option<DocumentFormat>,
        /// Path.
        path: std::path::PathBuf,
    },
    /// A label document with data-merge records (one label per record; none = one label).
    Label {
        /// The document.
        doc: Box<LabelDocument>,
        /// Records.
        data: Vec<serde_json::Map<String, serde_json::Value>>,
    },
}
