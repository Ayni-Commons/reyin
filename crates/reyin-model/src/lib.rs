//! Shared vocabulary and contracts for Reyin: units, print options, capabilities,
//! printer status, media and device profiles, the label document, raster bands, and the
//! [`Driver`](driver::Driver) and [`Transport`](transport::Transport) traits.
//!
//! This crate has no I/O, no platform code and no runtime.
//!
//! ```
//! use reyin_model::prelude::*;
//!
//! // Layers merge: the job wins over the media profile.
//! let media = PrintOptions { darkness_pct: Some(40), media_size: Some(MediaSize { width: Um::from_mm(100), length: Some(Um::from_mm(150)) }), ..Default::default() };
//! let job = PrintOptions { darkness_pct: Some(70), ..Default::default() };
//! let merged = job.over(&media);
//! assert_eq!(merged.darkness_pct, Some(70));
//!
//! // Conversion to dots happens once, at rasterization.
//! assert_eq!(Um::from_mm(100).to_dots(203), Dots(799));
//! ```
#![forbid(unsafe_code)]

pub mod capabilities;
pub mod device;
pub mod document;
pub mod driver;
pub mod error;
pub mod event;
pub mod geometry;
pub mod ids;
pub mod label;
pub mod media;
pub mod options;
pub mod paper;
pub mod queue;
pub mod raster;
pub mod status;
#[cfg(feature = "testing")]
pub mod testing;
pub mod transport;
pub mod units;

pub use error::{Error, ErrorCode};

/// The most used types in one import.
pub mod prelude {
    pub use crate::capabilities::{Capabilities, Features, IntRange};
    pub use crate::device::DeviceProfile;
    pub use crate::document::{Document, DocumentFormat, Language};
    pub use crate::driver::{
        Confirmation, Driver, InteractiveEncoder, JobEncoder, RawFilter, RawRefusal,
        RawRefusalKind, RawScope, ReplyFraming, StatusParse, Step,
    };
    pub use crate::error::{Error, ErrorCode};
    pub use crate::event::{Event, JobState, PauseReason};
    pub use crate::geometry::{DotRect, Margins, Rect, Rotation};
    pub use crate::ids::{DocumentId, JobId, PrinterId, ProfileId};
    pub use crate::label::{Element, LabelDocument};
    pub use crate::media::{MediaKind, MediaProfile, MediaSize};
    pub use crate::options::{LabelMode, MediaTracking, PrintOptions, ResolvedOptions};
    pub use crate::raster::{JobSetup, PageSetup, RasterBand};
    pub use crate::status::{PrinterState, PrinterStatus, StateReason};
    pub use crate::transport::{
        DeviceAddress, Transport, TransportError, TransportKind, TransportProvider,
    };
    pub use crate::units::{Dots, Dpi, Um};
}
