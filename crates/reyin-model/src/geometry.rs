//! Rectangles, margins and rotations in micrometres or dots.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::units::Um;

/// A rectangle in micrometres; origin top-left in reading orientation.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge.
    pub x: Um,
    /// Top edge.
    pub y: Um,
    /// Width.
    pub w: Um,
    /// Height.
    pub h: Um,
}

/// A rectangle on the device grid, in dots.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

/// A clockwise rotation; serialized as the number of degrees (0, 90, 180, 270).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    /// No rotation.
    #[default]
    R0,
    /// 90 degrees clockwise.
    R90,
    /// 180 degrees.
    R180,
    /// 270 degrees clockwise.
    R270,
}

impl Rotation {
    /// Degrees clockwise.
    pub const fn degrees(self) -> u16 {
        match self {
            Self::R0 => 0,
            Self::R90 => 90,
            Self::R180 => 180,
            Self::R270 => 270,
        }
    }

    /// The rotation for a number of degrees, if it is a multiple of 90 in 0..360.
    pub const fn from_degrees(deg: u16) -> Option<Self> {
        match deg {
            0 => Some(Self::R0),
            90 => Some(Self::R90),
            180 => Some(Self::R180),
            270 => Some(Self::R270),
            _ => None,
        }
    }
}

impl Serialize for Rotation {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u16(self.degrees())
    }
}

impl<'de> Deserialize<'de> for Rotation {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let deg = u16::deserialize(d)?;
        Self::from_degrees(deg).ok_or_else(|| {
            serde::de::Error::custom(format!("rotation must be 0, 90, 180 or 270, got {deg}"))
        })
    }
}

/// Margins (the safe area) in micrometres.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Margins {
    /// Top margin.
    pub top: Um,
    /// Right margin.
    pub right: Um,
    /// Bottom margin.
    pub bottom: Um,
    /// Left margin.
    pub left: Um,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_serializes_as_degrees() {
        assert_eq!(
            serde_json::to_string(&Rotation::R270).unwrap_or_default(),
            "270"
        );
        assert_eq!(
            serde_json::from_str::<Rotation>("90").ok(),
            Some(Rotation::R90)
        );
        assert!(serde_json::from_str::<Rotation>("45").is_err());
        assert!(serde_json::from_str::<Rotation>("-90").is_err());
        assert!(serde_json::from_str::<Rotation>("\"90\"").is_err());
    }
}
