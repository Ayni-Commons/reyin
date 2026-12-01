use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::BatchError;

/// The identifier of a batch: a ULID in its 26-character text form.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct BatchId(String);

impl BatchId {
    /// A new identifier (time-ordered).
    pub fn new() -> Self {
        Self(ulid::Ulid::new().to_string())
    }

    /// The text form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for BatchId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for BatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for BatchId {
    type Err = BatchError;

    /// Accepts only a valid ULID (stored in its canonical upper-case form).
    fn from_str(s: &str) -> Result<Self, BatchError> {
        let id = ulid::Ulid::from_string(s).map_err(|_| BatchError::InvalidSpec { field: "id" })?;
        Ok(Self(id.to_string()))
    }
}

impl<'de> Deserialize<'de> for BatchId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse()
            .map_err(|_| serde::de::Error::custom("invalid batch id"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_garbage() {
        let id = BatchId::new();
        assert_eq!(id.to_string().len(), 26);
        assert_eq!(id.to_string().parse::<BatchId>().unwrap(), id);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<BatchId>(&json).unwrap(), id);
        assert!("not-a-ulid".parse::<BatchId>().is_err());
        assert!(serde_json::from_str::<BatchId>("\"x\"").is_err());
    }
}
