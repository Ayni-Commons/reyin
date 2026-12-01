//! Embedded auxiliary profile tables that other crates consume.
//!
//! The data lives in this crate's `profiles/` directory so every publishable
//! workspace crate is a self-contained `.crate`. Consumers (for example
//! `reyin-transport-ble`) use these accessors instead of reading the repository
//! tree with `include_str!`/`include_dir!` at build time.

use std::sync::OnceLock;

use reyin_model::device::{IdentityEvidence, Ieee1284Match, UsbMatch};
use serde::Deserialize;
use uuid::Uuid;

/// One row of the bundled `profiles/ble-services.toml` table.
///
/// The table is data, not code: rows live in the workspace profile data and are
/// validated by `cargo xtask check-profiles`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BleServiceRow {
    /// Stable kebab-case row identifier.
    pub id: String,
    /// GATT service UUID.
    pub service_uuid: Uuid,
    /// Documented write characteristic UUID.
    pub write_characteristic_uuid: Uuid,
    /// Documented notify/indicate characteristic UUIDs, in preference order.
    pub notify_characteristic_uuids: Vec<Uuid>,
    /// Printers or transports the row applies to (`used_by` in the data file).
    pub used_by: Vec<String>,
    /// Verification marker: `documented` or `verify`.
    pub verification: String,
}

/// The bundled BLE service table and its declared schema version.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BleServicesFile {
    /// Declared schema version; only 1 is supported.
    pub(crate) schema_version: u16,
    /// Service rows, in file order.
    pub(crate) services: Vec<BleServiceRow>,
}

pub(crate) fn parse_ble_services(text: &str) -> Result<BleServicesFile, toml::de::Error> {
    toml::from_str(text)
}

/// The compiled-in BLE service table from `profiles/ble-services.toml`.
///
/// Parsed once on first use. `cargo xtask check-profiles` validates the same
/// file, so a malformed table fails CI before release.
pub fn ble_services() -> &'static [BleServiceRow] {
    static SERVICES: OnceLock<BleServicesFile> = OnceLock::new();
    let file = SERVICES.get_or_init(|| {
        parse_ble_services(include_str!("../profiles/ble-services.toml")).expect(
            "embedded profiles/ble-services.toml must parse; `cargo xtask check-profiles` validates it",
        )
    });
    assert_eq!(
        file.schema_version, 1,
        "unsupported embedded ble-services schema_version"
    );
    &file.services
}

/// One explicit family/model choice from the bundled compatibility leads.
///
/// These are claimed family hints, never discovery match rules or evidence that
/// every brand/model combination exists. Resolve `profile_id` through the active
/// [`crate::Catalog`] only after the user chooses a family.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ModelPickerRow {
    /// Stable family identifier, independent of model or brand spelling.
    pub id: String,
    /// Shared USB vendor id; insufficient to identify a command language.
    pub usb_vid: u16,
    /// Shared USB product id; insufficient to identify a command language.
    pub usb_pid: u16,
    /// Model names listed for this family, without invented brand combinations.
    pub models: Vec<String>,
    /// Advertised brand hints; not verified aliases for every listed model.
    pub brand_hints: Vec<String>,
    /// Existing family profile to resolve through the caller's active catalog.
    pub profile_id: String,
    /// Unverified family specifications, including paper rather than print width.
    pub claimed_specs: String,
    /// Evidence provenance and date; not a vendor certification.
    pub source: String,
    /// Evidence status: currently only `claimed` is supported.
    pub verification: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelPickerFile {
    pub(crate) schema_version: u16,
    pub(crate) families: Vec<ModelPickerRow>,
}

pub(crate) fn parse_model_picker(text: &str) -> Result<ModelPickerFile, toml::de::Error> {
    toml::from_str(text)
}

/// How a catalog lead was evidenced. This is documentation strength, never a
/// probability, and never a hardware-compatibility claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum LeadConfidence {
    /// A manufacturer page documents the model and its identifiers.
    ManufacturerDocumented,
    /// A USB ID database or vendor document names the VID:PID.
    DocumentedUsbId,
    /// Only a primary-source excerpt supports the lead.
    SourceExcerptOnly,
    /// A community observation supports the lead.
    CommunityObservation,
    /// A marketplace listing supports the lead.
    Marketplace,
    /// A claimed, unverified family lead.
    Claimed,
}

impl LeadConfidence {
    /// The suggestion score contributed to a candidate, always below the 60/100
    /// automatic-selection threshold so a lead is never auto-selected.
    pub fn suggestion_score(self) -> u8 {
        match self {
            Self::ManufacturerDocumented | Self::DocumentedUsbId => 55,
            Self::SourceExcerptOnly => 45,
            Self::CommunityObservation => 35,
            Self::Marketplace => 25,
            Self::Claimed => 20,
        }
    }

    /// The identity-evidence class shown to the user.
    pub fn identity_evidence(self) -> IdentityEvidence {
        match self {
            Self::ManufacturerDocumented => IdentityEvidence::ManufacturerDocumented,
            _ => IdentityEvidence::SourceExcerptOnly,
        }
    }
}

/// One editable identification lead. It is a suggestion with a disclaimer, not
/// a runtime match rule and not a hardware-compatibility guarantee.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentificationLead {
    /// Stable kebab-case lead id, also the source reference.
    pub id: String,
    /// Vendor name as claimed by the sources.
    pub vendor: String,
    /// Model names claimed by the sources.
    pub models: Vec<String>,
    /// Suggested profile to resolve through the active catalog, or the empty
    /// string when no profile exists (the lead is then informational only).
    pub profile_hint: String,
    /// Evidence strength.
    pub confidence: LeadConfidence,
    /// USB identity hints; a weak rule only suggests, never identifies.
    #[serde(default)]
    pub usb: Vec<UsbMatch>,
    /// IEEE-1284 identity hints.
    #[serde(default)]
    pub ieee1284: Vec<Ieee1284Match>,
    /// Bluetooth-name regular expressions that only suggest.
    #[serde(default)]
    pub bt_names: Vec<String>,
    /// Advertised BLE service UUIDs that only suggest.
    #[serde(default)]
    pub ble_services: Vec<Uuid>,
    /// Bounded source URLs.
    pub sources: Vec<String>,
    /// Claimed category and functionality, for the confidence note.
    pub claimed_specs: String,
    /// The user-facing disclaimer.
    pub disclaimer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeadsFile {
    pub(crate) schema_version: u16,
    pub(crate) leads: Vec<IdentificationLead>,
}

pub(crate) fn parse_leads(text: &str) -> Result<LeadsFile, toml::de::Error> {
    toml::from_str(text)
}

/// Bundled identification leads in stable file order. Editable in
/// `profiles/identification-leads.toml`; validated by `cargo xtask check-profiles`.
pub fn identification_leads() -> &'static [IdentificationLead] {
    static LEADS: OnceLock<LeadsFile> = OnceLock::new();
    let file = LEADS.get_or_init(|| {
        parse_leads(include_str!("../profiles/identification-leads.toml"))
            .expect("embedded identification-leads.toml must parse; cargo xtask check-profiles validates it")
    });
    assert_eq!(
        file.schema_version, 1,
        "unsupported identification-leads schema_version"
    );
    &file.leads
}

/// Bundled model-selection hints in stable file order.
///
/// No row is an automatic match. Runtime override directories do not replace
/// this table; resolve a chosen row's profile id in your active catalog so device
/// profile overrides still apply. The table is validated with the catalog.
///
/// ```
/// let row = &reyin_profiles::model_picker_rows()[0];
/// let catalog = reyin_profiles::Catalog::builtin();
/// assert_eq!(row.verification, "claimed");
/// assert!(catalog.device(&row.profile_id).is_some());
/// ```
pub fn model_picker_rows() -> &'static [ModelPickerRow] {
    static PICKER: OnceLock<ModelPickerFile> = OnceLock::new();
    let file = PICKER.get_or_init(|| {
        // Validates the embedded table, including profile references, once.
        let _ = crate::Catalog::builtin();
        parse_model_picker(include_str!("../profiles/model-picker.toml"))
            .expect("embedded model picker must parse; catalog validation checks it")
    });
    &file.families
}
