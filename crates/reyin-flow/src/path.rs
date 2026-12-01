//! Paths: `root(.segment)*`, the only way a flow reads data.

use std::fmt;

use crate::limits;

/// The first segment of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Root {
    /// The event that started the run (`trigger.payload...`).
    Trigger,
    /// Flow variables.
    Vars,
    /// Output of an earlier step (`steps.<id>...`).
    Steps,
    /// Facts about the run.
    Run,
    /// The current row, only in `run_batch.mapping`.
    Item,
    /// The current row number, only in `run_batch.mapping`.
    Index,
}

impl Root {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "trigger" => Self::Trigger,
            "vars" => Self::Vars,
            "steps" => Self::Steps,
            "run" => Self::Run,
            "item" => Self::Item,
            "index" => Self::Index,
            _ => return None,
        })
    }

    /// The root as written.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trigger => "trigger",
            Self::Vars => "vars",
            Self::Steps => "steps",
            Self::Run => "run",
            Self::Item => "item",
            Self::Index => "index",
        }
    }
}

/// A parsed path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Path {
    root: Root,
    rest: Vec<String>,
}

impl Path {
    /// Parses a path. `None` for anything outside the grammar: an unknown root
    /// (so `secret.x` is not a path), an empty or over-long segment, a segment
    /// character outside `[A-Za-z0-9_-]`, more than 12 segments, or a root that needs
    /// a segment (`trigger`, `vars`, `steps`, `run`) given alone, or `index` with one.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.split('.');
        let root = Root::parse(it.next()?)?;
        let mut rest = Vec::new();
        for seg in it {
            let ok = !seg.is_empty()
                && seg.len() <= limits::MAX_SEGMENT_CHARS
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !ok {
                return None;
            }
            rest.push(seg.to_owned());
            if rest.len() + 1 > limits::MAX_PATH_SEGMENTS {
                return None;
            }
        }
        let needs_segment = matches!(root, Root::Trigger | Root::Vars | Root::Steps | Root::Run);
        if (needs_segment && rest.is_empty()) || (root == Root::Index && !rest.is_empty()) {
            return None;
        }
        Some(Self { root, rest })
    }

    /// The root.
    #[must_use]
    pub fn root(&self) -> Root {
        self.root
    }

    /// The segments after the root.
    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.rest
    }

    /// Whether the path is `trigger.payload` or below it.
    #[must_use]
    pub fn is_trigger_payload(&self) -> bool {
        self.root == Root::Trigger && self.rest.first().is_some_and(|s| s == "payload")
    }
}

impl Path {
    /// Whether the path names a field below `trigger.payload` (not the whole payload).
    #[must_use]
    pub fn has_payload_field(&self) -> bool {
        self.is_trigger_payload() && self.rest.len() >= 2
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.root.as_str())?;
        for s in &self.rest {
            write!(f, ".{s}")?;
        }
        Ok(())
    }
}
