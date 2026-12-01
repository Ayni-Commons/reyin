//! Printer status, mirroring IPP `printer-state` and `printer-state-reasons`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::media::MediaKind;
use crate::options::MediaTracking;
use crate::units::Um;

/// Overall printer state (IPP `printer-state`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrinterState {
    /// Ready, nothing printing.
    Idle,
    /// Printing.
    Processing,
    /// Cannot print until something is fixed.
    Stopped,
}

/// Why the printer is in its state (IPP `printer-state-reasons` keywords).
///
/// Serialized as the bare keyword. Keywords this build does not know become
/// [`StateReason::Other`], so a newer core does not break an older reader.
/// Build reasons from keywords with [`StateReason::from_keyword`], so a known keyword
/// never ends up in `Other` (which would read back as the named variant).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum StateReason {
    /// Out of labels.
    MediaEmpty,
    /// Labels must be loaded to continue.
    MediaNeeded,
    /// Labels jammed.
    MediaJam,
    /// Few labels left.
    MediaLow,
    /// Print head or cover open.
    CoverOpen,
    /// Ribbon out.
    MarkerSupplyEmpty,
    /// Ribbon low.
    MarkerSupplyLow,
    /// Print head too hot.
    HeadTooHot,
    /// Paused on the printer.
    Paused,
    /// Not reachable.
    Offline,
    /// Media rejected (for example a non-genuine roll on printers that check RFID).
    MediaNotAuthorized,
    /// Cutter failed.
    CutterError,
    /// Anything else, with the driver's keyword.
    Other(String),
}

const STATE_REASONS: [(&str, StateReason); 12] = [
    ("media-empty", StateReason::MediaEmpty),
    ("media-needed", StateReason::MediaNeeded),
    ("media-jam", StateReason::MediaJam),
    ("media-low", StateReason::MediaLow),
    ("cover-open", StateReason::CoverOpen),
    ("marker-supply-empty", StateReason::MarkerSupplyEmpty),
    ("marker-supply-low", StateReason::MarkerSupplyLow),
    ("head-too-hot", StateReason::HeadTooHot),
    ("paused", StateReason::Paused),
    ("offline", StateReason::Offline),
    ("media-not-authorized", StateReason::MediaNotAuthorized),
    ("cutter-error", StateReason::CutterError),
];

impl StateReason {
    /// The IPP keyword.
    ///
    /// Kept exhaustive in the defining crate so a new named variant cannot
    /// silently serialize as `other`.
    pub fn as_str(&self) -> &str {
        match self {
            Self::MediaEmpty => "media-empty",
            Self::MediaNeeded => "media-needed",
            Self::MediaJam => "media-jam",
            Self::MediaLow => "media-low",
            Self::CoverOpen => "cover-open",
            Self::MarkerSupplyEmpty => "marker-supply-empty",
            Self::MarkerSupplyLow => "marker-supply-low",
            Self::Paused => "paused",
            Self::Offline => "offline",
            Self::HeadTooHot => "head-too-hot",
            Self::CutterError => "cutter-error",
            Self::MediaNotAuthorized => "media-not-authorized",
            Self::Other(keyword) => keyword,
        }
    }

    /// Parse a keyword; unknown keywords become [`StateReason::Other`].
    pub fn from_keyword(k: &str) -> Self {
        STATE_REASONS
            .iter()
            .find(|(name, _)| *name == k)
            .map_or_else(|| Self::Other(k.to_string()), |(_, r)| r.clone())
    }
}

impl Serialize for StateReason {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StateReason {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let k = std::borrow::Cow::<str>::deserialize(d)?;
        Ok(Self::from_keyword(&k))
    }
}

/// Media the printer reports as loaded, when it can tell.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedMedia {
    /// Label width.
    pub width: Option<Um>,
    /// Label length; `None` for continuous media or unknown.
    pub length: Option<Um>,
    /// Kind of media.
    pub kind: Option<MediaKind>,
    /// Tracking in use.
    pub tracking: Option<MediaTracking>,
    /// Vendor code reported by the printer (for example from an RFID roll).
    pub vendor_code: Option<String>,
}

/// A printer status snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterStatus {
    /// Overall state.
    pub state: PrinterState,
    /// Reasons, ordered.
    pub reasons: BTreeSet<StateReason>,
    /// What the printer reports loaded, if it can.
    pub media: Option<LoadedMedia>,
    /// Odometer, if reported.
    pub labels_printed: Option<u64>,
    /// Labels still to print in the current batch, if reported.
    pub batch_remaining: Option<u32>,
    /// This reply announces a finished page (drivers with `Confirmation::PageReplies`).
    pub page_completed: bool,
    /// Last raw reply, for diagnostics only. Never logged in full.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub raw: Option<bytes::Bytes>,
}

impl PrinterStatus {
    /// An idle printer with no reasons.
    pub fn idle() -> Self {
        Self {
            state: PrinterState::Idle,
            reasons: BTreeSet::new(),
            media: None,
            labels_printed: None,
            batch_remaining: None,
            page_completed: false,
            raw: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_use_ipp_keywords() {
        let s = serde_json::to_string(&StateReason::MediaEmpty).unwrap_or_default();
        assert_eq!(s, "\"media-empty\"");
        let o = serde_json::to_string(&StateReason::Other("ribbon-wrinkled".into()))
            .unwrap_or_default();
        assert_eq!(o, "\"ribbon-wrinkled\"");
        assert_eq!(
            serde_json::from_str::<StateReason>("\"cover-open\"").ok(),
            Some(StateReason::CoverOpen)
        );
        assert_eq!(
            serde_json::from_str::<StateReason>("\"on-fire\"").ok(),
            Some(StateReason::Other("on-fire".into()))
        );
        assert_eq!(
            serde_json::to_string(&StateReason::Other("on-fire".into())).ok(),
            Some("\"on-fire\"".into())
        );
        for (k, r) in &STATE_REASONS {
            assert_eq!(serde_json::to_string(r).ok(), Some(format!("\"{k}\"")));
            assert_eq!(r.as_str(), *k, "as_str covers every table entry");
            assert_eq!(&StateReason::from_keyword(k), r);
        }
    }
}
