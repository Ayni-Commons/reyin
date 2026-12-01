//! What a run record keeps of the data it handled: redacted excerpts.
//!
//! A run row shows the *shape* of a payload and of each step output, never the content.
//! Every scalar becomes `"<redacted>"` unless the flow's `history.keep` lists its path;
//! `history.redact` always wins, even under a kept parent; a key that names a credential is
//! replaced whatever the flow says. An excerpt is bounded (2 KiB by the same estimate as
//! [`crate::ports::payload_fits`]) and says so with a `"<truncated>"` marker.
//!
//! The resume context of a run is a different thing: it is bounded, kept only until the run
//! ends and is never part of a history view. This module is for the part that stays.

use serde_json::{Map, Value};

use crate::limits;
use crate::model::HistoryPolicy;
use crate::path::Path;
use crate::ports::payload_fits;
use crate::secrets::{credential_name, strict_secret_shape};

/// The replacement for a value that must not be shown.
pub const REDACTED: &str = "<redacted>";
/// The marker where an excerpt was cut.
pub const TRUNCATED: &str = "<truncated>";

/// Deepest level an excerpt shows; deeper values are cut.
const MAX_LEVELS: usize = 8;
/// Longest kept string, in characters.
const MAX_KEPT_CHARS: usize = 256;
/// Budget left in reserve for the marker that closes a cut excerpt.
const RESERVE: usize = 24;

/// Whether an object key names a credential. The nine names of the design (`authorization`,
/// `cookie`, `secret`, `token`, `password`, `api_key`, `api-key`, `signature`, `hmac`, any
/// case, as part of the key) plus everything the flow checker treats as a credential name.
#[must_use]
pub fn is_secret_key(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    credential_name(name) || n.contains("cookie") || n.contains("hmac")
}

/// Paths below `trigger.payload`, as segment lists relative to the payload. A path that is
/// not below the payload cannot reach a payload value and is ignored.
fn relative(paths: Option<&Vec<Path>>) -> Vec<Vec<&str>> {
    paths
        .into_iter()
        .flatten()
        .filter(|p| p.is_trigger_payload())
        .map(|p| p.segments().iter().skip(1).map(String::as_str).collect())
        .collect()
}

/// `p` is `prefix` or below it.
fn under(p: &[String], prefix: &[&str]) -> bool {
    p.len() >= prefix.len() && p.iter().zip(prefix).all(|(a, b)| a == b)
}

struct Walk<'a> {
    keep: Vec<Vec<&'a str>>,
    redact: Vec<Vec<&'a str>>,
    left: usize,
}

impl Walk<'_> {
    fn take(&mut self, n: usize) -> bool {
        if n > self.left {
            false
        } else {
            self.left -= n;
            true
        }
    }

    fn kept(&self, path: &[String]) -> bool {
        self.keep.iter().any(|k| under(path, k))
    }

    fn redacted(&self, path: &[String]) -> bool {
        self.redact.iter().any(|r| under(path, r))
    }

    fn cut(&mut self) -> Value {
        self.left = self.left.saturating_sub(RESERVE.min(self.left));
        Value::String(TRUNCATED.to_owned())
    }

    fn hidden(&mut self) -> Value {
        if self.take(REDACTED.len() + 4) {
            Value::String(REDACTED.to_owned())
        } else {
            self.cut()
        }
    }

    fn scalar(&mut self, v: &Value, path: &[String]) -> Value {
        let shown = match v {
            Value::Null => return Value::Null,
            Value::String(s) if self.kept(path) && !strict_secret_shape(s) => {
                let mut t: String = s.chars().take(MAX_KEPT_CHARS).collect();
                if t.len() < s.len() {
                    t.push_str(TRUNCATED);
                }
                Value::String(t)
            }
            Value::Bool(_) | Value::Number(_) if self.kept(path) => v.clone(),
            _ => Value::String(REDACTED.to_owned()),
        };
        let cost = match &shown {
            Value::String(s) => s.len().saturating_add(4),
            _ => 20,
        };
        if self.take(cost) { shown } else { self.cut() }
    }

    fn go(&mut self, v: &Value, path: &mut Vec<String>) -> Value {
        if self.redacted(path) {
            return self.hidden();
        }
        if path.len() >= MAX_LEVELS {
            return self.cut();
        }
        match v {
            Value::Object(m) => {
                if !self.take(4) {
                    return self.cut();
                }
                let mut out = Map::new();
                for (k, x) in m {
                    if self.left <= RESERVE {
                        out.insert(TRUNCATED.to_owned(), Value::Bool(true));
                        break;
                    }
                    if !self.take(k.len().saturating_add(4)) {
                        out.insert(TRUNCATED.to_owned(), Value::Bool(true));
                        break;
                    }
                    if is_secret_key(k) {
                        let r = self.hidden();
                        out.insert(k.clone(), r);
                        continue;
                    }
                    path.push(k.clone());
                    let shown = self.go(x, path);
                    path.pop();
                    out.insert(k.clone(), shown);
                }
                Value::Object(out)
            }
            Value::Array(a) => {
                if !self.take(4) {
                    return self.cut();
                }
                let mut out = Vec::new();
                for (i, x) in a.iter().enumerate() {
                    if self.left <= RESERVE {
                        out.push(Value::String(TRUNCATED.to_owned()));
                        break;
                    }
                    path.push(i.to_string());
                    out.push(self.go(x, path));
                    path.pop();
                }
                Value::Array(out)
            }
            other => self.scalar(other, path),
        }
    }
}

fn excerpt(v: &Value, policy: Option<&HistoryPolicy>) -> Value {
    let (keep, redact) = policy.map_or((Vec::new(), Vec::new()), |p| {
        (relative(p.keep.as_ref()), relative(p.redact.as_ref()))
    });
    let mut w = Walk {
        keep,
        redact,
        left: limits::MAX_EXCERPT_BYTES,
    };
    let out = w.go(v, &mut Vec::new());
    // The walk counts with the estimate of `payload_fits`; the check is the guarantee.
    if payload_fits(&out, limits::MAX_EXCERPT_BYTES) {
        out
    } else {
        Value::String(TRUNCATED.to_owned())
    }
}

/// The excerpt of a trigger payload for the run row: its shape, with the values at the
/// flow's `history.keep` paths shown (minus `history.redact`).
#[must_use]
pub fn payload_excerpt(payload: &Value, policy: Option<&HistoryPolicy>) -> Value {
    excerpt(payload, policy)
}

/// The excerpt of a step output: its shape only. No `keep` applies to outputs.
#[must_use]
pub fn output_excerpt(output: &Value) -> Value {
    excerpt(output, None)
}
