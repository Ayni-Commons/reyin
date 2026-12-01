//! What a printer can do.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::options::{LabelMode, MediaTracking, PrintMethod, Roll};
use crate::units::{Dots, Dpi, Um};

bitflags::bitflags! {
    /// Hardware features. Serialized as a list of snake_case names (`["cutter", "gap_sensor"]`).
    #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Features: u32 {
        /// Has a cutter.
        const CUTTER          = 1 << 0;
        /// Has a peeler (label dispenser).
        const PEELER          = 1 << 1;
        /// Has a tear bar.
        const TEAR_BAR        = 1 << 2;
        /// Can sense gaps between die-cut labels.
        const GAP_SENSOR      = 1 << 3;
        /// Can sense black marks.
        const MARK_SENSOR     = 1 << 4;
        /// Supports continuous media.
        const CONTINUOUS      = 1 << 5;
        /// Has more than one roll.
        const MULTI_ROLL      = 1 << 6;
        /// The printer answers status requests.
        const STATUS_QUERY    = 1 << 7;
        /// Can draw barcodes natively.
        const NATIVE_BARCODES = 1 << 8;
        /// Uses a ribbon (thermal transfer).
        const RIBBON          = 1 << 9;
        /// Can calibrate its media sensor on command.
        const CALIBRATE       = 1 << 10;
        /// Stores darkness, speed and similar settings.
        const PERSIST_SETTINGS= 1 << 11;
        /// Has a rewinder.
        const REWINDER        = 1 << 12;
    }
}

const FEATURE_NAMES: &[(&str, Features)] = &[
    ("cutter", Features::CUTTER),
    ("peeler", Features::PEELER),
    ("tear_bar", Features::TEAR_BAR),
    ("gap_sensor", Features::GAP_SENSOR),
    ("mark_sensor", Features::MARK_SENSOR),
    ("continuous", Features::CONTINUOUS),
    ("multi_roll", Features::MULTI_ROLL),
    ("status_query", Features::STATUS_QUERY),
    ("native_barcodes", Features::NATIVE_BARCODES),
    ("ribbon", Features::RIBBON),
    ("calibrate", Features::CALIBRATE),
    ("persist_settings", Features::PERSIST_SETTINGS),
    ("rewinder", Features::REWINDER),
];

impl Features {
    /// The flag for a snake_case name, if known.
    pub fn from_snake_name(name: &str) -> Option<Self> {
        FEATURE_NAMES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| *f)
    }

    /// Snake_case names of the set flags, in declaration order.
    pub fn names(self) -> Vec<&'static str> {
        FEATURE_NAMES
            .iter()
            .filter(|(_, f)| self.contains(*f))
            .map(|(n, _)| *n)
            .collect()
    }
}

impl Serialize for Features {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.names().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Features {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let mut out = Features::empty();
        for n in names {
            out |= Features::from_snake_name(&n)
                .ok_or_else(|| serde::de::Error::custom(format!("unknown feature `{n}`")))?;
        }
        Ok(out)
    }
}

/// An inclusive integer range with a default value.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntRange {
    /// Smallest allowed value.
    pub min: i32,
    /// Largest allowed value.
    pub max: i32,
    /// Value used when nothing else is set.
    pub default: i32,
}

impl IntRange {
    /// Whether `v` lies in `min..=max`.
    pub fn contains(&self, v: i32) -> bool {
        (self.min..=self.max).contains(&v)
    }
}

/// Capabilities of one printer, as the driver reports them for a profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Supported resolutions; the first is the default.
    pub resolutions: Vec<Dpi>,
    /// Print head width in dots.
    pub max_width: Dots,
    /// Shortest printable label.
    pub min_length: Um,
    /// Longest printable label.
    pub max_length: Um,
    /// Supported label modes; the first is the default.
    pub label_modes: Vec<LabelMode>,
    /// Supported media tracking; the first is the default.
    pub media_tracking: Vec<MediaTracking>,
    /// Supported print methods; the first is the default.
    pub print_methods: Vec<PrintMethod>,
    /// Darkness in percent (0..=100) with the printer's default.
    pub darkness_pct: IntRange,
    /// Speed in tenths of an inch per second.
    pub speed_ips_x10: IntRange,
    /// Tear-off offset range in micrometres, if adjustable.
    pub tear_offset: Option<IntRange>,
    /// Media offset (top and left) range in micrometres, if adjustable.
    pub media_offset: Option<IntRange>,
    /// Selectable rolls; empty means one main roll.
    pub rolls: Vec<Roll>,
    /// Hardware features.
    pub features: Features,
    /// Whether the link can carry replies from the printer.
    pub bidirectional: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_round_trip_as_names() {
        let f = Features::CUTTER | Features::GAP_SENSOR | Features::PERSIST_SETTINGS;
        let json = serde_json::to_string(&f).unwrap_or_default();
        assert_eq!(json, r#"["cutter","gap_sensor","persist_settings"]"#);
        assert_eq!(serde_json::from_str::<Features>(&json).ok(), Some(f));
        assert_eq!(
            serde_json::from_str::<Features>("[]").ok(),
            Some(Features::empty())
        );
    }

    #[test]
    fn unknown_feature_is_an_error() {
        assert!(serde_json::from_str::<Features>(r#"["laser"]"#).is_err());
        assert!(serde_json::from_str::<Features>(r#""cutter""#).is_err());
    }

    #[test]
    fn every_flag_has_a_name() {
        assert_eq!(Features::all().names().len(), FEATURE_NAMES.len());
    }
}
