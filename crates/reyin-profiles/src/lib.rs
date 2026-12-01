//! Embedded device profiles, media catalogs, runtime overrides, and device matching.
//!
//! ```
//! use reyin_model::document::Language;
//! use reyin_model::transport::DeviceIds;
//! use reyin_profiles::Catalog;
//!
//! let catalog = Catalog::builtin();
//! assert!(catalog.match_device(&DeviceIds::default()).is_empty());
//! if let Some(profile) = catalog.generic(Language::Zpl) {
//!     assert_eq!(profile.driver, "zpl");
//! }
//! ```
#![forbid(unsafe_code)]

mod catalog;
mod embedded;
mod matching;
mod policy;
#[cfg(test)]
mod tests;
mod validate;

pub use catalog::{Catalog, validate_directory};
pub use embedded::{
    BleServiceRow, IdentificationLead, LeadConfidence, ModelPickerRow, ble_services,
    identification_leads, model_picker_rows,
};
pub use matching::{Match, MatchedRule, WEAK_USB_SCORE};
pub use policy::{GENERIC_PROFILE_IDS, guess_language, identification_candidates};
pub use reyin_model::device::DeviceProfile;
pub use reyin_model::media::MediaProfile;
pub use validate::{ProfileIssue, validate};
