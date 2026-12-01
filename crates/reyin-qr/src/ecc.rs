//! Error-correction levels.

/// Error correction level for a QR symbol.
///
/// `M` is the default. `L` is allowed because it
/// gives the smallest symbol and so the largest modules for a dense payload on a
/// low-resolution printer; renders at `L`, and fits that had to fall back to a
/// level below the requested one, carry a "may not scan" warning at render time.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ecc {
    /// Low: ~7 % of codewords recoverable. Smallest symbol, least tolerant of dirt,
    /// dot gain and damage.
    L,
    /// Medium: ~15 % of codewords recoverable. The default.
    M,
    /// Quartile: ~25 % recoverable. Suggested for handled labels and required for logos.
    Q,
    /// High: ~30 % recoverable. Harsh environments.
    H,
}

impl Ecc {
    /// All levels from `self` upwards, in ascending strength.
    pub(crate) fn and_stronger(self) -> impl Iterator<Item = Ecc> {
        [Ecc::L, Ecc::M, Ecc::Q, Ecc::H]
            .into_iter()
            .skip_while(move |&e| e < self)
    }

    /// The levels below `self`, strongest first.
    pub(crate) fn weaker(self) -> impl Iterator<Item = Ecc> {
        [Ecc::H, Ecc::Q, Ecc::M, Ecc::L]
            .into_iter()
            .skip_while(move |&e| e >= self)
    }

    /// Map to the encoder's level.
    pub(crate) fn to_qgen(self) -> qrcodegen::QrCodeEcc {
        match self {
            Ecc::L => qrcodegen::QrCodeEcc::Low,
            Ecc::M => qrcodegen::QrCodeEcc::Medium,
            Ecc::Q => qrcodegen::QrCodeEcc::Quartile,
            Ecc::H => qrcodegen::QrCodeEcc::High,
        }
    }

    /// Fraction of the data area a centred logo may cover at this level (half of the
    /// level's recovery capacity).
    pub(crate) fn logo_ratio(self) -> f64 {
        match self {
            Ecc::L => 0.035, // half of ~7 %
            Ecc::M => 0.075, // half of ~15 %
            Ecc::Q => 0.125, // half of ~25 %
            Ecc::H => 0.15,  // half of ~30 %
        }
    }
}
