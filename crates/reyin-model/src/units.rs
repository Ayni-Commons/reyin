//! Lengths in micrometres, device positions in dots, and conversions between them.

use serde::{Deserialize, Serialize};

/// Micrometres per inch.
pub const UM_PER_INCH: i64 = 25_400;

/// Length in micrometres. All stored geometry uses this.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(transparent)]
pub struct Um(pub i32);

/// A count of print-head dots.
#[derive(
    Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(transparent)]
pub struct Dots(pub u32);

/// Resolution in dots per inch; x and y differ on some printers (for example 300×600).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Dpi {
    /// Horizontal resolution (across the print head).
    pub x: u16,
    /// Vertical resolution (along the feed direction).
    pub y: u16,
}

impl Dpi {
    /// The same resolution in both directions.
    pub const fn square(dpi: u16) -> Self {
        Self { x: dpi, y: dpi }
    }
}

/// Divide rounding half away from zero (for non-negative divisors).
fn div_round(n: i64, d: i64) -> i64 {
    if n >= 0 {
        (n + d / 2) / d
    } else {
        -((-n + d / 2) / d)
    }
}

impl Um {
    /// Whole millimetres to micrometres (`mm * 1000`), saturating.
    pub const fn from_mm(mm: i32) -> Self {
        Self(mm.saturating_mul(1000))
    }

    /// Inches to micrometres, rounded to the nearest micrometre and saturating.
    pub fn from_inches_f(inches: f64) -> Self {
        let v = (inches * UM_PER_INCH as f64).round();
        // `as` saturates for out-of-range floats and maps NaN to 0.
        Self(v as i32)
    }

    /// Convert to dots at `dpi`: `round(um * dpi / 25 400)`, rounding half away from
    /// zero and saturating at 0 for negative lengths.
    pub fn to_dots(self, dpi: u16) -> Dots {
        let n = i64::from(self.0) * i64::from(dpi);
        let v = div_round(n, UM_PER_INCH);
        Dots(v.clamp(0, i64::from(u32::MAX)) as u32)
    }
}

impl Dots {
    /// Convert to micrometres at `dpi`, rounding half away from zero and saturating.
    /// A `dpi` of 0 yields 0.
    pub fn to_um(self, dpi: u16) -> Um {
        if dpi == 0 {
            return Um(0);
        }
        let v = div_round(i64::from(self.0) * UM_PER_INCH, i64::from(dpi));
        Um(v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }
}

/// Serde helper: a [`Um`] written as millimetres (`6.35`), for hand-written files.
///
/// Rejects non-finite, negative and out-of-range values; rounds to the nearest micrometre.
pub mod mm_serde {
    use super::Um;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    /// Serialize as millimetres.
    pub fn serialize<S: Serializer>(v: &Um, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(f64::from(v.0) / 1000.0)
    }

    /// Deserialize from millimetres (integer or float).
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Um, D::Error> {
        let mm = f64::deserialize(d)?;
        let um = (mm * 1000.0).round();
        if !um.is_finite() || um < 0.0 || um > f64::from(i32::MAX) {
            return Err(D::Error::custom(format!("length {mm} mm is out of range")));
        }
        Ok(Um(um as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_resolutions() {
        // 1 inch is exactly dpi dots at every resolution.
        for dpi in [152u16, 203, 300, 600] {
            assert_eq!(Um(25_400).to_dots(dpi), Dots(u32::from(dpi)));
            assert_eq!(Dots(u32::from(dpi)).to_um(dpi), Um(25_400));
        }
        // 4 in at 203 dpi = 812 dots; 100 mm at 203 dpi = 799.2 -> 799; at 300 dpi = 1181.1 -> 1181.
        assert_eq!(Um::from_inches_f(4.0).to_dots(203), Dots(812));
        assert_eq!(Um::from_mm(100).to_dots(203), Dots(799));
        assert_eq!(Um::from_mm(100).to_dots(300), Dots(1181));
        assert_eq!(Um::from_mm(62).to_dots(300), Dots(732));
        assert_eq!(Um::from_mm(58).to_dots(152), Dots(347));
        assert_eq!(Um::from_mm(10).to_dots(600), Dots(236));
    }

    #[test]
    fn rounds_half_away_from_zero() {
        // 0.5 dot at 254 dpi is 50 um.
        assert_eq!(Um(50).to_dots(254), Dots(1));
        assert_eq!(Um(49).to_dots(254), Dots(0));
        assert_eq!(Dots(1).to_um(508), Um(50));
    }

    #[test]
    fn negative_lengths_saturate_at_zero() {
        assert_eq!(Um(-1000).to_dots(203), Dots(0));
        assert_eq!(Um(i32::MIN).to_dots(600), Dots(0));
    }

    #[test]
    fn extremes_do_not_overflow() {
        assert_eq!(Um(i32::MAX).to_dots(u16::MAX), Dots(u32::MAX));
        assert_eq!(Dots(u32::MAX).to_um(1), Um(i32::MAX));
        assert_eq!(Dots(5).to_um(0), Um(0));
        assert_eq!(Um::from_inches_f(f64::NAN), Um(0));
        assert_eq!(Um::from_inches_f(1e12), Um(i32::MAX));
        assert_eq!(Um::from_mm(i32::MAX), Um(i32::MAX));
    }
}
