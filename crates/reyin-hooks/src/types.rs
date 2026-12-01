//! Validated identifiers.

use std::fmt;

/// Why an identifier was refused. A fixed sentence; the input is not repeated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum IdError {
    /// The connection id is empty, longer than 64 bytes, or has a byte outside `[a-z0-9_-]`.
    #[error("invalid connection id")]
    Connection,
    /// The topic is empty, longer than 128 bytes, or has a byte that is not printable ASCII.
    #[error("invalid topic")]
    Topic,
    /// The trigger name is empty, longer than 64 bytes, or has a byte outside `[a-z0-9_-]`.
    #[error("invalid trigger name")]
    Trigger,
}

/// The name of a connection: `[a-z0-9_-]{1,64}`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(String);

impl ConnectionId {
    /// The longest id, in bytes.
    pub const MAX_BYTES: usize = 64;

    /// Parses an id.
    ///
    /// # Errors
    ///
    /// [`IdError::Connection`] when the text does not follow the grammar.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        let ok = !s.is_empty()
            && s.len() <= Self::MAX_BYTES
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError::Connection)
        }
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ConnectionId({})", self.0)
    }
}

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An opaque topic string from a verified header: 1 to 128 printable ASCII bytes
/// (for example `orders/paid`).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Topic(String);

impl Topic {
    /// The longest topic, in bytes.
    pub const MAX_BYTES: usize = 128;

    /// Parses a topic.
    ///
    /// # Errors
    ///
    /// [`IdError::Topic`] when the text does not follow the grammar.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        let ok = !s.is_empty()
            && s.len() <= Self::MAX_BYTES
            && s.bytes().all(|b| (0x21..=0x7e).contains(&b));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError::Topic)
        }
    }

    /// The topic.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Topic({})", self.0)
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The name of a trigger of a connection (the key of its cursor): `[a-z0-9_-]{1,64}`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TriggerName(String);

impl TriggerName {
    /// The longest name, in bytes.
    pub const MAX_BYTES: usize = 64;

    /// Parses a name.
    ///
    /// # Errors
    ///
    /// [`IdError::Trigger`] when the text does not follow the grammar.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        let ok = !s.is_empty()
            && s.len() <= Self::MAX_BYTES
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(IdError::Trigger)
        }
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TriggerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TriggerName({})", self.0)
    }
}

impl fmt::Display for TriggerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_grammar_table() {
        for ok in ["a", "shopify", "shop-1_x", &"a".repeat(64)] {
            assert!(ConnectionId::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "A", "a b", "a/b", "a.b", "é", &"a".repeat(65)] {
            assert_eq!(ConnectionId::parse(bad), Err(IdError::Connection), "{bad}");
        }
    }

    #[test]
    fn trigger_grammar_table() {
        for ok in ["a", "orders-poll", &"a".repeat(64)] {
            assert!(TriggerName::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "A", "a b", "a/b", &"a".repeat(65)] {
            assert_eq!(TriggerName::parse(bad), Err(IdError::Trigger), "{bad}");
        }
    }

    #[test]
    fn topic_grammar_table() {
        for ok in ["orders/paid", "a", &"t".repeat(128)] {
            assert!(Topic::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a b", "a\nb", "é", &"t".repeat(129)] {
            assert_eq!(Topic::parse(bad), Err(IdError::Topic), "{bad}");
        }
    }
}
