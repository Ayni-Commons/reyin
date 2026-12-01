//! QR payloads, fitting and verification for Reyin.
//!
//! Build static QR payloads in standard formats, encode them, decide whether they fit a
//! label at a given DPI (error correction M by default; L is allowed and falls back with a
//! warning when nothing stronger fits), and verify that a rendered 1-bit region decodes.
//!
//! See the standards in
//! `docs/standards/qr-code.md` and `docs/standards/qr-payload-formats.md`.
//!
//! ```
//! use reyin_model::units::{Dpi, Dots};
//! use reyin_qr::{Ecc, FitRequest, FitResult, Payload, fit};
//!
//! // A URL payload is serialized exactly as a phone expects it.
//! let payload = Payload::Url {
//!     url: "https://example.com/labels".into(),
//! };
//! assert_eq!(payload.serialize(), "https://example.com/labels");
//!
//! // Encode, then find the smallest symbol (at ECC M or the strongest weaker level that fits) that a 30x20 mm
//! // label area at 203 dpi.
//! let encoded = payload.encode().expect("short payload encodes");
//! let area = (Dots(600), Dots(400)); // 75 x 50 mm at 203 dpi
//! let request = FitRequest::new(encoded, area, Dpi::square(203));
//! match fit(&request) {
//!     FitResult::Fits {
//!         version,
//!         ecc,
//!         module_dots,
//!         ..
//!     } => {
//!         assert!(version >= 1);
//!         assert_ne!(ecc, Ecc::H); // a short URL does not need level H
//!         assert!(module_dots >= 3);
//!     }
//!     other => panic!("a short URL must fit a 75 mm label: {other:?}"),
//! }
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ecc;
mod encode;
mod error;
mod export;
mod fit;
mod formats;
mod logo;
mod matrix;
mod payload;
mod verify;

pub use ecc::Ecc;
pub use encode::EncodedPayload;
pub use error::Error;
pub use export::{to_png, to_svg};
pub use fit::{FitRequest, FitResult, Suggestion, best_fit, capacity_bytes, fit};
pub use logo::{LogoError, LogoSpec, check_logo};
pub use matrix::{QrMatrix, RasterRegion};
pub use payload::{
    CalendarEvent, Contact, CryptoScheme, FieldIssue, Payload, Severity, VcardVersion, WifiSecurity,
};
pub use verify::{RenderVariant, VerifyFailure, verify};
