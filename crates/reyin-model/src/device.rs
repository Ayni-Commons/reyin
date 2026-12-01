//! Device profiles: the Rust form of `profiles/devices/**/*.toml` (snake_case keys).
//!
//! Files write lengths as millimetres (`min_length_mm = 6.35`); in memory they are
//! micrometres. Unknown keys are rejected so typos in profiles fail loudly.

use serde::{Deserialize, Serialize};

use crate::capabilities::{Features, IntRange};
use crate::options::{LabelMode, PrintMethod, Roll};
use crate::units::{Dpi, Um};

/// An owned profile choice and the evidence used to rank it.
///
/// A candidate is not a selected profile or a hardware compatibility guarantee.
/// Resolve `profile_id` through the caller's active catalog so overrides apply.
/// Producers order candidates by their ranking policy, merge duplicate profile
/// ids and retain unique evidence in deterministic order. No raw identifiers or
/// complete profiles are copied into evidence.
///
/// ```
/// use reyin_model::device::{CandidateEvidence, IdentificationCandidate};
/// let candidate = {
///     let temporary_id = String::from("generic-tspl-203");
///     IdentificationCandidate {
///         profile_id: temporary_id.clone(),
///         evidence: vec![CandidateEvidence::CatalogMatch { score: 50 }],
///         identity: None,
///     }
/// }; // temporary discovery/catalog data can now be dropped.
/// let copy = candidate.clone();
/// assert_eq!(candidate, copy);
/// assert_eq!(candidate.profile_id, "generic-tspl-203");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentificationCandidate {
    /// Profile id in the active catalog, never a cached copy of a profile.
    pub profile_id: String,
    /// Unique ranking evidence; empty/duplicate evidence is avoided by producers.
    pub evidence: Vec<CandidateEvidence>,
    /// Optional display identity, separate from the profile/behavior choice.
    /// Producers set it only when a catalog model is actually known; leave it
    /// `None` when the evidence does not identify a model.
    pub identity: Option<CandidateIdentity>,
}

/// Why a profile appears in an identification candidate list.
///
/// Evidence and catalog scores describe hints, not verification or probability.
/// Enum declaration order does not define candidate rank. This is an in-process
/// contract only; no file, journal or cross-language serialization is defined.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CandidateEvidence {
    /// Existing profile matcher evidence, preserving its original score.
    CatalogMatch {
        /// Match strength from 0 to 100; not a confidence percentage.
        score: u8,
    },
    /// The first recognized IEEE-1284 CMD language nominates this profile.
    Ieee1284Command,
    /// Shared USB family evidence nominates a choice without identifying a model.
    SharedUsbFamily,
    /// No supported identity evidence; offer a generic profile for explicit choice.
    GenericFallback,
}

/// Optional owned identity attached to a candidate: what the evidence says the
/// printer likely is, kept separate from which profile drives printing.
///
/// This is display/diagnostic identity, not hardware verification: a named
/// catalog model does not prove the connected device is that model. An unknown
/// identity never authorizes a probe or an automatic selection;
/// [`IdentificationCandidate::profile_id`] remains the behavior choice.
///
/// The type is serde-compatible for in-memory display/diagnostics only (it is
/// not a cache, a file, journal or cross-language wire type; the candidate
/// contract stays in-process). The only producer is the shared setup policy in
/// Which copies these fields from the repository printer index
/// (`docs/data/printer-models.json`) and its reviewed catalog entries, never from
/// raw device observations or serial numbers. Claimed model-picker rows and
/// research-pending index entries never populate `CandidateIdentity`; when the
/// index has no reviewed entry, `identity` stays `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CandidateIdentity {
    /// Stable id from the repository printer index (`docs/data/printer-models.json`),
    /// independent of `IdentificationCandidate::profile_id` (a profile can serve
    /// several models). When the index has no reviewed entry there is no identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Vendor name claimed by the catalog/model index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// Model name claimed by the catalog/model index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Strength of the identity evidence; `Unknown` is the default and is omitted.
    #[serde(default, skip_serializing_if = "IdentityEvidence::is_unknown")]
    pub evidence: IdentityEvidence,
    /// Bounded source references. Entries use `printer-index:<model_id>`; the
    /// printer index holds each entry's URL and checked date, so they are not
    /// duplicated per candidate. Never raw observations, serials or addresses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

/// How strongly the catalog supports a candidate's identity.
///
/// This describes documentation strength only; it is not a probability and does
/// not authorize probing or automatic selection. The enum is non-exhaustive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum IdentityEvidence {
    /// A named model with a reviewed manufacturer page.
    ManufacturerDocumented,
    /// A named model supported only by a source excerpt, not a manufacturer page.
    SourceExcerptOnly,
    /// No model identity; a generic or manual choice applies.
    #[default]
    Unknown,
}

impl IdentityEvidence {
    /// Whether this is the no-model class.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

/// Provider-free setup hints a person can type when their printer is not listed.
///
/// Hints only narrow the displayed generic choices. They never establish
/// identity, authorize an active probe, strengthen a match or select a profile:
/// unknown values (`None`) stay unknown and must not be turned into rules. The
/// shared policy that consumes these hints is a follow-up package; the editor's
/// guided setup is the first consumer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupHints {
    /// Advertised or printed model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Advertised brand name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    /// Command language, using the driver id (`tspl`, `zpl`, `escpos`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// ESC/POS paper width label, for example `58` or `80`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    /// Print resolution in dpi, for example `203`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
}

impl SetupHints {
    /// Whether every hint is unknown. Missing, empty and whitespace-only values
    /// are all unknown; an all-unknown set cannot narrow choices and never
    /// authorizes a probe.
    pub fn is_unknown(&self) -> bool {
        fn unknown(value: &Option<String>) -> bool {
            value.as_deref().is_none_or(|text| text.trim().is_empty())
        }
        unknown(&self.model)
            && unknown(&self.brand)
            && unknown(&self.language)
            && unknown(&self.width)
            && unknown(&self.resolution)
    }
}

/// One printer model (or a generic fallback per language).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceProfile {
    /// File format version.
    pub schema_version: u16,
    /// Unique kebab-case id, for example `zebra-zd421-203`.
    pub id: String,
    /// Vendor name.
    pub vendor: String,
    /// Model name.
    pub model: String,
    /// Driver id, for example `zpl`.
    pub driver: String,
    /// Driver-specific options, validated by `Driver::validate_options`.
    #[serde(default = "empty_object")]
    pub driver_options: serde_json::Value,
    /// Identity rules used to recognise the printer.
    #[serde(rename = "match", default)]
    pub match_rules: MatchRules,
    /// Media handling limits.
    pub media: MediaLimits,
    /// Hardware features.
    #[serde(default = "Features::empty")]
    pub features: Features,
    /// Supported label modes; the first is the default.
    #[serde(default)]
    pub label_modes: Vec<LabelMode>,
    /// Supported print methods; the first is the default.
    #[serde(default)]
    pub print_methods: Vec<PrintMethod>,
    /// Selectable rolls (multi-roll printers only).
    #[serde(default)]
    pub rolls: Vec<Roll>,
    /// Adjustable ranges.
    pub ranges: Ranges,
    /// Transport tuning.
    #[serde(default)]
    pub transport: TransportTuning,
    /// Known quirks.
    #[serde(default)]
    pub quirks: Quirks,
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// Identity rules and explicit-choice hints; the strongest identity rule wins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchRules {
    /// USB vendor and product ids.
    #[serde(default)]
    pub usb: Vec<UsbMatch>,
    /// IEEE 1284 device id: `mfg` exact, `mdl` a regular expression.
    #[serde(default)]
    pub ieee1284: Vec<Ieee1284Match>,
    /// Bluetooth name regular expressions.
    #[serde(default)]
    pub bt_name: Vec<String>,
    /// Bluetooth name regexes that only nominate explicit profile choices.
    /// These hints cannot establish identity, authorize active probes, or
    /// strengthen a BLE-service match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bt_name_hint: Vec<String>,
    /// Advertised BLE service UUIDs.
    #[serde(default)]
    pub ble_service: Vec<uuid::Uuid>,
}

/// A USB match rule: a vendor/product pair, optionally narrowed by the device's
/// product and manufacturer strings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbMatch {
    /// Vendor id.
    pub vid: u16,
    /// Product id.
    pub pid: u16,
    /// Regular expression the USB product string must match. A device that reports
    /// no product string does not match a rule that has one. Use `(?i)` for case
    /// insensitive matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    /// Regular expression the USB manufacturer string must match (same rules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    /// A weak rule only nominates the profile as a candidate (it never wins on its
    /// own). Use it for vendor/product ids shared by unrelated printers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub weak: bool,
}

impl UsbMatch {
    /// A plain vendor/product rule.
    pub const fn new(vid: u16, pid: u16) -> Self {
        Self {
            vid,
            pid,
            product: None,
            manufacturer: None,
            weak: false,
        }
    }
}

/// An IEEE 1284 match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ieee1284Match {
    /// `MFG` value, compared exactly.
    pub mfg: String,
    /// `MDL` regular expression.
    pub mdl: String,
}

/// Media limits of the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaLimits {
    /// Supported resolutions; the first is the default.
    pub resolutions: Vec<Dpi>,
    /// Ask the printer for its resolution (for example `~HI`).
    #[serde(default)]
    pub resolution_query: bool,
    /// Print head width in dots.
    pub max_width_dots: u32,
    /// Shortest label (`min_length_mm` in files).
    #[serde(rename = "min_length_mm", with = "crate::units::mm_serde")]
    pub min_length: Um,
    /// Longest label (`max_length_mm` in files).
    #[serde(rename = "max_length_mm", with = "crate::units::mm_serde")]
    pub max_length: Um,
    /// Dots before the printable area starts.
    #[serde(default)]
    pub print_area_offset_dots: u32,
}

/// Darkness range: percent for users, plus the printer's native scale.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DarknessRange {
    /// Lowest percent.
    pub min: i32,
    /// Highest percent.
    pub max: i32,
    /// Default percent.
    pub default: i32,
    /// Printer's native value at `min` (for example 0 for ZPL `~SD`).
    pub native_min: i32,
    /// Printer's native value at `max` (for example 30 for ZPL `~SD`).
    pub native_max: i32,
}

impl DarknessRange {
    /// Map a percent to the printer's native scale, rounding to nearest.
    pub fn to_native(&self, pct: u8) -> i32 {
        let pct = i64::from(pct.min(100));
        let span = i64::from(self.native_max) - i64::from(self.native_min);
        let v = i64::from(self.native_min) + (span * pct + 50).div_euclid(100);
        v as i32
    }
}

/// Adjustable ranges.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ranges {
    /// Darkness.
    pub darkness: DarknessRange,
    /// Speed in tenths of an inch per second.
    pub speed_ips_x10: IntRange,
    /// Tear-off offset in micrometres.
    #[serde(default)]
    pub tear_offset_um: Option<IntRange>,
    /// Media offset in micrometres.
    #[serde(default)]
    pub media_offset_um: Option<IntRange>,
}

/// Transport tuning per model.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportTuning {
    /// Bytes per write; default 16 KiB for USB and TCP, MTU − 3 for BLE, 990 for Bluetooth Classic.
    #[serde(default)]
    pub chunk_bytes: Option<u32>,
    /// Optional delay between write chunks in milliseconds; used to pace Bluetooth Classic links.
    #[serde(default)]
    pub chunk_delay_ms: Option<u32>,
    /// USB settings.
    #[serde(default)]
    pub usb: Option<UsbTuning>,
    /// BLE settings.
    #[serde(default)]
    pub ble: Option<BleTuning>,
    /// TCP settings.
    #[serde(default)]
    pub tcp: Option<TcpTuning>,
}

/// USB settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbTuning {
    /// Interface number to claim.
    #[serde(default)]
    pub interface: u8,
}

/// BLE settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BleTuning {
    /// MTU to request.
    #[serde(default)]
    pub mtu_target: Option<u16>,
    /// Use write-without-response.
    #[serde(default)]
    pub write_without_response: bool,
    /// Pause between chunks.
    #[serde(default)]
    pub chunk_delay_ms: u16,
    /// Service UUID to write to, if not the profile's first `ble_service`.
    #[serde(default)]
    pub service: Option<uuid::Uuid>,
    /// Characteristic to write to.
    #[serde(default)]
    pub write_characteristic: Option<uuid::Uuid>,
    /// Characteristic to subscribe to for replies.
    #[serde(default)]
    pub notify_characteristic: Option<uuid::Uuid>,
}

/// TCP settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TcpTuning {
    /// Port; default 9100.
    #[serde(default)]
    pub port: Option<u16>,
}

/// Known quirks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quirks {
    /// Send a reset before each job.
    #[serde(default)]
    pub needs_reset_before_job: bool,
    /// Status queries only work while idle.
    #[serde(default)]
    pub status_only_when_idle: bool,
    /// Bitmap bits are inverted (1 = white).
    #[serde(default)]
    pub inverted_bitmap: bool,
    /// Feed one label after media is reloaded.
    #[serde(default)]
    pub feed_after_reload: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_name_hints_default_and_round_trip_without_identity_rules() {
        let empty: MatchRules = serde_json::from_str("{}").expect("old shape");
        assert!(empty.bt_name_hint.is_empty());
        assert!(
            serde_json::to_value(&empty)
                .expect("serialize")
                .get("bt_name_hint")
                .is_none()
        );
        let raw = r#"{"bt_name_hint":["(?i)^BlueTooth Printer$"]}"#;
        let hints: MatchRules = serde_json::from_str(raw).expect("hint rule");
        assert_eq!(hints.bt_name_hint, ["(?i)^BlueTooth Printer$"]);
        assert!(hints.bt_name.is_empty());
        assert!(hints.ble_service.is_empty());
        let back: MatchRules =
            serde_json::from_value(serde_json::to_value(&hints).expect("serialize"))
                .expect("round trip");
        assert_eq!(hints, back);
        let toml: MatchRules =
            toml::from_str(r#"bt_name_hint = ["(?i)^BlueTooth Printer$"]"#).expect("TOML hint");
        assert_eq!(toml, hints);
        for invalid in [
            r#"{"bt_name_hint":null}"#,
            r#"{"bt_name_hint":"name"}"#,
            r#"{"bt_name_hint":[1]}"#,
            r#"{"bt_name_hints":[]}"#,
        ] {
            assert!(
                serde_json::from_str::<MatchRules>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn usb_match_serde_round_trips_and_stays_minimal() {
        let plain = UsbMatch::new(0x0A5F, 0x0181);
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            r#"{"vid":2655,"pid":385}"#
        );
        let rich = UsbMatch {
            product: Some("(?i)label".into()),
            manufacturer: Some("^Printer$".into()),
            weak: true,
            ..UsbMatch::new(0x0416, 0x5011)
        };
        let back: UsbMatch = serde_json::from_str(&serde_json::to_string(&rich).unwrap()).unwrap();
        assert_eq!(back, rich);
        // An old reader's shape (no new fields) still parses; unknown keys stay an error.
        assert_eq!(
            serde_json::from_str::<UsbMatch>(r#"{"vid":1,"pid":2}"#).unwrap(),
            UsbMatch::new(1, 2)
        );
        assert!(serde_json::from_str::<UsbMatch>(r#"{"vid":1,"pid":2,"nope":true}"#).is_err());
    }

    #[test]
    fn darkness_maps_to_native_scale() {
        let d = DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 0,
            native_max: 30,
        };
        assert_eq!(d.to_native(0), 0);
        assert_eq!(d.to_native(50), 15);
        assert_eq!(d.to_native(100), 30);
        assert_eq!(d.to_native(255), 30);
        let neg = DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: -15,
            native_max: 15,
        };
        assert_eq!(neg.to_native(0), -15);
        assert_eq!(neg.to_native(50), 0);
    }

    #[test]
    fn candidate_identity_defaults_and_round_trips() {
        // Backward compatibility: an absent identity and absent optional fields.
        let empty: CandidateIdentity = serde_json::from_str("{}").expect("old identity");
        assert_eq!(empty, CandidateIdentity::default());
        assert_eq!(empty.evidence, IdentityEvidence::Unknown);
        let value = serde_json::to_value(&empty).expect("serialize");
        assert!(value.get("modelId").is_none());
        assert!(value.get("sources").is_none());
        assert!(
            value.get("evidence").is_none(),
            "unknown evidence is omitted"
        );
        let raw = r#"{"modelId":"tsc-te210-203","vendor":"TSC","model":"TE210","evidence":"manufacturer-documented","sources":["printer-index:tsc-te210-203"]}"#;
        let named: CandidateIdentity = serde_json::from_str(raw).expect("named identity");
        assert_eq!(named.evidence, IdentityEvidence::ManufacturerDocumented);
        let back: CandidateIdentity =
            serde_json::from_value(serde_json::to_value(&named).expect("ser")).expect("de");
        assert_eq!(back, named);
        let excerpt: CandidateIdentity =
            serde_json::from_str(r#"{"evidence":"source-excerpt-only"}"#).expect("excerpt");
        assert_eq!(excerpt.evidence, IdentityEvidence::SourceExcerptOnly);
        let back: CandidateIdentity =
            serde_json::from_value(serde_json::to_value(&excerpt).expect("ser")).expect("de");
        assert_eq!(back, excerpt);
        // Unknown and snake_case keys stay errors.
        assert!(serde_json::from_str::<CandidateIdentity>(r#"{"model_id":"x"}"#).is_err());
        assert!(serde_json::from_str::<CandidateIdentity>(r#"{"evidence":"certain"}"#).is_err());
    }

    #[test]
    fn unknown_identity_never_claims_a_model() {
        let unknown = CandidateIdentity::default();
        assert!(unknown.model_id.is_none() && unknown.model.is_none() && unknown.vendor.is_none());
        assert_eq!(unknown.evidence, IdentityEvidence::Unknown);
        assert!(unknown.sources.is_empty());
    }

    #[test]
    fn setup_hints_default_to_unknown_and_round_trip() {
        let unknown = SetupHints::default();
        assert!(unknown.is_unknown());
        // An absent object is the all-unknown default.
        let empty: SetupHints = serde_json::from_str("{}").expect("empty hints");
        assert_eq!(empty, SetupHints::default());
        // Empty and whitespace-only values are unknown, not filters.
        for blank in [
            SetupHints {
                model: Some(String::new()),
                ..SetupHints::default()
            },
            SetupHints {
                brand: Some("   ".into()),
                ..SetupHints::default()
            },
            SetupHints {
                language: Some("\t".into()),
                ..SetupHints::default()
            },
        ] {
            assert!(blank.is_unknown());
        }
        // Every field alone is enough to make the set known.
        for one in [
            SetupHints {
                model: Some("TE210".into()),
                ..SetupHints::default()
            },
            SetupHints {
                brand: Some("TSC".into()),
                ..SetupHints::default()
            },
            SetupHints {
                language: Some("tspl".into()),
                ..SetupHints::default()
            },
            SetupHints {
                width: Some("58".into()),
                ..SetupHints::default()
            },
            SetupHints {
                resolution: Some("203".into()),
                ..SetupHints::default()
            },
        ] {
            assert!(!one.is_unknown());
        }
        let typed = SetupHints {
            language: Some("tspl".into()),
            resolution: Some("203".into()),
            ..SetupHints::default()
        };
        assert!(!typed.is_unknown());
        let back: SetupHints =
            serde_json::from_value(serde_json::to_value(&typed).expect("ser")).expect("de");
        assert_eq!(back, typed);
        assert!(
            serde_json::to_value(&unknown)
                .expect("serialize")
                .get("brand")
                .is_none()
        );
        assert!(serde_json::from_str::<SetupHints>(r#"{"language":5}"#).is_err());
        assert!(serde_json::from_str::<SetupHints>(r#"{"unknownHint":"x"}"#).is_err());
    }
}
