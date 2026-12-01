//! Validated names: flow ids, step ids, aliases, connection kinds and variable names.

use std::fmt;

use crate::limits;

/// `[a-z0-9][a-z0-9-]{0,max-1}`.
pub(crate) fn is_slug(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `[a-z][a-z0-9_]{0,max-1}`, the grammar of variable names and template variable keys.
pub(crate) fn is_ident(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

macro_rules! slug_type {
    ($(#[$m:meta])* $name:ident, $max:expr, $ok:expr) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// Parses the value; `None` when it does not follow the grammar.
            #[must_use]
            pub fn parse(s: &str) -> Option<Self> {
                (is_slug(s, $max) && $ok(s)).then(|| Self(s.to_owned()))
            }

            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

slug_type!(
    /// A flow id: `[a-z0-9][a-z0-9-]{0,63}`.
    FlowId,
    limits::MAX_FLOW_ID,
    |_: &str| true
);
slug_type!(
    /// A step id: `[a-z0-9][a-z0-9-]{0,39}`.
    StepId,
    limits::MAX_STEP_ID,
    |_: &str| true
);
slug_type!(
    /// An alias for a connection, printer or template: `[a-z0-9][a-z0-9-]{0,39}`; the
    /// word `local` is reserved for local notifications.
    Alias,
    limits::MAX_STEP_ID,
    |s: &str| s != "local"
);
slug_type!(
    /// An open connection kind such as `shopify`: `[a-z0-9][a-z0-9-]{0,31}`.
    ConnectionKind,
    limits::MAX_KIND,
    |_: &str| true
);

/// A variable name: `[a-z][a-z0-9_]{0,39}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VarName(String);

impl VarName {
    /// Parses the value; `None` when it does not follow the grammar.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        is_ident(s, limits::MAX_VAR_NAME).then(|| Self(s.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VarName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
